use super::*;

/// The name of the per-cgroup slot scheduler autogroups are counted in.
pub(crate) mod autogroup;
mod clock;
mod config;
// Visible to the crate in tests only, for `exposition::http::serve_for_test`.
#[cfg(not(test))]
mod exposition;
#[cfg(test)]
pub(crate) mod exposition;

mod external_metrics;
/// What a slot means: its labels and the `__uid__` minted per occupant.
#[allow(unused_imports)]
pub mod identity;
// Kubernetes names for cgroups: parsing and the log-directory resolver build
// and are tested on every platform; only the Linux cgroup samplers call them.
pub(crate) mod kubernetes;
pub mod sampler_status;
mod samplers;
mod timing;

use config::Config;
use external_metrics::{ExternalMetricsStore, Protocol, ServerState};
use samplers::{Sampler, SamplerResult, SAMPLERS};

use std::sync::OnceLock;
use std::time::Instant;

/// Process start time, recorded once at the top of `run()`. Read by the
/// `/status` endpoint to report uptime.
static AGENT_START: OnceLock<Instant> = OnceLock::new();

/// Record the agent's start time. Idempotent; the first call wins.
fn record_agent_start() {
    let _ = AGENT_START.set(Instant::now());
    // Anchor the timeline here rather than letting the first consumer do it.
    // The anchor is minted on first use, and an `Instant` taken before it
    // saturates to it — so a lazily anchored agent would stamp its first
    // samples with one timestamp and report a start time later than its own.
    epoch::anchor_now();
}

/// Seconds since the agent started, or 0 if never recorded (e.g. a unit test
/// that does not call `run()`).
pub(crate) fn agent_uptime_seconds() -> u64 {
    AGENT_START
        .get()
        .map(|start| start.elapsed().as_secs())
        .unwrap_or(0)
}

/// The producer epoch: minted once per process, on every platform.
pub mod epoch;

#[cfg(target_os = "linux")]
mod bpf;

pub mod pmu;

// The group state machine builds and is tested on every platform; its
// `perf_event::Counter` members and the online-CPU gate are Linux-only.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod perf_group;

// Like `perf_group`: the state machine and target selection build and are
// tested everywhere; only `cpu_power` on Linux uses them.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod scoped_counter;

// Fed by the Linux BPF builder; the accounting builds and is tested on every
// platform, and every BPF sampler's `stats.rs` names `MAX_BPF_PROGRAMS`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub mod recursion_misses;

#[cfg(target_os = "linux")]
use bpf::*;

#[cfg(target_os = "linux")]
pub use bpf::{kernel_has_btf, process_cgroup_info, CgroupInfo};

// This is the maximum number of CPUs we track with BPF counters.
pub const MAX_CPUS: usize = 1024;

// This is the maximum number of CPU packages (sockets) we track.
pub const MAX_PACKAGES: usize = 8;

// This is the maximum number of cgroups we track with BPF counters.
pub const MAX_CGROUPS: usize = 4096;

/// The number of copies of each per-cgroup counter map; each CPU writes the
/// copy `cgroup_shard_table()` assigns it. Must match `CGROUP_SHARDS` in
/// `bpf/cgroup.h`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const CGROUP_SHARDS: usize = 16;

// This is the maximum PID we track with BPF counters.
pub const MAX_PID: usize = 4194304;

/// The number of filesystem slots per-filesystem BPF counters carry: slot 0
/// is "other", 63 are assignable. See `bpf/filesystems.rs`.
pub const MAX_FILESYSTEMS: usize = 64;

/// Runs Rezolus in `agent` mode in which it gathers systems telemetry and
/// exposes metrics on an OTel/Prometheus compatible endpoint and a
/// Rezolus-specific msgpack endpoint.
///
/// This is the default mode for running Rezolus.
/// Turn on host-wide BPF run-time statistics and return the fd that keeps them
/// on. The kernel refcounts this: statistics stay enabled while any process
/// holds such an fd and turn off when the last one closes, so holding it for
/// the agent's lifetime (and closing it on exit) is what makes the setting
/// self-scoped rather than a persistent sysctl. `BPF_ENABLE_STATS` is a
/// bpf(2) command since Linux 5.8, matching the CO-RE baseline (principle 2);
/// on an older or restrictive kernel the call fails and the caller degrades to
/// stats-absent.
#[cfg(target_os = "linux")]
fn enable_bpf_run_stats() -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // Safety: FFI call with a plain enum arg; returns a new fd or -1/errno.
    let fd = unsafe { libbpf_sys::bpf_enable_stats(libbpf_sys::BPF_STATS_RUN_TIME) };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // Safety: `fd` is a fresh, owned fd returned by the kernel.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }
}

pub fn run(config: PathBuf) {
    record_agent_start();

    let config: Arc<Config> = {
        debug!("loading config: {config:?}");
        match Config::load(&config) {
            Ok(c) => c.into(),
            Err(error) => {
                eprintln!("error loading config file: {config:?}\n{error}");
                std::process::exit(1);
            }
        }
    };

    #[cfg(target_os = "linux")]
    config.scheduler().apply();

    // After the scheduler class is applied, so the log writer thread takes
    // it, and before anything below logs: a message before this is dropped.
    let _log_drain = configure_logging(config.log().level().to_tracing_level());
    info!(
        "config files read, in order: {}",
        crate::common::config_files::describe(config.files())
    );

    // BPF run-time stats are host-wide (one global kernel switch), so they are
    // opt-in. When enabled, acquire a BPF_ENABLE_STATS fd and hold it for the
    // agent's lifetime: while any process holds such an fd the kernel keeps
    // run-time accounting on, and dropping it on exit turns it back off,
    // leaving no persistent `kernel.bpf_stats_enabled` sysctl behind. The
    // binding lives to the end of `run()` (which never returns), so the fd
    // stays open for the whole process. See `General::bpf_stats`.
    #[cfg(target_os = "linux")]
    let _bpf_stats_fd = if config.general().bpf_stats() {
        match enable_bpf_run_stats() {
            Ok(fd) => {
                bpf::RUN_STATS_HELD.store(true, std::sync::atomic::Ordering::Relaxed);
                info!(
                    "bpf_stats=true: enabled host-wide BPF run-time statistics; \
                     rezolus_bpf_run_time/count will populate. This taxes EVERY BPF \
                     program on the host, not just Rezolus's."
                );
                Some(fd)
            }
            Err(e) => {
                warn!(
                    "bpf_stats=true but BPF_ENABLE_STATS failed ({e}); \
                     rezolus_bpf_run_time/count will be absent"
                );
                None
            }
        }
    } else {
        None
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .thread_name("rezolus")
        .build()
        .expect("failed to launch async runtime");

    if let Some(warning) =
        crate::agent::pmu::unknown_priority_warning(config.general().pmu_priority())
    {
        warn!("{warning}");
    }

    // Decide the PMU allocation BEFORE anything opens an event, because a
    // pinned event that loses the race is not refused — it opens, never gets
    // scheduled, and reads nothing. Ranking here rather than inside the
    // samplers is also what makes one budget cover both ways they open events:
    // `cpu_perf` goes through the BPF builder, the other five (`cpu_branch`,
    // `cpu_dtlb`, `cpu_l3`, `cpu_frequency`, `cpu_power`) call
    // `perf_event::Builder` directly, and a refused sampler simply never runs
    // its `init`, so it cannot open anything either way.
    let available = crate::agent::pmu::probe_available();
    let reserved = config.general().reserved_pmu_counters();
    // Which CPUs give up counters. Unset means all of them, which is what the
    // agent did before the mask existed.
    let cpu_split = crate::agent::pmu::cpu_split(config.general().reserved_pmu_cpus());
    // Plans over the enabled samplers. A disabled one has no grant, so the
    // loop below calls its `init`, which returns `Ok(None)`, and records it as
    // disabled. `demand` counts core counters only; uncore and MSR samplers
    // use separate hardware.
    let (pmu_plan, demand) = crate::agent::pmu::budget(&config, available, reserved, &cpu_split);
    crate::agent::pmu::publish_allocation(&pmu_plan);

    if demand > available.saturating_sub(reserved) {
        info!(
            "core PMU budget {available}/cpu ({reserved} reserved), core demand {demand}/cpu — not every PMU sampler can run; see /samplers"
        );
    }

    let mut samplers = Vec::new();
    let mut live: std::collections::HashSet<&'static str> = std::collections::HashSet::new();

    for entry in SAMPLERS {
        if let Some(grant) = pmu_plan.iter().find(|g| g.sampler == entry.name) {
            if let Some((cpus, total)) = grant.partial {
                // Runs, but not everywhere. Recorded before `init` so the
                // reason survives whatever the sampler reports about itself.
                crate::agent::sampler_status::set_pmu_limited(entry.name, cpus, total);
            }
            if !grant.granted {
                // Skipped, not failed: nothing broke, there were not enough
                // counters. Reported with the numbers so an operator can see
                // the trade being made and re-rank if they disagree with it.
                crate::agent::sampler_status::set_pmu_starved(
                    entry.name,
                    grant.wants,
                    grant.free_at_decision,
                );
                continue;
            }
        }

        match (entry.init)(config.clone()) {
            Ok(Some(s)) => {
                // BPF samplers already recorded active + per-program detail in
                // the builder; this only fills in non-BPF samplers.
                crate::agent::sampler_status::set_active_if_absent(entry.name);
                live.insert(entry.name);
                samplers.push(s);
            }
            Ok(None) => crate::agent::sampler_status::set_disabled(entry.name),
            // "this machine cannot" is not "this broke". A sampler says so by
            // returning `Unsupported`; everything else is still a failure.
            Err(e) => match e.downcast_ref::<crate::agent::sampler_status::Unsupported>() {
                Some(u) => crate::agent::sampler_status::set_unsupported(entry.name, u.0.clone()),
                None => crate::agent::sampler_status::set_failed(entry.name, e.to_string()),
            },
        }
    }

    // Every sampler has now had its chance to initialise and bound its own
    // groups, so anything still unbacked never will be. See
    // `bound_groups_without_a_live_sampler`.
    let bounded = crate::agent::samplers::bound_groups_without_a_live_sampler(&live);
    if bounded > 0 {
        debug!("bounded {bounded} acquisition group(s) with no live sampler to zero members");
    }

    log_sampler_health_summary();

    let samplers = Arc::new(samplers.into_boxed_slice());

    // Initialize external metrics store if enabled
    let external_store = if config.external_metrics().enabled() {
        // Build set of reserved (internal) metric names to prevent collisions
        let reserved_names: std::collections::HashSet<String> = metriken::metrics()
            .iter()
            .map(|m| m.name().to_string())
            .collect();

        debug!(
            "external metrics: {} internal metric names reserved",
            reserved_names.len()
        );

        let store = Arc::new(ExternalMetricsStore::new(
            config.external_metrics().metric_ttl(),
            config.external_metrics().max_metrics(),
            reserved_names,
        ));

        let protocol = Protocol::from_str(config.external_metrics().protocol())
            .expect("invalid protocol (should have been caught by config validation)");

        let server_state = Arc::new(ServerState::new(
            Arc::clone(&store),
            protocol,
            config.external_metrics().max_connections(),
            config.external_metrics().max_metrics_per_connection(),
        ));

        let socket_path = config.external_metrics().socket_path().clone();
        let socket_group = config.external_metrics().socket_group().map(String::from);
        let socket_mode = config.external_metrics().socket_mode();
        rt.spawn(async move {
            if let Err(e) = external_metrics::serve(
                &socket_path,
                server_state,
                socket_group.as_deref(),
                socket_mode,
            )
            .await
            {
                error!("external metrics server error: {}", e);
            }
        });

        Some(store)
    } else {
        None
    };

    rt.spawn(async move {
        exposition::http::serve(config, samplers, external_store).await;
    });

    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Emit a single classified summary of sampler health after init, mirroring
/// the `/samplers` endpoint. Replaces scattered per-probe attach warnings:
/// degraded/failed at `warn!`, unsupported at `info!`, plus a one-line tally.
fn log_sampler_health_summary() {
    use crate::agent::sampler_status::{ProbeVerdict, SamplerHealth, SamplerState};

    let statuses = crate::agent::sampler_status::snapshot();
    let mut healthy = 0usize;
    let mut unsupported = 0usize;
    let mut degraded = 0usize;
    let mut failed = 0usize;

    for s in &statuses {
        match (&s.state, s.health) {
            // Matched ahead of the health arms so it is never rolled into
            // `unsupported` alongside a missing kernel capability: this one is
            // a resource decision the operator can change, and the numbers are
            // what let them decide.
            (SamplerState::PmuLimited { cpus, of }, _) => {
                degraded += 1;
                info!(
                    "sampler {}: running on {cpus} of {of} CPUs — PMU counters reserved \
                     on the rest",
                    s.name
                );
                // The programs are a separate reason, so they get their own
                // line, as they would for a sampler running everywhere.
                let probes: Vec<String> = s
                    .programs
                    .iter()
                    .filter(|p| p.verdict == ProbeVerdict::Broken)
                    .map(|p| {
                        format!(
                            "{} ({})",
                            p.label.as_deref().unwrap_or(&p.name),
                            p.error.as_deref().unwrap_or("not attached")
                        )
                    })
                    .collect();
                if !probes.is_empty() {
                    warn!("sampler {}: degraded — {}", s.name, probes.join(", "));
                }
            }
            (SamplerState::PmuStarved { wants, free }, _) => {
                unsupported += 1;
                info!(
                    "sampler {}: not started — PMU budget exhausted (needs {wants}/cpu, \
                     {free} free)",
                    s.name
                );
            }
            (SamplerState::Failed { error }, _) => {
                failed += 1;
                error!("sampler {}: failed — {}", s.name, error);
            }
            (_, Some(SamplerHealth::Failed)) => {
                failed += 1;
                error!("sampler {}: failed", s.name);
            }
            (_, Some(SamplerHealth::Degraded)) => {
                degraded += 1;
                let probes: Vec<String> = s
                    .programs
                    .iter()
                    .filter(|p| p.verdict == ProbeVerdict::Broken)
                    .map(|p| {
                        format!(
                            "{} ({})",
                            p.label.as_deref().unwrap_or(&p.name),
                            p.error.as_deref().unwrap_or("not attached")
                        )
                    })
                    .collect();
                warn!("sampler {}: degraded — {}", s.name, probes.join(", "));
            }
            // Before the health arm below: `set_unsupported` records health
            // `Unsupported` too, and that arm prints only probe verdicts, which
            // a sampler refused at init has none of.
            (SamplerState::Unsupported { reason }, _) => {
                unsupported += 1;
                info!("sampler {}: unsupported — {reason}", s.name);
            }
            (_, Some(SamplerHealth::Unsupported)) => {
                unsupported += 1;
                let probes: Vec<String> = s
                    .unsupported_hooks()
                    .iter()
                    .map(|(label, reason)| format!("{label}: {reason}"))
                    .collect();
                info!("sampler {}: unsupported — {}", s.name, probes.join("; "));
            }
            (_, Some(SamplerHealth::Healthy)) => healthy += 1,
            (SamplerState::Disabled, None) => {}
            (SamplerState::Active, None) => healthy += 1, // non-BPF sampler
        }
    }

    info!(
        "samplers: {} healthy, {} unsupported, {} degraded, {} failed",
        healthy, unsupported, degraded, failed
    );
}
