//! The name of the per-cgroup slot that holds scheduler autogroups.
//!
//! The per-cgroup BPF programs charge a task to its `task->sched_task_group`.
//! With `CONFIG_SCHED_AUTOGROUP` and `kernel.sched_autogroup_enabled` = 1
//! (the default), a task of any scheduling class whose CPU controller task
//! group is the root one runs in its session's autogroup instead
//! (`autogroup_task_group()` in `kernel/sched/autogroup.h`, from
//! `sched_change_group()` and, at fork, `sched_post_fork()` in 5.16 and
//! `sched_cgroup_fork()` from 5.17; `task_wants_autogroup()` checks no
//! class). Each `setsid()` makes a new autogroup
//! (`sched_autogroup_create_attach()`), whose task group comes from
//! `sched_create_group()`, a zeroed allocation whose css is never
//! initialized, so its `css.id` and `css.serial_nr` are both 0. A css id
//! from cgroup's idr starts at 1 (the root's) and a serial number at 1, so
//! no cgroup has either 0. The initial session's autogroup is the root task
//! group (`autogroup_default.tg = &root_task_group`), id 1.
//!
//! `handle_new_cgroup_read()` (`bpf/cgroup.h`) compares serial 0 with the
//! serial-number map's initial 0 and takes slot 0 as known, so it never sends
//! a name for it and never zeroes it. The counts land in slot 0 all the same,
//! and every autogroup on the host shares it. Since the agent publishes only
//! slots with labels, slot 0 is given a fixed name here, once, when a sampler
//! registers its per-cgroup counter maps.
//!
//! The name is not a path: every name `cgroup_name_label()` makes starts with
//! `/` (or `.../` for a deep one), and this one does not, so it cannot be
//! confused with a cgroup. It is made of characters the viewer's cgroup
//! selector accepts, so it can be selected.

use metriken::group::SlotIdentity;
use std::collections::BTreeMap;

/// The per-cgroup slot every scheduler autogroup is counted in: their task
/// groups have no cgroup, so their css id is 0.
pub const AUTOGROUP_SLOT: usize = 0;

/// The `name` label of [`AUTOGROUP_SLOT`]. Not a path, so no cgroup has it.
pub const AUTOGROUP_NAME: &str = "autogroups";

/// The labels of [`AUTOGROUP_SLOT`].
pub fn autogroup_labels() -> BTreeMap<String, String> {
    [("name".to_string(), AUTOGROUP_NAME.to_string())]
        .into_iter()
        .collect()
}

/// Give [`AUTOGROUP_SLOT`] its name in each of `identities`, once per
/// identity however many times it is named. Called when a sampler registers
/// its per-cgroup counter maps. Nothing releases or reassigns the slot later:
/// BPF never sends a `cgroup_info` for id 0 (its serial number is 0, the
/// map's initial value), and the BPF cgroup samplers release no slot.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn name_autogroup_slot<'a>(identities: impl IntoIterator<Item = &'a SlotIdentity>) {
    let mut named: Vec<*const SlotIdentity> = Vec::new();
    for identity in identities {
        let ptr = identity as *const SlotIdentity;
        if named.contains(&ptr) {
            continue;
        }
        named.push(ptr);
        // Not through `kubernetes::assign`, which every other assignment to
        // these identities goes through so that its `retry` cannot relabel a
        // slot that changed hands: `retry` relabels only pending slots, and
        // this one is never pending (its name is not a path, so it is never a
        // pod's), never released and never reassigned.
        identity.assign(AUTOGROUP_SLOT, autogroup_labels());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken::group::UID_LABEL;
    use metriken::CounterGroup;

    static COUNTERS_A: CounterGroup = CounterGroup::new(8);
    static COUNTERS_B: CounterGroup = CounterGroup::new(8);
    static IDENTITY: SlotIdentity = SlotIdentity::grouped(&[&[&COUNTERS_A], &[&COUNTERS_B]]);

    /// The slot every autogroup is counted in is published under the name,
    /// in every group of the identity: the agent publishes only slots with
    /// labels, so a slot 0 with no name drops the autogroups' counts.
    #[test]
    fn slot_zero_is_named_in_every_group() {
        name_autogroup_slot([&IDENTITY, &IDENTITY]);
        for group in [&COUNTERS_A, &COUNTERS_B] {
            let labels = group
                .load_metadata(AUTOGROUP_SLOT)
                .expect("slot 0 has labels");
            assert_eq!(labels.get("name").map(String::as_str), Some("autogroups"));
            assert!(labels.contains_key(UID_LABEL));
        }
        let uid = IDENTITY.uid(AUTOGROUP_SLOT).expect("slot 0 is live");
        // Naming it again (another sampler, the same identity) is the same
        // occupant, not a new series.
        name_autogroup_slot([&IDENTITY]);
        assert_eq!(IDENTITY.uid(AUTOGROUP_SLOT), Some(uid));
        assert!(COUNTERS_A.load_metadata(1).is_none());
    }

    /// The name is not a cgroup path, and the viewer's selector accepts it
    /// (`SELECTABLE` in `cgroup_selection.js`).
    #[test]
    fn the_name_is_not_a_path() {
        assert!(!AUTOGROUP_NAME.starts_with('/'));
        assert!(!AUTOGROUP_NAME.starts_with("..."));
        assert!(!AUTOGROUP_NAME.is_empty());
        assert!(AUTOGROUP_NAME
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_.:@=,~%-".contains(c)));
    }

    /// The builder names slot 0 for the identities a sampler passes to
    /// `.cgroup_counters()`. The call is Linux-only code, so without it only
    /// Linux clippy's dead-code lint would notice; this reads the source.
    #[test]
    fn the_builder_names_slot_zero_of_its_cgroup_counters() {
        let builder = include_str!("bpf/builder.rs");
        let lines: Vec<&str> = builder.lines().map(str::trim_start).collect();
        let call = lines
            .iter()
            .position(|l| l.starts_with("crate::agent::autogroup::name_autogroup_slot("))
            .expect("bpf/builder.rs calls name_autogroup_slot");
        assert!(
            lines[call..lines.len().min(call + 4)]
                .iter()
                .any(|l| l.starts_with("self.cgroup_counters")),
            "name_autogroup_slot is called with the builder's cgroup counters"
        );
    }
}
