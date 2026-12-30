// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2025 The Rezolus Authors

#include <vmlinux.h>
#include "../../../agent/bpf/helpers.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_core_read.h>

#define COUNTER_GROUP_WIDTH 8
#define MAX_CPUS 1024

// counter offsets
#define DROP 0
#define TX_BUSY 1
#define TX_COMPLETE 2
#define TX_TIMEOUT 3

// counters
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CPUS* COUNTER_GROUP_WIDTH);
} counters SEC(".maps");

/*
 * rx/tx drop
 */

// Compare the tracepoint's reason with the running kernel's value of each
// counted SKB_DROP_REASON_*, relocated by CO-RE. The constants in the bundled
// vmlinux.h are not usable here: the kernel inserts new reasons in the middle
// of enum skb_drop_reason, so the numbers differ between releases (NO_SOCKET
// is 2 in v6.1 and 3 in v6.12; CPU_BACKLOG is 46 in v6.1, 56 in v6.12 and 66
// in v7.4), and a switch on them counts other reasons on most kernels.
//
// Each comparison is guarded by bpf_core_enum_value_exists: a kernel whose
// enum lacks a value (v5.17 and v5.18 lack several; v7.4 has no HDR_TRUNC)
// leaves bpf_core_enum_value unrelocatable, libbpf poisons the instruction,
// and the verifier rejects the program unless the guard makes it unreachable.
// That reason is then not counted. This relies on the value load staying
// inside the exists branch; clang can hoist it out of a loop, so do not use
// REASON_IS in one.
//
// A chain of comparisons rather than a table: a case label must be a
// compile-time constant, and a table indexed by reason would have to be built
// at run time from the relocated values, with a bounds check and a map or
// global load per event and an initialization race to reason about. The chain
// is straight-line code with nothing for the verifier to track: four
// instructions per counted reason (load the exists result, test it, load the
// value, compare).
#define REASON_IS(reason, value)                                                                   \
    (bpf_core_enum_value_exists(enum skb_drop_reason, value) &&                                    \
     (reason) == bpf_core_enum_value(enum skb_drop_reason, value))

static __always_inline int counted_reason(u32 reason) {
    // From v6.0 a subsystem's reasons carry the subsystem in the upper bits
    // (SKB_DROP_REASON_SUBSYS_MASK, 0xffff0000); every counted reason is a
    // core reason below SKB_DROP_REASON_MAX, so a subsystem reason cannot
    // equal one. Rejecting those up front only saves the comparisons.
    if (reason & 0xffff0000)
        return 0;

    // The reason plain kfree_skb() passes. Not a drop this metric counts;
    // checked first so the common uncounted reason skips the chain.
    if (REASON_IS(reason, SKB_DROP_REASON_NOT_SPECIFIED))
        return 0;

    // device/hardware issues
    if (REASON_IS(reason, SKB_DROP_REASON_DEV_HDR))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_DEV_READY))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_FULL_RING))
        return 1;

    // memory/resource exhaustion
    if (REASON_IS(reason, SKB_DROP_REASON_NOMEM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_SOCKET_RCVBUFF))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_PROTO_MEM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_CPU_BACKLOG))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_QDISC_DROP))
        return 1;

    // checksum/corruption errors
    if (REASON_IS(reason, SKB_DROP_REASON_IP_CSUM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_TCP_CSUM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_UDP_CSUM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_ICMP_CSUM))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_SKB_CSUM))
        return 1;

    // size/format issues
    if (REASON_IS(reason, SKB_DROP_REASON_PKT_TOO_BIG))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_PKT_TOO_SMALL))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_HDR_TRUNC))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_IP_INHDR))
        return 1;

    // network infrastructure issues
    if (REASON_IS(reason, SKB_DROP_REASON_NEIGH_CREATEFAIL))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_NEIGH_FAILED))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_NEIGH_QUEUEFULL))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_NEIGH_DEAD))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_IP_OUTNOROUTES))
        return 1;
    if (REASON_IS(reason, SKB_DROP_REASON_IP_INNOROUTES))
        return 1;

    return 0;
}

SEC("tracepoint/skb/kfree_skb")
int kfree_skb(struct trace_event_raw_kfree_skb* ctx) {
    // skip accounting if the reason field doesn't exist (kernel < 5.17)
    if (!bpf_core_field_exists(ctx->reason)) {
        return 0;
    }

    // A direct, CO-RE relocated load from the tracepoint record, as
    // net_dev_xmit reads args->rc; no bpf_probe_read_kernel call.
    u32 reason = ctx->reason;

    if (!counted_reason(reason)) {
        return 0;
    }

    u32 idx = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id() + DROP;
    array_incr(&counters, idx);
    return 0;
}

/*
 * transmit busy and complete
 */

SEC("tracepoint/net/net_dev_xmit")
int net_dev_xmit(struct trace_event_raw_net_dev_xmit* args) {
    u32 offset = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id();

    u32 idx = 0;

    if (args->rc != 0) {
        idx = offset + TX_BUSY;

        array_incr(&counters, idx);
    } else {
        idx = offset + TX_COMPLETE;

        array_incr(&counters, idx);
    }

    return 0;
}

/*
 * transmit timeouts - driver specific probes
 */

int tx_timeout() {
    u32 idx = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id() + TX_TIMEOUT;

    array_incr(&counters, idx);

    return 0;
}

// virt_net - VirtIO
SEC("kprobe/virtnet_tx_timeout")
__attribute__((weak)) int virtio_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// ena - AWS Elastic Network Adapter
SEC("kprobe/ena_tx_timeout")
__attribute__((weak)) int ena_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// gve - Google Cloud Virtual Ethernet
SEC("kprobe/gve_tx_timeout")
__attribute__((weak)) int gve_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// mlx4 - Mellanox ConnectX-3/4
SEC("kprobe/mlx4_en_tx_timeout")
__attribute__((weak)) int mlx4_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// mlx5 - Mellanox ConnectX-5
SEC("kprobe/mlx5e_tx_timeout")
__attribute__((weak)) int mlx5_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// e1000e - Intel 1GbE
SEC("kprobe/e1000_tx_timeout")
__attribute__((weak)) int e1000_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// igb - Intel 1GbE
SEC("kprobe/igb_tx_timeout")
__attribute__((weak)) int igb_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// ixgbe - Intel 10GbE
SEC("kprobe/ixgbe_tx_timeout")
__attribute__((weak)) int ixgbe_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// i40e - Intel 40GbE
SEC("kprobe/i40e_tx_timeout")
__attribute__((weak)) int i40e_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// ice - Intel 25/100GbE
SEC("kprobe/ice_tx_timeout")
__attribute__((weak)) int ice_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// bnxt_en - Modern Broadcom NICs
SEC("kprobe/bnxt_tx_timeout")
__attribute__((weak)) int bnxt_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

// tg3 - Legacy Broadcom
SEC("kprobe/tg3_tx_timeout")
__attribute__((weak)) int tg3_tx_timeout(struct pt_regs* ctx) {
    return tx_timeout();
}

char LICENSE[] SEC("license") = "GPL";
