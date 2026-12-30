//! Whether the system clock is synchronized, and the error bounds the kernel
//! holds for it, from one read-only `adjtimex` call (`modes = 0`) per
//! `interval` (10 s by default). Linux only.
//!
//! A host whose time daemon never started stamps its recordings as normally
//! as any other, and an analysis that joins two hosts by time is then wrong
//! without an error. These gauges record what the kernel knows about the
//! clock.
//!
//! An agent's row timestamps are the system clock's reading when the agent
//! started, plus monotonic time since. These gauges describe the system clock
//! at each reading. If the clock was wrong when the agent started and is
//! stepped later, `clock_synchronized` reads 1 afterwards while the row
//! timestamps keep the original error until the agent restarts.
//!
//! # What `adjtimex` reports
//!
//! From `kernel/time/ntp.c` (`ntp_adjtimex`, which older kernels name
//! `__do_adjtimex`; `second_overflow`; `process_adjtimex_modes`;
//! `__ntp_clear`), `kernel/time/timekeeping.c` (the `TK_UPDATE_ALL` callers)
//! and `adjtimex(2)`:
//!
//! - The return value is the clock state, and `TIME_ERROR` (5) whenever
//!   `is_error_status(time_status)` holds: `STA_UNSYNC` or `STA_CLOCKERR` is
//!   set, or a requested PPS discipline has lost its signal or exceeded its
//!   jitter or wander limits. Between the second boundary at which a leap
//!   second is due and the timer tick that applies it, the kernel can replace
//!   that result with `TIME_OOP` or `TIME_WAIT`, so `STA_UNSYNC` is checked as
//!   well.
//! - `status & STA_UNSYNC` is set at boot, by the kernel when `maxerror`
//!   passes 16 s, by the resets below, and by the time daemon; only the
//!   daemon clears it.
//! - `maxerror` and `esterror` are in microseconds whatever `STA_NANO` says.
//!   Both are 16 s (`NTP_PHASE_LIMIT`) at boot. The kernel sets both back to
//!   16 s, and sets `STA_UNSYNC`, whenever the clock is stepped
//!   (`settimeofday`, `clock_settime`, `ADJ_SETOFFSET`), the clocksource
//!   changes, or a resume from suspend injects the sleep time from the RTC
//!   (`timekeeping_inject_sleeptime64`; a resume timed by the persistent clock
//!   does not reset them). They stay there until the time daemon writes new
//!   values, which current kernels clamp to `[0, 16 s]`. The kernel adds
//!   `MAXFREQ` (500 ppm, so 500 us) to `maxerror` every second and, when it
//!   passes 16 s, holds it there and sets `STA_UNSYNC`. Apart from those
//!   resets, `esterror` is what the daemon last wrote.
//!
//! `clock_synchronized` is 1 only when the return value is not `TIME_ERROR`
//! and `STA_UNSYNC` is clear. The return value is the broader test (it covers
//! `STA_CLOCKERR` and PPS failures too); `STA_UNSYNC` is checked as well
//! because the leap-second override above can hide it.
//!
//! # What the bound does not cover
//!
//! The kernel knows only what the time daemon writes. `maxerror` is what the
//! daemon last wrote plus 500 us for every second since; it is no better than
//! the daemon's own estimate, and systemd-timesyncd writes 0 to both fields.
//! With no daemon it is 16 s, which means "unknown", not "within 16 s": a clock
//! that was never set can be off by anything. A daemon that reports itself
//! unsynchronized writes 16 s to both fields too (chrony's
//! `REF_SetUnsynchronised`), so 16 s in `esterror` means there is no estimate.
//! A daemon that stops leaves
//! `clock_synchronized` at 1 until `maxerror` passes 16 s, up to 8.9 hours
//! later. chrony on Linux leaves `STA_UNSYNC` set unless `rtcsync` is
//! configured (`set_sync_status` in chrony's `sys_timex.c`, so that the kernel
//! does not copy the time to the RTC), while still writing a small `maxerror`;
//! on such a host `clock_synchronized` reads 0 and `clock_maximum_error` is the
//! better guide.
//!
//! # Not recorded
//!
//! `offset` is left out. It is the phase adjustment the kernel's PLL has yet
//! to apply (`time_offset`), which a daemon sets with `ADJ_OFFSET`; it is not
//! the clock's distance from true time, and a daemon that steers the clock by
//! frequency leaves it at 0 whatever the clock's error. Its unit also changes
//! with `STA_NANO`. A gauge of it could be mistaken for the clock's error.
//!
//! # Cost and failures
//!
//! One system call with no I/O and no lock beyond the timekeeper's, made
//! inline on the sample cycle (it is not a principle 17 source). Reads
//! between intervals are skipped, and the gauges keep the last reading, which
//! the group's acquisition window dates. `modes = 0` needs no privilege
//! (`adjtimex(2)`: only a nonzero `modes` other than `ADJ_OFFSET_SS_READ`
//! needs `CAP_SYS_TIME`). A sandbox can still refuse the call: if the first
//! call fails with `EPERM`, `EACCES` or `ENOSYS` the sampler reports itself
//! unsupported and no gauge is ever set. A later failure leaves the gauges
//! and the window at the last good reading and marks the sampler degraded
//! (`adjtimex_failed`) until a call succeeds.
//!
//! The polling ([`Poller`]) and the interpretation ([`interpret`],
//! [`reading_of`]) compile on Linux and macOS so they are tested off Linux;
//! only the system call and the registration are Linux-only.

const NAME: &str = "clock_sync";

mod stats;

use stats::*;

#[cfg(target_os = "linux")]
use crate::agent::*;

use crate::agent::samplers::blocking::SCRAPE_TOLERANCE;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `TIME_ERROR` from `include/uapi/linux/timex.h`.
const TIME_ERROR: i32 = 5;

/// `STA_UNSYNC` from `include/uapi/linux/timex.h`.
const STA_UNSYNC: i32 = 0x0040;

// The two values are written out so the interpretation compiles everywhere;
// on Linux they must be the C library's.
#[cfg(target_os = "linux")]
const _: () = assert!(TIME_ERROR == libc::TIME_ERROR && STA_UNSYNC == libc::STA_UNSYNC);

/// Microseconds to nanoseconds.
const NS_PER_US: i64 = 1_000;

/// Built-in read cadence when `[samplers.clock_sync] interval` is unset.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);

/// The runtime condition a failing call after a good start reports.
const FAILED_CONDITION: &str = "adjtimex_failed";

/// What one successful `adjtimex` call says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Reading {
    synchronized: bool,
    /// `maxerror` in nanoseconds, or `None` when the kernel reported a
    /// negative value (possible only on kernels that did not clamp it).
    maximum_error_ns: Option<i64>,
    /// `esterror` in nanoseconds, `None` likewise.
    estimated_error_ns: Option<i64>,
}

/// Interpret a successful `adjtimex` call: its return value `state` and the
/// `status`, `maxerror` and `esterror` fields it filled. Kept free of the
/// system call so it is tested on every platform.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn interpret(state: i32, status: i32, maxerror_us: i64, esterror_us: i64) -> Reading {
    Reading {
        synchronized: state != TIME_ERROR && status & STA_UNSYNC == 0,
        maximum_error_ns: microseconds_to_ns(maxerror_us),
        estimated_error_ns: microseconds_to_ns(esterror_us),
    }
}

/// Interpret a filled `timex`. macOS's libc has the same fields (it has
/// `ntp_adjtime`), which is what lets this be tested there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn reading_of(state: i32, tx: &libc::timex) -> Reading {
    // `maxerror` and `esterror` are C `long`, `i64` on the 64-bit targets
    // Rezolus builds for.
    interpret(state, tx.status, tx.maxerror, tx.esterror)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn microseconds_to_ns(us: i64) -> Option<i64> {
    (us >= 0).then(|| us.saturating_mul(NS_PER_US))
}

/// Set the gauges from a reading. A bound the kernel reported as negative
/// leaves its gauge at the previous value.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn record(reading: &Reading) {
    CLOCK_SYNCHRONIZED.set(reading.synchronized as i64);
    if let Some(ns) = reading.maximum_error_ns {
        CLOCK_MAXIMUM_ERROR.set(ns);
    }
    if let Some(ns) = reading.estimated_error_ns {
        CLOCK_ESTIMATED_ERROR.set(ns);
    }
}

/// Whether a failed call means the platform will not answer (a seccomp filter
/// or a sandbox without the call), rather than a fault.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn refused(errno: i32) -> bool {
    errno == libc::EPERM || errno == libc::EACCES || errno == libc::ENOSYS
}

/// Whether a read is due at `now`, given the last one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn due(last: Option<Instant>, now: Instant, interval: Duration) -> bool {
    let tolerance = SCRAPE_TOLERANCE.min(interval / 2);
    last.is_none_or(|last| now.saturating_duration_since(last) + tolerance >= interval)
}

/// The sampler's state between refreshes, and what one refresh does with a
/// call, kept apart from the call itself.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Poller {
    interval: Duration,
    state: Mutex<State>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct State {
    /// When the last call was made, successful or not.
    last: Option<Instant>,
    /// Whether the last call failed, so the condition is logged and cleared
    /// once per change.
    failing: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Poller {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Mutex::new(State {
                last: None,
                failing: false,
            }),
        }
    }

    /// At `now`, make the `call` if a read is due, and record what it says.
    fn poll(&self, now: Instant, call: impl FnOnce() -> std::io::Result<Reading>) {
        use crate::agent::sampler_status::{clear_runtime_degraded, set_runtime_degraded};

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !due(state.last, now, self.interval) {
            return;
        }
        state.last = Some(now);

        // Acquisition-group bracket (principle 18): acquire before the call,
        // finish after every gauge is set. A failed call drops the guard
        // unfinished, so the previous window and values stand.
        let guard = CLOCK_SYNC_ACQ.acquire();
        match call() {
            Ok(reading) => {
                record(&reading);
                guard.finish();
                if state.failing {
                    state.failing = false;
                    clear_runtime_degraded(NAME, FAILED_CONDITION);
                    tracing::info!("{NAME}: adjtimex succeeded again");
                }
            }
            Err(e) => {
                drop(guard);
                if !state.failing {
                    state.failing = true;
                    let reason = format!("adjtimex: {e}");
                    tracing::warn!("{NAME}: {reason}; keeping the last reading");
                    set_runtime_degraded(NAME, FAILED_CONDITION, reason);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    // Probe once so a sandbox that refuses the call is reported as
    // unsupported, with no gauge ever set, rather than as a failure.
    if let Err(e) = adjtimex() {
        let reason = format!("adjtimex: {e}");
        if e.raw_os_error().is_some_and(refused) {
            return Err(crate::agent::sampler_status::Unsupported(reason).into());
        }
        return Err(anyhow::anyhow!(reason));
    }

    let interval = config.sampler_interval(NAME).unwrap_or(DEFAULT_INTERVAL);
    debug!("{NAME}: reading every {interval:?}");

    Ok(Some(Box::new(ClockSync {
        poller: Poller::new(interval),
    })))
}

#[cfg(target_os = "linux")]
#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

#[cfg(target_os = "linux")]
struct ClockSync {
    poller: Poller,
}

/// One read-only call: the return value and the filled `timex`.
#[cfg(target_os = "linux")]
fn adjtimex() -> std::io::Result<(i32, libc::timex)> {
    // SAFETY: an all-zero `timex` is valid, and `modes = 0` asks the kernel
    // only to fill it in.
    let mut tx: libc::timex = unsafe { std::mem::zeroed() };
    let state = unsafe { libc::adjtimex(&mut tx) };
    if state < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok((state, tx))
    }
}

#[cfg(target_os = "linux")]
#[async_trait]
impl Sampler for ClockSync {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn refresh(&self) {
        self.poller.poll(Instant::now(), || {
            adjtimex().map(|(state, tx)| reading_of(state, &tx))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 s, `NTP_PHASE_LIMIT` in microseconds: where the kernel starts and
    /// stops `maxerror` and `esterror`.
    const CEILING_US: i64 = 16_000_000;

    /// `TIME_OK`, `TIME_OOP` and `TIME_WAIT` from `include/uapi/linux/timex.h`.
    const TIME_OK: i32 = 0;
    const TIME_OOP: i32 = 3;
    const TIME_WAIT: i32 = 4;

    /// `STA_PLL` and `STA_NANO`, bits a synchronized ntpd or chrony host may
    /// have set alongside a clear `STA_UNSYNC`.
    const STA_PLL: i32 = 0x0001;
    const STA_NANO: i32 = 0x2000;

    /// The tests that touch the gauges, the acquisition group and the
    /// sampler's runtime conditions, all process-wide, take this first.
    static GLOBALS: Mutex<()> = Mutex::new(());

    #[test]
    fn a_synchronized_clock() {
        // A daemon that has bounded the error at 1.5 ms and estimates 20 us.
        let r = interpret(TIME_OK, STA_PLL | STA_NANO, 1_500, 20);
        assert_eq!(
            r,
            Reading {
                synchronized: true,
                maximum_error_ns: Some(1_500_000),
                estimated_error_ns: Some(20_000),
            }
        );
    }

    #[test]
    fn sta_unsync_is_not_synchronized_even_when_the_return_value_hides_it() {
        // The kernel returns TIME_ERROR whenever STA_UNSYNC is set, but between
        // the second boundary at which a leap second is due and the tick that
        // applies it, it can return TIME_OOP or TIME_WAIT instead.
        assert!(!interpret(TIME_OOP, STA_UNSYNC, 1_500, 20).synchronized);
        assert!(interpret(TIME_OOP, 0, 1_500, 20).synchronized);
    }

    #[test]
    fn a_time_error_return_is_not_synchronized() {
        // STA_CLOCKERR (0x1000) gives TIME_ERROR with STA_UNSYNC clear.
        let r = interpret(TIME_ERROR, 0x1000, 1_500, 20);
        assert!(!r.synchronized);
        // The bounds are still recorded: they are what the kernel holds.
        assert_eq!(r.maximum_error_ns, Some(1_500_000));
    }

    #[test]
    fn the_flag_values_are_the_kernels() {
        // Written as literals from include/uapi/linux/timex.h, so a wrong
        // constant fails here as well as in the Linux build's assertion.
        assert!(!interpret(5, 0, 0, 0).synchronized, "TIME_ERROR is 5");
        assert!(interpret(TIME_WAIT, 0, 0, 0).synchronized, "TIME_WAIT is 4");
        assert!(
            !interpret(TIME_OK, 0x0040, 0, 0).synchronized,
            "STA_UNSYNC is 0x0040"
        );
        // Every other status bit leaves a TIME_OK clock synchronized.
        assert!(interpret(TIME_OK, 0xffff & !0x0040, 0, 0).synchronized);
    }

    #[test]
    fn maxerror_at_the_kernels_ceiling() {
        // The boot state, the state after a clock step, and the state the
        // kernel reaches on its own once maxerror passes 16 s.
        let r = interpret(TIME_ERROR, STA_UNSYNC, CEILING_US, CEILING_US);
        assert_eq!(
            r,
            Reading {
                synchronized: false,
                maximum_error_ns: Some(16_000_000_000),
                estimated_error_ns: Some(16_000_000_000),
            }
        );
    }

    #[test]
    fn the_error_fields_ignore_sta_nano() {
        // maxerror and esterror are microseconds whatever STA_NANO says.
        assert_eq!(
            interpret(TIME_OK, STA_NANO, 7, 3),
            interpret(TIME_OK, 0, 7, 3)
        );
    }

    #[test]
    fn a_negative_error_is_not_recorded() {
        // Kernels before the ADJ_MAXERROR / ADJ_ESTERROR clamp stored what
        // the daemon wrote.
        let r = interpret(TIME_OK, 0, -1, -5);
        assert_eq!(r.maximum_error_ns, None);
        assert_eq!(r.estimated_error_ns, None);
        assert_eq!(interpret(TIME_OK, 0, 0, 0).maximum_error_ns, Some(0));
    }

    #[test]
    fn an_absurd_error_saturates() {
        assert_eq!(
            interpret(TIME_OK, 0, i64::MAX, 0).maximum_error_ns,
            Some(i64::MAX)
        );
    }

    #[test]
    fn a_timex_is_read_by_field() {
        // SAFETY: an all-zero `timex` is valid.
        let mut tx: libc::timex = unsafe { std::mem::zeroed() };
        tx.status = STA_UNSYNC;
        tx.maxerror = 1_500;
        tx.esterror = 20;
        assert_eq!(
            reading_of(TIME_OK, &tx),
            Reading {
                synchronized: false,
                maximum_error_ns: Some(1_500_000),
                estimated_error_ns: Some(20_000),
            }
        );
        tx.status = 0;
        assert!(reading_of(TIME_OK, &tx).synchronized);
        assert!(!reading_of(TIME_ERROR, &tx).synchronized);
    }

    #[test]
    fn the_default_interval_is_ten_seconds() {
        // config/agent.toml and docs/metrics.md state it.
        assert_eq!(DEFAULT_INTERVAL, Duration::from_secs(10));
    }

    #[test]
    fn a_read_is_due_at_the_interval_less_the_tolerance() {
        let t0 = Instant::now();
        let ten = Duration::from_secs(10);
        assert!(due(None, t0, ten));
        assert!(!due(Some(t0), t0 + Duration::from_millis(9_949), ten));
        assert!(due(Some(t0), t0 + Duration::from_millis(9_950), ten));
        // The tolerance is at most half the interval.
        let tiny = Duration::from_millis(60);
        assert!(!due(Some(t0), t0 + Duration::from_millis(29), tiny));
        assert!(due(Some(t0), t0 + Duration::from_millis(30), tiny));
    }

    #[test]
    fn a_sandbox_refusal_is_unsupported_and_anything_else_a_fault() {
        assert!(refused(libc::EPERM));
        assert!(refused(libc::EACCES));
        assert!(refused(libc::ENOSYS));
        assert!(!refused(libc::EFAULT));
        assert!(!refused(libc::EINVAL));
    }

    fn gauges() -> (i64, i64, i64) {
        (
            CLOCK_SYNCHRONIZED.value(),
            CLOCK_MAXIMUM_ERROR.value(),
            CLOCK_ESTIMATED_ERROR.value(),
        )
    }

    #[test]
    fn a_reading_sets_each_gauge() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        record(&Reading {
            synchronized: true,
            maximum_error_ns: Some(1_500_000),
            estimated_error_ns: Some(20_000),
        });
        assert_eq!(gauges(), (1, 1_500_000, 20_000));
        // A bound the kernel reported as negative keeps its previous value.
        record(&Reading {
            synchronized: false,
            maximum_error_ns: None,
            estimated_error_ns: Some(30_000),
        });
        assert_eq!(gauges(), (0, 1_500_000, 30_000));
        record(&Reading {
            synchronized: false,
            maximum_error_ns: Some(2_000_000),
            estimated_error_ns: None,
        });
        assert_eq!(gauges(), (0, 2_000_000, 30_000));
    }

    #[test]
    fn a_poll_reads_once_per_interval_and_a_failure_keeps_the_last_reading() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        // The condition's name is part of the status interface; spelled out
        // here so a rename fails.
        let condition = || crate::agent::sampler_status::runtime_condition(NAME, "adjtimex_failed");
        let a = Reading {
            synchronized: true,
            maximum_error_ns: Some(1_000_000),
            estimated_error_ns: Some(10_000),
        };
        let b = Reading {
            synchronized: false,
            maximum_error_ns: Some(16_000_000_000),
            estimated_error_ns: Some(16_000_000_000),
        };
        // Not the default, so a poller that ignored its interval fails.
        let interval = Duration::from_secs(4);
        assert_ne!(interval, DEFAULT_INTERVAL);
        let p = Poller::new(interval);
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let calls = std::cell::Cell::new(0);
        let ok = |r: Reading| {
            calls.set(calls.get() + 1);
            Ok(r)
        };
        let fail = || {
            calls.set(calls.get() + 1);
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        };

        // The first poll reads, sets the gauges and stamps the group.
        let before = CLOCK_SYNC_ACQ.window();
        p.poll(at(0), || ok(a));
        let first = CLOCK_SYNC_ACQ.window();
        assert!(first.is_some() && first != before, "the window is stamped");
        assert_eq!(gauges(), (1, 1_000_000, 10_000));
        assert_eq!(calls.get(), 1);
        assert_eq!(condition(), None);

        // Within the interval: no call.
        p.poll(at(1), || ok(b));
        assert_eq!(calls.get(), 1);
        assert_eq!(gauges(), (1, 1_000_000, 10_000));

        // A failed call leaves the gauges and the window, and degrades.
        p.poll(at(4), fail);
        assert_eq!(calls.get(), 2);
        assert_eq!(gauges(), (1, 1_000_000, 10_000));
        assert_eq!(CLOCK_SYNC_ACQ.window(), first);
        assert!(condition().is_some_and(|r| r.starts_with("adjtimex: ")));

        // A failure counts as a read for the interval too.
        p.poll(at(5), || ok(b));
        assert_eq!(calls.get(), 2);

        // The next good call records and clears the condition.
        p.poll(at(8), || ok(b));
        assert_eq!(calls.get(), 3);
        assert_eq!(gauges(), (0, 16_000_000_000, 16_000_000_000));
        let second = CLOCK_SYNC_ACQ.window();
        assert_ne!(second, first);
        assert_eq!(condition(), None);

        // A second failure after the recovery degrades again.
        p.poll(at(12), fail);
        assert_eq!(calls.get(), 4);
        assert_eq!(gauges(), (0, 16_000_000_000, 16_000_000_000));
        assert_eq!(CLOCK_SYNC_ACQ.window(), second);
        assert!(condition().is_some_and(|r| r.starts_with("adjtimex: ")));

        // And the next good call clears it again.
        p.poll(at(16), || ok(a));
        assert_eq!(calls.get(), 5);
        assert_eq!(gauges(), (1, 1_000_000, 10_000));
        assert_eq!(condition(), None);
    }

    /// The real call: it succeeds without privilege, or a sandbox refuses it.
    #[cfg(target_os = "linux")]
    #[test]
    fn adjtimex_answers_or_is_refused() {
        match adjtimex() {
            Ok((state, tx)) => {
                assert!((0..=TIME_ERROR).contains(&state), "state {state}");
                let r = reading_of(state, &tx);
                assert!(r.maximum_error_ns.is_some_and(|ns| ns <= 16_000_000_000));
            }
            Err(e) => assert!(
                e.raw_os_error().is_some_and(refused),
                "adjtimex failed with {e}"
            ),
        }
    }
}
