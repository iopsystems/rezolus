//! `rezolus_bpf_recursion_misses`: the runs of each BPF program that the
//! kernel skipped, from `bpf_prog_info.recursion_misses`.
//!
//! The kernel skips a run of a BPF program when a recursion guard is already
//! held on that CPU, and counts the skip in the program's `recursion_misses`
//! whether or not `kernel.bpf_stats_enabled` is set. There are two guards. A
//! `tp_btf`, `raw_tp`, `fentry` or `fexit` program has its own per-CPU guard,
//! held by a run of the same program. A `kprobe` or classic `tracepoint`
//! program checks the per-CPU `bpf_prog_active`, held by any program of those
//! kinds and by a `bpf()` map operation on that CPU. From Linux 7.0 a `tp_btf`
//! or `raw_tp` program at a preemptible hook can be preempted while it holds
//! its guard (`sys_enter` and `sys_exit` from 7.2), and `fentry`/`fexit`
//! programs can on any preemptible kernel; every run of that program on that
//! CPU meanwhile is skipped. See `docs/metrics.md`, "BPF program statistics".
//!
//! The BPF builder reads the field from the `bpf_prog_get_info_by_fd` call it
//! already makes for `rezolus_bpf_run_time` and `rezolus_bpf_run_count`, and
//! hands each program's reading to [`RecursionMisses::publish`]. This module
//! does not depend on BPF, so its accounting is tested on every platform.

use metriken::CounterGroup;
use std::collections::HashMap;

/// The number of programs one sampler's `rezolus_bpf_recursion_misses` can
/// hold: one slot per program of its BPF object, in libbpf's order. The
/// largest object has 30 (`ext4_journal`). A program past the last slot is
/// not published; `every_bpf_object_fits_the_recursion_miss_slots` in
/// `samplers/mod.rs` keeps that from happening.
pub const MAX_BPF_PROGRAMS: usize = 64;

/// The label that names the program on each series.
pub const PROGRAM_LABEL: &str = "program";

/// `BPF_PROG_TYPE_KPROBE` (`kprobe`, `kretprobe`, `uprobe`) in the kernel's
/// `enum bpf_prog_type`, as `bpf_prog_info.type` reports it.
pub const BPF_PROG_TYPE_KPROBE: u32 = 2;
/// `BPF_PROG_TYPE_TRACEPOINT` (a classic `tracepoint` program).
pub const BPF_PROG_TYPE_TRACEPOINT: u32 = 5;

/// Whether the running kernel counts this program's skipped runs, so that
/// its `recursion_misses` (once the kernel's `bpf_prog_info` has the field)
/// is a reading rather than a zero nothing writes.
///
/// `kprobe` and classic `tracepoint` programs are skipped in
/// `trace_call_bpf`, which counts the skip from mainline 6.7. This goes by
/// the release number: on an older kernel they have no reading, even where a
/// distribution backported the count, and neither have they when the release
/// cannot be read. Every other kind is counted wherever the field exists
/// (5.12).
///
/// `prog_type` is `bpf_prog_info.type`; `release` the running kernel's
/// `(major, minor)`.
pub fn misses_are_counted(prog_type: u32, release: Option<(u32, u32)>) -> bool {
    match prog_type {
        BPF_PROG_TYPE_KPROBE | BPF_PROG_TYPE_TRACEPOINT => release.is_some_and(|v| v >= (6, 7)),
        _ => true,
    }
}

/// How much a program's cumulative miss count grew between two readings.
///
/// `previous` is the last reading of this program, `None` before the first.
/// The first reading counts in full: the program was loaded by this agent,
/// so every miss it reports happened while this agent ran it. A reading below
/// the previous one counts in full, as a program whose count restarted from
/// zero (a replaced program). A replacement whose count has already passed
/// the old one's cannot be told apart from growth, and is undercounted by the
/// old count.
pub fn misses_growth(previous: Option<u64>, current: u64) -> u64 {
    match previous {
        Some(previous) if current >= previous => current - previous,
        _ => current,
    }
}

#[derive(Default)]
struct Slot {
    /// The program's last reading.
    previous: Option<u64>,
    /// What this slot publishes: the sum of every growth.
    total: u64,
    /// Whether the slot carries its `program` label, which makes it a member
    /// of the series.
    member: bool,
}

/// One sampler's per-program miss counters.
pub struct RecursionMisses {
    metric: &'static CounterGroup,
    slots: Vec<Slot>,
}

impl RecursionMisses {
    pub fn new(metric: &'static CounterGroup) -> Self {
        Self {
            metric,
            slots: Vec::new(),
        }
    }

    /// Publish one refresh's readings, one per program in the object's
    /// order: the program's name and its `recursion_misses`, or `None` when
    /// it has no reading.
    ///
    /// `None` covers a program that is not loaded (its twin runs, or config
    /// turned it off), a `bpf_prog_get_info_by_fd` call that failed, a
    /// kernel older than 5.12 whose `bpf_prog_info` ends before the field,
    /// and a program whose skips the kernel does not count
    /// ([`misses_are_counted`]).
    /// None of these is a reading of zero, so the program's series is absent
    /// for that refresh: its label is removed and its value unset. Its total
    /// and last reading are kept, so a later reading continues the series
    /// rather than restarting it.
    pub fn publish<'a>(&mut self, readings: impl IntoIterator<Item = (&'a str, Option<u64>)>) {
        for (idx, (name, reading)) in readings.into_iter().enumerate() {
            // `every_bpf_object_fits_the_recursion_miss_slots` keeps every
            // object within the slots; the builder warns if one is not. The
            // group ignores an index past its end, so this keeps `slots`
            // from growing past it.
            if idx >= self.metric.entries() {
                break;
            }
            if self.slots.len() <= idx {
                self.slots.resize_with(idx + 1, Slot::default);
            }
            let slot = &mut self.slots[idx];
            match reading {
                Some(current) => {
                    slot.total = slot
                        .total
                        .wrapping_add(misses_growth(slot.previous, current));
                    slot.previous = Some(current);
                    self.metric.set(idx, slot.total);
                    if !slot.member {
                        self.metric.set_metadata(
                            idx,
                            HashMap::from([(PROGRAM_LABEL.to_string(), name.to_string())]),
                        );
                        slot.member = true;
                    }
                }
                None => {
                    if slot.member {
                        self.metric.clear_metadata(idx);
                        slot.member = false;
                    }
                    // `u64::MAX` is the group's never-written sentinel, so
                    // the value reads as absent too.
                    self.metric.set(idx, u64::MAX);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(metric: &CounterGroup, idx: usize) -> Option<String> {
        metric
            .load_metadata(idx)
            .and_then(|m| m.get(PROGRAM_LABEL).cloned())
    }

    #[test]
    fn growth_is_the_difference_between_readings() {
        assert_eq!(misses_growth(Some(3), 10), 7);
        assert_eq!(misses_growth(Some(10), 10), 0);
    }

    #[test]
    fn the_first_reading_counts_in_full() {
        assert_eq!(misses_growth(None, 0), 0);
        assert_eq!(misses_growth(None, 5), 5);
    }

    #[test]
    fn a_reading_below_the_previous_is_a_replaced_program() {
        assert_eq!(misses_growth(Some(10), 4), 4);
        assert_eq!(misses_growth(Some(10), 0), 0);
    }

    /// The counter accumulates across readings and across a program whose
    /// count restarted, and each program keeps its own slot and label.
    #[test]
    fn publish_accumulates_per_program_across_a_restart() {
        static METRIC: CounterGroup = CounterGroup::new(MAX_BPF_PROGRAMS);
        let mut misses = RecursionMisses::new(&METRIC);

        misses.publish([("sys_enter", Some(0)), ("sys_exit", Some(2))]);
        assert_eq!(METRIC.value(0), Some(0));
        assert_eq!(METRIC.value(1), Some(2));
        assert_eq!(label(&METRIC, 0).as_deref(), Some("sys_enter"));
        assert_eq!(label(&METRIC, 1).as_deref(), Some("sys_exit"));

        misses.publish([("sys_enter", Some(5)), ("sys_exit", Some(2))]);
        assert_eq!(METRIC.value(0), Some(5));
        assert_eq!(METRIC.value(1), Some(2));

        // sys_enter was reloaded: its count restarted and reads 1.
        misses.publish([("sys_enter", Some(1)), ("sys_exit", Some(3))]);
        assert_eq!(METRIC.value(0), Some(6), "a restart adds the new count");
        assert_eq!(METRIC.value(1), Some(3));

        misses.publish([("sys_enter", Some(4)), ("sys_exit", Some(3))]);
        assert_eq!(METRIC.value(0), Some(9));
    }

    /// A program with no reading has no series: not a zero. A program that
    /// is never readable never gets one, and one that becomes unreadable
    /// loses its series until it reads again, then continues from its total.
    #[test]
    fn an_unreadable_program_is_absent_not_zero() {
        static METRIC: CounterGroup = CounterGroup::new(MAX_BPF_PROGRAMS);
        let mut misses = RecursionMisses::new(&METRIC);

        misses.publish([("loaded", Some(3)), ("twin_not_loaded", None)]);
        assert_eq!(METRIC.value(0), Some(3));
        assert_eq!(METRIC.value(1), None);
        assert_eq!(label(&METRIC, 1), None);
        assert_eq!(METRIC.metadata_snapshot().len(), 1);

        misses.publish([("loaded", None), ("twin_not_loaded", None)]);
        assert_eq!(METRIC.value(0), None, "an unreadable program is absent");
        assert_eq!(label(&METRIC, 0), None);
        assert!(METRIC.metadata_snapshot().is_empty());

        misses.publish([("loaded", Some(5)), ("twin_not_loaded", None)]);
        assert_eq!(METRIC.value(0), Some(5), "the series continues");
        assert_eq!(label(&METRIC, 0).as_deref(), Some("loaded"));
    }

    /// A program past the last slot is dropped and gets no state:
    /// `CounterGroup` ignores an index out of range, so what the guard keeps
    /// from happening is the slot state growing past the group.
    #[test]
    fn a_program_past_the_last_slot_is_not_published() {
        static METRIC: CounterGroup = CounterGroup::new(1);
        let mut misses = RecursionMisses::new(&METRIC);

        misses.publish([("first", Some(1)), ("second", Some(2))]);
        assert_eq!(METRIC.value(0), Some(1));
        assert_eq!(METRIC.metadata_snapshot().len(), 1);
        assert_eq!(misses.slots.len(), 1, "no state for the second program");
    }

    /// A program with a reading of zero is a member of the series, published
    /// as 0 with its label: zero is a reading, unlike `None`.
    #[test]
    fn a_reading_of_zero_is_published_as_zero() {
        static METRIC: CounterGroup = CounterGroup::new(MAX_BPF_PROGRAMS);
        let mut misses = RecursionMisses::new(&METRIC);

        misses.publish([("quiet", Some(0))]);
        assert_eq!(METRIC.value(0), Some(0));
        assert_eq!(label(&METRIC, 0).as_deref(), Some("quiet"));
    }

    #[test]
    fn kprobe_and_tracepoint_misses_are_counted_from_6_7() {
        for prog_type in [BPF_PROG_TYPE_KPROBE, BPF_PROG_TYPE_TRACEPOINT] {
            assert!(!misses_are_counted(prog_type, Some((5, 15))));
            assert!(!misses_are_counted(prog_type, Some((6, 6))));
            assert!(misses_are_counted(prog_type, Some((6, 7))));
            assert!(misses_are_counted(prog_type, Some((7, 0))));
            assert!(
                !misses_are_counted(prog_type, None),
                "an unreadable release is not taken as new enough"
            );
        }
    }

    /// `tp_btf`, `raw_tp`, `fentry` and `fexit` (`BPF_PROG_TYPE_TRACING` 26,
    /// `BPF_PROG_TYPE_RAW_TRACEPOINT` 17) are counted wherever the field
    /// exists, whatever the release.
    #[test]
    fn other_programs_misses_are_counted_on_any_release() {
        for prog_type in [17, 26] {
            assert!(misses_are_counted(prog_type, Some((5, 12))));
            assert!(misses_are_counted(prog_type, None));
        }
    }
}
