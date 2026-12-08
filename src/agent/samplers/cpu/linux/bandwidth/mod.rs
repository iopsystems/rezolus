//! Collects CPU CFS bandwidth control and throttling stats using BPF and traces:
//! * `tg_set_bandwidth` on 6.17+, else `tg_set_cfs_bandwidth` (fexit when the
//!   kernel's BTF has it, else kprobe)
//! * `throttle_cfs_rq` (fentry when the kernel's BTF has it, else kprobe)
//! * `unthrottle_cfs_rq` (fentry when the kernel's BTF has it, else kprobe)
//! * `sched_cfs_period_timer` (fexit when the kernel's BTF has it, else kprobe)
//!
//! And produces these stats:
//! * `cgroup_cpu_bandwidth_quota`
//! * `cgroup_cpu_bandwidth_period_duration`
//! * `cgroup_cpu_throttled_time`
//! * `cgroup_cpu_throttled`
//! * `cgroup_cpu_bandwidth_periods`
//! * `cgroup_cpu_bandwidth_throttled_periods`
//! * `cgroup_cpu_bandwidth_throttled_time`
//!
//! And counts the events that can change a cgroup's cpuset (cgroup creation,
//! v1 rename and removal, the cpuset controller enabled or disabled, cpuset
//! and partition writes, CPU hotplug), reading cgroupfs after one, on a
//! thread of its own and at most once per `interval` (default 10s), to
//! produce `cgroup_cpuset_cpus`; see [`cpuset`].

const NAME: &str = "cpu_bandwidth";

mod bpf {
    include!(concat!(env!("OUT_DIR"), "/cpu_bandwidth.bpf.rs"));
}

mod cpuset;
mod stats;

use bpf::*;
use stats::*;

use crate::agent::*;

use std::sync::Arc;

unsafe impl plain::Plain for bpf::types::cgroup_info {}
unsafe impl plain::Plain for bpf::types::bandwidth_info {}

impl_cgroup_info!(bpf::types::cgroup_info);

/// The metrics a cgroup id reaches, one list per acquisition group.
///
/// One id spans several groups, and each group's schema carries its own copy
/// of the labels, so each group's metrics need their own entry.
static CGROUP_IDENTITY: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_GROUPS);

static CGROUP_IDENTITY_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] = &[
    &[
        &CGROUP_CPU_BANDWIDTH_QUOTA,
        &CGROUP_CPU_BANDWIDTH_PERIOD_DURATION,
    ],
    &[&CGROUP_CPU_BANDWIDTH_PERIODS],
    &[&CGROUP_CPU_BANDWIDTH_THROTTLED_PERIODS],
    &[&CGROUP_CPU_BANDWIDTH_THROTTLED_TIME],
    &[&CGROUP_CPU_THROTTLED],
    &[&CGROUP_CPU_THROTTLED_TIME],
];

fn handle_cgroup_info(data: &[u8]) -> i32 {
    process_cgroup_info::<bpf::types::cgroup_info>(data, &CGROUP_IDENTITY)
}

/// The kernel's "no quota" spelling: `RUNTIME_INF`, defined as `(u64)~0ULL`.
const RUNTIME_INF: u64 = u64::MAX;

/// What `cgroup_cpu_bandwidth_quota` reports for an unquota'd cgroup.
///
/// Negative, so it cannot be read as a nanosecond count, and distinct from `0`
/// — which is what an unwritten gauge slot reads as, and so cannot mean
/// "unlimited" without colliding with "never observed".
const QUOTA_UNLIMITED: i64 = -1;

/// Map a raw CFS quota onto the gauge.
///
/// Every cgroup written as `cpu.max = "max <period>"` arrives here as
/// `RUNTIME_INF`, which is the common case rather than an edge one: that is what
/// a Kubernetes pod with no CPU limit gets. Left to the plain `as i64` cast it
/// would land on `-1` anyway, but by accident of two's complement rather than by
/// decision — so name the sentinel and document it on the metric.
fn quota_gauge(quota: u64) -> i64 {
    if quota == RUNTIME_INF {
        QUOTA_UNLIMITED
    } else {
        quota as i64
    }
}

fn handle_bandwidth_info(data: &[u8]) -> i32 {
    let mut bandwidth_info = bpf::types::bandwidth_info::default();

    if plain::copy_from_bytes(&mut bandwidth_info, data).is_ok() {
        let id = bandwidth_info.id;
        let quota = bandwidth_info.quota;
        let period = bandwidth_info.period;

        if id < MAX_CGROUPS as u32 {
            let _ = CGROUP_CPU_BANDWIDTH_QUOTA.set(id as usize, quota_gauge(quota));
            let _ = CGROUP_CPU_BANDWIDTH_PERIOD_DURATION.set(id as usize, period as i64);
        }
    }

    0
}

/// The hooks with one kernel function each, `(function, fentry/fexit
/// program, kprobe program)`. All three live behind `CONFIG_CFS_BANDWIDTH`,
/// so on a kernel built without it none exists, and an fentry program naming
/// a target the kernel's BTF does not have fails to LOAD, which takes the
/// whole sampler down with it. The kprobe twins miss at attach instead, which
/// is tolerated and reported as unsupported. See `kernel_can_fentry`.
const HOOKS: [(&str, &str, &str); 3] = [
    (
        "throttle_cfs_rq",
        "throttle_cfs_rq_fentry",
        "throttle_cfs_rq_kprobe",
    ),
    (
        "unthrottle_cfs_rq",
        "unthrottle_cfs_rq_fentry",
        "unthrottle_cfs_rq_kprobe",
    ),
    (
        "sched_cfs_period_timer",
        "sched_cfs_period_timer_fexit",
        "sched_cfs_period_timer_kprobe",
    ),
];

/// The cpu.max write hook, `(function, fexit program, kprobe program)`, one
/// pair per kernel function. Kernel 6.17 added `tg_set_bandwidth`, which
/// validates the write and calls `tg_set_cfs_bandwidth`. From 6.17 that is
/// its only caller and `tg_set_cfs_bandwidth` takes microseconds instead of
/// nanoseconds; the 6.18 and 7.2 builds measured inline it, and a probe on
/// it fails with ENOENT there.
const SET_BANDWIDTH_HOOKS: [(&str, &str, &str); 2] = [
    (
        "tg_set_bandwidth",
        "tg_set_bandwidth_fexit",
        "tg_set_bandwidth_kprobe",
    ),
    (
        "tg_set_cfs_bandwidth",
        "tg_set_cfs_bandwidth_fexit",
        "tg_set_cfs_bandwidth_kprobe",
    ),
];

/// A cpuset hook, `(function, fexit program, kretprobe program)`.
type Hook = (&'static str, &'static str, &'static str);

/// The events after which `cgroup_cpuset_cpus` is read again, each with the
/// functions that can report it: `(label, hooks)`. An event is covered when
/// the kernel has at least one of its functions; each function present gets
/// one program, and a missing one gets none. Each function has an
/// out-of-line symbol to attach to: its address is taken (a kernfs, cftype
/// or cgroup_subsys callback, or a work function) or it is called from
/// another file. See the comment above the programs in mod.bpf.c.
const CPUSET_EVENTS: [(&str, &[Hook]); 6] = [
    (
        "cpuset: cgroup creation",
        &[
            (
                "cgroup_mkdir",
                "cgroup_mkdir_fexit",
                "cgroup_mkdir_kretprobe",
            ),
            // A v1 rename publishes the cgroup under its new path. cgroup v2
            // has no rename, and the event is covered by cgroup_mkdir alone.
            (
                "cgroup1_rename",
                "cgroup1_rename_fexit",
                "cgroup1_rename_kretprobe",
            ),
        ],
    ),
    (
        "cpuset: cgroup removal",
        &[
            (
                "cgroup_rmdir",
                "cgroup_rmdir_fexit",
                "cgroup_rmdir_kretprobe",
            ),
            // Before 6.15, removing a partition root gives its CPUs back to
            // the parent here, in work queued after cgroup_rmdir returns
            // (from 6.15 cpuset_css_killed does it inside cgroup_rmdir).
            (
                "cpuset_css_offline",
                "cpuset_css_offline_fexit",
                "cpuset_css_offline_kretprobe",
            ),
        ],
    ),
    (
        "cpuset: controller enabled or disabled",
        &[(
            "cgroup_subtree_control_write",
            "cgroup_subtree_control_write_fexit",
            "cgroup_subtree_control_write_kretprobe",
        )],
    ),
    (
        "cpuset: cpuset.cpus writes",
        &[(
            "cpuset_write_resmask",
            "cpuset_write_resmask_fexit",
            "cpuset_write_resmask_kretprobe",
        )],
    ),
    (
        "cpuset: partition changes",
        &[
            (
                "cpuset_partition_write",
                "cpuset_partition_write_fexit",
                "cpuset_partition_write_kretprobe",
            ),
            (
                "sched_partition_write",
                "sched_partition_write_fexit",
                "sched_partition_write_kretprobe",
            ),
        ],
    ),
    (
        "cpuset: CPU hotplug",
        &[
            (
                "cpuset_update_active_cpus",
                "cpuset_update_active_cpus_fexit",
                "cpuset_update_active_cpus_kretprobe",
            ),
            (
                "cpuset_hotplug_workfn",
                "cpuset_hotplug_workfn_fexit",
                "cpuset_hotplug_workfn_kretprobe",
            ),
        ],
    ),
];

/// Which cpuset hook programs to leave unloaded, and which events no function
/// of this kernel covers.
#[derive(Debug, Default, PartialEq)]
struct CpusetPrograms {
    /// The kretprobe where fentry can attach, else the fexit, and both where
    /// the kernel lacks the function: an fexit naming a function missing from
    /// BTF fails to load, and takes the whole skeleton with it.
    disabled: Vec<&'static str>,
    /// One `(program, label, reason)` per uncovered event, for
    /// `unavailable_programs`, so the sampler reads unsupported rather than
    /// healthy while `cgroup_cpuset_cpus` can go stale. Empty when the host
    /// has no cpuset hierarchy, where every program is in `disabled`: there
    /// is nothing to read, so no probe is attached.
    unavailable: Vec<(&'static str, &'static str, &'static str)>,
}

fn cpuset_programs(
    can_fentry: impl Fn(&str) -> bool,
    has_function: impl Fn(&str) -> bool,
    has_hierarchy: bool,
) -> CpusetPrograms {
    let mut programs = CpusetPrograms::default();
    for (label, hooks) in CPUSET_EVENTS {
        // No hierarchy: nothing to read, so no event is worth a probe.
        if !has_hierarchy {
            for (_, fexit, kretprobe) in hooks.iter().copied() {
                programs.disabled.extend([fexit, kretprobe]);
            }
            continue;
        }
        let mut covered = false;
        for (function, fexit, kretprobe) in hooks.iter().copied() {
            if can_fentry(function) {
                programs.disabled.push(kretprobe);
                covered = true;
            } else if has_function(function) {
                debug!("{NAME}: fentry cannot attach to `{function}`, using a kretprobe");
                programs.disabled.push(fexit);
                covered = true;
            } else {
                programs.disabled.extend([fexit, kretprobe]);
            }
        }
        if !covered {
            // Reported through the first function's fexit, taken back out of
            // `disabled` so it is named once.
            let fexit = hooks[0].1;
            programs.disabled.retain(|p| *p != fexit);
            programs.unavailable.push((
                fexit,
                label,
                "no hook function in this kernel; cgroup_cpuset_cpus can miss these changes",
            ));
        }
    }
    programs
}

/// The programs to leave unloaded, given whether the kernel has
/// `tg_set_bandwidth` and which functions fentry can attach to.
///
/// Each hook is chosen on its own, so a function this kernel lacks BTF for
/// sends only its own hook to a kprobe. The cpu.max write hook
/// is `tg_set_bandwidth` where the kernel has it, else `tg_set_cfs_bandwidth`;
/// both programs of the other function are disabled, so the hook is attached
/// once. The kprobe on `tg_set_cfs_bandwidth` reads its arguments as
/// nanoseconds, which is right only where `tg_set_bandwidth` does not exist;
/// a 6.17+ kernel on which `kernel_has_function` misses `tg_set_bandwidth`
/// (inlined into every caller, or present only as a renamed clone) and BTF
/// lacks `tg_set_cfs_bandwidth` would load it and read microseconds as
/// nanoseconds.
fn disabled_programs(
    has_tg_set_bandwidth: bool,
    can_fentry: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    let (used, unused) = if has_tg_set_bandwidth {
        (SET_BANDWIDTH_HOOKS[0], SET_BANDWIDTH_HOOKS[1])
    } else {
        (SET_BANDWIDTH_HOOKS[1], SET_BANDWIDTH_HOOKS[0])
    };

    let mut disabled = vec![unused.1, unused.2];

    for (function, fentry, kprobe) in HOOKS.into_iter().chain([used]) {
        if can_fentry(function) {
            disabled.push(kprobe);
        } else {
            debug!("{NAME}: fentry cannot attach to `{function}`, using its kprobe");
            disabled.push(fentry);
        }
    }

    disabled
}

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    let mut disabled =
        disabled_programs(kernel_has_function("tg_set_bandwidth"), kernel_can_fentry);
    let hierarchy = cpuset::find();
    let cpuset = cpuset_programs(kernel_can_fentry, kernel_has_function, hierarchy.is_some());
    disabled.extend(cpuset.disabled);

    let bpf = BpfBuilder::new(
        &config,
        NAME,
        BpfProgStats {
            run_time: &BPF_RUN_TIME,
            run_count: &BPF_RUN_COUNT,
        },
        ModSkelBuilder::default,
    )
    .packed_counters(
        "throttled_time",
        &CGROUP_CPU_THROTTLED_TIME,
        &CGROUP_THROTTLED_TIME_ACQ,
    )
    .packed_counters(
        "throttled_count",
        &CGROUP_CPU_THROTTLED,
        &CGROUP_THROTTLED_COUNT_ACQ,
    )
    .packed_counters(
        "bandwidth_periods",
        &CGROUP_CPU_BANDWIDTH_PERIODS,
        &CGROUP_BANDWIDTH_PERIODS_ACQ,
    )
    .packed_counters(
        "bandwidth_throttled_periods",
        &CGROUP_CPU_BANDWIDTH_THROTTLED_PERIODS,
        &CGROUP_BANDWIDTH_THROTTLED_PERIODS_ACQ,
    )
    .packed_counters(
        "bandwidth_throttled_time",
        &CGROUP_CPU_BANDWIDTH_THROTTLED_TIME,
        &CGROUP_BANDWIDTH_THROTTLED_TIME_ACQ,
    )
    .ringbuf_handler("cgroup_info", handle_cgroup_info)
    .ringbuf_handler("bandwidth_info", handle_bandwidth_info)
    .map_sweep("cpuset_changes", cpuset::sweep)
    .disabled_programs(&disabled)
    .unavailable_programs(&cpuset.unavailable)
    .build()?;

    // Only once the probes are attached, so a sampler that failed to load
    // leaves no thread behind.
    if let Some(hierarchy) = hierarchy {
        let interval = config
            .sampler_interval(NAME)
            .unwrap_or(cpuset::DEFAULT_INTERVAL);
        cpuset::start(hierarchy, interval);
    }

    Ok(Some(Box::new(bpf)))
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

impl SkelExt for ModSkel<'_> {
    fn map(&self, name: &str) -> &libbpf_rs::Map<'_> {
        match name {
            "cgroup_info" => &self.maps.cgroup_info,
            "bandwidth_info" => &self.maps.bandwidth_info,
            "throttled_time" => &self.maps.throttled_time,
            "throttled_count" => &self.maps.throttled_count,
            "bandwidth_periods" => &self.maps.bandwidth_periods,
            "bandwidth_throttled_periods" => &self.maps.bandwidth_throttled_periods,
            "bandwidth_throttled_time" => &self.maps.bandwidth_throttled_time,
            "cpuset_changes" => &self.maps.cpuset_changes,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        // Every program: which ones are autoloaded is a runtime decision, so
        // logging a subset would report programs that are not running.
        debug!(
            "{NAME} tg_set_bandwidth_fexit() BPF instruction count: {}",
            self.progs.tg_set_bandwidth_fexit.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_bandwidth_kprobe() BPF instruction count: {}",
            self.progs.tg_set_bandwidth_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_cfs_bandwidth_fexit() BPF instruction count: {}",
            self.progs.tg_set_cfs_bandwidth_fexit.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_cfs_bandwidth_kprobe() BPF instruction count: {}",
            self.progs.tg_set_cfs_bandwidth_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} throttle_cfs_rq_fentry() BPF instruction count: {}",
            self.progs.throttle_cfs_rq_fentry.insn_cnt()
        );
        debug!(
            "{NAME} throttle_cfs_rq_kprobe() BPF instruction count: {}",
            self.progs.throttle_cfs_rq_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} unthrottle_cfs_rq_fentry() BPF instruction count: {}",
            self.progs.unthrottle_cfs_rq_fentry.insn_cnt()
        );
        debug!(
            "{NAME} unthrottle_cfs_rq_kprobe() BPF instruction count: {}",
            self.progs.unthrottle_cfs_rq_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} sched_cfs_period_timer_fexit() BPF instruction count: {}",
            self.progs.sched_cfs_period_timer_fexit.insn_cnt()
        );
        debug!(
            "{NAME} sched_cfs_period_timer_kprobe() BPF instruction count: {}",
            self.progs.sched_cfs_period_timer_kprobe.insn_cnt()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cpuset_programs, disabled_programs, quota_gauge, CpusetPrograms, CPUSET_EVENTS,
        QUOTA_UNLIMITED, RUNTIME_INF,
    };

    /// Each cpuset hook function the kernel has loads exactly one program,
    /// the fexit when fentry can attach; a missing function loads none, and
    /// an event none of whose functions exists is reported unavailable.
    #[test]
    fn each_cpuset_hook_loads_one_program_or_none() {
        let all: Vec<_> = CPUSET_EVENTS
            .iter()
            .flat_map(|(_, hooks)| hooks.iter())
            .flat_map(|(_, fexit, kretprobe)| [*fexit, *kretprobe])
            .collect();
        let loaded = |p: &CpusetPrograms| -> Vec<&str> {
            all.iter()
                .copied()
                .filter(|n| !p.disabled.contains(n) && !p.unavailable.iter().any(|u| u.0 == *n))
                .collect()
        };
        let unavailable =
            |p: &CpusetPrograms| -> Vec<&str> { p.unavailable.iter().map(|u| u.1).collect() };

        // Kernel 7.2: no cpuset_hotplug_workfn (hotplug is synchronous from
        // 6.10) and no sched_partition_write (renamed in 6.15).
        let on_7_2 = |f: &str| f != "cpuset_hotplug_workfn" && f != "sched_partition_write";
        let p = cpuset_programs(on_7_2, on_7_2, true);
        assert_eq!(
            loaded(&p),
            [
                "cgroup_mkdir_fexit",
                "cgroup1_rename_fexit",
                "cgroup_rmdir_fexit",
                "cpuset_css_offline_fexit",
                "cgroup_subtree_control_write_fexit",
                "cpuset_write_resmask_fexit",
                "cpuset_partition_write_fexit",
                "cpuset_update_active_cpus_fexit",
            ]
        );
        assert!(p.unavailable.is_empty());

        // Kernel 6.6: the partition write is sched_partition_write, and
        // hotplug runs in cpuset_hotplug_workfn.
        let on_6_6 = |f: &str| f != "cpuset_partition_write";
        let p = cpuset_programs(on_6_6, on_6_6, true);
        assert_eq!(
            loaded(&p),
            [
                "cgroup_mkdir_fexit",
                "cgroup1_rename_fexit",
                "cgroup_rmdir_fexit",
                "cpuset_css_offline_fexit",
                "cgroup_subtree_control_write_fexit",
                "cpuset_write_resmask_fexit",
                "sched_partition_write_fexit",
                "cpuset_update_active_cpus_fexit",
                "cpuset_hotplug_workfn_fexit",
            ]
        );
        assert!(p.unavailable.is_empty());

        // No BTF, and kallsyms lists only the cgroup core functions: the
        // events no function covers are reported, not left to read healthy.
        let p = cpuset_programs(|_| false, |f| f.starts_with("cgroup_"), true);
        assert_eq!(
            loaded(&p),
            [
                "cgroup_mkdir_kretprobe",
                "cgroup_rmdir_kretprobe",
                "cgroup_subtree_control_write_kretprobe",
            ]
        );
        assert_eq!(
            unavailable(&p),
            [
                "cpuset: cpuset.cpus writes",
                "cpuset: partition changes",
                "cpuset: CPU hotplug",
            ]
        );

        // A kernel without cgroup1_rename (cgroup v2 has no rename):
        // creation is still covered by cgroup_mkdir, so nothing is reported.
        let no_rename = |f: &str| on_6_6(f) && f != "cgroup1_rename";
        let p = cpuset_programs(no_rename, no_rename, true);
        assert!(!loaded(&p).contains(&"cgroup1_rename_fexit"));
        assert!(loaded(&p).contains(&"cgroup_mkdir_fexit"));
        assert!(p.unavailable.is_empty());

        // No cpuset hierarchy, on a kernel that has every hook: nothing
        // loads and nothing is reported.
        let p = cpuset_programs(on_7_2, on_7_2, false);
        assert!(loaded(&p).is_empty());
        assert!(p.unavailable.is_empty());
    }

    /// The programs not in `disabled`, after checking that every name in it
    /// is a program of this skeleton.
    fn loaded(disabled: &[&str]) -> Vec<&'static str> {
        let all = [
            "throttle_cfs_rq_fentry",
            "throttle_cfs_rq_kprobe",
            "unthrottle_cfs_rq_fentry",
            "unthrottle_cfs_rq_kprobe",
            "sched_cfs_period_timer_fexit",
            "sched_cfs_period_timer_kprobe",
            "tg_set_bandwidth_fexit",
            "tg_set_bandwidth_kprobe",
            "tg_set_cfs_bandwidth_fexit",
            "tg_set_cfs_bandwidth_kprobe",
        ];
        assert!(disabled.iter().all(|d| all.contains(d)), "{disabled:?}");
        all.into_iter().filter(|p| !disabled.contains(p)).collect()
    }

    /// Kernel 6.18 and 7.2: `tg_set_cfs_bandwidth` is inlined, so it has no
    /// BTF and no symbol. The write hook is the fexit on `tg_set_bandwidth`,
    /// and the other hooks stay on fentry.
    #[test]
    fn an_inlined_tg_set_cfs_bandwidth_leaves_the_other_hooks_on_fentry() {
        let disabled = disabled_programs(true, |f| f != "tg_set_cfs_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_bandwidth_fexit",
            ]
        );
    }

    /// Before 6.17 there is no `tg_set_bandwidth`; the write hook is on
    /// `tg_set_cfs_bandwidth`.
    #[test]
    fn without_tg_set_bandwidth_the_write_hook_is_tg_set_cfs_bandwidth() {
        let disabled = disabled_programs(false, |f| f != "tg_set_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_cfs_bandwidth_fexit",
            ]
        );
    }

    /// A kernel where `tg_set_bandwidth` exists but has no BTF (kallsyms
    /// lists it): its kprobe, which converts microseconds; never the kprobe
    /// on `tg_set_cfs_bandwidth`, which would read them as nanoseconds.
    #[test]
    fn a_tg_set_bandwidth_without_btf_takes_its_own_kprobe() {
        let disabled = disabled_programs(true, |f| f != "tg_set_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_bandwidth_kprobe",
            ]
        );
    }

    /// No BTF at all: every hook on its kprobe.
    #[test]
    fn without_btf_every_hook_is_a_kprobe() {
        let disabled = disabled_programs(false, |_| false);
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_kprobe",
                "unthrottle_cfs_rq_kprobe",
                "sched_cfs_period_timer_kprobe",
                "tg_set_cfs_bandwidth_kprobe",
            ]
        );
    }

    #[test]
    fn an_unlimited_quota_maps_to_the_sentinel() {
        // `cpu.max = "max <period>"` reaches the write hook as
        // RUNTIME_INF. Pinning this is the point of naming the sentinel: the
        // plain cast lands on -1 by two's-complement accident, and a later
        // refactor could just as easily land on i64::MAX.
        assert_eq!(quota_gauge(RUNTIME_INF), QUOTA_UNLIMITED);
    }

    #[test]
    fn a_real_quota_passes_through_as_nanoseconds() {
        // `cpu.max = "50000 100000"` — 50ms of quota, in nanoseconds.
        assert_eq!(quota_gauge(50_000_000), 50_000_000);
    }
}
