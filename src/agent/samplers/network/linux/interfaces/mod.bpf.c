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
#define CONGESTED 4
#define FLOOD 5
#define STEP 6
// Not a counter: the address of the last packet qdisc_drop saw on this CPU.
// The agent reads only slots 0 to 6. Kept in the CPU's own bank, the cache
// line its counters are in, so CPUs do not write each other's lines.
#define LAST_QDISC_SKB 7

// counters
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CPUS* COUNTER_GROUP_WIDTH);
} counters SEC(".maps");

/*
 * rx/tx drop, and qdisc congestion drops
 */

// What to do with a drop reason (reasons.rs `class`). For a counted class
// the counter is the class less one.
#define CLASS_NONE 0
#define CLASS_DROP 1
// SKB_DROP_REASON_QDISC_DROP while qdisc_drop is attached: a drop, unless
// qdisc_drop counted this packet by its qdisc reason just before.
#define CLASS_QDISC_DROP 2
#define CLASS_CONGESTED 5
#define CLASS_FLOOD 6
#define CLASS_STEP 7

// The class of each core SKB_DROP_REASON_* value: entry `v` is the class of
// the running kernel's value `v`. The agent fills it before load from the
// kernel's BTF, by name, from `enum skb_drop_reason` (reasons.rs has the
// lists and the reasons for them). Numbers compiled in are not usable: the
// kernel inserts new reasons in the middle of the enum, so values differ
// between releases and within a stable series (CPU_BACKLOG is 46 in v6.1, 56
// in v6.12, 58 in v6.12.111 and 66 in v7.4).
//
// One byte per value rather than one bit: a lookup is then an add and a byte
// load, with no shift and mask. The largest core reason is 127 up to v7.4; a
// counted reason whose value is not below DROP_REASONS is left out by the
// agent, with a warning.
#define DROP_REASONS 256

const volatile u8 reason_class[DROP_REASONS] = {};

// The class of each qdisc reason (enum qdisc_drop_reason, from v7.1), by its
// low 16 bits; an index past the table is a drop. Filled only when the agent
// attaches qdisc_drop.
#define QDISC_REASONS 32

const volatile u8 qdisc_reason_class[QDISC_REASONS] = {};

// The qdisc subsystem's number, the upper 16 bits of a qdisc reason
// (SKB_DROP_REASON_SUBSYS_QDISC, 3 in v7.1), from BTF; 0 when qdisc reasons
// are not counted. The verifier removes the branch that tests it when 0.
const volatile u32 qdisc_subsys = 0;

static __always_inline u32 qdisc_class(u32 reason) {
    u32 index = reason & 0xffff;

    if (index >= QDISC_REASONS) {
        return CLASS_DROP;
    }
    return qdisc_reason_class[index];
}

// SKB_DROP_REASON_QDISC_DROP while qdisc_drop is attached.
// __tcf_kfree_skb_list (net/sched/sch_generic.c) fires qdisc_drop and then
// frees the same packet as QDISC_DROP, on one CPU with bottom halves off, so
// a packet qdisc_drop saw is the last one it recorded on this CPU, and it
// was counted there by its qdisc reason. One it did not see (not attached,
// or skipped as a recursion miss) is counted here as a drop, as before 7.1.
// On a PREEMPT_RT kernel a task can be preempted between the two events; if
// another task drops a packet on that CPU meanwhile, the first packet is also
// counted in network_drop.
static __always_inline int qdisc_drop_freed(struct trace_event_raw_kfree_skb* ctx) {
    u32 offset = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id();
    u32 idx = offset + LAST_QDISC_SKB;
    u64* last = bpf_map_lookup_elem(&counters, &idx);

    if (last && *last == (u64)ctx->skbaddr) {
        return 0;
    }

    array_incr(&counters, offset + DROP);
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
    u32 class;

    if (reason < DROP_REASONS) {
        class = reason_class[reason];
    } else if (qdisc_subsys && (reason >> 16) == qdisc_subsys) {
        // From v7.1, a dequeue drop by codel, fq_codel, cake or dualpi2
        // under a parent without TCQ_F_DEQUEUE_DROPS (qdisc_dequeue_drop,
        // include/net/sch_generic.h) is freed here with its qdisc reason and
        // never passes qdisc_drop.
        class = qdisc_class(reason);
    } else {
        // Another subsystem's reason (SKB_DROP_REASON_SUBSYS_MASK, from
        // v6.4): not counted.
        return 0;
    }

    if (class == CLASS_NONE) {
        return 0;
    }

    if (class == CLASS_QDISC_DROP) {
        return qdisc_drop_freed(ctx);
    }

    array_incr(&counters, COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id() + class - 1);
    return 0;
}

// qdisc:qdisc_drop, from v7.1 (include/trace/events/qdisc.h): one event per
// packet a qdisc dropped onto its free list, with the qdisc's own reason.
// The agent disables it unless BTF has the tracepoint with these five
// arguments. raw_tp rather than tp_btf: the arguments are read by position
// either way, and raw_tp attaches without vmlinux BTF.
SEC("raw_tp/qdisc_drop")
int BPF_PROG(qdisc_drop, void* qdisc, void* txq, void* dev, struct sk_buff* skb, u32 reason) {
    u32 offset = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id();
    u32 idx = offset + LAST_QDISC_SKB;
    u64* last = bpf_map_lookup_elem(&counters, &idx);

    if (last) {
        *last = (u64)skb;
    }

    u32 class = qdisc_class(reason);

    if (class == CLASS_NONE) {
        return 0;
    }

    array_incr(&counters, offset + class - 1);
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
