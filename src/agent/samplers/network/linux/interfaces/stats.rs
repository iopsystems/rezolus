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

/*
 * system-wide
 */

#[metric(
    name = "network_drop",
    description = "Packets freed with one of 23 drop reasons: device errors (DEV_HDR, DEV_READY, FULL_RING), resource exhaustion (NOMEM, SOCKET_RCVBUFF, PROTO_MEM, CPU_BACKLOG, QDISC_DROP), checksum errors (IP_CSUM, TCP_CSUM, UDP_CSUM, ICMP_CSUM, SKB_CSUM), malformed packets (PKT_TOO_BIG, PKT_TOO_SMALL, HDR_TRUNC, IP_INHDR), and neighbour or route failures (NEIGH_CREATEFAIL, NEIGH_FAILED, NEIGH_QUEUEFULL, NEIGH_DEAD, IP_OUTNOROUTES, IP_INNOROUTES). A reason the running kernel does not define is not counted. Linux 5.17 and later.",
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
