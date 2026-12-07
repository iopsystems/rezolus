//! Collects CPU CFS bandwidth control and throttling stats using BPF and traces:
//! * `tg_set_bandwidth` on 6.17+, else `tg_set_cfs_bandwidth` (fexit when the
//!   kernel's BTF has it, else kprobe)
//! * `throttle_cfs_rq` (fentry when the kernel's BTF has it, else kprobe)
//! * `unthrottle_cfs_rq` (fentry when the kernel's BTF has it, else kprobe)
//! * `sched_cfs_period_timer` (fexit when the kernel's BTF has it, else kprobe)
//!
//! And produces these stats:
//! * `cgroup_cpu_bandwidth_quota`
//! * `cgroup_cpu_bandwidth_period_duration`
//! * `cgroup_cpu_throttled_time`
//! * `cgroup_cpu_throttled`
//! * `cgroup_cpu_bandwidth_periods`
//! * `cgroup_cpu_bandwidth_throttled_periods`
//! * `cgroup_cpu_bandwidth_throttled_time`

const NAME: &str = "cpu_bandwidth";

mod bpf {
    include!(concat!(env!("OUT_DIR"), "/cpu_bandwidth.bpf.rs"));
}

mod stats;

use bpf::*;
use stats::*;

use crate::agent::*;

use std::sync::Arc;

unsafe impl plain::Plain for bpf::types::cgroup_info {}
unsafe impl plain::Plain for bpf::types::bandwidth_info {}

impl_cgroup_info!(bpf::types::cgroup_info);

/// The metrics a cgroup id reaches, one list per acquisition group.
///
/// One id spans several groups, and each group's schema carries its own copy
/// of the labels, so each group's metrics need their own entry.
static CGROUP_IDENTITY: metriken::group::SlotIdentity =
    metriken::group::SlotIdentity::grouped(CGROUP_IDENTITY_GROUPS);

static CGROUP_IDENTITY_GROUPS: &[&[&dyn metriken::group::SlotMetadata]] = &[
    &[
        &CGROUP_CPU_BANDWIDTH_QUOTA,
        &CGROUP_CPU_BANDWIDTH_PERIOD_DURATION,
    ],
    &[&CGROUP_CPU_BANDWIDTH_PERIODS],
    &[&CGROUP_CPU_BANDWIDTH_THROTTLED_PERIODS],
    &[&CGROUP_CPU_BANDWIDTH_THROTTLED_TIME],
    &[&CGROUP_CPU_THROTTLED],
    &[&CGROUP_CPU_THROTTLED_TIME],
];

fn handle_cgroup_info(data: &[u8]) -> i32 {
    process_cgroup_info::<bpf::types::cgroup_info>(data, &CGROUP_IDENTITY)
}

/// The kernel's "no quota" spelling: `RUNTIME_INF`, defined as `(u64)~0ULL`.
const RUNTIME_INF: u64 = u64::MAX;

/// What `cgroup_cpu_bandwidth_quota` reports for an unquota'd cgroup.
///
/// Negative, so it cannot be read as a nanosecond count, and distinct from `0`
/// — which is what an unwritten gauge slot reads as, and so cannot mean
/// "unlimited" without colliding with "never observed".
const QUOTA_UNLIMITED: i64 = -1;

/// Map a raw CFS quota onto the gauge.
///
/// Every cgroup written as `cpu.max = "max <period>"` arrives here as
/// `RUNTIME_INF`, which is the common case rather than an edge one: that is what
/// a Kubernetes pod with no CPU limit gets. Left to the plain `as i64` cast it
/// would land on `-1` anyway, but by accident of two's complement rather than by
/// decision — so name the sentinel and document it on the metric.
fn quota_gauge(quota: u64) -> i64 {
    if quota == RUNTIME_INF {
        QUOTA_UNLIMITED
    } else {
        quota as i64
    }
}

fn handle_bandwidth_info(data: &[u8]) -> i32 {
    let mut bandwidth_info = bpf::types::bandwidth_info::default();

    if plain::copy_from_bytes(&mut bandwidth_info, data).is_ok() {
        let id = bandwidth_info.id;
        let quota = bandwidth_info.quota;
        let period = bandwidth_info.period;

        if id < MAX_CGROUPS as u32 {
            let _ = CGROUP_CPU_BANDWIDTH_QUOTA.set(id as usize, quota_gauge(quota));
            let _ = CGROUP_CPU_BANDWIDTH_PERIOD_DURATION.set(id as usize, period as i64);
        }
    }

    0
}

/// The hooks with one kernel function each, `(function, fentry/fexit
/// program, kprobe program)`. All three live behind `CONFIG_CFS_BANDWIDTH`,
/// so on a kernel built without it none exists, and an fentry program naming
/// a target the kernel's BTF does not have fails to LOAD, which takes the
/// whole sampler down with it. The kprobe twins miss at attach instead, which
/// is tolerated and reported as unsupported. See `kernel_can_fentry`.
const HOOKS: [(&str, &str, &str); 3] = [
    (
        "throttle_cfs_rq",
        "throttle_cfs_rq_fentry",
        "throttle_cfs_rq_kprobe",
    ),
    (
        "unthrottle_cfs_rq",
        "unthrottle_cfs_rq_fentry",
        "unthrottle_cfs_rq_kprobe",
    ),
    (
        "sched_cfs_period_timer",
        "sched_cfs_period_timer_fexit",
        "sched_cfs_period_timer_kprobe",
    ),
];

/// The cpu.max write hook, `(function, fexit program, kprobe program)`, one
/// pair per kernel function. Kernel 6.17 added `tg_set_bandwidth`, which
/// validates the write and calls `tg_set_cfs_bandwidth`. From 6.17 that is
/// its only caller and `tg_set_cfs_bandwidth` takes microseconds instead of
/// nanoseconds; the 6.18 and 7.2 builds measured inline it, and a probe on
/// it fails with ENOENT there.
const SET_BANDWIDTH_HOOKS: [(&str, &str, &str); 2] = [
    (
        "tg_set_bandwidth",
        "tg_set_bandwidth_fexit",
        "tg_set_bandwidth_kprobe",
    ),
    (
        "tg_set_cfs_bandwidth",
        "tg_set_cfs_bandwidth_fexit",
        "tg_set_cfs_bandwidth_kprobe",
    ),
];

/// The programs to leave unloaded, given whether the kernel has
/// `tg_set_bandwidth` and which functions fentry can attach to.
///
/// Each hook is chosen on its own, so a function this kernel lacks BTF for
/// sends only its own hook to a kprobe. The cpu.max write hook
/// is `tg_set_bandwidth` where the kernel has it, else `tg_set_cfs_bandwidth`;
/// both programs of the other function are disabled, so the hook is attached
/// once. The kprobe on `tg_set_cfs_bandwidth` reads its arguments as
/// nanoseconds, which is right only where `tg_set_bandwidth` does not exist;
/// a 6.17+ kernel on which `kernel_has_function` misses `tg_set_bandwidth`
/// (inlined into every caller, or present only as a renamed clone) and BTF
/// lacks `tg_set_cfs_bandwidth` would load it and read microseconds as
/// nanoseconds.
fn disabled_programs(
    has_tg_set_bandwidth: bool,
    can_fentry: impl Fn(&str) -> bool,
) -> Vec<&'static str> {
    let (used, unused) = if has_tg_set_bandwidth {
        (SET_BANDWIDTH_HOOKS[0], SET_BANDWIDTH_HOOKS[1])
    } else {
        (SET_BANDWIDTH_HOOKS[1], SET_BANDWIDTH_HOOKS[0])
    };

    let mut disabled = vec![unused.1, unused.2];

    for (function, fentry, kprobe) in HOOKS.into_iter().chain([used]) {
        if can_fentry(function) {
            disabled.push(kprobe);
        } else {
            debug!("{NAME}: fentry cannot attach to `{function}`, using its kprobe");
            disabled.push(fentry);
        }
    }

    disabled
}

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    let disabled = disabled_programs(kernel_has_function("tg_set_bandwidth"), kernel_can_fentry);

    let bpf = BpfBuilder::new(
        &config,
        NAME,
        BpfProgStats {
            run_time: &BPF_RUN_TIME,
            run_count: &BPF_RUN_COUNT,
        },
        ModSkelBuilder::default,
    )
    .packed_counters(
        "throttled_time",
        &CGROUP_CPU_THROTTLED_TIME,
        &CGROUP_THROTTLED_TIME_ACQ,
    )
    .packed_counters(
        "throttled_count",
        &CGROUP_CPU_THROTTLED,
        &CGROUP_THROTTLED_COUNT_ACQ,
    )
    .packed_counters(
        "bandwidth_periods",
        &CGROUP_CPU_BANDWIDTH_PERIODS,
        &CGROUP_BANDWIDTH_PERIODS_ACQ,
    )
    .packed_counters(
        "bandwidth_throttled_periods",
        &CGROUP_CPU_BANDWIDTH_THROTTLED_PERIODS,
        &CGROUP_BANDWIDTH_THROTTLED_PERIODS_ACQ,
    )
    .packed_counters(
        "bandwidth_throttled_time",
        &CGROUP_CPU_BANDWIDTH_THROTTLED_TIME,
        &CGROUP_BANDWIDTH_THROTTLED_TIME_ACQ,
    )
    .ringbuf_handler("cgroup_info", handle_cgroup_info)
    .ringbuf_handler("bandwidth_info", handle_bandwidth_info)
    .disabled_programs(&disabled)
    .build()?;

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
            "bandwidth_info" => &self.maps.bandwidth_info,
            "throttled_time" => &self.maps.throttled_time,
            "throttled_count" => &self.maps.throttled_count,
            "bandwidth_periods" => &self.maps.bandwidth_periods,
            "bandwidth_throttled_periods" => &self.maps.bandwidth_throttled_periods,
            "bandwidth_throttled_time" => &self.maps.bandwidth_throttled_time,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        // Every program: which ones are autoloaded is a runtime decision, so
        // logging a subset would report programs that are not running.
        debug!(
            "{NAME} tg_set_bandwidth_fexit() BPF instruction count: {}",
            self.progs.tg_set_bandwidth_fexit.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_bandwidth_kprobe() BPF instruction count: {}",
            self.progs.tg_set_bandwidth_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_cfs_bandwidth_fexit() BPF instruction count: {}",
            self.progs.tg_set_cfs_bandwidth_fexit.insn_cnt()
        );
        debug!(
            "{NAME} tg_set_cfs_bandwidth_kprobe() BPF instruction count: {}",
            self.progs.tg_set_cfs_bandwidth_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} throttle_cfs_rq_fentry() BPF instruction count: {}",
            self.progs.throttle_cfs_rq_fentry.insn_cnt()
        );
        debug!(
            "{NAME} throttle_cfs_rq_kprobe() BPF instruction count: {}",
            self.progs.throttle_cfs_rq_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} unthrottle_cfs_rq_fentry() BPF instruction count: {}",
            self.progs.unthrottle_cfs_rq_fentry.insn_cnt()
        );
        debug!(
            "{NAME} unthrottle_cfs_rq_kprobe() BPF instruction count: {}",
            self.progs.unthrottle_cfs_rq_kprobe.insn_cnt()
        );
        debug!(
            "{NAME} sched_cfs_period_timer_fexit() BPF instruction count: {}",
            self.progs.sched_cfs_period_timer_fexit.insn_cnt()
        );
        debug!(
            "{NAME} sched_cfs_period_timer_kprobe() BPF instruction count: {}",
            self.progs.sched_cfs_period_timer_kprobe.insn_cnt()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{disabled_programs, quota_gauge, QUOTA_UNLIMITED, RUNTIME_INF};

    /// The programs not in `disabled`, after checking that every name in it
    /// is a program of this skeleton.
    fn loaded(disabled: &[&str]) -> Vec<&'static str> {
        let all = [
            "throttle_cfs_rq_fentry",
            "throttle_cfs_rq_kprobe",
            "unthrottle_cfs_rq_fentry",
            "unthrottle_cfs_rq_kprobe",
            "sched_cfs_period_timer_fexit",
            "sched_cfs_period_timer_kprobe",
            "tg_set_bandwidth_fexit",
            "tg_set_bandwidth_kprobe",
            "tg_set_cfs_bandwidth_fexit",
            "tg_set_cfs_bandwidth_kprobe",
        ];
        assert!(disabled.iter().all(|d| all.contains(d)), "{disabled:?}");
        all.into_iter().filter(|p| !disabled.contains(p)).collect()
    }

    /// Kernel 6.18 and 7.2: `tg_set_cfs_bandwidth` is inlined, so it has no
    /// BTF and no symbol. The write hook is the fexit on `tg_set_bandwidth`,
    /// and the other hooks stay on fentry.
    #[test]
    fn an_inlined_tg_set_cfs_bandwidth_leaves_the_other_hooks_on_fentry() {
        let disabled = disabled_programs(true, |f| f != "tg_set_cfs_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_bandwidth_fexit",
            ]
        );
    }

    /// Before 6.17 there is no `tg_set_bandwidth`; the write hook is on
    /// `tg_set_cfs_bandwidth`.
    #[test]
    fn without_tg_set_bandwidth_the_write_hook_is_tg_set_cfs_bandwidth() {
        let disabled = disabled_programs(false, |f| f != "tg_set_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_cfs_bandwidth_fexit",
            ]
        );
    }

    /// A kernel where `tg_set_bandwidth` exists but has no BTF (kallsyms
    /// lists it): its kprobe, which converts microseconds; never the kprobe
    /// on `tg_set_cfs_bandwidth`, which would read them as nanoseconds.
    #[test]
    fn a_tg_set_bandwidth_without_btf_takes_its_own_kprobe() {
        let disabled = disabled_programs(true, |f| f != "tg_set_bandwidth");
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_fentry",
                "unthrottle_cfs_rq_fentry",
                "sched_cfs_period_timer_fexit",
                "tg_set_bandwidth_kprobe",
            ]
        );
    }

    /// No BTF at all: every hook on its kprobe.
    #[test]
    fn without_btf_every_hook_is_a_kprobe() {
        let disabled = disabled_programs(false, |_| false);
        assert_eq!(
            loaded(&disabled),
            [
                "throttle_cfs_rq_kprobe",
                "unthrottle_cfs_rq_kprobe",
                "sched_cfs_period_timer_kprobe",
                "tg_set_cfs_bandwidth_kprobe",
            ]
        );
    }

    #[test]
    fn an_unlimited_quota_maps_to_the_sentinel() {
        // `cpu.max = "max <period>"` reaches the write hook as
        // RUNTIME_INF. Pinning this is the point of naming the sentinel: the
        // plain cast lands on -1 by two's-complement accident, and a later
        // refactor could just as easily land on i64::MAX.
        assert_eq!(quota_gauge(RUNTIME_INF), QUOTA_UNLIMITED);
    }

    #[test]
    fn a_real_quota_passes_through_as_nanoseconds() {
        // `cpu.max = "50000 100000"` — 50ms of quota, in nanoseconds.
        assert_eq!(quota_gauge(50_000_000), 50_000_000);
    }
}
