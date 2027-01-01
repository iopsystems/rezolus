use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use linkme::distributed_slice;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `network/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only.
//
/// Brackets the `counters` map's refresh (single writer: this sampler's
/// own BPF refresh path).
pub static COUNTERS_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("network_interfaces"),
    "network_interfaces_counters",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static COUNTERS_ACQ_REG: &'static AcquisitionGroup = &COUNTERS_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "network_interfaces"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "network_interfaces"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("network_interfaces"),
    "network_interfaces_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a BPF program that the kernel skipped because a recursion guard was already held on that CPU",
    metadata = { sampler = "network_interfaces", acq_group = "network_interfaces_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * system-wide
 */

#[metric(
    name = "network_drop",
    description = "Packets freed with a drop reason that indicates a device error, resource exhaustion (including a full qdisc queue, and a qdisc's congestion drops on kernels that report them with the same reason), a checksum error, a malformed packet, or a neighbour or route failure (27 reasons). A reason the running kernel does not define is not counted. Linux 5.17 and later.",
    metadata = { unit = "packets", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_DROP: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "network_transmit_busy",
    description = "Calls to a network device's transmit function that returned non-zero: busy (the buffer is requeued and counted again when accepted), dropped, or an error; one per buffer, summed over every device a packet passes through",
    metadata = { unit = "packets", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_TX_BUSY: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "network_transmit_complete",
    description = "Calls to a network device's transmit function that it accepted, one per buffer, summed over every device a packet passes through",
    metadata = { unit = "packets", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_TX_COMPLETE: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "network_transmit_timeout",
    description = "Transmit timeout events indicating hardware lockup or severe transmission delays. These are serious issues requiring investigation.",
    metadata = { unit = "events", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_TX_TIMEOUT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "network_qdisc_congestion_drop",
    description = "Packets a qdisc dropped to signal congestion rather than for lack of room, by reason: congested (the drop decision of codel, fq_codel, cake, pie, fq_pie, red, sfb, gred and dualpi2), flood (cake dropping from a flow unresponsive to congestion signals), step (dualpi2 dropping a packet that is not ECN-capable over its L4S step, from 6.17). Linux 6.14 and later; a reason is absent where the kernel does not report it",
    metadata = { unit = "packets", reason = "congested", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_QDISC_CONGESTION_DROP_CONGESTED: LazyCounter =
    LazyCounter::new(Counter::default);

#[metric(
    name = "network_qdisc_congestion_drop",
    description = "Packets a qdisc dropped to signal congestion rather than for lack of room, by reason: congested (the drop decision of codel, fq_codel, cake, pie, fq_pie, red, sfb, gred and dualpi2), flood (cake dropping from a flow unresponsive to congestion signals), step (dualpi2 dropping a packet that is not ECN-capable over its L4S step, from 6.17). Linux 6.14 and later; a reason is absent where the kernel does not report it",
    metadata = { unit = "packets", reason = "flood", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_QDISC_CONGESTION_DROP_FLOOD: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "network_qdisc_congestion_drop",
    description = "Packets a qdisc dropped to signal congestion rather than for lack of room, by reason: congested (the drop decision of codel, fq_codel, cake, pie, fq_pie, red, sfb, gred and dualpi2), flood (cake dropping from a flow unresponsive to congestion signals), step (dualpi2 dropping a packet that is not ECN-capable over its L4S step, from 6.17). Linux 6.14 and later; a reason is absent where the kernel does not report it",
    metadata = { unit = "packets", reason = "step", acq_group = "network_interfaces_counters" }
)]
pub static NETWORK_QDISC_CONGESTION_DROP_STEP: LazyCounter = LazyCounter::new(Counter::default);

/// Stands in for a `network_qdisc_congestion_drop` label the running kernel
/// cannot supply, so that the BPF counter slots keep their positions. Not
/// registered, and so never exported: the label is absent, not 0.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static UNPUBLISHED: LazyCounter = LazyCounter::new(Counter::default);
