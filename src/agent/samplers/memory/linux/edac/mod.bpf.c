// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2026 The Rezolus Authors

// This BPF program counts the memory errors the kernel's EDAC core reports,
// per memory controller, from the ras:mc_event tracepoint.
//
// edac_raw_mc_handle_error() (drivers/edac/edac_mc.c) fires mc_event once per
// report, for a registered controller (mci), before it adds error_count to
// the controller's ce_count (type CORRECTED) or ue_count (every other type).
// The program adds error_count, as the kernel does, to the counter of the
// event's type: see error_counter() for how each type is counted.
//
// The tracepoint has a tp_btf twin and a raw_tp twin sharing one handler;
// mod.rs disables the unused twin on kernel_btf_has_tracepoints. Its argument
// list has been (err_type, error_msg, label, error_count, mc_index, ...) since
// it was added; only the first five are read.
//
// Errors are rare: nothing runs here while none occur.

#include <vmlinux.h>
#include "../../../agent/bpf/helpers.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>

// The tracepoint passes mc_index as a u8, so a controller's slot is its index
// modulo 256. The order of the maps MUST match MAPS in stats.rs.
#define MAX_CONTROLLERS 256

// Counter slots: which map an event lands in. error_counter() returns one of
// these; stats.rs's tests read the values here and in the MAP_TYPE lines below.
#define C_NONE -1
#define C_CORRECTED 0
#define C_UNCORRECTED 1

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CONTROLLERS);
} corrected SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CONTROLLERS);
} uncorrected SEC(".maps");

// The kernel's enum hw_event_mc_err_type (include/linux/edac.h), as a local
// flavor: libbpf matches it to the kernel's by name with the ___rezolus
// suffix dropped, so this program does not need the enum in vmlinux.h (the
// aarch64 header lacks it). The values here are the numbering since Linux
// v4.10 and are used only when libbpf finds no such enum (EDAC built as a
// module whose BTF it cannot read: a kernel before 5.11 or without module BTF,
// or a configured btf_path). The kernel renumbered the enum once, in v4.10:
// through v4.9 it was CORRECTED, UNCORRECTED, FATAL, INFO, and v4.10 inserted
// DEFERRED before FATAL. It has not changed since, through 5.8 (the fleet
// floor) and the current tree.
enum hw_event_mc_err_type___rezolus {
    HW_EVENT_ERR_CORRECTED___rezolus = 0,
    HW_EVENT_ERR_UNCORRECTED___rezolus = 1,
    HW_EVENT_ERR_DEFERRED___rezolus = 2,
    HW_EVENT_ERR_FATAL___rezolus = 3,
    HW_EVENT_ERR_INFO___rezolus = 4,
};

// When the kernel's BTF has the enum, its value for `name` through CO-RE
// relocation, and a value the kernel lacks matches nothing (the exists guard
// keeps the poisoned load unreachable). Without the enum in BTF, the v4.10+
// numbering above.
#define TYPE_IS(type, name, fallback)                                                              \
    (bpf_core_type_exists(enum hw_event_mc_err_type___rezolus)                                     \
         ? (bpf_core_enum_value_exists(enum hw_event_mc_err_type___rezolus,                        \
                                       HW_EVENT_ERR_##name##___rezolus) &&                         \
            (type) == bpf_core_enum_value(enum hw_event_mc_err_type___rezolus,                     \
                                          HW_EVENT_ERR_##name##___rezolus))                        \
         : (type) == (fallback))

#define MAP_TYPE(type, name, fallback, counter)                                                    \
    if (TYPE_IS(type, name, fallback))                                                             \
    return counter

// The counter an event of `type` adds to.
//
// - CORRECTED: an error ECC corrected. memory_errors_corrected; the kernel's
//   ce_count.
// - UNCORRECTED: not corrected but not fatal (in an unused area, or recovered
//   by a retry). memory_errors_uncorrected.
// - DEFERRED: uncorrectable, handling deferred until the poisoned data is
//   consumed (AMD). memory_errors_uncorrected.
// - FATAL: uncorrected and unrecoverable. memory_errors_uncorrected.
// - INFO: a CPER informational record (ghes_edac's GHES_SEV_NO and unknown
//   severities). Not an error: not counted. The kernel's ue_count counts it.
//
// With edac_mc_panic_on_ue set, the kernel panics right after the event for
// every type but CORRECTED.
//
// So memory_errors_corrected is the kernel's ce_count, and
// memory_errors_uncorrected is its ue_count less INFO records.
//
// Keep one MAP_TYPE per line: stats.rs's tests read them.
static __always_inline int error_counter(unsigned int type) {
    MAP_TYPE(type, CORRECTED, 0, C_CORRECTED);
    MAP_TYPE(type, UNCORRECTED, 1, C_UNCORRECTED);
    MAP_TYPE(type, DEFERRED, 2, C_UNCORRECTED);
    MAP_TYPE(type, FATAL, 3, C_UNCORRECTED);
    return C_NONE;
}

// error_count is the number of errors the report covers. The kernel's
// edac_raw_error_desc carries it as a u16 and adds it to ce_count/ue_count,
// so one event can count many errors and a count of zero adds nothing.
static int __always_inline handle_mc_event(unsigned int type, int error_count, u8 mc_index) {
    int counter = error_counter(type);
    u32 idx = mc_index;

    if (error_count <= 0 || idx >= MAX_CONTROLLERS) {
        return 0;
    }

    if (counter == C_CORRECTED) {
        array_add(&corrected, idx, (u64)error_count);
    } else if (counter == C_UNCORRECTED) {
        array_add(&uncorrected, idx, (u64)error_count);
    }

    return 0;
}

SEC("tp_btf/mc_event")
int BPF_PROG(mc_event_btf, unsigned int err_type, const char* error_msg, const char* label,
             int error_count, u8 mc_index) {
    return handle_mc_event(err_type, error_count, mc_index);
}

SEC("raw_tp/mc_event")
int BPF_PROG(mc_event_raw, unsigned int err_type, const char* error_msg, const char* label,
             int error_count, u8 mc_index) {
    return handle_mc_event(err_type, error_count, mc_index);
}

char LICENSE[] SEC("license") = "GPL";
