//! Collects CPU DTLB (Data Translation Lookaside Buffer) miss counters:
//!
//! * `cpu_dtlb_miss` - DTLB misses (AMD/ARM combined)
//! * `cpu_dtlb_miss{op="load"}` - DTLB load misses (Intel only)
//! * `cpu_dtlb_miss{op="store"}` - DTLB store misses (Intel only)
//!
//! High DTLB miss rates indicate memory access patterns with poor locality
//! or working sets larger than the TLB can cache. Consider using huge pages
//! to reduce TLB pressure.
//!
//! Event codes are processor-specific:
//! - Intel: DTLB_LOAD_MISSES (0x08), DTLB_STORE_MISSES (0x49)
//! - AMD: L1_DTLB_MISS (0x45)
//! - ARM: L1D_TLB_REFILL (0x05)

const NAME: &str = "cpu_dtlb";

use crate::agent::perf_group::CpuGroup;
use crate::agent::*;

use perf_event::events::Event;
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

    if get_events().is_none() {
        return Err(crate::agent::sampler_status::Unsupported(
            "no DTLB miss events are known for this processor".to_string(),
        )
        .into());
    }

    let inner = DtlbInner::new()?;

    Ok(Some(Box::new(Dtlb {
        inner: inner.into(),
    })))
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

struct Dtlb {
    inner: Mutex<DtlbInner>,
}

#[async_trait]
impl Sampler for Dtlb {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn refresh(&self) {
        let mut inner = self.inner.lock().await;

        let _ = inner.refresh().await;
    }
}

struct DtlbInner {
    perf_threads: Vec<std::thread::JoinHandle<()>>,
    perf_sync: Vec<SyncPrimitive>,
}

impl DtlbInner {
    pub fn new() -> Result<Self, std::io::Error> {
        let (perf_threads, perf_sync) = spawn_threads()?;

        // Boot-fixed population bound, same rationale as `CpuCounters::new`
        // (principle 18 / `docs/principles.md`): the real number of per-CPU
        // slots this sweep will ever populate, not each member
        // `CounterGroup`'s `MAX_CPUS`-sized backing array.
        // Declare the members we can actually populate — see the note in
        // `BpfBuilder::build`. `allowed_cpus` is unrestricted unless a
        // `reserved_pmu_cpus` mask kept this sampler off part of the machine.
        // Present CPUs, not `0..possible_cpus()`: the possible mask is
        // hot-add capacity, so a dense prefix over it declares members this
        // host will never populate. See `bpf::present_cpus`.
        let allowed = crate::agent::pmu::allowed_cpus(NAME, crate::agent::bpf::present_cpus());
        CPU_DTLB_ACQ.set_member_set(&allowed);

        Ok(Self {
            perf_threads,
            perf_sync,
        })
    }

    // Brackets the perf-thread sweep: `acquire()` before triggering the
    // thread(s), `finish()` only after `join_all` confirms every thread has
    // notified back — which happens strictly after that thread's `set()`
    // calls (see `Core::refresh()`), so the bracket spans the real read
    // span (stamp-last, principle 18). A single core's failed perf read is
    // individually, normally fallible (unsupported PMU slot, descheduled
    // counter — see `Core::refresh()`), not a bulk sweep failure, so there
    // is no discard path here: the same "no discard, every call
    // independently fallible" ruling principle 18 already applies to the
    // GPU/drivehealth device-sweep archetype.
    pub async fn refresh(&mut self) -> Result<(), std::io::Error> {
        for thread in self.perf_threads.iter() {
            if thread.is_finished() {
                panic!("{} perf thread exited early", NAME);
            }
        }

        let guard = CPU_DTLB_ACQ.acquire();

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

#[derive(Clone, Copy)]
pub struct LowLevelEvent {
    event_type: u32,
    config: u64,
}

impl LowLevelEvent {
    pub fn new(event_type: u32, config: u64) -> Self {
        Self { event_type, config }
    }
}

impl Event for LowLevelEvent {
    fn update_attrs(self, attr: &mut perf_event_open_sys::bindings::perf_event_attr) {
        attr.type_ = self.event_type;
        attr.config = self.config;
    }
}

/// A struct that represents a CPU core and contains the DTLB counters
struct Core {
    /// perf events for this core: load misses (leader), and store misses when
    /// the processor has a separate store event and it opened
    group: CpuGroup,
    /// whether the group has the store miss member
    store: bool,
    /// the core id
    id: usize,
}

impl Core {
    /// A core whose CPU is offline at startup is left out. An opened group is
    /// reopened after its CPU goes offline and back; see
    /// `crate::agent::perf_group`.
    pub fn new(id: usize) -> Result<Self, ()> {
        let Some((load_event, store_event)) = get_events() else {
            return Err(());
        };

        // The store event is optional (ARM doesn't have a separate store
        // event), and a CPU whose store event does not open still measures
        // load misses. Which members the group has is fixed here, so a
        // reopened group publishes the same metrics.
        if let Some(store_event) = store_event {
            let opener = Box::new(move |id| open_group(id, load_event, Some(store_event)));
            match CpuGroup::open(NAME, id, opener) {
                Ok(group) => {
                    return Ok(Core {
                        group,
                        store: true,
                        id,
                    })
                }
                // An offline CPU: the load-only group would fail the same way.
                Err(e) if e.raw_os_error() == Some(libc::ENODEV) => return Err(()),
                Err(e) => {
                    debug!(
                        "could not open the DTLB load and store miss group on CPU{id}, \
                         trying load misses alone: {e}"
                    );
                }
            }
        }

        let opener = Box::new(move |id| open_group(id, load_event, None));
        match CpuGroup::open(NAME, id, opener) {
            Ok(group) => Ok(Core {
                group,
                store: false,
                id,
            }),
            Err(_) => Err(()),
        }
    }

    pub fn refresh(&mut self) {
        let Some(read) = self.group.read() else {
            return;
        };

        // Separate load/store events (Intel) or combined (AMD/ARM)
        match (self.store, read.values) {
            (true, [load, store]) => {
                // Intel: use labeled metrics for load and store
                let _ = CPU_DTLB_MISS_LOAD.set(self.id, *load);
                let _ = CPU_DTLB_MISS_STORE.set(self.id, *store);
            }
            (false, [load]) => {
                // AMD/ARM: use unlabeled metric for combined misses
                let _ = CPU_DTLB_MISS.set(self.id, *load);
            }
            _ => {}
        }
    }

    /// Whether the counters were reopened since the last call.
    fn take_reopened(&mut self) -> bool {
        self.group.take_reopened()
    }
}

/// Open the DTLB counter group on one CPU: load misses leads, store misses
/// (when given) is attached, and the group is enabled.
fn open_group(
    id: usize,
    load_event: LowLevelEvent,
    store_event: Option<LowLevelEvent>,
) -> std::io::Result<Vec<perf_event::Counter>> {
    let mut load_miss = perf_event::Builder::new(load_event)
        .one_cpu(id)
        .any_pid()
        .exclude_hv(false)
        .exclude_kernel(false)
        .pinned(true)
        .read_format(
            ReadFormat::TOTAL_TIME_ENABLED | ReadFormat::TOTAL_TIME_RUNNING | ReadFormat::GROUP,
        )
        .build()
        .inspect_err(|e| debug!("failed to enable the dtlb_load_miss counter on CPU{id}: {e}"))?;

    let store_miss = match store_event {
        Some(store_event) => Some(
            perf_event::Builder::new(store_event)
                .one_cpu(id)
                .any_pid()
                .exclude_hv(false)
                .exclude_kernel(false)
                .build_with_group(&mut load_miss)?,
        ),
        None => None,
    };

    load_miss.enable_group().inspect_err(|e| {
        error!("failed to enable the perf group on CPU{id}: {e}");
    })?;

    Ok(std::iter::once(load_miss).chain(store_miss).collect())
}

/// The events to open on this host, from the table the PMU plan charges the
/// sampler by (`crate::agent::samplers::cpu::dtlb_events`). A CPU whose store
/// event does not open uses one counter fewer than it was charged.
fn get_events() -> Option<(LowLevelEvent, Option<LowLevelEvent>)> {
    const PERF_TYPE_RAW: u32 = 4;

    let uarch = crate::agent::samplers::cpu::dtlb_events::host_uarch()?;
    let Some(events) = crate::agent::samplers::cpu::dtlb_events::for_uarch(&uarch) else {
        debug!("unsupported microarchitecture for DTLB metrics: {uarch}");
        return None;
    };
    Some((
        LowLevelEvent::new(PERF_TYPE_RAW, events.load),
        events
            .store
            .map(|store| LowLevelEvent::new(PERF_TYPE_RAW, store)),
    ))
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
            "no cores available for DTLB sampling",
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
            "no cores available for DTLB sampling",
        ));
    }

    debug!("{} waiting for perf threads to launch", NAME);

    while pt_pending.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }

    debug!("all perf threads launched");

    Ok((perf_threads, perf_sync))
}
