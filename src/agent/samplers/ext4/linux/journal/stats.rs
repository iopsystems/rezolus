use crate::common::HISTOGRAM_GROUPING_POWER;
use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use crate::agent::MAX_FILESYSTEMS;
use linkme::distributed_slice;

// this is hard-coded still and must match the BPF histograms which are fixed to
// use 2^64-1 as the max value
static LATENCY_HISTOGRAM_MAX: u8 = 64;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `ext4/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only.
//
// Groups follow principle 18's like-entities rule as `blockio`'s latency
// phases apply it: the four commit-phase histograms are one family
// distinguished by the `phase` label and share a group; the checkpoint,
// lock-stall and handle-start histograms are each their own family; every
// counter lives in one `counters` map read in one sweep, as `blockio` reads
// ops and bytes from one map.
pub static COMMIT_LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_commit_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static COMMIT_LATENCIES_ACQ_REG: &'static AcquisitionGroup = &COMMIT_LATENCIES_ACQ;

pub static CHECKPOINT_LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_checkpoint_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CHECKPOINT_LATENCIES_ACQ_REG: &'static AcquisitionGroup = &CHECKPOINT_LATENCIES_ACQ;

pub static STALL_LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_stall_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static STALL_LATENCIES_ACQ_REG: &'static AcquisitionGroup = &STALL_LATENCIES_ACQ;

pub static HANDLE_LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_handle_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static HANDLE_LATENCIES_ACQ_REG: &'static AcquisitionGroup = &HANDLE_LATENCIES_ACQ;

pub static COUNTERS_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_counters",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static COUNTERS_ACQ_REG: &'static AcquisitionGroup = &COUNTERS_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "ext4_journal"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "ext4_journal"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("ext4_journal"),
    "ext4_journal_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a Rezolus BPF program that the kernel skipped because another run of the same program held its recursion guard on that CPU",
    metadata = { sampler = "ext4_journal", acq_group = "ext4_journal_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * journal commit phases
 *
 * Each phase is timed in BPF with bpf_ktime_get_ns() between jbd2's
 * commit-phase tracepoints, not taken from jbd2_run_stats, whose phases are
 * differences of two jiffies reads.
 */

#[metric(
    name = "ext4_journal_commit_latency",
    description = "Distribution of the time, per journal commit, that the transaction was open and accumulating handles before the commit began. A commit is requested when the journal's commit interval (5 s by default) expires, or sooner by an fsync or other synchronous operation, a full transaction or a shortage of journal space, and starts once the previous commit has finished. In nanoseconds",
    metadata = { unit = "nanoseconds", phase = "running", acq_group = "ext4_journal_commit_latencies" }
)]
pub static EXT4_JOURNAL_COMMIT_RUNNING: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "ext4_journal_commit_latency",
    description = "Distribution of the time, per journal commit, that the transaction spent locked: waiting for its outstanding handles to finish, cleaning the checkpoint list and switching the revoke table. In nanoseconds",
    metadata = { unit = "nanoseconds", phase = "locked", acq_group = "ext4_journal_commit_latencies" }
)]
pub static EXT4_JOURNAL_COMMIT_LOCKED: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "ext4_journal_commit_latency",
    description = "Distribution of the time, per journal commit, spent submitting the transaction's data writes (ordered mode) and its revoke records. The wait for those writes is in the logging phase. In nanoseconds",
    metadata = { unit = "nanoseconds", phase = "flushing", acq_group = "ext4_journal_commit_latencies" }
)]
pub static EXT4_JOURNAL_COMMIT_FLUSHING: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "ext4_journal_commit_latency",
    description = "Distribution of the time, per journal commit, spent writing the transaction's metadata blocks to the journal, waiting for its data writes, flushing the device cache and writing the commit record. This is where fsync waits on the device. In nanoseconds",
    metadata = { unit = "nanoseconds", phase = "logging", acq_group = "ext4_journal_commit_latencies" }
)]
pub static EXT4_JOURNAL_COMMIT_LOGGING: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "ext4_journal_handle_start_latency",
    description = "Distribution of the time a thread took to start a journal handle, from calling into jbd2 to the handle being granted. Includes waiting for the committing transaction to leave the locked state, for journal space and for credits. Handle restarts are not included. In nanoseconds",
    metadata = { unit = "nanoseconds", acq_group = "ext4_journal_handle_latencies" }
)]
pub static EXT4_JOURNAL_HANDLE_START_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

/*
 * checkpoint and lock stalls
 */

#[metric(
    name = "ext4_journal_checkpoint_latency",
    description = "Distribution of the time from a checkpoint first working on a committed transaction to the transaction being dropped from the checkpoint list with its buffers at their final location. Transactions dropped without being checkpointed are not included. In nanoseconds",
    metadata = { unit = "nanoseconds", acq_group = "ext4_journal_checkpoint_latencies" }
)]
pub static EXT4_JOURNAL_CHECKPOINT_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "ext4_journal_lock_buffer_stall_latency",
    description = "Distribution of the time the journal spent stalled on a locked buffer, as reported by jbd2 in whole milliseconds. In nanoseconds",
    metadata = { unit = "nanoseconds", acq_group = "ext4_journal_stall_latencies" }
)]
pub static EXT4_JOURNAL_LOCK_BUFFER_STALL_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

/*
 * counters: one `counters` map, one bank per (CPU, filesystem slot), summed
 * over CPUs in userspace into one `CounterGroup` entry per slot
 * (`bpf/filesystems.rs`): slot 0 is `mount="other"`, the rest carry the
 * mount's labels, and totals are `sum(...)` over slots. Order here is
 * documentation; the order that matters is the `counters` vec in mod.rs,
 * which must match the C_* indices in mod.bpf.c.
 */

#[metric(
    name = "ext4_journal_commits",
    description = "The number of journal (jbd2) transaction commits",
    metadata = { unit = "commits", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_COMMITS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_commit_handles",
    description = "The number of handles (metadata operations) committed to the journal, summed over commits",
    metadata = { unit = "handles", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_COMMIT_HANDLES: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_commit_blocks",
    description = "The number of metadata blocks dirtied by committed transactions, summed over commits",
    metadata = { unit = "blocks", kind = "dirtied", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_COMMIT_BLOCKS_DIRTIED: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_commit_blocks",
    description = "The number of blocks written to the journal by committed transactions (metadata plus descriptor and commit blocks), summed over commits",
    metadata = { unit = "blocks", kind = "logged", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_COMMIT_BLOCKS_LOGGED: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_checkpoints",
    description = "The number of journal checkpoints",
    metadata = { unit = "checkpoints", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_CHECKPOINTS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_checkpoint_buffers",
    description = "The number of buffers journal checkpoints wrote to their final location",
    metadata = { unit = "buffers", outcome = "written", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_CHECKPOINT_BUFFERS_WRITTEN: CounterGroup =
    CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_checkpoint_buffers",
    description = "The number of buffers journal checkpoints found already written and dropped without I/O",
    metadata = { unit = "buffers", outcome = "dropped", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_CHECKPOINT_BUFFERS_DROPPED: CounterGroup =
    CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_checkpoint_forced_to_close",
    description = "The number of transactions a checkpoint had to force closed to free journal space. A rising rate means the journal is too small for the write rate",
    metadata = { unit = "transactions", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_CHECKPOINT_FORCED_TO_CLOSE: CounterGroup =
    CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_sync_file",
    description = "The number of fsync calls that reached ext4",
    metadata = { unit = "operations", op = "fsync", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_SYNC_FILE_FSYNC: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_sync_file",
    description = "The number of fdatasync calls that reached ext4",
    metadata = { unit = "operations", op = "fdatasync", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_SYNC_FILE_FDATASYNC: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_sync_file_errors",
    description = "The number of fsync and fdatasync calls ext4 completed with an error",
    metadata = { unit = "operations", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_SYNC_FILE_ERRORS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_errors",
    description = "The number of errors ext4 reported (ext4_error and its variants), counted as they occur and before any errors=remount-ro takes effect. Absent on kernels without the ext4_error tracepoint",
    metadata = { unit = "errors", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_ERRORS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_shutdowns",
    description = "The number of forced ext4 filesystem shutdowns",
    metadata = { unit = "shutdowns", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_SHUTDOWNS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);

#[metric(
    name = "ext4_journal_lock_buffer_stalls",
    description = "The number of times the journal stalled on a locked buffer",
    metadata = { unit = "stalls", acq_group = "ext4_journal_counters" }
)]
pub static EXT4_JOURNAL_LOCK_BUFFER_STALLS: CounterGroup = CounterGroup::new(MAX_FILESYSTEMS);
