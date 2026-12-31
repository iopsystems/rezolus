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

// Whether each core SKB_DROP_REASON_* value is counted: entry `v` is 1 when
// the running kernel's value `v` is one of the reasons `network_drop` counts.
// The agent fills it before load from the kernel's BTF, by name, from `enum
// skb_drop_reason` (reasons.rs has the list and the reasons for it). Numbers
// compiled in are not usable: the kernel inserts new reasons in the middle of
// the enum, so values differ between releases and within a stable series
// (CPU_BACKLOG is 46 in v6.1, 56 in v6.12, 58 in v6.12.111 and 66 in v7.4).
//
// One byte per value rather than one bit: a lookup is then an add and a byte
// load, with no shift and mask, and every path through the program is as
// short as or shorter than the chain of CO-RE comparisons this replaced (an
// uncounted reason 10 instructions instead of up to 102, a counted one 20
// instead of 24 to 112). Core reasons number under 130 up to v7.4; a counted
// reason whose value is not below DROP_REASONS is left out by the agent, with
// a warning.
//
// A reason with a subsystem in its upper 16 bits (SKB_DROP_REASON_SUBSYS_MASK,
// from v6.4) is above DROP_REASONS and not counted. From v7.1 that includes
// the qdisc subsystem's reasons (enum qdisc_drop_reason), which reach this
// tracepoint only from a dequeue drop by an AQM qdisc under a software parent:
// congestion signals, not counted here.
#define DROP_REASONS 256

const volatile u8 counted_reasons[DROP_REASONS] = {};

SEC("tracepoint/skb/kfree_skb")
int kfree_skb(struct trace_event_raw_kfree_skb* ctx) {
    // skip accounting if the reason field doesn't exist (kernel < 5.17)
    if (!bpf_core_field_exists(ctx->reason)) {
        return 0;
    }

    // A direct, CO-RE relocated load from the tracepoint record, as
    // net_dev_xmit reads args->rc; no bpf_probe_read_kernel call.
    u32 reason = ctx->reason;

    if (reason >= DROP_REASONS || !counted_reasons[reason]) {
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
