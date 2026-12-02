//! Collects CPU branch performance counters:
//!
//! * `cpu_branch_instructions` - Total branch instructions retired
//! * `cpu_branch_misses` - Branch mispredictions
//!
//! These stats can be used to calculate branch misprediction rate:
//! misprediction_rate = cpu_branch_misses / cpu_branch_instructions
//!
//! Uses portable hardware perf events that work across Intel, AMD, and ARM.

const NAME: &str = "cpu_branch";

use crate::agent::perf_group::CpuGroup;
use crate::agent::*;
use tracing::trace;

use perf_event::events::Hardware;
use perf_event::ReadFormat;
use tokio::sync::Mutex;
use walkdir::WalkDir;

use std::collections::BTreeSet;
use std::thread::JoinHandle;

mod stats;

use stats::*;

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    let inner = BranchInner::new()?;

    Ok(Some(Box::new(Branch {
        inner: inner.into(),
    })))
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

struct Branch {
    inner: Mutex<BranchInner>,
}

#[async_trait]
impl Sampler for Branch {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn refresh(&self) {
        let mut inner = self.inner.lock().await;

        let _ = inner.refresh().await;
    }
}

struct BranchInner {
    perf_threads: Vec<std::thread::JoinHandle<()>>,
    perf_sync: Vec<SyncPrimitive>,
}

impl BranchInner {
    pub fn new() -> Result<Self, std::io::Error> {
        let (perf_threads, perf_sync) = spawn_threads()?;

        // Boot-fixed population bound, same rationale as `CpuCounters::new`
        // (principle 18): the real number of per-CPU slots this sweep will
        // ever populate, not each member `CounterGroup`'s `MAX_CPUS`-sized
        // backing array.
        // Declare the members we can actually populate — see the note in
        // `BpfBuilder::build`. `allowed_cpus` is unrestricted unless a
        // `reserved_pmu_cpus` mask kept this sampler off part of the machine.
        // Present CPUs, not `0..possible_cpus()`: the possible mask is
        // hot-add capacity, so a dense prefix over it declares members this
        // host will never populate. See `bpf::present_cpus`.
        let allowed = crate::agent::pmu::allowed_cpus(NAME, crate::agent::bpf::present_cpus());
        CPU_BRANCH_ACQ.set_member_set(&allowed);

        Ok(Self {
            perf_threads,
            perf_sync,
        })
    }

    // Brackets the perf-thread sweep: `acquire()` before triggering the
    // thread(s), `finish()` only after `join_all` confirms every thread has
    // notified back — strictly after that thread's `set()` calls (see
    // `Core::refresh()`), so the bracket spans the real read span
    // (stamp-last, principle 18). A single core's failed perf read is
    // individually, normally fallible, not a bulk sweep failure, so there
    // is no discard path here (same ruling as `cpu_dtlb`).
    pub async fn refresh(&mut self) -> Result<(), std::io::Error> {
        for thread in self.perf_threads.iter() {
            if thread.is_finished() {
                panic!("{} perf thread exited early", NAME);
            }
        }

        let guard = CPU_BRANCH_ACQ.acquire();

        let perf_futures: Vec<_> = self
            .perf_sync
            .iter()
            .map(|s| {
                s.trigger();
                s.wait_notify()
            })
            .collect();

        futures::future::join_all(perf_futures).await;

        guard.finish();

        Ok(())
    }
}

/// A struct that represents a CPU core and contains the branch counters
struct Core {
    /// perf events for this core: branch instructions (leader), branch misses
    group: CpuGroup,
    /// the core id
    id: usize,
}

impl Core {
    /// A core whose CPU is offline at startup is left out. An opened group is
    /// reopened after its CPU goes offline and back; see
    /// `crate::agent::perf_group`.
    pub fn new(id: usize) -> Result<Self, ()> {
        match CpuGroup::open(NAME, id, Box::new(open_group)) {
            Ok(group) => Ok(Core { group, id }),
            Err(_) => Err(()),
        }
    }

    pub fn refresh(&mut self) {
        let Some(read) = self.group.read() else {
            return;
        };

        if let [instructions, misses] = read.values {
            trace!(
                "CPU{} branch: instructions={}, misses={}",
                self.id,
                instructions,
                misses
            );

            let _ = CPU_BRANCH_INSTRUCTIONS.set(self.id, *instructions);
            let _ = CPU_BRANCH_MISSES.set(self.id, *misses);
        }
    }

    /// Whether the counters were reopened since the last call.
    fn take_reopened(&mut self) -> bool {
        self.group.take_reopened()
    }
}

/// Open the branch counter group on one CPU: branch instructions leads, branch
/// misses is attached, and the group is enabled.
fn open_group(id: usize) -> std::io::Result<Vec<perf_event::Counter>> {
    let mut branch_instructions = perf_event::Builder::new(Hardware::BRANCH_INSTRUCTIONS)
        .one_cpu(id)
        .any_pid()
        .exclude_hv(false)
        .exclude_kernel(false)
        .pinned(true)
        .read_format(
            ReadFormat::TOTAL_TIME_ENABLED | ReadFormat::TOTAL_TIME_RUNNING | ReadFormat::GROUP,
        )
        .build()
        .inspect_err(|e| log_open_error("branch_instructions", id, e))?;

    let branch_misses = perf_event::Builder::new(Hardware::BRANCH_MISSES)
        .one_cpu(id)
        .any_pid()
        .exclude_hv(false)
        .exclude_kernel(false)
        .build_with_group(&mut branch_instructions)
        .inspect_err(|e| log_open_error("branch_misses", id, e))?;

    branch_instructions.enable_group().inspect_err(|e| {
        error!("failed to enable the perf group on CPU{id}: {e}");
    })?;

    Ok(vec![branch_instructions, branch_misses])
}

fn log_open_error(counter: &str, id: usize, e: &std::io::Error) {
    debug!("failed to enable the {counter} counter on CPU{id}: {e}");
}

fn logical_cores() -> Result<Vec<usize>, std::io::Error> {
    let mut cores: BTreeSet<usize> = BTreeSet::new();

    for entry in WalkDir::new("/sys/devices/system/cpu")
        .min_depth(1)
        .max_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        let filename = path.file_name().and_then(|v| v.to_str()).unwrap_or("");

        if filename.starts_with("cpu") && filename[3..].chars().all(char::is_numeric) {
            if let Ok(core_id) = filename[3..].parse() {
                cores.insert(core_id);
            }
        }
    }

    Ok(cores.iter().copied().collect())
}

fn spawn_threads() -> Result<(Vec<JoinHandle<()>>, Vec<SyncPrimitive>), std::io::Error> {
    // on virtualized environments, it is typically better to use multiple
    // threads to read the perf counters to get more consistent snapshot latency
    if is_virt() {
        spawn_threads_multi()
    } else {
        spawn_threads_single()
    }
}

fn spawn_threads_single() -> Result<(Vec<JoinHandle<()>>, Vec<SyncPrimitive>), std::io::Error> {
    debug!("using single-threaded perf counter collection");

    // Narrowed to the CPUs this sampler may claim counters on: with a
    // `reserved_pmu_cpus` mask the reservation applies to only part of the
    // machine, so the budget can fit here and not there. Unrestricted unless a
    // mask actually excluded this sampler from somewhere.
    let mut logical_cores = crate::agent::pmu::allowed_cpus(NAME, logical_cores()?);

    let mut perf_threads = Vec::new();
    let mut perf_sync = Vec::new();

    let psync = SyncPrimitive::new();
    let psync2 = psync.clone();

    let mut cores = Vec::new();

    for core in logical_cores.drain(..) {
        if let Ok(core) = Core::new(core) {
            cores.push(core);
        }
    }

    if cores.is_empty() {
        return Err(std::io::Error::other(
            "no cores available for branch sampling",
        ));
    }

    perf_threads.push(std::thread::spawn(move || loop {
        psync.wait_trigger();

        for core in cores.iter_mut() {
            core.refresh();
        }

        psync.notify();
    }));

    perf_sync.push(psync2);

    Ok((perf_threads, perf_sync))
}

fn spawn_threads_multi() -> Result<(Vec<JoinHandle<()>>, Vec<SyncPrimitive>), std::io::Error> {
    debug!("using multi-threaded perf counter collection");

    // Narrowed to the CPUs this sampler may claim counters on: with a
    // `reserved_pmu_cpus` mask the reservation applies to only part of the
    // machine, so the budget can fit here and not there. Unrestricted unless a
    // mask actually excluded this sampler from somewhere.
    let mut logical_cores = crate::agent::pmu::allowed_cpus(NAME, logical_cores()?);

    let pt_pending = Arc::new(AtomicUsize::new(logical_cores.len()));

    let mut perf_threads = Vec::new();
    let mut perf_sync = Vec::new();

    for core in logical_cores.drain(..) {
        if let Ok(mut core) = Core::new(core) {
            let psync = SyncPrimitive::new();
            let psync2 = psync.clone();

            let pt_pending = pt_pending.clone();

            perf_threads.push(std::thread::spawn(move || {
                if !core_affinity::set_for_current(core_affinity::CoreId { id: core.id }) {
                    warn!("failed to pin perf thread for core: {}", core.id);
                }

                pt_pending.fetch_sub(1, Ordering::Relaxed);

                loop {
                    psync.wait_trigger();

                    core.refresh();

                    // Taking a CPU offline drops every thread's affinity to
                    // it: pin again once its counters are reopened.
                    if core.take_reopened()
                        && !core_affinity::set_for_current(core_affinity::CoreId { id: core.id })
                    {
                        debug!("failed to re-pin perf thread for core: {}", core.id);
                    }

                    psync.notify();
                }
            }));

            perf_sync.push(psync2);
        } else {
            pt_pending.fetch_sub(1, Ordering::Relaxed);
        }
    }

    if perf_threads.is_empty() {
        return Err(std::io::Error::other(
            "no cores available for branch sampling",
        ));
    }

    debug!("{} waiting for perf threads to launch", NAME);

    while pt_pending.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }

    debug!("all perf threads launched");

    Ok((perf_threads, perf_sync))
}
