use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use linkme::distributed_slice;

// Compiled on every platform, so metric identity and descriptions are the same
// everywhere; only Linux has the sampler. Elsewhere the metrics attribute to
// `unattributed`, and so must the group (see
// `crate::agent::samplers::bpf_sampler_name`).
const GROUP_SAMPLER: &str = crate::agent::samplers::bpf_sampler_name("clock_sync");

/// Brackets the sampler's one `adjtimex` call; its `refresh()` is the only
/// writer.
pub static CLOCK_SYNC_ACQ: AcquisitionGroup =
    AcquisitionGroup::new(GROUP_SAMPLER, "clock_sync_adjtimex");

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CLOCK_SYNC_ACQ_REG: &'static AcquisitionGroup = &CLOCK_SYNC_ACQ;

#[metric(
    name = "clock_synchronized",
    description = "1 when the kernel's NTP state says the system clock is synchronized: adjtimex did not return TIME_ERROR and STA_UNSYNC is clear. The kernel knows only what the time daemon tells it. chrony on Linux leaves STA_UNSYNC set unless rtcsync is configured, so 0 is not by itself proof of an unsynchronized clock; read clock_maximum_error with it",
    metadata = { acq_group = "clock_sync_adjtimex" }
)]
pub static CLOCK_SYNCHRONIZED: LazyGauge = LazyGauge::new(Gauge::default);

#[metric(
    name = "clock_maximum_error",
    description = "The kernel's maximum error of the system clock (adjtimex maxerror). The time daemon sets it; the kernel adds 500 us every second and stops at 16 s, the ceiling, which it also holds at boot and after a clock step until a daemon sets a value. It is a bound only as good as the daemon's own estimate, and says nothing when no daemon runs",
    metadata = { unit = "nanoseconds", acq_group = "clock_sync_adjtimex" }
)]
pub static CLOCK_MAXIMUM_ERROR: LazyGauge = LazyGauge::new(Gauge::default);

#[metric(
    name = "clock_estimated_error",
    description = "The time daemon's estimated error of the system clock (adjtimex esterror). The kernel holds 16 s at boot and after a clock step, until a daemon sets a value. It does not change if the daemon stops. systemd-timesyncd always writes 0, which is not an estimate",
    metadata = { unit = "nanoseconds", acq_group = "clock_sync_adjtimex" }
)]
pub static CLOCK_ESTIMATED_ERROR: LazyGauge = LazyGauge::new(Gauge::default);
