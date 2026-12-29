//! Shared acquisition-window timing for Regime-R samplers (read-at-refresh).
//! Captures an anchored begin + monotonic width so an NTP step during the read
//! cannot corrupt the window — begin comes from the source's timeline
//! (`agent::epoch`), the same clock every row is stamped on, because the
//! archive stores a window as an offset from its row's `ts`. See
//! `docs/journal/2026-07-10-all-sampler-observation-windows.md`.
//!
//! Every Regime-R sampler now brackets its read section with a declared
//! [`AcquisitionGroup`] (`acquire()`/`finish()`/`discard()`) rather than the
//! ungrouped, per-call `timed()`/`Acquisition` helpers this module used to
//! export — the last two callers (`drivehealth` and the GPU samplers)
//! migrated in Stage 3c wave 2 Part B (see `docs/principles.md` principle
//! 18). Both were removed once that landed: a windowless per-metric stamp
//! disconnected from any registered group no longer has a caller, and
//! keeping unused public timing primitives around invites a new one to
//! reappear outside the group discipline.

use metriken::Window;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// A lock-free window slot shared between a sampler's acquisition path and
/// the snapshot builder: a seqlock over (begin_ns, end_ns). One writer (the
/// sampler's refresh/blocking task) and any number of readers. Readers retry
/// on a torn read; the worst case for a racing scrape is pairing values with
/// the previous tick's window (the design's stamp-last rule: samplers set
/// values first, stamp the window last, so the window can only lag, never
/// lead).
pub(crate) struct GroupWindowSlot {
    // even = stable, odd = write in progress; 0 = never stamped. Parity
    // survives u64 wrap (2^64 is even); a wrap that lands exactly on 0
    // degrades to "no window" for one cycle, never a wrong window.
    seq: AtomicU64,
    begin_ns: AtomicU64,
    end_ns: AtomicU64,
}

impl GroupWindowSlot {
    pub(crate) const fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            begin_ns: AtomicU64::new(0),
            end_ns: AtomicU64::new(0),
        }
    }

    // The fences below are load-bearing on weak-memory targets (arm64): a
    // `Release` STORE only orders accesses that come BEFORE it, so it cannot
    // pin the field stores that come after the odd `seq` store — without the
    // release fence they may become visible first, and a reader can pass both
    // sequence checks around a torn pair. Symmetrically, an `Acquire` LOAD
    // only orders accesses AFTER it, so the field reads need the acquire
    // fence to keep them from sinking below the validation load. The
    // contention test caught exactly this tear on an arm64 host when the
    // fences were plain Release/Acquire orderings on the seq accesses; x86's
    // stronger model hides it.
    //
    /// # Single-writer contract
    ///
    /// This slot supports exactly one concurrent writer. The seqlock's
    /// odd/even parity is what lets readers detect a torn write; two
    /// writers racing each other can each observe an even `seq`, both bump
    /// it odd, and interleave their field stores before either bumps it
    /// back even — the result is a torn window (a begin from one writer
    /// paired with an end from the other) behind a seq value that reads as
    /// perfectly stable. There is no retry that catches this: it is not a
    /// transient tear a reader spins past, it is a permanently wrong pair.
    /// A sampler that drives its acquisition from more than one task (for
    /// example a drivehealth-style sampler with a blocking probe task
    /// alongside `refresh()`) must stamp the group from that one task only,
    /// never from both.
    pub(crate) fn store(&self, w: Window) {
        let s = self.seq.load(Ordering::Relaxed);
        debug_assert_eq!(
            s & 1,
            0,
            "GroupWindowSlot has a single writer; concurrent store() detected"
        );
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed); // odd: in progress
        std::sync::atomic::fence(Ordering::Release); // field stores stay below the odd store
        self.begin_ns.store(w.begin_ns, Ordering::Relaxed);
        self.end_ns.store(w.end_ns, Ordering::Relaxed);
        self.seq.store(s.wrapping_add(2), Ordering::Release); // even: stable
    }

    /// Retries on a torn read with no bound or backoff. That's acceptable
    /// here because the writer's critical section is nanoseconds long
    /// against a millisecond-scale sampler tick — the writer's duty cycle
    /// makes an unlucky reader spin at most a couple of iterations.
    pub(crate) fn load(&self) -> Option<Window> {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 == 0 {
                return None; // never stamped
            }
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue; // write in progress
            }
            let begin = self.begin_ns.load(Ordering::Relaxed);
            let end = self.end_ns.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire); // field reads stay above the validation load
            if self.seq.load(Ordering::Relaxed) == s1 {
                return Some(Window::new(begin, end));
            }
        }
    }
}

/// One declared acquisition group: `<sampler>/<name>` plus its window slot.
/// Samplers declare these as statics and register them on
/// [`crate::agent::samplers::ACQUISITION_GROUPS`]; the V3 snapshot builder
/// enumerates the slice to assemble SnapshotV3 groups. The name `main` is
/// reserved for the builder's transitional default groups.
pub(crate) struct AcquisitionGroup {
    pub sampler: &'static str,
    pub name: &'static str,
    slot: GroupWindowSlot,
    // `usize::MAX` = unbounded (walk the full backing array's `entries()`);
    // anything else is the real member-population bound, INCLUDING ZERO.
    //
    // The sentinel is MAX rather than 0 because zero is a legitimate bound: a
    // device sweep on a host with none of that vendor's hardware has exactly
    // zero members. With 0 as the sentinel, such a group could not say so —
    // `set_member_bound(0)` was indistinguishable from never calling it, and
    // the walk fell back to backing capacity, declaring `MAX_GPUS`-worth of
    // phantom all-null members. See `set_member_bound`/`member_bound`.
    member_bound: AtomicUsize,
    /// Members that are not a dense prefix, when a prefix cannot describe them.
    ///
    /// `member_bound` says "the first N indices"; some groups populate an
    /// arbitrary subset instead — a sampler allowed only part of the machine
    /// populates the CPUs it was allowed, which is rarely `0..n`. Declaring the
    /// prefix anyway leaves the rest registered-but-never-written, and what
    /// that publishes depends on the backing: an OWNED `CounterGroup` reads
    /// `None` since metriken 0.11's `u64::MAX` sentinel, but an EXTERNALLY
    /// backed one (a BPF mmap, which the kernel zero-fills and which therefore
    /// cannot hold a sentinel) still reads `0`. That is a wrong value rather
    /// than missing data, and BPF-backed per-CPU/per-cgroup groups are exactly
    /// the ones a partial reservation under-populates — so this is the failure
    /// this area exists to remove.
    member_set: OnceLock<Vec<usize>>,
    // Init-time flag: true means this group's acquisition IS the exposition
    // read itself (mmap-direct `PackedCounters`), not a sampler `refresh()`.
    // See `set_reader_stamped`/`is_reader_stamped`.
    reader_stamped: AtomicBool,
    // Members are the slots with metadata, as for a reader-stamped group,
    // while the sampler stamps the window. See `new_slotted`.
    slotted: bool,
    cache_snapshots: bool,
    snapshot_revision: AtomicU64,
    snapshot_lock: tokio::sync::RwLock<()>,
    // When some members' values were fixed before the read that brackets
    // them, on the source's timeline; 0 when none were. See `values_fixed_at`.
    values_fixed_ns: AtomicU64,
}

impl AcquisitionGroup {
    /// Declare a group. The V3 snapshot builder only reads groups that
    /// samplers have already registered on `ACQUISITION_GROUPS`; it never
    /// constructs one itself.
    pub(crate) const fn new(sampler: &'static str, name: &'static str) -> Self {
        Self {
            sampler,
            name,
            slot: GroupWindowSlot::new(),
            member_bound: AtomicUsize::new(usize::MAX),
            member_set: OnceLock::new(),
            reader_stamped: AtomicBool::new(false),
            slotted: false,
            cache_snapshots: false,
            snapshot_revision: AtomicU64::new(0),
            snapshot_lock: tokio::sync::RwLock::const_new(()),
            values_fixed_ns: AtomicU64::new(0),
        }
    }

    /// Declare a group that is reader-stamped from the moment its `static`
    /// initializes — before `main` runs, independent of whether the
    /// specific `PackedCounters` instance that would otherwise call
    /// `set_reader_stamped()` ever actually constructs.
    ///
    /// `PackedCounters::new` ALSO calls `set_reader_stamped()` on its group
    /// (idempotent, harmless here) — that call alone is not sufficient by
    /// itself. It only runs once a sampler's `init()` has actually gotten
    /// far enough to attach a live BPF map, which does not happen when the
    /// sampler is disabled via config, and does not happen at all outside
    /// a running agent (unit tests construct snapshots directly, without
    /// ever calling any sampler's `init()`). A `#[metric]` static's
    /// registration — and therefore its `acq_group` tag and membership in
    /// `create`/`create_v3`'s walk — is compile-time and unconditional,
    /// independent of the sampler's runtime/config state; a group that
    /// stayed "declared but not yet known reader-stamped" in that gap
    /// would fall through to the sampler-stamped declared-group path,
    /// which walks `0..entries()` (or `0..member_bound`) and — since a
    /// declared group's unpopulated members intentionally emit `None`
    /// rather than being skipped (see the CounterGroup/GaugeGroup arms'
    /// doc comments) — pushes one entry per capacity slot. That is a
    /// bounded, cheap cost for a `CpuCounters`-scale bound (≤`MAX_CPUS` =
    /// 1024) but was measured to allocate ~4.2M entries and exhaust an
    /// 8 GB container for `task_cpu_usage` (`MAX_PID` = 4,194,304) when
    /// this gap was hit in a test that never ran `cpu_usage`'s BPF
    /// sampler. Declaring the group's statics with this constructor
    /// instead of `new()` closes the gap entirely, for every packed/sparse
    /// group regardless of `MAX_PID`/`MAX_CGROUPS` scale.
    // Only meaningfully reachable via the Linux-only PackedCounters path,
    // but the const value itself is harmless (and correctly inert) to
    // construct on any platform — see the read-side note on
    // `is_reader_stamped`.
    pub(crate) const fn new_reader_stamped(sampler: &'static str, name: &'static str) -> Self {
        Self {
            sampler,
            name,
            slot: GroupWindowSlot::new(),
            member_bound: AtomicUsize::new(usize::MAX),
            member_set: OnceLock::new(),
            reader_stamped: AtomicBool::new(true),
            slotted: false,
            cache_snapshots: false,
            snapshot_revision: AtomicU64::new(0),
            snapshot_lock: tokio::sync::RwLock::const_new(()),
            values_fixed_ns: AtomicU64::new(0),
        }
    }

    /// Declare a sampler-stamped group whose members are the slots with
    /// metadata, as a reader-stamped group's are. For `CgroupCounters`: its
    /// refresh stamps the window, and a cgroup slot is a member once the
    /// cgroup's labels are set. A bound would publish every slot below the
    /// highest live cgroup id, and css ids are allocated across all cgroups,
    /// not only the ones that run.
    pub(crate) const fn new_slotted(sampler: &'static str, name: &'static str) -> Self {
        Self {
            sampler,
            name,
            slot: GroupWindowSlot::new(),
            member_bound: AtomicUsize::new(usize::MAX),
            member_set: OnceLock::new(),
            reader_stamped: AtomicBool::new(false),
            slotted: true,
            cache_snapshots: false,
            snapshot_revision: AtomicU64::new(0),
            snapshot_lock: tokio::sync::RwLock::const_new(()),
            values_fixed_ns: AtomicU64::new(0),
        }
    }

    /// Whether this group was declared with [`new_slotted`](Self::new_slotted).
    pub(crate) fn is_slotted(&self) -> bool {
        self.slotted
    }

    /// Opt into whole-snapshot reuse for a sparse, sampler-stamped group.
    /// Acquisition runs on a blocking worker: its write lock may wait briefly
    /// for an in-progress snapshot copy. Scrapes only try the read lock.
    /// Every change to values, membership or metadata must be inside this
    /// group's acquire/drop bracket, including failed reads and removals.
    /// A sweep that reads for long should read under
    /// [`begin_staged`](Self::begin_staged) and change things only under the
    /// guard `publish_blocking()` returns, so a frame built while it reads
    /// copies the previous sweep instead of finding the group locked.
    /// A discarded acquisition must leave values and metadata unchanged:
    /// `/metrics/stream` skips a group whose window did not advance, so a
    /// change made under `discard()` would reach `/metrics/binary` and never a
    /// stream subscriber.
    /// Reader-stamped/mmap groups cannot use this: their writers run outside
    /// the acquisition bracket. Groups built with other constructors are not cached.
    pub(crate) const fn new_cached_sparse(sampler: &'static str, name: &'static str) -> Self {
        let mut group = Self::new_slotted(sampler, name);
        group.cache_snapshots = true;
        group
    }

    pub(crate) fn try_snapshot_read(&self) -> Option<tokio::sync::RwLockReadGuard<'_, ()>> {
        self.snapshot_lock.try_read().ok()
    }

    pub(crate) fn caches_snapshots(&self) -> bool {
        self.cache_snapshots && !self.is_reader_stamped()
    }

    /// Nonblocking: None while a writer is active. Reading before and after
    /// copying a group proves its values/labels/window belong to one revision.
    pub(crate) fn snapshot_revision(&self) -> Option<u64> {
        // Keep previous metric loads before the final revision check, just
        // as GroupWindowSlot::load does for its own seqlock payload.
        std::sync::atomic::fence(Ordering::Acquire);
        let revision = self.snapshot_revision.load(Ordering::Acquire);
        (revision & 1 == 0).then_some(revision)
    }

    /// Limits the V3 member walk to `0..n`; zero declares an empty population.
    ///
    /// The group's single writer must store the bound before stamping its window.
    /// This atomic store does not synchronize a snapshot's value or metadata reads;
    /// stamp-last ordering alone does not make a changing population coherent.
    /// Principle 18 allows revising the bound each read for a changing
    /// population and accepts that one-snapshot incoherence. The V3 builder
    /// reads the bound once per build, before the window, so every metric of
    /// the group has the same members within one snapshot, possibly those of
    /// the sweep before the window's.
    pub(crate) fn set_member_bound(&self, n: usize) {
        self.member_bound.store(n, Ordering::Relaxed);
    }

    /// Unbound the group if its bound is still zero; leave any other bound.
    /// For a sampler that initialises after start (`samplers::deferred`):
    /// its groups are bounded to zero while it waits, and after init the
    /// ones init did not bound itself go back to unbounded. A group init
    /// bounded to exactly zero is lifted too; none of the deferred samplers
    /// does that.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn lift_zero_bound(&self) {
        let _ =
            self.member_bound
                .compare_exchange(0, usize::MAX, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Declare the group's members explicitly, for a population that is not a
    /// dense prefix.
    ///
    /// Takes precedence over [`set_member_bound`](Self::set_member_bound) — a
    /// bound describes a prefix, and a caller that knows the exact set knows
    /// strictly more. Call it once, at sampler init, before any snapshot walk
    /// reads it: the set is stored once, and a second call is ignored rather
    /// than racing.
    ///
    /// Indices are sorted and de-duplicated, so the walk stays in index order
    /// regardless of the order the caller discovered them in.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn set_member_set(&self, members: &[usize]) {
        let mut members = members.to_vec();
        members.sort_unstable();
        members.dedup();
        let _ = self.member_set.set(members);
    }

    /// The group's explicit member set, if one was declared.
    pub(crate) fn member_set(&self) -> Option<&[usize]> {
        self.member_set.get().map(|v| v.as_slice())
    }

    /// The group's member-population bound, if one has been set (`None`
    /// means unbounded: walk the full `entries()`).
    ///
    /// `Some(0)` is a real answer — "this group has no members" — and is
    /// distinct from `None`. A GPU sampler on a host without that vendor's
    /// hardware reports exactly that, and the difference is what keeps a
    /// phantom all-null table out of every archive.
    pub(crate) fn member_bound(&self) -> Option<usize> {
        match self.member_bound.load(Ordering::Relaxed) {
            usize::MAX => None,
            n => Some(n),
        }
    }

    /// Mark this group as reader-stamped: its acquisition window is
    /// stamped by the snapshot builder's exposition-time read (a
    /// `PackedCounters` mmap-direct group), not by any sampler's
    /// `refresh()`. `refresh()` never calls `acquire()`/`finish()` for
    /// these groups — `PackedCounters::refresh()` is a no-op, since values
    /// live directly in the attached mmap and are read on demand by
    /// `create`/`create_v3`. The single writer for a reader-stamped
    /// group's window slot is therefore the builder task itself (see
    /// `docs/principles.md` principle 18's single-writer contract, and
    /// `GroupWindowSlot::store`'s doc comment) — safe because the snapshot
    /// builder is invoked serially (guarded by a mutex upstream), never
    /// concurrently with itself.
    ///
    /// Expected to be called exactly once per group, at sampler init
    /// (`PackedCounters::new`). Calling it more than once (e.g. two
    /// `.packed_counters()` calls sharing one like-entities group, or a
    /// group already declared with [`new_reader_stamped`](Self::new_reader_stamped))
    /// is idempotent and harmless. Prefer declaring the group with
    /// `new_reader_stamped` in the first place — see its doc comment for
    /// why relying on this call alone leaves a gap.
    // Only called from `PackedCounters::new`, which is Linux-only.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn set_reader_stamped(&self) {
        self.reader_stamped.store(true, Ordering::Relaxed);
    }

    /// Whether this group is reader-stamped (see `set_reader_stamped`).
    /// Read unconditionally by `create`/`create_v3` on every platform,
    /// whether or not anything ever set it (mirrors `member_bound`'s
    /// read-side note above).
    pub(crate) fn is_reader_stamped(&self) -> bool {
        self.reader_stamped.load(Ordering::Relaxed)
    }

    /// Bracket one read section. Set values between `acquire()` and
    /// `finish()`; `finish()` stamps the window LAST so a racing scrape can
    /// pair values with the previous window but never with a future one.
    ///
    /// On the success path, call `finish()` once values are set. On an
    /// error path, call `discard()` (or just let `?` return and drop the
    /// guard — the two are equivalent). Dropping the guard without
    /// `finish()` does NOT stamp: the group keeps whatever window it had
    /// before, which readers see as "nothing new" this tick. That is a
    /// deliberate choice — see [`AcquisitionGuard`] for the reasoning.
    ///
    /// # Single-writer contract
    ///
    /// A group has exactly one writer. Calling `acquire()` concurrently
    /// from two tasks for the same group is a bug: both guards stamp the
    /// same underlying [`GroupWindowSlot`], and two interleaved `store()`s
    /// can produce a torn window that reads as perfectly valid (see
    /// [`GroupWindowSlot::store`]) — there is no retry that catches it. A
    /// sampler whose reads span more than one task (a drivehealth-style
    /// blocking probe running alongside `refresh()`) must have that one
    /// task own the group and call `acquire()`/`finish()`, not `refresh()`
    /// as well.
    pub(crate) fn acquire(&self) -> AcquisitionGuard<'_> {
        assert!(
            !self.caches_snapshots(),
            "cached groups require acquire_blocking() on a blocking worker"
        );
        self.begin_guard()
    }

    /// Some members' values were fixed at `ns` (on the source's timeline, as
    /// `anchored_ts` gives it) by a step that runs before the read, and stay
    /// so until the next such step. Every window published after this begins
    /// no later than `ns`. `None` says no member's value is fixed early.
    ///
    /// `cpu_usage` calls it from the sweep that moves `process_table`'s
    /// counts into `process_cpu_usage`: a process holding an entry has the
    /// value of that move until the next one. `gpu_amd_pmu` calls it with the
    /// oldest time a GPU worker last added to its running totals.
    // Only called from Linux samplers.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn values_fixed_at(&self, ns: Option<u64>) {
        self.values_fixed_ns
            .store(ns.unwrap_or(0), Ordering::Release);
    }

    /// A guard on this group's slot that carries `values_fixed_at`, when set.
    fn begin_guard(&self) -> AcquisitionGuard<'_> {
        let mut guard = AcquisitionGuard::begin(&self.slot);
        let fixed = self.values_fixed_ns.load(Ordering::Acquire);
        if fixed != 0 {
            guard.fixed_ns = Some(fixed);
        }
        guard
    }

    /// Acquire on a blocking worker. Cached groups may wait for a snapshot
    /// copy, so this must not run on a Tokio async worker.
    // Only called from the Linux `memory_cgroup` sampler.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn acquire_blocking(&self) -> AcquisitionGuard<'_> {
        if self.caches_snapshots() {
            self.begin_staged().publish_blocking()
        } else {
            self.begin_guard()
        }
    }

    /// Begin a cached group's acquisition without excluding snapshot copies:
    /// the window begins here, and the reads that follow change nothing a
    /// copy can see. [`StagedAcquisition::publish_blocking`] then takes the
    /// write lock to change values, membership and labels.
    ///
    /// A sweep that read under the lock would hold it for the whole sweep.
    /// The stream builds its frame right after the pass dispatches the sweep,
    /// so with a sampler interval equal to the stream interval every frame
    /// found the lock held, reused its cached copy, and sent no row: the
    /// copy is only refreshed by a build, and no build saw the lock free
    /// between one sweep's end and the next one's start. Reading unlocked
    /// leaves the previous sweep's values in place, consistent with its
    /// window, for a frame to copy while this sweep reads.
    ///
    /// Dropping it unpublished changes nothing, as `discard()` would, and
    /// leaves the cached copy valid.
    // Only called from the Linux `memory_cgroup` sampler and tests.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn begin_staged(&self) -> StagedAcquisition<'_> {
        assert!(
            self.caches_snapshots(),
            "begin_staged() is for groups declared with new_cached_sparse()"
        );
        StagedAcquisition {
            group: self,
            guard: self.begin_guard(),
        }
    }

    /// Read the group's current window, if it has ever been stamped. Used
    /// by the V3 snapshot builder; read-only by design — reaching around
    /// this and storing into the slot directly would bypass the guard's
    /// stamp-last discipline.
    pub(crate) fn window(&self) -> Option<Window> {
        self.slot.load()
    }
}

/// Begin-marker for a group read section: captures wall-clock begin plus a
/// monotonic start instant at `acquire()`, so the published width comes
/// from monotonic elapsed time and cannot be corrupted by an NTP step
/// during the read (same clock discipline `now_wall_ns()`/`Instant` give
/// every acquisition primitive in this module).
///
/// `finish()` is the ONLY path that stamps the window into the slot.
/// `discard()` (or an ordinary drop, e.g. via a `?`-return) consumes the
/// guard WITHOUT stamping.
///
/// This is a deliberate design choice: a group's values live in ordinary
/// metric storage that a failed read may have left untouched from the
/// previous tick, so stamping unconditionally on drop would pair last
/// tick's values with THIS tick's window — a confident, wrong observation
/// for an interval nothing actually measured. Not stamping leaves the
/// group's window exactly where it was; readers see "no new data this
/// tick", which is the honest signal. A group whose reads keep failing
/// simply stops advancing, visibly, in the data — missing beats wrong.
pub(crate) struct AcquisitionGuard<'a> {
    slot: &'a GroupWindowSlot,
    snapshot_revision: Option<&'a AtomicU64>,
    snapshot_write: Option<tokio::sync::RwLockWriteGuard<'a, ()>>,
    begin_ns: u64,
    begin_mono: Instant,
    // Set by `mark_end()`; when present, `finish()` publishes THIS end
    // instead of re-deriving it from elapsed-at-publish-time. See
    // `mark_end`'s doc comment for why the two can differ.
    marked_end_ns: Option<u64>,
    // The group's `values_fixed_at`, when set: the published begin is no
    // later than this.
    fixed_ns: Option<u64>,
}

impl<'a> AcquisitionGuard<'a> {
    pub(crate) fn begin(slot: &'a GroupWindowSlot) -> Self {
        let begin_mono = Instant::now();
        Self {
            slot,
            snapshot_revision: None,
            snapshot_write: None,
            // The source's timeline, the same one every row is stamped on.
            //
            // A window is stored in the archive as an OFFSET from its row's
            // `ts` (`window_offset_columns` subtracts one from the other), so
            // the two must be on one clock or the offset silently absorbs the
            // difference between two. It used to be a raw wall reading, which
            // also meant a clock step moved a window's origin while its width
            // — derived monotonically — stayed put.
            begin_ns: crate::agent::epoch::anchored_ts(begin_mono).max(0) as u64,
            begin_mono,
            marked_end_ns: None,
            fixed_ns: None,
        }
    }

    /// Record the window's end AT THIS INSTANT — the moment the group's
    /// last member value was actually read — instead of letting `finish()`
    /// derive it from elapsed-at-publish-time.
    ///
    /// Publication order is unchanged: `finish()` still runs after this,
    /// still stamps last, still gives a racing reader the same "can only
    /// lag, never lead" guarantee (stamp-last constrains WHEN the slot
    /// becomes visible, not what END value it carries). What changes is
    /// the CONTENT of the published window.
    ///
    /// This matters specifically for reader-stamped groups
    /// (`PackedCounters` mmap-direct — see `AcquisitionGroup::set_reader_stamped`):
    /// their bracket spans `acquire()` at the group's first member touch
    /// through `finish()`, which in `create`/`create_v3` runs at the
    /// group's emit point — AFTER the rest of that tick's registry walk
    /// (every other group's schema assembly, hashing, etc.) has also run.
    /// Without `mark_end()`, that walk time gets counted INTO the window's
    /// width, inflating a genuine microsecond-scale read span into a
    /// millisecond-scale one that has nothing to do with how long this
    /// group's own values took to read. Calling `mark_end()` immediately
    /// after the group's member-value loop — before any of that
    /// unrelated walk work — pins the width to the group's own read span;
    /// `finish()` (called later, at the same publish point as before)
    /// only decides WHEN that already-decided width becomes visible.
    ///
    /// A guard that never calls this behaves exactly as before:
    /// `finish()` derives the end from elapsed-at-publish-time, which is
    /// what a sampler-stamped group's bracket wants (its member-value
    /// loop runs immediately before `finish()`, so publish-time elapsed
    /// already IS the read span).
    pub(crate) fn mark_end(&mut self) {
        let elapsed = self.begin_mono.elapsed().as_nanos() as u64;
        self.marked_end_ns = Some(self.begin_ns + elapsed);
    }

    /// Stamp begin (captured at `acquire()`) through end into the slot —
    /// the end marked by `mark_end()`, if one was recorded, otherwise
    /// begin plus monotonic elapsed AT THIS CALL (the original behavior).
    /// Call this once the read section succeeded and values are set —
    /// stamp-last, so a racing reader never pairs a value with a window
    /// that outran it.
    pub(crate) fn finish(self) {
        let end_ns = self
            .marked_end_ns
            .unwrap_or_else(|| self.begin_ns + self.begin_mono.elapsed().as_nanos() as u64);
        let begin_ns = self
            .fixed_ns
            .map_or(self.begin_ns, |f| f.min(self.begin_ns));
        self.slot.store(Window::new(begin_ns, end_ns));
    }

    /// Consume the guard without stamping. Use on an error path to make the
    /// "no update this tick" intent explicit at the call site; a bare
    /// `?`-return that drops the guard has the identical effect.
    ///
    /// `drivehealth` is the exemplar production caller: its `spawn_blocking`
    /// sweep calls this explicitly when `read_all` produced zero usable
    /// drive readings (see `samplers::drivehealth::linux::mod`), spelling
    /// out "this sweep found nothing" at the call site rather than relying
    /// on an implicit bare-drop. Other sites still use the equivalent
    /// bare-drop path (a `?`-return) where the guard was never going to be
    /// finished either way.
    pub(crate) fn discard(self) {}
}

impl Drop for AcquisitionGuard<'_> {
    fn drop(&mut self) {
        if let Some(revision) = self.snapshot_revision {
            // finish() publishes its window before this release; discard()
            // still invalidates cached values while preserving the window.
            revision.fetch_add(1, Ordering::Release);
        }
    }
}

/// A cached group's acquisition while it reads, from
/// [`AcquisitionGroup::begin_staged`]. Its window began when it was created.
/// Nothing a snapshot copy can see may change until
/// [`publish_blocking`](Self::publish_blocking) returns the guard.
pub(crate) struct StagedAcquisition<'a> {
    group: &'a AcquisitionGroup,
    guard: AcquisitionGuard<'a>,
}

impl<'a> StagedAcquisition<'a> {
    /// Take the group's write lock, waiting for a snapshot copy in progress,
    /// so must run on a blocking worker. The returned guard keeps the window's
    /// begin; publish the staged readings under it, then `finish()` (or
    /// `discard()`) it. Keep the work under it free of I/O: a frame built
    /// while it is held reuses the cached copy, so a sweep that finished
    /// before it and was not yet copied is never sent.
    pub(crate) fn publish_blocking(self) -> AcquisitionGuard<'a> {
        let Self { group, mut guard } = self;
        guard.snapshot_write = Some(group.snapshot_lock.blocking_write());
        let previous = group.snapshot_revision.fetch_add(1, Ordering::AcqRel);
        debug_assert_eq!(previous & 1, 0, "cached acquisition group has two writers");
        guard.snapshot_revision = Some(&group.snapshot_revision);
        guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_acquisition_leaves_the_group_readable_until_it_publishes() {
        let group = AcquisitionGroup::new_cached_sparse("test", "staged");
        group.acquire_blocking().finish();
        // Dropped unpublished: nothing changed, so the revision stays.
        drop(group.begin_staged());
        assert_eq!(group.snapshot_revision(), Some(2));
        let staged = group.begin_staged();
        assert_eq!(group.snapshot_revision(), Some(2));
        assert!(group.try_snapshot_read().is_some());
        std::thread::sleep(std::time::Duration::from_millis(1));
        let guard = staged.publish_blocking();
        assert_eq!(group.snapshot_revision(), None);
        assert!(group.try_snapshot_read().is_none());
        guard.finish();
        assert_eq!(group.snapshot_revision(), Some(4));
        // The window begins when the stage began, not at publish.
        let staged_window = group.window().unwrap();
        assert!(staged_window.end_ns - staged_window.begin_ns >= 1_000_000);
        let uncached = std::panic::catch_unwind(|| {
            drop(AcquisitionGroup::new("test", "plain").begin_staged());
        });
        assert!(uncached.is_err());
    }

    #[test]
    fn cached_snapshot_revision_covers_success_discard_and_inflight_updates() {
        let group = AcquisitionGroup::new_cached_sparse("test", "cached");
        assert!(group.caches_snapshots());
        assert_eq!(group.snapshot_revision(), Some(0));
        let guard = group.acquire_blocking();
        assert_eq!(group.snapshot_revision(), None);
        assert!(group.try_snapshot_read().is_none());
        assert_eq!(group.window(), None); // Never waits for the active writer.
        guard.finish();
        assert_eq!(group.snapshot_revision(), Some(2));
        let window = group.window();
        assert!(window.is_some());
        {
            let _failed = group.acquire_blocking();
            assert_eq!(group.snapshot_revision(), None);
        }
        assert_eq!(group.snapshot_revision(), Some(4));
        assert_eq!(group.window(), window);
        group.acquire_blocking().discard();
        assert_eq!(group.snapshot_revision(), Some(6));
        assert_eq!(group.window(), window);
        assert!(!AcquisitionGroup::new("test", "plain").caches_snapshots());
        assert!(!AcquisitionGroup::new_reader_stamped("test", "reader").caches_snapshots());
    }

    #[tokio::test]
    async fn cached_acquisition_requires_the_explicit_blocking_api() {
        let plain = AcquisitionGroup::new("test", "plain");
        plain.acquire().finish();
        let cached = std::sync::Arc::new(AcquisitionGroup::new_cached_sparse("test", "cached"));
        let misuse = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cached.acquire()));
        let error = misuse
            .err()
            .expect("async acquire must reject cached groups");
        let message = error
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| error.downcast_ref::<String>().map(String::as_str))
            .unwrap();
        assert!(message.contains("acquire_blocking()"));
        let worker = cached.clone();
        tokio::task::spawn_blocking(move || worker.acquire_blocking().finish())
            .await
            .unwrap();
        assert!(cached.window().is_some());
    }

    /// A window's begin is on the SOURCE's timeline, the same one rows are
    /// stamped on.
    ///
    /// The archive stores a window as an offset from its row's `ts`
    /// (`window_offset_columns` subtracts one from the other), so two clocks
    /// here would make that offset carry the difference between them rather
    /// than the read's position within the tick.
    ///
    /// What this can check is the timeline's identity — the window falls
    /// between two readings of it, which a clock with a different origin (a
    /// monotonic count from boot, say) could not do. What it cannot check is
    /// the case the change is FOR: an anchored begin and a raw wall begin
    /// differ only once the wall clock steps, and a test cannot step the
    /// machine's clock.
    #[test]
    fn a_windows_begin_is_on_the_sources_timeline() {
        static SLOT: GroupWindowSlot = GroupWindowSlot::new();
        let before = crate::agent::epoch::anchored_ts(Instant::now());
        AcquisitionGuard::begin(&SLOT).finish();
        let after = crate::agent::epoch::anchored_ts(Instant::now());

        let w = SLOT.load().expect("the guard stamped it");
        assert!(
            (before as u64..=after as u64).contains(&w.begin_ns),
            "the window began at {}, outside the {before}..={after} the source's \
             clock read around it",
            w.begin_ns
        );
        assert!(
            w.end_ns >= w.begin_ns,
            "a window does not end before it starts"
        );
    }

    /// A window opened after `values_fixed_at(Some(t))` begins no later than
    /// `t` and ends where it would have; `None` stops that.
    #[test]
    fn a_window_begins_no_later_than_the_values_were_fixed() {
        static GROUP: AcquisitionGroup =
            AcquisitionGroup::new_reader_stamped("test_sampler", "values_fixed_probe");
        let fixed = crate::agent::epoch::anchored_ts(Instant::now()) as u64;
        std::thread::sleep(std::time::Duration::from_millis(2));

        GROUP.values_fixed_at(Some(fixed));
        let before = crate::agent::epoch::anchored_ts(Instant::now()) as u64;
        GROUP.acquire().finish();
        let w = GROUP.window().expect("the guard stamped it");
        assert_eq!(w.begin_ns, fixed);
        assert!(w.end_ns >= before, "the end is the read's");

        GROUP.values_fixed_at(None);
        GROUP.acquire().finish();
        let w = GROUP.window().expect("the guard stamped it");
        assert!(w.begin_ns >= before, "the begin is the read's again");
    }

    #[test]
    fn group_slot_roundtrips_a_window() {
        let slot = GroupWindowSlot::new();
        assert_eq!(slot.load(), None, "unstamped slot is empty");
        let w = Window::new(1_000, 2_000);
        slot.store(w);
        assert_eq!(slot.load(), Some(w));
        let w2 = Window::new(3_000, 4_000);
        slot.store(w2);
        assert_eq!(slot.load(), Some(w2), "latest stamp wins");
    }

    // This test's value depends on two things that must not be weakened:
    // an arm64 runner in CI (x86's TSO memory model hides this bug class —
    // it was invisible there even when the release/acquire fences were
    // missing) and >=5M reader iterations in a debug build. Measured by the
    // reviewer on the CI's only weak-memory runner (macos-latest, arm64,
    // debug build): the pre-fix tear was caught 0/30 runs at 200k
    // iterations, but 5/5 at 5M — and 5M costs ~0.42s on correct code. Do
    // not shrink either the iteration count or drop the arm64 requirement.
    /// A group must be able to say it has ZERO members, distinctly from
    /// having said nothing.
    ///
    /// The bound used 0 as its "unset" sentinel, so `set_member_bound(0)` was
    /// indistinguishable from never calling it and the snapshot walk fell back
    /// to the backing array's full capacity. A GPU vendor sampler on a host
    /// without that vendor's hardware therefore declared `MAX_GPUS`-worth of
    /// phantom, all-null members — which put a table into every archive whose
    /// metric names collided with the other vendor's vendor-neutral ones, and
    /// made `avg(gpu_utilization)` ambiguous on machines that had no GPU at
    /// all.
    ///
    /// This is the same failure the acquisition-group design exists to avoid,
    /// one level down: a sentinel colliding with a legitimate value. Zero
    /// members is a real answer.
    #[test]
    fn a_group_can_declare_zero_members_distinctly_from_unset() {
        static UNSET: AcquisitionGroup = AcquisitionGroup::new("s", "unset");
        static ZERO: AcquisitionGroup = AcquisitionGroup::new("s", "zero");
        static SOME: AcquisitionGroup = AcquisitionGroup::new("s", "some");

        assert_eq!(
            UNSET.member_bound(),
            None,
            "a group that never set a bound is unbounded: walk everything"
        );

        ZERO.set_member_bound(0);
        assert_eq!(
            ZERO.member_bound(),
            Some(0),
            "zero members must survive as zero, not decay into `unbounded` and \
             walk the whole backing array"
        );

        SOME.set_member_bound(7);
        assert_eq!(SOME.member_bound(), Some(7));
    }

    #[test]
    fn group_slot_is_tear_free_under_contention() {
        // Writer stamps (n, n+1) pairs; readers must never observe a mixed pair.
        let slot = std::sync::Arc::new(GroupWindowSlot::new());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let ws = slot.clone();
        let wstop = stop.clone();
        let wbarrier = barrier.clone();
        let writer = std::thread::spawn(move || {
            wbarrier.wait();
            let mut n = 0u64;
            while !wstop.load(std::sync::atomic::Ordering::Relaxed) {
                ws.store(Window::new(n, n + 1));
                n += 2;
            }
        });

        barrier.wait();
        // Read at least MIN_READS times, then keep going until at least
        // MIN_OBSERVED of the reads have returned a stamp and the writer has
        // made more than MIN_ADVANCES distinct stamps. None of the three
        // floors may shrink. A read that returns no stamp detects no tear.
        // The writer's progress depends on scheduling, not on the lock: on a
        // loaded machine the writer gets starved. CI has seen 88 distinct
        // stamps across 5M reads, and 104 reads out of 5M that returned a
        // stamp. The loop stops at MAX_READS, so a writer that never runs
        // fails the checks below instead of looping forever.
        const MIN_READS: u64 = 5_000_000;
        const MIN_OBSERVED: u64 = 1_000_000;
        const MIN_ADVANCES: u64 = 100;
        const MAX_READS: u64 = 100_000_000;

        let mut reads = 0u64;
        let mut observed = 0u64; // Some(_) loads: contention actually exercised
        let mut advanced = 0u64; // distinct begin_ns values: writer made progress
        let mut last_begin = None;
        while reads < MAX_READS
            && (reads < MIN_READS || observed < MIN_OBSERVED || advanced <= MIN_ADVANCES)
        {
            reads += 1;
            if let Some(w) = slot.load() {
                assert_eq!(w.end_ns, w.begin_ns + 1, "torn read: {w:?}");
                observed += 1;
                if last_begin != Some(w.begin_ns) {
                    advanced += 1;
                    last_begin = Some(w.begin_ns);
                }
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();

        assert!(
            observed >= MIN_OBSERVED,
            "reader saw too few stamps ({observed}) in {reads} reads — not exercising contention"
        );
        assert!(
            advanced > MIN_ADVANCES,
            "writer made no visible progress ({advanced}) in {reads} reads — vacuous run"
        );
    }

    #[test]
    fn member_bound_defaults_unbounded_then_roundtrips() {
        let group = AcquisitionGroup::new("test_sampler", "member_bound_probe");
        assert_eq!(group.member_bound(), None, "unset bound is unbounded");
        group.set_member_bound(3);
        assert_eq!(group.member_bound(), Some(3));
        // A later store replaces the bound; samplers revise it as membership
        // changes.
        group.set_member_bound(5);
        assert_eq!(group.member_bound(), Some(5));
    }

    #[test]
    fn new_reader_stamped_is_true_from_construction_with_no_setter_call() {
        // Pins the fix for the gap `set_reader_stamped` alone leaves: a
        // group must read as reader-stamped from the instant its `static`
        // initializes, before any `PackedCounters` ever constructs (or
        // never does, e.g. a disabled sampler, or a snapshot builder test
        // that never runs sampler init at all).
        let group = AcquisitionGroup::new_reader_stamped("test_sampler", "reader_stamped_probe");
        assert!(group.is_reader_stamped());
    }

    #[test]
    fn reader_stamped_defaults_false_then_sticks_true() {
        let group = AcquisitionGroup::new("test_sampler", "reader_stamped_probe");
        assert!(!group.is_reader_stamped(), "default is sampler-stamped");
        group.set_reader_stamped();
        assert!(group.is_reader_stamped());
        // Idempotent: a second call (e.g. two packed_counters() calls
        // sharing one like-entities group) is harmless.
        group.set_reader_stamped();
        assert!(group.is_reader_stamped());
    }

    #[test]
    fn acquisition_guard_stamps_on_finish() {
        static SLOT: GroupWindowSlot = GroupWindowSlot::new();
        let acq = AcquisitionGuard::begin(&SLOT);
        std::thread::sleep(std::time::Duration::from_millis(3));
        acq.finish();
        let w = SLOT.load().expect("finish() stamped the slot");
        assert!(w.begin_ns > 0, "wall-clock begin");
        assert!(w.width_ns() >= 2_000_000, ">=2ms width: {}", w.width_ns());
    }

    #[test]
    fn mark_end_pins_the_width_to_the_read_span_not_the_publish_delay() {
        // The exact shape this exists for: a group's member-value loop
        // finishes quickly, but `finish()` (publish) is deferred behind
        // unrelated work — e.g. `create_v3`'s emit loop processing every
        // OTHER group before reaching this one. Without `mark_end()`, that
        // deferred-publish delay leaks into the reported width.
        // Asserted RELATIVELY, against the elapsed time this thread actually
        // observed, rather than against an absolute ceiling on the width. A
        // `sleep(3ms)` is a floor, not a duration: on a loaded machine — CI
        // running this test beside the parquet/SQLite fixture tests, say — it
        // returns after 20ms+, and an absolute bound then fails a mechanism
        // that worked perfectly. What `mark_end()` promises is that the span
        // AFTER it is excluded, and that is exactly what `total - width`
        // measures, however slowly the sleeps themselves run.
        static SLOT: GroupWindowSlot = GroupWindowSlot::new();
        let started = std::time::Instant::now();
        let mut acq = AcquisitionGuard::begin(&SLOT);
        std::thread::sleep(std::time::Duration::from_millis(3)); // the group's own read span
        acq.mark_end();
        std::thread::sleep(std::time::Duration::from_millis(50)); // unrelated walk work, NOT this group's read
        acq.finish();
        let total_ns = started.elapsed().as_nanos() as u64;

        let w = SLOT.load().expect("finish() stamped the slot");
        assert!(w.begin_ns > 0, "wall-clock begin");
        assert!(
            total_ns.saturating_sub(w.width_ns()) >= 40_000_000,
            "the ~50ms between mark_end() and finish() must be EXCLUDED from the width: \
             total {total_ns}ns, width {}ns, difference {}ns",
            w.width_ns(),
            total_ns.saturating_sub(w.width_ns())
        );
        assert!(
            w.width_ns() >= 2_000_000,
            ">=2ms width (the marked read span itself): {}",
            w.width_ns()
        );
    }

    #[test]
    fn finish_without_mark_end_derives_the_end_at_publish_time_as_before() {
        // A guard that never calls mark_end() behaves exactly as it did
        // before mark_end() existed — the sampler-stamped path, whose
        // member-value loop runs immediately before finish().
        static SLOT: GroupWindowSlot = GroupWindowSlot::new();
        let acq = AcquisitionGuard::begin(&SLOT);
        std::thread::sleep(std::time::Duration::from_millis(3));
        acq.finish();
        let w = SLOT.load().expect("finish() stamped the slot");
        assert!(w.width_ns() >= 2_000_000, ">=2ms width: {}", w.width_ns());
    }

    #[test]
    fn acquisition_guard_drop_discards() {
        static SLOT: GroupWindowSlot = GroupWindowSlot::new();
        {
            let _acq = AcquisitionGuard::begin(&SLOT);
            // early return / ? path: guard dropped without finish()
        }
        assert!(
            SLOT.load().is_none(),
            "drop must not stamp: a failed read leaves the slot exactly as it was"
        );
        // Explicit discard() is documented as identical to the drop path.
        AcquisitionGuard::begin(&SLOT).discard();
        assert!(
            SLOT.load().is_none(),
            "discard() must not stamp, same as the drop path"
        );
    }
}
