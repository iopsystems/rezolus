//! Collects syscall counts and latencies using BPF and traces:
//! * `sys_enter` and `sys_exit` (raw tracepoints: `tp_btf`, or `raw_tp`
//!   without kernel BTF)
//!
//! And produces these stats:
//! * `syscall` (part `counts`)
//! * `cgroup_syscall` (part `counts`, with `cgroup_attribution`)
//! * `syscall_latency` (part `latency`)
//! * `syscall_errors` (part `errors`)
//! * `cgroup_syscall_errors` (part `errors`, with `cgroup_attribution`)
//!
//! One program per hook: this sampler replaced `syscall_counts` and
//! `syscall_latency`, which each had a program on `sys_enter`
//! (docs/journal/2026-10-03-one-program-per-hook.md). The parts are the
//! config options `counts` and `latency`, both on by default, and `errors`,
//! off by default; a config that still names the old samplers is translated
//! at load (`Config::load`). `Parts` (stats.rs) decides which programs load
//! and which maps are created.

const NAME: &str = "syscall";

mod bpf {
    include!(concat!(env!("OUT_DIR"), "/syscall_syscall.bpf.rs"));
}

mod stats;

use bpf::*;
use stats::*;

use super::syscall_lut;
use crate::agent::*;

use libbpf_rs::skel::OpenSkel as _;
use std::sync::{Arc, OnceLock};

unsafe impl plain::Plain for bpf::types::cgroup_info {}
impl_cgroup_info!(bpf::types::cgroup_info);

/// The per-cgroup metrics of the `counts` part, one acquisition group.
static CGROUP_COUNTS_METRICS: &[&dyn metriken::group::SlotMetadata] = &[
    &CGROUP_SYSCALL_OTHER,
    &CGROUP_SYSCALL_READ,
    &CGROUP_SYSCALL_WRITE,
    &CGROUP_SYSCALL_POLL,
    &CGROUP_SYSCALL_LOCK,
    &CGROUP_SYSCALL_TIME,
    &CGROUP_SYSCALL_SLEEP,
    &CGROUP_SYSCALL_SOCKET,
    &CGROUP_SYSCALL_YIELD,
    &CGROUP_SYSCALL_FILESYSTEM,
    &CGROUP_SYSCALL_MEMORY,
    &CGROUP_SYSCALL_PROCESS,
    &CGROUP_SYSCALL_QUERY,
    &CGROUP_SYSCALL_IPC,
    &CGROUP_SYSCALL_TIMER,
    &CGROUP_SYSCALL_EVENT,
    &CGROUP_SYSCALL_SYNC,
    &CGROUP_SYSCALL_TRANSFER,
    &CGROUP_SYSCALL_EXEC,
    &CGROUP_SYSCALL_CLONE,
    &CGROUP_SYSCALL_METADATA,
];

/// The per-cgroup metrics of the `errors` part, one acquisition group.
static CGROUP_ERRORS_METRICS: &[&dyn metriken::group::SlotMetadata] = &[
    &CGROUP_SYSCALL_ERRORS_OTHER,
    &CGROUP_SYSCALL_ERRORS_WOULD_BLOCK,
    &CGROUP_SYSCALL_ERRORS_INTERRUPTED,
    &CGROUP_SYSCALL_ERRORS_RESOURCE,
    &CGROUP_SYSCALL_ERRORS_PERMISSION,
    &CGROUP_SYSCALL_ERRORS_NOT_FOUND,
    &CGROUP_SYSCALL_ERRORS_CONNECTION,
];

// The metrics a cgroup id reaches, one list per acquisition group. One id
// spans several groups, and each group's schema carries its own copy of the
// labels, so each group's metrics need their own entry.
//
// An identity labels a slot in every group it lists, and a slotted group
// publishes every labelled slot, so a group no part fills would carry a null
// series per cgroup in every snapshot. Hence one identity per combination of
// the parts with per-cgroup series, chosen in `init` (`cgroup_identity`).
static CGROUP_IDENTITY_COUNTS: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_COUNTS_GROUPS);
static CGROUP_IDENTITY_COUNTS_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] =
    &[CGROUP_COUNTS_METRICS];

static CGROUP_IDENTITY_ERRORS: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_ERRORS_GROUPS);
static CGROUP_IDENTITY_ERRORS_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] =
    &[CGROUP_ERRORS_METRICS];

static CGROUP_IDENTITY_BOTH: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_BOTH_GROUPS);
static CGROUP_IDENTITY_BOTH_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] =
    &[CGROUP_COUNTS_METRICS, CGROUP_ERRORS_METRICS];

/// The identity of the parts that are on, for the ringbuf handler, which is
/// a plain `fn` and cannot capture it. Set once in `init`.
static CGROUP_IDENTITY: OnceLock<&'static metriken::group::SlotIdentity> = OnceLock::new();

/// The identity that labels exactly the per-cgroup groups `parts` fills.
fn cgroup_identity(parts: &Parts) -> Option<&'static metriken::group::SlotIdentity> {
    match parts.per_cgroup() {
        PerCgroup::None => None,
        PerCgroup::Counts => Some(&CGROUP_IDENTITY_COUNTS),
        PerCgroup::Errors => Some(&CGROUP_IDENTITY_ERRORS),
        PerCgroup::Both => Some(&CGROUP_IDENTITY_BOTH),
    }
}

fn handle_cgroup_info(data: &[u8]) -> i32 {
    match CGROUP_IDENTITY.get() {
        Some(identity) => process_cgroup_info::<bpf::types::cgroup_info>(data, identity),
        None => 0,
    }
}

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    let Some(parts) = Parts::new(
        config.part(NAME, "counts"),
        config.part(NAME, "latency"),
        config.part(NAME, "errors"),
        config.cgroup_attribution_or(NAME, true),
    ) else {
        return Ok(None);
    };
    let Parts {
        counts,
        latency,
        errors,
        cgroup_attribution,
    } = parts;

    // A part that is off backs none of its metrics, so its groups have no
    // members; bound them, or every snapshot would carry them empty (the
    // sampler is live, so `bound_groups_without_a_live_sampler` skips them).
    if !counts {
        COUNTERS_ACQ.set_member_bound(0);
    }
    if !latency {
        LATENCIES_ACQ.set_member_bound(0);
    }
    if !errors {
        ERRORS_ACQ.set_member_bound(0);
    }

    let counters = COUNTERS.to_vec();

    // One of each tp_btf/raw_tp twin, and no program on a hook no part needs.
    let disabled = parts.disabled_programs(kernel_has_btf());
    let left_out = parts.maps_left_out();

    let mut builder = BpfBuilder::new(
        &config,
        NAME,
        BpfProgStats {
            run_time: &BPF_RUN_TIME,
            run_count: &BPF_RUN_COUNT,
            recursion_misses: &BPF_RECURSION_MISSES,
            programs: &BPF_PROGRAMS_ACQ,
        },
        ModSkelBuilder::default,
    )
    .map("syscall_lut", syscall_lut())
    .disabled_programs(&disabled)
    // The switches are read-only data the verifier folds at load (see
    // `counts`, `latency`, `errors` and `cgroup_attribution` in mod.bpf.c);
    // a part's maps and series exist only when it is on.
    .pre_load(move |open| {
        let rodata = open
            .maps
            .rodata_data
            .as_mut()
            .expect("the program declares read-only data");
        rodata.counts = counts as u8;
        rodata.latency = latency as u8;
        rodata.errors = errors as u8;
        rodata.cgroup_attribution = cgroup_attribution as u8;

        // A part that is off has its maps left out of the object, as the
        // separate sampler's would have been (`start` alone is 32 MiB of
        // kernel memory). libbpf poisons the references to a map it does not
        // create, and those references sit in code the verifier removes.
        for mut map in open.open_object_mut().maps_mut() {
            let name = map.name().to_string_lossy().to_string();
            if left_out.iter().any(|m| *m == name) {
                if let Err(e) = map.set_autocreate(false) {
                    debug!("{NAME}: could not leave map {name} out of the object: {e}");
                }
            }
        }
    });

    if counts {
        builder = builder.cpu_counters("counters", counters, &COUNTERS_ACQ);
    }

    if latency {
        // All the syscall-class latency histograms share ONE group: they are
        // LIKE ENTITIES (one "syscall latency" family, distinguished by the
        // `op` label) read as a single sweep — see stats.rs's `LATENCIES_ACQ`
        // doc comment. `BpfBuilder` batches every `.histogram()` call below
        // (same group reference) into one `HistogramBatch`, so it is stamped
        // once per refresh, not once per class.
        for (map, histogram) in LATENCIES {
            builder = builder.histogram(map, histogram, &LATENCIES_ACQ);
        }
    }

    if errors {
        builder = builder.counters("syscall_errors", ERRORS.to_vec(), &ERRORS_ACQ);
    }

    if let Some(identity) = cgroup_identity(&parts) {
        // The agent initializes each sampler once; a second init would keep
        // the first identity.
        let identity = *CGROUP_IDENTITY.get_or_init(|| identity);

        if parts.counts_per_cgroup() {
            for (map, counter) in CGROUP_COUNTERS {
                builder = builder.cgroup_counters(map, counter, &CGROUP_COUNTERS_ACQ, identity);
            }
        }

        if parts.errors_per_cgroup() {
            for (map, counter) in CGROUP_ERRORS {
                builder = builder.cgroup_counters(map, counter, &CGROUP_ERRORS_ACQ, identity);
            }
        }

        builder = builder.ringbuf_handler("cgroup_info", handle_cgroup_info);
    }

    let bpf = builder.build()?;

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
            "cgroup_syscall_other" => &self.maps.cgroup_syscall_other,
            "cgroup_syscall_read" => &self.maps.cgroup_syscall_read,
            "cgroup_syscall_write" => &self.maps.cgroup_syscall_write,
            "cgroup_syscall_poll" => &self.maps.cgroup_syscall_poll,
            "cgroup_syscall_lock" => &self.maps.cgroup_syscall_lock,
            "cgroup_syscall_time" => &self.maps.cgroup_syscall_time,
            "cgroup_syscall_sleep" => &self.maps.cgroup_syscall_sleep,
            "cgroup_syscall_socket" => &self.maps.cgroup_syscall_socket,
            "cgroup_syscall_yield" => &self.maps.cgroup_syscall_yield,
            "cgroup_syscall_filesystem" => &self.maps.cgroup_syscall_filesystem,
            "cgroup_syscall_memory" => &self.maps.cgroup_syscall_memory,
            "cgroup_syscall_process" => &self.maps.cgroup_syscall_process,
            "cgroup_syscall_query" => &self.maps.cgroup_syscall_query,
            "cgroup_syscall_ipc" => &self.maps.cgroup_syscall_ipc,
            "cgroup_syscall_timer" => &self.maps.cgroup_syscall_timer,
            "cgroup_syscall_event" => &self.maps.cgroup_syscall_event,
            "cgroup_syscall_sync" => &self.maps.cgroup_syscall_sync,
            "cgroup_syscall_transfer" => &self.maps.cgroup_syscall_transfer,
            "cgroup_syscall_exec" => &self.maps.cgroup_syscall_exec,
            "cgroup_syscall_clone" => &self.maps.cgroup_syscall_clone,
            "cgroup_syscall_metadata" => &self.maps.cgroup_syscall_metadata,
            "cgroup_syscall_errors_other" => &self.maps.cgroup_syscall_errors_other,
            "cgroup_syscall_errors_would_block" => &self.maps.cgroup_syscall_errors_would_block,
            "cgroup_syscall_errors_interrupted" => &self.maps.cgroup_syscall_errors_interrupted,
            "cgroup_syscall_errors_resource" => &self.maps.cgroup_syscall_errors_resource,
            "cgroup_syscall_errors_permission" => &self.maps.cgroup_syscall_errors_permission,
            "cgroup_syscall_errors_not_found" => &self.maps.cgroup_syscall_errors_not_found,
            "cgroup_syscall_errors_connection" => &self.maps.cgroup_syscall_errors_connection,
            "counters" => &self.maps.counters,
            "syscall_errors" => &self.maps.syscall_errors,
            "syscall_lut" => &self.maps.syscall_lut,
            "other_latency" => &self.maps.other_latency,
            "read_latency" => &self.maps.read_latency,
            "write_latency" => &self.maps.write_latency,
            "poll_latency" => &self.maps.poll_latency,
            "lock_latency" => &self.maps.lock_latency,
            "time_latency" => &self.maps.time_latency,
            "sleep_latency" => &self.maps.sleep_latency,
            "socket_latency" => &self.maps.socket_latency,
            "yield_latency" => &self.maps.yield_latency,
            "filesystem_latency" => &self.maps.filesystem_latency,
            "memory_latency" => &self.maps.memory_latency,
            "process_latency" => &self.maps.process_latency,
            "query_latency" => &self.maps.query_latency,
            "ipc_latency" => &self.maps.ipc_latency,
            "timer_latency" => &self.maps.timer_latency,
            "event_latency" => &self.maps.event_latency,
            "sync_latency" => &self.maps.sync_latency,
            "transfer_latency" => &self.maps.transfer_latency,
            "exec_latency" => &self.maps.exec_latency,
            "clone_latency" => &self.maps.clone_latency,
            "metadata_latency" => &self.maps.metadata_latency,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        debug!(
            "{NAME} sys_enter_btf() BPF instruction count: {}",
            self.progs.sys_enter_btf.insn_cnt()
        );
        debug!(
            "{NAME} sys_enter_raw() BPF instruction count: {}",
            self.progs.sys_enter_raw.insn_cnt()
        );
        debug!(
            "{NAME} sys_exit_btf() BPF instruction count: {}",
            self.progs.sys_exit_btf.insn_cnt()
        );
        debug!(
            "{NAME} sys_exit_raw() BPF instruction count: {}",
            self.progs.sys_exit_raw.insn_cnt()
        );
    }
}
