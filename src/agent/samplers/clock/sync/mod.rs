//! Whether the system clock is synchronized, and the error bounds the kernel
//! holds for it, from one read-only `adjtimex` call (`modes = 0`) per
//! `interval` (10 s by default). Linux only.
//!
//! A recording's timestamps come from this clock. A host whose time daemon
//! never started stamps its recordings as normally as any other, and an
//! analysis that joins two hosts by time is then wrong without an error. These
//! gauges record what the kernel knows about that.
//!
//! # What `adjtimex` reports
//!
//! From `kernel/time/ntp.c` (`ntp_adjtimex`, `second_overflow`,
//! `process_adjtimex_modes`, `__ntp_clear`) and `adjtimex(2)`:
//!
//! - The return value is the clock state, and `TIME_ERROR` (5) whenever
//!   `is_error_status(time_status)` holds: `STA_UNSYNC` or `STA_CLOCKERR` is
//!   set, or a requested PPS discipline has lost its signal or exceeded its
//!   jitter or wander limits. During a leap second the kernel then overwrites
//!   the result with `TIME_OOP` or `TIME_WAIT`, so `TIME_ERROR` can be masked
//!   for that second.
//! - `status & STA_UNSYNC` is set at boot, by the kernel when `maxerror`
//!   reaches its ceiling, and by the time daemon; only the daemon clears it.
//! - `maxerror` and `esterror` are in microseconds whatever `STA_NANO` says.
//!   Both start at `NTP_PHASE_LIMIT` (16 s). The daemon sets them (clamped to
//!   `[0, 16 s]` by current kernels); the kernel adds `MAXFREQ` (500 ppm, so
//!   500 us) to `maxerror` every second and, when it passes 16 s, holds it
//!   there and sets `STA_UNSYNC`. `esterror` is never changed by the kernel.
//!
//! `clock_synchronized` is 1 only when the return value is not `TIME_ERROR`
//! and `STA_UNSYNC` is clear. The return value is the broader test (it covers
//! `STA_CLOCKERR` and PPS failures too); `STA_UNSYNC` is checked as well
//! because the leap-second override above can hide it.
//!
//! # What the bound does not cover
//!
//! The kernel knows only what the time daemon writes. `maxerror` is the
//! daemon's bound plus 500 us for every second since the daemon last wrote it;
//! it is no better than the daemon's own estimate. With no daemon it is 16 s
//! from boot, which means "unknown", not "within 16 s": a clock that was never
//! set can be off by anything. chrony on Linux leaves `STA_UNSYNC` set unless
//! `rtcsync` is configured (`set_sync_status` in chrony's `sys_timex.c`, so
//! that the kernel does not copy the time to the RTC), while still writing a
//! small `maxerror`; on such a host `clock_synchronized` reads 0 and
//! `clock_maximum_error` is the better guide.
//!
//! # Not recorded
//!
//! `offset` is left out. It is the phase adjustment the kernel's PLL has yet
//! to apply (`time_offset`), which a daemon sets with `ADJ_OFFSET`; it is not
//! the clock's distance from true time, and a daemon that steers the clock by
//! frequency leaves it at 0 whatever the clock's error. Its unit also changes
//! with `STA_NANO`. A gauge named for it would invite exactly the misreading
//! this sampler exists to prevent.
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

#[cfg(target_os = "linux")]
const NAME: &str = "clock_sync";

mod stats;

#[cfg(target_os = "linux")]
use stats::*;

#[cfg(target_os = "linux")]
use crate::agent::*;

use std::time::{Duration, Instant};

/// `TIME_ERROR` from `include/uapi/linux/timex.h`.
const TIME_ERROR: i32 = 5;

/// `STA_UNSYNC` from `include/uapi/linux/timex.h`.
const STA_UNSYNC: i32 = 0x0040;

/// Microseconds to nanoseconds.
const NS_PER_US: i64 = 1_000;

/// Built-in read cadence when `[samplers.clock_sync] interval` is unset.
#[cfg(target_os = "linux")]
const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);

/// How early a read may come and still count as due, so a scrape cycle that
/// matches the interval is not skipped for timer jitter. Capped at half the
/// interval.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const TOLERANCE: Duration = Duration::from_millis(50);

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

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn microseconds_to_ns(us: i64) -> Option<i64> {
    (us >= 0).then(|| us.saturating_mul(NS_PER_US))
}

/// Whether a failed call means the platform will not answer (a seccomp filter
/// or a sandbox without the call), rather than a fault.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn refused(errno: i32) -> bool {
    errno == libc::EPERM || errno == libc::EACCES || errno == libc::ENOSYS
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
        interval,
        state: std::sync::Mutex::new(State {
            last: None,
            failing: false,
        }),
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
    interval: Duration,
    state: std::sync::Mutex<State>,
}

#[cfg(target_os = "linux")]
struct State {
    /// When the last call was made, successful or not.
    last: Option<Instant>,
    /// Whether the last call failed, so the condition is logged and cleared
    /// once per change.
    failing: bool,
}

/// Whether a read is due at `now`, given the last one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn due(last: Option<Instant>, now: Instant, interval: Duration) -> bool {
    let tolerance = TOLERANCE.min(interval / 2);
    last.is_none_or(|last| now.saturating_duration_since(last) + tolerance >= interval)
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
        use crate::agent::sampler_status::{clear_runtime_degraded, set_runtime_degraded};

        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if !due(state.last, now, self.interval) {
            return;
        }
        state.last = Some(now);

        // Acquisition-group bracket (principle 18): acquire before the call,
        // finish after every gauge is set. A failed call drops the guard
        // unfinished, so the previous window and values stand.
        let guard = CLOCK_SYNC_ACQ.acquire();
        match adjtimex() {
            Ok((rc, tx)) => {
                // `maxerror` and `esterror` are C `long`, `i64` on the 64-bit
                // targets Rezolus builds for.
                let reading = interpret(rc, tx.status, tx.maxerror, tx.esterror);
                CLOCK_SYNCHRONIZED.set(reading.synchronized as i64);
                if let Some(ns) = reading.maximum_error_ns {
                    CLOCK_MAXIMUM_ERROR.set(ns);
                }
                if let Some(ns) = reading.estimated_error_ns {
                    CLOCK_ESTIMATED_ERROR.set(ns);
                }
                guard.finish();
                if state.failing {
                    state.failing = false;
                    clear_runtime_degraded(NAME, "adjtimex_failed");
                    info!("{NAME}: adjtimex succeeded again");
                }
            }
            Err(e) => {
                drop(guard);
                if !state.failing {
                    state.failing = true;
                    let reason = format!("adjtimex: {e}");
                    warn!("{NAME}: {reason}; keeping the last reading");
                    set_runtime_degraded(NAME, "adjtimex_failed", reason);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 s, `NTP_PHASE_LIMIT` in microseconds: where the kernel starts and
    /// stops `maxerror` and `esterror`.
    const CEILING_US: i64 = 16_000_000;

    /// `TIME_OK` and `TIME_OOP` from `include/uapi/linux/timex.h`.
    const TIME_OK: i32 = 0;
    const TIME_OOP: i32 = 3;

    /// `STA_PLL` and `STA_NANO`, bits a synchronized ntpd or chrony host may
    /// have set alongside a clear `STA_UNSYNC`.
    const STA_PLL: i32 = 0x0001;
    const STA_NANO: i32 = 0x2000;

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
        // The kernel returns TIME_ERROR whenever STA_UNSYNC is set, except
        // during a leap second, when TIME_OOP or TIME_WAIT overwrite it.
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
    fn maxerror_at_the_kernels_ceiling() {
        // No daemon has ever written: the boot state, and the state the
        // kernel reaches on its own once maxerror grows to 16 s.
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
}
