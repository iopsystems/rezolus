use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use linkme::distributed_slice;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `memory/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only. That is also what runs the tests below on macOS.

/// Counter slots per map: the tracepoint passes `mc_index` as a `u8`, so a
/// controller's slot is its index modulo 256. Matches `MAX_CONTROLLERS` in
/// mod.bpf.c.
pub const MAX_CONTROLLERS: usize = 256;

// Reader-stamped (mmap-direct `PackedCounters`) groups, one per metric
// family (principle 18): corrected and uncorrected are two metric names, read
// from two maps.
pub static CORRECTED_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("memory_edac"),
    "memory_edac_corrected",
);
pub static UNCORRECTED_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("memory_edac"),
    "memory_edac_uncorrected",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CORRECTED_ACQ_REG: &'static AcquisitionGroup = &CORRECTED_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static UNCORRECTED_ACQ_REG: &'static AcquisitionGroup = &UNCORRECTED_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "memory_edac"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "memory_edac"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("memory_edac"),
    "memory_edac_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a BPF program that the kernel skipped because a recursion guard was already held on that CPU",
    metadata = { sampler = "memory_edac", acq_group = "memory_edac_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * per memory controller
 */

#[metric(
    name = "memory_errors_corrected",
    description = "Memory errors ECC corrected, as reported by the memory controller's EDAC driver (ras:mc_event, type corrected), summed by each report's error count: the controller's EDAC ce_count since the agent started. Absent, not zero, where no EDAC driver is bound, and blind to errors firmware handles without forwarding them to EDAC",
    metadata = { unit = "errors", acq_group = "memory_edac_corrected" }
)]
pub static MEMORY_ERRORS_CORRECTED: CounterGroup = CounterGroup::new(MAX_CONTROLLERS);

#[metric(
    name = "memory_errors_uncorrected",
    description = "Memory errors ECC could not correct, as reported by the memory controller's EDAC driver (ras:mc_event types uncorrected, deferred and fatal), summed by each report's error count: the controller's EDAC ue_count since the agent started, less informational records. Absent, not zero, where no EDAC driver is bound, and blind to errors firmware handles without forwarding them to EDAC",
    metadata = { unit = "errors", acq_group = "memory_edac_uncorrected" }
)]
pub static MEMORY_ERRORS_UNCORRECTED: CounterGroup = CounterGroup::new(MAX_CONTROLLERS);

/// Counter slot of `memory_errors_corrected` (`C_CORRECTED` in mod.bpf.c).
pub const CORRECTED: usize = 0;
/// Counter slot of `memory_errors_uncorrected` (`C_UNCORRECTED`).
pub const UNCORRECTED: usize = 1;

/// The BPF maps by counter slot, each with the counter group mmapped onto it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static MAPS: [(&str, &CounterGroup); 2] = [
    ("corrected", &MEMORY_ERRORS_CORRECTED),
    ("uncorrected", &MEMORY_ERRORS_UNCORRECTED),
];

/// The kernel's `enum hw_event_mc_err_type` (include/linux/edac.h): each
/// enumerator, its value since Linux v4.10, and the counter slot an event of
/// that type adds to (`None`: not counted). mod.bpf.c's `error_counter()`
/// holds the same table; the tests below compare the two. Only the tests read
/// it: it is the reference the BPF program is checked against.
#[allow(dead_code)]
pub const ERROR_TYPES: [(&str, u32, Option<usize>); 5] = [
    ("CORRECTED", 0, Some(CORRECTED)),
    ("UNCORRECTED", 1, Some(UNCORRECTED)),
    ("DEFERRED", 2, Some(UNCORRECTED)),
    ("FATAL", 3, Some(UNCORRECTED)),
    // A CPER informational record, not an error.
    ("INFO", 4, None),
];

/// What one `mc_event` adds: the counter slot and the amount, for an event of
/// `err_type` (numbered as in [`ERROR_TYPES`]) reporting `error_count`
/// errors. `None` adds nothing: a type that is not counted, or a count that
/// is not positive. This is the decision mod.bpf.c's `handle_mc_event()`
/// makes, written out so it can be tested without an event; only the tests
/// call it.
#[allow(dead_code)]
pub fn counted(err_type: u32, error_count: i32) -> Option<(usize, u64)> {
    let slot = ERROR_TYPES
        .iter()
        .find(|(_, value, _)| *value == err_type)
        .and_then(|(_, _, slot)| *slot)?;

    (error_count > 0).then_some((slot, error_count as u64))
}

#[cfg(test)]
mod edac_tests {
    use super::*;

    const BPF: &str = include_str!("mod.bpf.c");

    /// The value of `#define <name> <value>` in mod.bpf.c.
    fn define(name: &str) -> i64 {
        let prefix = format!("#define {name} ");
        BPF.lines()
            .find_map(|l| l.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("mod.bpf.c defines {name}"))
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{name} is a number"))
    }

    /// The `MAP_TYPE(type, NAME, fallback, COUNTER)` lines of
    /// `error_counter()`, as (NAME, fallback, counter slot).
    fn bpf_map_types() -> Vec<(String, u32, usize)> {
        BPF.lines()
            .map(str::trim)
            .filter_map(|l| l.strip_prefix("MAP_TYPE(type, "))
            .map(|rest| {
                let args: Vec<&str> = rest
                    .trim_end_matches(';')
                    .trim_end_matches(')')
                    .split(',')
                    .map(str::trim)
                    .collect();
                assert_eq!(args.len(), 3, "MAP_TYPE line: {rest}");
                let slot = define(args[2]);
                (
                    args[0].to_string(),
                    args[1].parse().expect("a numeric fallback"),
                    usize::try_from(slot).expect("a counter slot, not C_NONE"),
                )
            })
            .collect()
    }

    /// Every counted type in `ERROR_TYPES` has the `MAP_TYPE` line in
    /// mod.bpf.c with the same fallback and counter, in the same order, and
    /// no other type is mapped there.
    #[test]
    fn bpf_error_counter_matches_the_type_table() {
        let expect: Vec<(String, u32, usize)> = ERROR_TYPES
            .iter()
            .filter_map(|(name, value, slot)| slot.map(|s| (name.to_string(), *value, s)))
            .collect();
        assert_eq!(bpf_map_types(), expect);
        assert_eq!(define("C_NONE"), -1);
    }

    /// The local flavor of the kernel enum in mod.bpf.c lists every type
    /// with the value `ERROR_TYPES` gives it: the values the program falls
    /// back to when the kernel's BTF has no enum.
    #[test]
    fn bpf_enum_flavor_matches_the_type_table() {
        for (name, value, _) in ERROR_TYPES {
            let line = format!("HW_EVENT_ERR_{name}___rezolus = {value},");
            assert!(
                BPF.lines().any(|l| l.trim() == line),
                "mod.bpf.c's enum hw_event_mc_err_type___rezolus has `{line}`"
            );
        }
    }

    /// The counter slots name the maps in `MAPS` order, the handler adds
    /// each slot to its own map, and each map's metric is named for it.
    #[test]
    fn maps_are_in_counter_order() {
        assert_eq!(define("C_CORRECTED") as usize, CORRECTED);
        assert_eq!(define("C_UNCORRECTED") as usize, UNCORRECTED);

        for (slot, (map, group)) in MAPS.iter().enumerate() {
            let guard = format!("counter == C_{}", map.to_uppercase());
            let lines: Vec<&str> = BPF.lines().map(str::trim).collect();
            let at = lines
                .iter()
                .position(|l| l.contains(&guard))
                .unwrap_or_else(|| panic!("mod.bpf.c tests `{guard}`"));
            assert_eq!(
                lines[at + 1],
                format!("array_add(&{map}, idx, (u64)error_count);"),
                "slot {slot} adds to the {map} map"
            );
            assert!(
                BPF.contains(&format!("}} {map} SEC(\".maps\");")),
                "mod.bpf.c declares the {map} map"
            );

            let name = metriken::metrics()
                .static_metrics()
                .iter()
                .find(|m| {
                    m.as_any()
                        .and_then(|a| a.downcast_ref::<CounterGroup>())
                        .is_some_and(|a| std::ptr::eq(a, *group))
                })
                .expect("the counter group is registered")
                .name()
                .to_string();
            assert_eq!(name, format!("memory_errors_{map}"), "MAPS[{slot}]");
        }
    }

    /// The text of `#define <name>(...)` in mod.bpf.c, continuation lines
    /// joined and whitespace collapsed to single spaces.
    fn macro_body(name: &str) -> String {
        let prefix = format!("#define {name}(");
        let mut lines = BPF.lines().skip_while(|l| !l.starts_with(&prefix));
        let mut text = String::new();
        for line in lines.by_ref() {
            let (body, more) = match line.trim_end().strip_suffix('\\') {
                Some(body) => (body, true),
                None => (line, false),
            };
            text.push_str(body);
            text.push(' ');
            if !more {
                break;
            }
        }
        assert!(!text.is_empty(), "mod.bpf.c defines {name}");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The type test reads the kernel's enum through CO-RE when its BTF has
    /// it, and falls back to the numbering in `ERROR_TYPES` only when it
    /// does not. Any edit to the macro, such as dropping the CO-RE branch,
    /// fails here: review it against the kernel before updating the text.
    #[test]
    fn bpf_type_test_uses_core_relocation_first() {
        assert_eq!(
            macro_body("TYPE_IS"),
            "#define TYPE_IS(type, name, fallback) \
             (bpf_core_type_exists(enum hw_event_mc_err_type___rezolus) \
             ? (bpf_core_enum_value_exists(enum hw_event_mc_err_type___rezolus, \
             HW_EVENT_ERR_##name##___rezolus) && \
             (type) == bpf_core_enum_value(enum hw_event_mc_err_type___rezolus, \
             HW_EVENT_ERR_##name##___rezolus)) \
             : (type) == (fallback))"
        );
        assert_eq!(
            macro_body("MAP_TYPE"),
            "#define MAP_TYPE(type, name, fallback, counter) \
             if (TYPE_IS(type, name, fallback)) return counter"
        );
    }

    /// The names of the parameters in a C parameter list.
    fn param_names(list: &str) -> Vec<String> {
        list.split(',')
            .map(|p| {
                p.trim()
                    .rsplit(|c: char| c.is_whitespace() || c == '*')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    /// Both programs take the tracepoint's arguments in the kernel's order
    /// (`err_type, error_msg, label, error_count, mc_index`) and pass type,
    /// count and controller to the handler in the handler's order, so a
    /// swapped argument fails here.
    #[test]
    fn programs_pass_the_tracepoint_arguments_in_order() {
        let flat = BPF.split_whitespace().collect::<Vec<_>>().join(" ");

        let handler = "static int __always_inline handle_mc_event(";
        let at = flat
            .find(handler)
            .expect("mod.bpf.c defines handle_mc_event")
            + handler.len();
        let list = &flat[at..at + flat[at..].find(')').unwrap()];
        assert_eq!(param_names(list), ["type", "error_count", "mc_index"]);
        assert!(BPF.contains("u32 idx = mc_index;"), "the slot is mc_index");

        for prog in ["mc_event_btf", "mc_event_raw"] {
            let head = format!("int BPF_PROG({prog}, ");
            let at = flat
                .find(&head)
                .unwrap_or_else(|| panic!("mod.bpf.c defines {prog}"))
                + head.len();
            let list = &flat[at..at + flat[at..].find(')').unwrap()];
            let params = param_names(list);
            assert_eq!(
                params,
                ["err_type", "error_msg", "label", "error_count", "mc_index"],
                "{prog}'s arguments"
            );
            let body = &flat[at..at + flat[at..].find('}').unwrap()];
            assert!(
                body.contains("{ return handle_mc_event(err_type, error_count, mc_index); "),
                "{prog} passes type, count and controller in order: {body}"
            );
        }
    }

    #[test]
    fn max_controllers_matches_the_bpf_maps() {
        assert_eq!(define("MAX_CONTROLLERS") as usize, MAX_CONTROLLERS);
    }

    /// The handler drops counts that are not positive, as `counted` does.
    #[test]
    fn bpf_handler_drops_counts_that_are_not_positive() {
        assert!(BPF.contains("if (error_count <= 0 || idx >= MAX_CONTROLLERS) {"));
    }

    #[test]
    fn corrected_errors_count_as_corrected_by_their_count() {
        assert_eq!(counted(0, 1), Some((CORRECTED, 1)));
        assert_eq!(counted(0, 7), Some((CORRECTED, 7)));
        assert_eq!(counted(0, 65535), Some((CORRECTED, 65535)));
    }

    #[test]
    fn uncorrected_deferred_and_fatal_count_as_uncorrected() {
        assert_eq!(counted(1, 2), Some((UNCORRECTED, 2)));
        assert_eq!(counted(2, 3), Some((UNCORRECTED, 3)));
        assert_eq!(counted(3, 1), Some((UNCORRECTED, 1)));
    }

    #[test]
    fn info_records_and_unknown_types_are_not_counted() {
        assert_eq!(counted(4, 1), None);
        assert_eq!(counted(5, 1), None);
        assert_eq!(counted(u32::MAX, 1), None);
    }

    #[test]
    fn a_count_that_is_not_positive_adds_nothing() {
        assert_eq!(counted(0, 0), None);
        assert_eq!(counted(1, 0), None);
        assert_eq!(counted(0, -1), None);
    }
}
