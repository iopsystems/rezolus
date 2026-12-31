//! Which raw events `cpu_dtlb` opens on a microarchitecture.
//!
//! One table for both of its readers: the sampler, which opens the events, and
//! the PMU plan (`crate::agent::pmu`), which charges the sampler one counter
//! per event before it runs. Kept outside `linux/` so the plan, and its tests,
//! compile on every platform.

/// The raw `config` values of the DTLB miss events, for `PERF_TYPE_RAW`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DtlbEvents {
    /// Load misses, or all misses where the processor does not tell loads
    /// from stores.
    pub load: u64,
    /// Store misses, where the processor has a separate event for them.
    pub store: Option<u64>,
}

impl DtlbEvents {
    /// How many counters these events take on each CPU.
    pub fn counters(&self) -> usize {
        1 + usize::from(self.store.is_some())
    }
}

/// The events for a microarchitecture by its archspec name, or `None` for one
/// the sampler does not support.
pub fn for_uarch(uarch: &str) -> Option<DtlbEvents> {
    match uarch {
        // AMD Zen family
        // L1_DTLB_MISS: Event 0x45, Umask 0xFF (all page sizes)
        // AMD doesn't have a separate store miss event, uses same counter
        "zen" | "zen2" | "zen3" | "zen4" | "zen5" => Some(DtlbEvents {
            load: (0xFF << 8) | 0x45,
            store: None,
        }),

        // Intel server CPUs
        // DTLB_LOAD_MISSES.MISS_CAUSES_A_WALK: Event 0x08, Umask 0x01
        // DTLB_STORE_MISSES.MISS_CAUSES_A_WALK: Event 0x49, Umask 0x01
        "skylake" | "skylake_avx512" | "cascadelake" | "icelake" | "sapphirerapids"
        | "emeraldrapids" | "graniterapids" | "haswell" | "broadwell" => Some(DtlbEvents {
            load: (0x01 << 8) | 0x08,
            store: Some((0x01 << 8) | 0x49),
        }),

        // ARM Graviton / Neoverse
        // L1D_TLB_REFILL: Event 0x05 (L1 DTLB refill)
        // ARM doesn't distinguish load vs store TLB misses at this level
        "neoverse_n1" | "neoverse_v1" | "neoverse_n2" | "neoverse_v2" | "graviton2"
        | "graviton3" | "graviton4" | "cortex_a72" => Some(DtlbEvents {
            load: 0x05,
            store: None,
        }),

        _ => None,
    }
}

/// This host's microarchitecture by its archspec name, if archspec knows it.
pub fn host_uarch() -> Option<String> {
    archspec::cpu::host().ok().map(|u| u.name().to_owned())
}

/// How many counters `cpu_dtlb` opens on each CPU of a host with this
/// microarchitecture: none where it is unsupported or unknown, since the
/// sampler then opens nothing.
pub fn counters(uarch: Option<&str>) -> usize {
    uarch.and_then(for_uarch).map_or(0, |e| e.counters())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong code counts another event without an error, so the codes are
    /// written out here.
    #[test]
    fn the_event_codes_of_each_vendor() {
        let events = |load, store| Some(DtlbEvents { load, store });
        for amd in ["zen", "zen2", "zen3", "zen4", "zen5"] {
            assert_eq!(for_uarch(amd), events(0xFF45, None), "{amd}");
        }
        for intel in ["haswell", "skylake_avx512", "icelake", "sapphirerapids"] {
            assert_eq!(for_uarch(intel), events(0x0108, Some(0x0149)), "{intel}");
        }
        for arm in ["neoverse_n1", "neoverse_v2", "graviton2", "graviton3"] {
            assert_eq!(for_uarch(arm), events(0x05, None), "{arm}");
        }
    }

    #[test]
    fn counters_follow_the_store_event() {
        assert_eq!(counters(Some("zen4")), 1);
        assert_eq!(counters(Some("neoverse_v2")), 1);
        assert_eq!(counters(Some("icelake")), 2);
        assert_eq!(counters(Some("not_a_uarch")), 0);
        assert_eq!(counters(None), 0);
    }
}
