use serde::{Deserialize, Serialize};

pub use crate::storage::{BlockDeviceSummary, MountSummary, PartitionSummary};

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "macos")]
mod macos;

/// A compact, cross-platform summary of the system hardware and configuration.
/// Designed to be embedded as metadata in parquet recordings.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemSummary {
    /// Operating system name (e.g., "linux", "macos")
    pub os: String,
    /// Kernel version string
    pub kernel: String,
    /// CPU architecture (e.g., "x86_64", "aarch64")
    pub arch: String,
    /// Hostname
    pub hostname: Option<String>,

    // CPU
    /// CPU model name (e.g., "Apple M2 Max", "Intel Xeon E5-2690 v4")
    pub cpu_model: Option<String>,
    /// CPU vendor (e.g., "GenuineIntel", "AuthenticAMD", "Apple")
    pub cpu_vendor: Option<String>,
    /// Total logical CPUs
    pub cpus: usize,
    /// Physical cores
    pub cores: Option<usize>,
    /// CPU sockets / packages
    pub packages: Option<usize>,
    /// Whether SMT / Hyperthreading is enabled
    pub smt: Option<bool>,

    // Memory
    /// Total system memory in bytes
    pub memory_total_bytes: Option<u64>,

    // NUMA
    /// Number of NUMA nodes (Linux only)
    pub numa_nodes: Option<usize>,

    // CPU topology — per-CPU placement in the physical hierarchy
    pub cpu_topology: Vec<CpuTopologyEntry>,

    // Cache topology (deduplicated)
    pub caches: Vec<CacheSummary>,

    // Network interfaces
    pub nics: Vec<NicSummary>,

    // GPUs
    pub gpus: Vec<GpuSummary>,

    /// Block devices, from sysfs (Linux only). Left out of the JSON when
    /// empty, as on macOS; absent from a summary written before storage was
    /// recorded, which reads as empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub storage: Vec<BlockDeviceSummary>,
}

/// Placement of a single logical CPU in the physical hierarchy.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CpuTopologyEntry {
    /// Logical CPU ID (matches metric labels like `cpu_usage{id="42"}`)
    pub cpu: usize,
    /// Physical core ID
    pub core: usize,
    /// Die ID within the package
    pub die: usize,
    /// Package / socket ID
    pub package: usize,
    /// NUMA node this CPU belongs to
    pub numa_node: Option<usize>,
}

/// Summary of a single cache level, deduplicated across CPUs.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheSummary {
    /// Cache level name (e.g., "L1d", "L1i", "L2", "L3")
    pub level: String,
    /// Cache size as human-readable string (e.g., "32K", "4M")
    pub size: Option<String>,
    /// Number of instances of this cache
    pub instances: usize,
    /// Which logical CPUs share each instance of this cache.
    /// Each inner Vec is one cache instance's set of CPU IDs.
    pub shared_cpus: Vec<Vec<usize>>,
}

/// Summary of a network interface.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NicSummary {
    /// Interface name (e.g., "eth0", "en0")
    pub name: String,
    /// Link speed in Mbps
    pub speed: Option<usize>,
    /// NUMA node this NIC is attached to
    pub numa_node: Option<usize>,
    /// NIC driver name.
    ///
    /// `None` for an interface with no bus parent — a bond, bridge, veth, tap
    /// or tun. That absence is also the discriminator between a physical NIC
    /// and a virtual one: the driver is read through
    /// `/sys/class/net/<if>/device/`, which only exists when
    /// `SET_NETDEV_DEV()` gave the device a bus parent.
    pub driver: Option<String>,
    /// The kernel's link state: `up`, or `unknown` for a device with no
    /// carrier to report on (a tap or tun for its whole life).
    ///
    /// Recorded rather than only filtered on, so a reader can tell a NIC that
    /// is carrying from one that simply never says. `None` for a summary
    /// written before this field existed.
    #[serde(default)]
    pub operstate: Option<String>,
}

/// Summary of a GPU device.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuSummary {
    /// Device index, matching the `id` label on GPU metrics.
    ///
    /// Vendor-local: each vendor's sampler numbers its devices from 0, so this
    /// is unique only within a `vendor`, not across the list. Pair it with
    /// `vendor` when joining to metrics.
    pub index: usize,
    /// Device name (e.g., "NVIDIA A100", "Apple M2 Max")
    pub name: Option<String>,
    /// Vendor identifier (e.g., "nvidia", "apple")
    pub vendor: String,
    /// Total video memory in bytes
    pub memory_bytes: Option<u64>,
    /// Driver version string
    pub driver: Option<String>,
    /// NUMA node this GPU is attached to
    pub numa_node: Option<usize>,
    /// PCI bus identifier, e.g. `0000:04:00.0`.
    ///
    /// Unlike `index`, this is stable across reboots and hardware changes, so
    /// it is the identifier to join on when correlating a GPU across
    /// recordings. Note the formats differ by source: NVML reports an 8-digit
    /// domain (`00000000:01:00.0`) where sysfs uses four (`0000:01:00.0`), so
    /// normalize before comparing across vendors. `None` on platforms with no
    /// PCI (Apple).
    pub pci_bus_id: Option<String>,
    /// Architecture / compute capability:
    /// - NVIDIA: compute capability, e.g. "8.0".
    /// - AMD: LLVM target / gfx name, e.g. "gfx942".
    /// - Intel: "integrated" or "discrete".
    pub architecture: Option<String>,
    /// Current PCIe link generation (1-7).
    ///
    /// The *current* negotiated state, not the card's maximum: power management
    /// downshifts an idle GPU, so a gen4 x16 card commonly reads gen1 x1 at
    /// rest. `None` for an integrated GPU, which has no PCIe link.
    pub pcie_gen: Option<usize>,
    /// Current PCIe link width in lanes. See `pcie_gen` on why this moves.
    pub pcie_width: Option<usize>,
    /// Number of compute cores: NVIDIA SM count, AMD CU count. `None` on Intel,
    /// whose driver exposes no EU count in sysfs.
    pub cores: Option<usize>,
}

/// Collect a cross-platform system summary.
///
/// Returns `None` on unsupported platforms.
pub fn summary() -> Option<SystemSummary> {
    #[cfg(target_os = "linux")]
    {
        Some(linux::collect())
    }
    #[cfg(target_os = "macos")]
    {
        Some(macos::collect())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_produces_valid_output() {
        let s = summary().expect("summary should succeed on this platform");

        assert!(!s.os.is_empty());
        assert!(!s.arch.is_empty());
        assert!(s.cpus > 0);

        // Should be serializable to JSON
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.is_empty());

        // Should round-trip through JSON
        let deserialized: SystemSummary = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.os, s.os);
        assert_eq!(deserialized.cpus, s.cpus);
    }

    #[test]
    fn deserialize_missing_fields() {
        // Simulates reading a parquet file written by an older version that
        // had fewer fields. All missing fields should get defaults.
        let json = r#"{"os": "linux", "kernel": "5.15.0"}"#;
        let s: SystemSummary = serde_json::from_str(json).unwrap();
        assert_eq!(s.os, "linux");
        assert_eq!(s.cpus, 0);
        assert!(s.gpus.is_empty());
        assert!(s.caches.is_empty());
    }

    #[test]
    fn deserialize_unknown_fields() {
        // Simulates reading a parquet file written by a newer version that
        // has fields we don't know about yet. Should not fail.
        let json = r#"{"os": "linux", "kernel": "6.8.0", "arch": "x86_64", "cpus": 128, "some_future_field": true}"#;
        let s: SystemSummary = serde_json::from_str(json).unwrap();
        assert_eq!(s.os, "linux");
        assert_eq!(s.cpus, 128);
    }
}

#[cfg(test)]
mod nic_summary_tests {
    use super::*;

    /// `operstate` arrived after the first summaries were written, and a
    /// `systeminfo` blob is embedded verbatim in every recording. An older
    /// recording must still deserialize rather than failing the whole summary.
    #[test]
    fn a_summary_without_operstate_still_deserializes() {
        let nic: NicSummary =
            serde_json::from_str(r#"{"name":"eth0","speed":10000,"driver":"bnxt_en"}"#)
                .expect("a pre-operstate NicSummary must still parse");
        assert_eq!(nic.name, "eth0");
        assert_eq!(nic.operstate, None, "absent means unknown, not 'down'");
    }

    /// The whole summary, not just the NIC: `SystemSummary` is what actually
    /// round-trips through a recording's metadata.
    #[test]
    fn an_older_system_summary_round_trips() {
        let summary: SystemSummary = serde_json::from_str(
            r#"{"os":"linux","kernel":"6.8.0","arch":"x86_64",
                "nics":[{"name":"eth0","driver":"igb"}]}"#,
        )
        .expect("an older SystemSummary must still parse");
        assert_eq!(summary.nics.len(), 1);
        assert_eq!(summary.nics[0].operstate, None);
    }

    /// `driver: None` is the physical/virtual discriminator, and the same one
    /// the BPF predicate uses (a bus parent). Pinned here because a reader
    /// deciding "is this a NIC or a bridge" depends on it.
    #[test]
    fn an_absent_driver_is_how_a_virtual_interface_reads() {
        let virtual_nic = NicSummary {
            name: "bond0".to_string(),
            speed: Some(20000),
            numa_node: None,
            driver: None,
            operstate: Some("up".to_string()),
        };
        assert!(
            virtual_nic.driver.is_none(),
            "a bond has no bus parent, so no driver is readable through it"
        );
    }
}

#[cfg(test)]
mod storage_summary_tests {
    use super::*;

    /// Every recording made before storage was recorded has no `storage`
    /// key; it must still parse, as an empty inventory.
    #[test]
    fn a_summary_without_storage_still_deserializes() {
        let s: SystemSummary =
            serde_json::from_str(r#"{"os":"linux","kernel":"6.8.0","arch":"x86_64","cpus":4}"#)
                .expect("a pre-storage SystemSummary must still parse");
        assert!(s.storage.is_empty());
    }

    #[test]
    fn storage_round_trips_with_absent_fields_left_out() {
        let json = r#"{"os":"linux","storage":[
            {"name":"nvme0n1","model":"Example","nsid":1,"size_bytes":4096,
             "partitions":[{"name":"nvme0n1p1","number":1,
                            "mounts":[{"mountpoint":"/","fstype":"ext4"}]}]},
            {"name":"sda"}
        ]}"#;
        let s: SystemSummary = serde_json::from_str(json).unwrap();
        assert_eq!(s.storage.len(), 2);
        assert_eq!(s.storage[0].partitions[0].mounts[0].mountpoint, "/");
        assert_eq!(s.storage[1].model, None);

        let out = serde_json::to_value(&s).unwrap();
        assert_eq!(out["storage"][1], serde_json::json!({"name": "sda"}));
    }

    /// macOS has no sysfs to read: its summary writes no `storage` key at
    /// all rather than an empty list.
    #[test]
    fn an_empty_inventory_is_left_out_of_the_json() {
        let s = SystemSummary::default();
        let out = serde_json::to_value(&s).unwrap();
        assert!(out.get("storage").is_none(), "{out}");
    }
}
