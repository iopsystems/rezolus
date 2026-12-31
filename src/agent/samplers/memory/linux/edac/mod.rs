//! Counts memory errors reported through the kernel's EDAC core, per memory
//! controller, from the `ras:mc_event` tracepoint:
//! * `memory_errors_corrected` — corrected errors (the controller's EDAC
//!   `ce_count`)
//! * `memory_errors_uncorrected` — uncorrected, deferred and fatal errors
//!   (its `ue_count`, less informational records)
//!
//! Each is labelled `controller` (`mcN`) and, when sysfs names it,
//! `controller_name` (`mcN/mc_name`). mod.bpf.c says how each error type is
//! counted; an event adds its `error_count`, as the kernel does.
//!
//! The program runs only when an error is reported. Each refresh also checks
//! the counter slots, and the rescan below reads sysfs. It is on by default.
//!
//! Where it reports nothing: a host with no EDAC driver bound (no
//! `/sys/devices/system/edac/mc/mcN`, the usual case in a VM) reports the
//! sampler unsupported and publishes no series; and a server whose firmware
//! handles memory errors first (GHES) with no `ghes_edac` bound fires
//! `mc_event` only for errors that the kernel passes to the machine-check
//! log (x86, with a physical address) and that an EDAC driver there decodes.
//! With `ghes_edac` bound, firmware-reported errors do arrive here.
//! On x86, the kernel's Corrected Errors Collector (`CONFIG_RAS_CEC`, unless
//! booted with `ras=cec_disable`) takes corrected DRAM errors off the
//! machine-check chain before the EDAC drivers see them and passes on only
//! the one that takes a page to its threshold, so most corrected errors
//! never fire `mc_event` (docs/metrics.md says which).
//!
//! Controllers: an EDAC driver is often a module udev loads after the agent
//! starts, so with no controller at init the sampler waits (unsupported
//! meanwhile, see `deferred::until_ready`) and starts when one registers.
//! Once running, it rescans `/sys/devices/system/edac/mc` at most once per
//! `interval` (default 60s), and at once when a controller it has not
//! labelled reports an error, so a controller registered later gets its
//! series too. The rescan runs in the map sweep on the BPF thread, which
//! `AsyncBpf::refresh` waits for, so it delays that refresh. That is
//! accepted rather than moved to a thread of its own (as `cpuset::sweep`
//! is): it is one `read_dir` and one small `mc_name` read per controller,
//! a few files on a server, against `cpuset`'s walk of the whole cgroup
//! tree. Its cost has not been measured. The program counts every
//! controller from the start; a slot is published once labelled, and a
//! controller with errors that sysfs no longer lists is still published,
//! without `controller_name`. A slot's labels never change once set: a
//! driver unbound after the start leaves its controllers' series flat and
//! the sampler active, and a different controller registered later under
//! the same `mcN` keeps the first one's `controller_name`.
//!
//! Not recorded: the DIMM. The event carries the DIMM's label as a string and
//! its position as up to three layer indices whose meaning is per driver; a
//! per-DIMM slot would need the controller's layer geometry from sysfs, and a
//! string key would make the map unbounded. Per-controller counts say which
//! controller; `edac-util` or the kernel log say which DIMM.

const NAME: &str = "memory_edac";

mod bpf {
    include!(concat!(env!("OUT_DIR"), "/memory_edac.bpf.rs"));
}

mod discovery;
mod stats;

use bpf::*;
use discovery::{Controller, EDAC_MC};
use stats::*;

use crate::agent::*;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Default rescan interval for controllers registered after start.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

const TRACEPOINT: &str = "mc_event";
const PROG_BTF: &str = "mc_event_btf";
const PROG_RAW: &str = "mc_event_raw";
const LABEL: &str = "memory errors (ras:mc_event)";

/// Slots whose labels are set.
static LABELLED: [AtomicBool; MAX_CONTROLLERS] =
    [const { AtomicBool::new(false) }; MAX_CONTROLLERS];
/// The rescan interval, from the config.
static RESCAN_INTERVAL: OnceLock<Duration> = OnceLock::new();
/// When sysfs was last scanned.
static LAST_SCAN: Mutex<Option<Instant>> = Mutex::new(None);

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    crate::agent::samplers::deferred::until_ready(
        NAME,
        "an EDAC memory controller registered",
        || discovery::waiting_reason(Path::new(EDAC_MC)),
        config,
        start,
    )
}

fn start(config: Arc<Config>) -> SamplerResult {
    let _ = RESCAN_INTERVAL.set(config.sampler_interval(NAME).unwrap_or(DEFAULT_INTERVAL));

    // `until_ready` saw a controller just now. If it has gone again, start
    // anyway rather than report unsupported for good (a deferred init is not
    // retried): the sweep labels whatever registers or reports later.
    let found = discovery::controllers(Path::new(EDAC_MC));
    *LAST_SCAN.lock().unwrap() = Some(Instant::now());
    info!("{NAME}: {} EDAC memory controller(s)", found.len());

    let (keep, drop) = if kernel_btf_has_tracepoints(&[TRACEPOINT]) {
        (PROG_BTF, PROG_RAW)
    } else {
        (PROG_RAW, PROG_BTF)
    };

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
    .packed_counters(MAPS[CORRECTED].0, MAPS[CORRECTED].1, &CORRECTED_ACQ)
    .packed_counters(MAPS[UNCORRECTED].0, MAPS[UNCORRECTED].1, &UNCORRECTED_ACQ)
    .disabled_programs(&[drop])
    .required_programs(&[(keep, LABEL)]);

    for (map, _) in &MAPS {
        builder = builder.map_sweep(map, sweep);
    }

    let sampler = builder.build()?;

    // After the load: a labelled slot is a published series, and a sampler
    // that failed to load must publish none.
    for controller in &found {
        label(controller);
    }

    Ok(Some(Box::new(sampler)))
}

/// Label the slot of `controller` in both counter groups, unless it is
/// labelled. The tracepoint passes the index as a `u8`, so controller 256
/// shares slot 0 with controller 0; the first one labelled names the slot.
fn label(controller: &Controller) {
    let slot = controller.index % MAX_CONTROLLERS;

    if controller.index >= MAX_CONTROLLERS {
        warn!(
            "{NAME}: controller mc{} has an index above 255; ras:mc_event reports it as mc{slot} \
             and its errors are counted there",
            controller.index
        );
    }

    if LABELLED[slot].swap(true, Ordering::Relaxed) {
        return;
    }

    for (_, group) in &MAPS {
        group.insert_metadata(slot, "controller".to_string(), format!("mc{slot}"));
        if let Some(name) = &controller.name {
            group.insert_metadata(slot, "controller_name".to_string(), name.clone());
        }
    }
}

/// Run on the BPF thread at every refresh, once per map: rescan sysfs when
/// the interval has passed or when an unlabelled slot has counted an error,
/// and publish such a slot even if sysfs does not list its controller.
fn sweep(values: &[AtomicU64]) {
    let unlabelled_errors = values
        .iter()
        .take(MAX_CONTROLLERS)
        .enumerate()
        .any(|(i, v)| v.load(Ordering::Relaxed) != 0 && !LABELLED[i].load(Ordering::Relaxed));

    let interval = RESCAN_INTERVAL.get().copied().unwrap_or(DEFAULT_INTERVAL);
    let due = {
        let mut last = LAST_SCAN.lock().unwrap();
        let due = last.is_none_or(|t| t.elapsed() >= interval) || unlabelled_errors;
        if due {
            *last = Some(Instant::now());
        }
        due
    };

    if !due {
        return;
    }

    for controller in discovery::controllers(Path::new(EDAC_MC)) {
        if !LABELLED[controller.index % MAX_CONTROLLERS].load(Ordering::Relaxed) {
            info!(
                "{NAME}: memory controller mc{} registered",
                controller.index
            );
            label(&controller);
        }
    }

    for (index, v) in values.iter().take(MAX_CONTROLLERS).enumerate() {
        if v.load(Ordering::Relaxed) != 0 && !LABELLED[index].load(Ordering::Relaxed) {
            label(&Controller { index, name: None });
        }
    }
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
            "corrected" => &self.maps.corrected,
            "uncorrected" => &self.maps.uncorrected,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        debug!(
            "{NAME} mc_event_btf() BPF instruction count: {}",
            self.progs.mc_event_btf.insn_cnt()
        );
    }
}
