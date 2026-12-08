//! The `isolated` label on the per-CPU `cpu_usage` series.
//!
//! Each present CPU's `cpu_usage` and `cpu_usage_exited_tasks` slots carry
//! `isolated="true"` when the CPU is in `/sys/devices/system/cpu/isolated`
//! and `isolated="false"` otherwise. A query can then
//! split CPU time between isolated and housekeeping CPUs, e.g.
//! `sum(irate(cpu_usage{isolated="false"}[5m]))`.
//!
//! This sampler reads the list once at init, so the label is on the series
//! from the first snapshot. `cpu_cores`, which reads the same file on every
//! refresh to count isolated CPUs, passes each list it reads to [`apply`],
//! which relabels only when the list differs from the one applied last. With
//! the `cpu_cores` sampler disabled the labels keep their startup values. A
//! CPU whose label changes becomes a new series. Without the file (a kernel that
//! does not have it) no CPU is labelled.

use super::stats::{CPU_USAGE_EXITED, CPU_USAGE_SYSTEM, CPU_USAGE_USER};

use metriken::CounterGroup;
use std::sync::Mutex;

/// The kernel's list of CPUs isolated from scheduler load balancing: those
/// named by `isolcpus=` with the `domain` flag (a bare CPU list implies it;
/// `isolcpus=managed_irq,4-31` alone isolates nothing here). The load balancer
/// places no work there. The kernel removes them from init's affinity mask at
/// boot, but a task's mask can include them again (on a Debian 13 host,
/// services that systemd started had every CPU), so `nproc` can count them.
pub const ISOLATED: &str = "/sys/devices/system/cpu/isolated";

/// The label key.
pub const LABEL: &str = "isolated";

/// The groups that carry the label: the members of the `cpu_usage_cpu`
/// acquisition group.
static GROUPS: [&CounterGroup; 3] = [&CPU_USAGE_USER, &CPU_USAGE_SYSTEM, &CPU_USAGE_EXITED];

/// The isolated list applied last, or `None` before `cpu_usage` has been
/// initialized (it is disabled, or not yet started), when [`apply`] does
/// nothing.
static APPLIED: Mutex<Option<Vec<usize>>> = Mutex::new(None);

/// Label the slots from `isolated`, and from then on let [`apply`] relabel
/// them. Called by `cpu_usage`'s init.
pub fn enable(isolated: Vec<usize>) {
    enable_in(
        &APPLIED,
        &GROUPS,
        &crate::agent::bpf::present_cpus(),
        isolated,
    );
}

/// Relabel the slots when `isolated` differs from the list applied last.
/// Does nothing while `cpu_usage` is not running, so a disabled sampler's
/// groups gain no metadata.
pub fn apply(isolated: &[usize]) {
    apply_in(&APPLIED, &GROUPS, crate::agent::bpf::present_cpus, isolated);
}

fn enable_in(
    applied: &Mutex<Option<Vec<usize>>>,
    groups: &[&CounterGroup],
    cpus: &[usize],
    isolated: Vec<usize>,
) {
    let mut applied = applied.lock().unwrap_or_else(|e| e.into_inner());
    label(groups, cpus, &isolated);
    *applied = Some(isolated);
}

/// Returns whether it relabelled. `cpus` is called only then.
fn apply_in(
    applied: &Mutex<Option<Vec<usize>>>,
    groups: &[&CounterGroup],
    cpus: impl FnOnce() -> Vec<usize>,
    isolated: &[usize],
) -> bool {
    let mut applied = applied.lock().unwrap_or_else(|e| e.into_inner());
    match applied.as_mut() {
        Some(last) if last != isolated => {
            label(groups, &cpus(), isolated);
            *last = isolated.to_vec();
            true
        }
        _ => false,
    }
}

/// The label value for `cpu`.
fn value(isolated: &[usize], cpu: usize) -> &'static str {
    if isolated.binary_search(&cpu).is_ok() {
        "true"
    } else {
        "false"
    }
}

/// Set the label on every slot in `cpus` of every group. `isolated` is sorted
/// (`parse_cpu_list` returns it so).
///
/// Not atomic: a snapshot taken while this runs can see some CPUs (or one
/// CPU's three groups) under the old value and the rest under the new, for
/// one interval. A relabel happens only when the kernel's isolated list
/// changes, and `isolcpus=` sets that list at boot; making the relabel atomic
/// would need a lock the snapshot path takes, so the mixed interval is
/// accepted.
fn label(groups: &[&CounterGroup], cpus: &[usize], isolated: &[usize]) {
    for cpu in cpus {
        let value = value(isolated, *cpu);
        for group in groups {
            group.insert_metadata(*cpu, LABEL.to_string(), value.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cpu_is_labelled_by_membership() {
        static GROUP: CounterGroup = CounterGroup::new(8);
        label(&[&GROUP], &[0, 1, 2, 3], &[1, 3]);
        let got: Vec<_> = (0..4)
            .map(|cpu| GROUP.load_metadata(cpu).unwrap()[LABEL].clone())
            .collect();
        assert_eq!(got, ["false", "true", "false", "true"]);
        // A CPU that is not present gets no label.
        assert!(GROUP.load_metadata(4).is_none());

        // The isolated set changes: the labels follow.
        label(&[&GROUP], &[0, 1, 2, 3], &[0]);
        let got: Vec<_> = (0..4)
            .map(|cpu| GROUP.load_metadata(cpu).unwrap()[LABEL].clone())
            .collect();
        assert_eq!(got, ["true", "false", "false", "false"]);
    }

    #[test]
    fn apply_relabels_only_after_enable_and_only_on_a_change() {
        static GROUP: CounterGroup = CounterGroup::new(8);
        static APPLIED: Mutex<Option<Vec<usize>>> = Mutex::new(None);
        let cpus = || vec![0, 1, 2, 3];
        let label_of = |cpu| GROUP.load_metadata(cpu).map(|m| m[LABEL].clone());

        // Before enable (cpu_usage disabled or not started): nothing.
        assert!(!apply_in(&APPLIED, &[&GROUP], cpus, &[1]));
        assert_eq!(label_of(1), None);

        enable_in(&APPLIED, &[&GROUP], &cpus(), vec![1]);
        assert_eq!(label_of(1).as_deref(), Some("true"));

        // The same list: no relabel, and the CPU list is not even read.
        assert!(!apply_in(&APPLIED, &[&GROUP], || unreachable!(), &[1]));

        // A different list: relabelled.
        assert!(apply_in(&APPLIED, &[&GROUP], cpus, &[2]));
        assert_eq!(label_of(1).as_deref(), Some("false"));
        assert_eq!(label_of(2).as_deref(), Some("true"));
    }
}
