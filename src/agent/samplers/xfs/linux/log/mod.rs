//! Times the two places a thread blocks on the XFS log, using BPF and traces:
//! * `xfs_log_grant_sleep` / `xfs_log_grant_wake` — a transaction waiting for
//!   log space
//! * `fentry`/`fexit` on `xfs_log_force` and `xfs_log_force_seq` — a log
//!   force, the synchronous log write an fsync waits for
//! * `xfs_log_cil_wait` — a committing transaction that found the CIL over
//!   its hard limit (count only; nothing traces the wake)
//!
//! And produces these stats:
//! * `xfs_log_wait_latency{wait}` — host-wide histograms
//! * `xfs_log_waits{wait}`, `xfs_log_wait_time{wait}` — per filesystem
//!   (`mount`, `fstype`, `devnum`, `block_device`, plus `mount="other"`), as
//!   the ext4 samplers' counters are
//! * `cgroup_xfs_log_waits{wait}`, `cgroup_xfs_log_wait_time{wait}` — per
//!   cgroup of the waiting thread: the time request threads are held by the
//!   log. Only with `cgroup_attribution = true`; the per-cgroup path is half
//!   the end hook's cost, so it is off by default
//!
//! The counts duplicate two fields the `xfs_stats` sampler reads from sysfs
//! (`xfs_log_space_sleeps`, `xfs_log_forces`) and should equal them per
//! mount; the time and the cgroup are what the stats file cannot carry.
//! `xfs_log_wait_time / xfs_log_waits` is the mean per filesystem.
//!
//! **Opt-in**: the force pairs run on every fsync, so this costs on the
//! request path (measured in the journal entry). It is in the config's
//! `OPT_IN_SAMPLERS`, so `[defaults]` never enables it; only
//! `[samplers.xfs_log] enabled = true` does.
//!
//! Kernel support: the start timestamp is in task local storage
//! (`BPF_MAP_TYPE_TASK_STORAGE`, usable from tracing programs since 5.12),
//! and the tracepoints and functions are XFS's, so where XFS is a module the
//! kernel needs module BTF (5.11). The floor is 5.12. The fsync path's force
//! is `xfs_log_force_seq` from 5.13 and `xfs_log_force_lsn` before; the
//! sampler loads whichever the kernel's BTF has. On a kernel whose BTF lacks
//! `xfs_log_cil_wait` that counter reads 0, not absent. Where fentry cannot
//! attach to the force functions (`kernel_can_fentry`: aarch64 without ftrace
//! direct calls, before 6.4) the force series read 0 and the log-space and
//! CIL series are still recorded. Each hook left out is listed in the
//! sampler's status as unsupported, so `rezolus status` reports it. See
//! docs/journal/2026-09-29-xfs-samplers.md (step 2).

const NAME: &str = "xfs_log";

mod bpf {
    include!(concat!(env!("OUT_DIR"), "/xfs_log.bpf.rs"));
}

mod stats;

use bpf::*;
use stats::*;

use crate::agent::*;

use std::sync::Arc;

unsafe impl plain::Plain for bpf::types::cgroup_info {}
impl_cgroup_info!(bpf::types::cgroup_info);

/// The tracepoints the log-space pair attaches to. Both or nothing: a `tp_btf`
/// target missing from BTF fails the whole skeleton at load.
const TRACEPOINTS: &[&str] = &["xfs_log_grant_sleep", "xfs_log_grant_wake"];

/// What a filesystem slot means, published when the mount table changes.
static FS_IDENTITY: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(FS_IDENTITY_GROUPS);

static FS_IDENTITY_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] = &[&[
    &XFS_LOG_WAITS_SPACE,
    &XFS_LOG_WAITS_FORCE,
    &XFS_LOG_WAITS_CIL,
    &XFS_LOG_WAIT_TIME_SPACE,
    &XFS_LOG_WAIT_TIME_FORCE,
]];

/// What a cgroup slot means, published as the BPF side discovers cgroups.
static CGROUP_IDENTITY: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_GROUPS);

static CGROUP_IDENTITY_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] = &[&[
    &CGROUP_XFS_LOG_WAITS_SPACE,
    &CGROUP_XFS_LOG_WAITS_FORCE,
    &CGROUP_XFS_LOG_WAIT_TIME_SPACE,
    &CGROUP_XFS_LOG_WAIT_TIME_FORCE,
]];

fn handle_cgroup_info(data: &[u8]) -> i32 {
    process_cgroup_info::<bpf::types::cgroup_info>(data, &CGROUP_IDENTITY)
}

/// Which programs to load, from the kernel's BTF: the twins to disable, the
/// (program, capability) pairs required, and the (program, capability,
/// reason) triples this kernel cannot run. The log-space pair is always
/// required; the whole-log force pair only where fentry can attach to
/// `xfs_log_force` (`has_force`); the fsync path's force is one of two
/// functions by kernel version, and the CIL wait is optional.
fn select_programs(
    has_force: bool,
    has_force_seq: bool,
    has_force_lsn: bool,
    has_cil_wait: bool,
) -> crate::agent::bpf::ProgramSelection {
    let mut disabled = Vec::new();
    let mut unavailable = Vec::new();
    let mut required = vec![
        ("xfs_log_grant_sleep", "log space wait latency"),
        ("xfs_log_grant_wake", "log space wait latency"),
    ];

    if has_force {
        required.push(("xfs_log_force_fentry", "log force latency"));
        required.push(("xfs_log_force_fexit", "log force latency"));
    } else {
        const REASON: &str = "fentry cannot attach to xfs_log_force on this kernel";
        unavailable.push(("xfs_log_force_fentry", "log force latency", REASON));
        unavailable.push(("xfs_log_force_fexit", "log force latency", REASON));
    }

    // The two are the same function under two names across kernel versions;
    // a kernel has one of them. Prefer _seq if BTF somehow had both.
    if has_force_seq {
        required.push(("xfs_log_force_seq_fentry", "fsync log force latency"));
        required.push(("xfs_log_force_seq_fexit", "fsync log force latency"));
        disabled.push("xfs_log_force_lsn_fentry");
        disabled.push("xfs_log_force_lsn_fexit");
    } else if has_force_lsn {
        required.push(("xfs_log_force_lsn_fentry", "fsync log force latency"));
        required.push(("xfs_log_force_lsn_fexit", "fsync log force latency"));
        disabled.push("xfs_log_force_seq_fentry");
        disabled.push("xfs_log_force_seq_fexit");
    } else {
        const REASON: &str =
            "fentry can attach to neither xfs_log_force_seq nor xfs_log_force_lsn on this kernel";
        for prog in [
            "xfs_log_force_seq_fentry",
            "xfs_log_force_seq_fexit",
            "xfs_log_force_lsn_fentry",
            "xfs_log_force_lsn_fexit",
        ] {
            unavailable.push((prog, "fsync log force latency", REASON));
        }
    }

    if has_cil_wait {
        required.push(("xfs_log_cil_wait", "CIL wait count"));
    } else {
        unavailable.push((
            "xfs_log_cil_wait",
            "CIL wait count",
            "the kernel's BTF has no xfs_log_cil_wait tracepoint",
        ));
    }

    crate::agent::bpf::ProgramSelection {
        disabled,
        required,
        unavailable,
    }
}

/// Kernel modules this sampler needs loaded; see `samplers::deferred`. xfs
/// is a module on distributions whose root filesystem is not XFS, and loads
/// at the first XFS mount, which can come after the agent has started.
const MODULES: &[&str] = &["xfs"];

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    // This machine cannot, rather than this sampler failed: reported as
    // unsupported, so `rezolus status` does not exit non-zero for a kernel
    // that predates what the sampler needs. Checked before waiting for xfs,
    // so such a kernel says so instead of "waiting for kernel module xfs".
    if !kernel_tracing_has_task_storage() {
        return Err(crate::agent::sampler_status::Unsupported(
            "tracing programs cannot use task local storage on this kernel (needs 5.12+)"
                .to_string(),
        )
        .into());
    }

    crate::agent::samplers::deferred::until_loaded(NAME, MODULES, config, init_now)
}

fn init_now(config: Arc<Config>) -> SamplerResult {
    // Reached once xfs is loaded or built in; a kernel whose BTF still lacks
    // the tracepoints (xfs a module, no module BTF) cannot run this.
    if !kernel_btf_has_tracepoints(TRACEPOINTS) {
        return Err(crate::agent::sampler_status::Unsupported(
            "the kernel's BTF does not describe the XFS log grant tracepoints; needs XFS \
             loaded, with vmlinux BTF if built in or module BTF (kernels 5.11+) if a module"
                .to_string(),
        )
        .into());
    }

    if kernel_btf_func_arg_count("xfs_log_force").is_none() {
        return Err(crate::agent::sampler_status::Unsupported(
            "the kernel's BTF has no xfs_log_force to attach to".to_string(),
        )
        .into());
    }

    // `kernel_can_fentry`: the function is in BTF and the trampoline can
    // attach to it on this kernel (aarch64 needs ftrace direct calls, 6.4+).
    // Where it cannot, the force hooks are left out and the grant and CIL
    // tracepoints still run.
    let has_force = kernel_can_fentry("xfs_log_force");
    if !has_force {
        info!("{NAME}: fentry cannot attach to xfs_log_force on this kernel; log forces are not timed");
    }

    let has_force_seq = kernel_can_fentry("xfs_log_force_seq");
    let has_force_lsn = !has_force_seq && kernel_can_fentry("xfs_log_force_lsn");
    if !has_force_seq && !has_force_lsn {
        info!(
            "{NAME}: fentry can attach to neither xfs_log_force_seq nor xfs_log_force_lsn; \
             forces from the fsync path are not timed"
        );
    }

    let has_cil_wait = kernel_btf_has_tracepoints(&["xfs_log_cil_wait"]);
    if !has_cil_wait {
        info!("{NAME}: the kernel's BTF has no xfs_log_cil_wait; the CIL wait count reads 0");
    }

    let selection = select_programs(has_force, has_force_seq, has_force_lsn, has_cil_wait);

    // Order MUST match the C_* indices in mod.bpf.c: waits (space, force,
    // cil), then time (space, force).
    let counters = vec![
        &XFS_LOG_WAITS_SPACE,
        &XFS_LOG_WAITS_FORCE,
        &XFS_LOG_WAITS_CIL,
        &XFS_LOG_WAIT_TIME_SPACE,
        &XFS_LOG_WAIT_TIME_FORCE,
    ];

    let cgroup_attribution = config.cgroup_attribution(NAME);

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
    .filesystem_counters(
        "counters",
        "fs_slots",
        counters,
        &COUNTERS_ACQ,
        &FS_IDENTITY,
    )
    // The two latencies share ONE group: like entities of one family,
    // distinguished by `wait` — see stats.rs.
    .histogram("space_latency", &XFS_LOG_WAIT_LATENCY_SPACE, &LATENCIES_ACQ)
    .histogram("force_latency", &XFS_LOG_WAIT_LATENCY_FORCE, &LATENCIES_ACQ)
    .disabled_programs(&selection.disabled)
    .required_programs(&selection.required)
    .unavailable_programs(&selection.unavailable)
    // The switch is read-only data the verifier folds at load (see
    // `cgroup_attribution` in mod.bpf.c); the cgroup maps and their series
    // exist only when it is on.
    .pre_load(move |open| {
        open.maps
            .rodata_data
            .as_mut()
            .expect("the program declares read-only data")
            .cgroup_attribution = cgroup_attribution as u8;
        if !cgroup_attribution {
            let maps = &mut open.maps;
            for map in [
                &mut maps.cgroup_info,
                &mut maps.cgroup_serial_numbers,
                &mut maps.cgroup_waits_space,
                &mut maps.cgroup_waits_force,
                &mut maps.cgroup_time_space,
                &mut maps.cgroup_time_force,
            ] {
                if let Err(e) = map.set_autocreate(false) {
                    debug!("{NAME}: could not leave a map out of the object: {e}");
                }
            }
        }
    });

    if cgroup_attribution {
        builder = builder
            .cgroup_counters(
                "cgroup_waits_space",
                &CGROUP_XFS_LOG_WAITS_SPACE,
                &CGROUP_ACQ,
                &CGROUP_IDENTITY,
            )
            .cgroup_counters(
                "cgroup_waits_force",
                &CGROUP_XFS_LOG_WAITS_FORCE,
                &CGROUP_ACQ,
                &CGROUP_IDENTITY,
            )
            .cgroup_counters(
                "cgroup_time_space",
                &CGROUP_XFS_LOG_WAIT_TIME_SPACE,
                &CGROUP_ACQ,
                &CGROUP_IDENTITY,
            )
            .cgroup_counters(
                "cgroup_time_force",
                &CGROUP_XFS_LOG_WAIT_TIME_FORCE,
                &CGROUP_ACQ,
                &CGROUP_IDENTITY,
            )
            .ringbuf_handler("cgroup_info", handle_cgroup_info);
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
            "counters" => &self.maps.counters,
            "fs_slots" => &self.maps.fs_slots,
            "space_latency" => &self.maps.space_latency,
            "force_latency" => &self.maps.force_latency,
            "cgroup_info" => &self.maps.cgroup_info,
            "cgroup_waits_space" => &self.maps.cgroup_waits_space,
            "cgroup_waits_force" => &self.maps.cgroup_waits_force,
            "cgroup_time_space" => &self.maps.cgroup_time_space,
            "cgroup_time_force" => &self.maps.cgroup_time_force,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        debug!(
            "{NAME} xfs_log_grant_wake() BPF instruction count: {}",
            self.progs.xfs_log_grant_wake.insn_cnt()
        );
        debug!(
            "{NAME} xfs_log_force_seq_fexit() BPF instruction count: {}",
            self.progs.xfs_log_force_seq_fexit.insn_cnt()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exactly one fsync-path force pair is loaded, the one whose function
    /// the kernel has, and none when it has neither.
    #[test]
    fn the_fsync_force_pair_follows_the_kernels_function_name() {
        let s = select_programs(true, true, false, true);
        assert!(s.requires("xfs_log_force_seq_fexit"));
        assert!(s.disabled.contains(&"xfs_log_force_lsn_fentry"));
        assert!(s.requires("xfs_log_cil_wait"));
        assert!(s.unavailable.is_empty());

        let s = select_programs(true, false, true, false);
        assert!(s.requires("xfs_log_force_lsn_fexit"));
        assert!(s.disabled.contains(&"xfs_log_force_seq_fentry"));
        assert!(s.lacks("xfs_log_cil_wait"));

        let s = select_programs(true, false, false, false);
        for prog in [
            "xfs_log_force_seq_fentry",
            "xfs_log_force_seq_fexit",
            "xfs_log_force_lsn_fentry",
            "xfs_log_force_lsn_fexit",
        ] {
            assert!(s.lacks(prog), "{prog} not reported unavailable");
        }
        assert!(!s.required.iter().any(|(p, _)| p.contains("force_seq")));
        assert!(!s.required.iter().any(|(p, _)| p.contains("force_lsn")));
    }

    /// Every program is in exactly one of the three lists, and the grant
    /// pair is always required.
    #[test]
    fn every_program_is_selected_once() {
        let all = [
            "xfs_log_grant_sleep",
            "xfs_log_grant_wake",
            "xfs_log_force_fentry",
            "xfs_log_force_fexit",
            "xfs_log_force_seq_fentry",
            "xfs_log_force_seq_fexit",
            "xfs_log_force_lsn_fentry",
            "xfs_log_force_lsn_fexit",
            "xfs_log_cil_wait",
        ];
        for force in [true, false] {
            for (seq, lsn) in [(true, false), (false, true), (false, false)] {
                for cil in [true, false] {
                    let s = select_programs(force, seq, lsn, cil);
                    for prog in all {
                        let n = s.disabled.iter().filter(|p| **p == prog).count()
                            + s.required.iter().filter(|(p, _)| *p == prog).count()
                            + s.unavailable.iter().filter(|(p, _, _)| *p == prog).count();
                        assert_eq!(n, 1, "{prog} selected {n} times");
                    }
                    assert!(s.requires("xfs_log_grant_wake"));
                }
            }
        }
    }

    /// Where fentry cannot attach (aarch64 before 6.4), every force program
    /// is reported unavailable and the grant and CIL tracepoints still load.
    #[test]
    fn without_fentry_the_tracepoints_still_load() {
        let s = select_programs(false, false, false, true);
        for prog in [
            "xfs_log_force_fentry",
            "xfs_log_force_fexit",
            "xfs_log_force_seq_fentry",
            "xfs_log_force_lsn_fexit",
        ] {
            assert!(s.lacks(prog), "{prog} not reported unavailable");
        }
        assert!(!s.required.iter().any(|(p, _)| p.contains("force")));
        assert!(s.requires("xfs_log_grant_sleep"));
        assert!(s.requires("xfs_log_cil_wait"));
    }
}
