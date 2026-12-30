use super::{CacheSummary, CpuTopologyEntry, GpuSummary, NicSummary, SystemSummary};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;

pub fn collect() -> SystemSummary {
    let kernel = read_string("/proc/version").unwrap_or_default();
    let hostname = read_string("/proc/sys/kernel/hostname").ok();

    let cpu = collect_cpu_info();
    let cpu_topology = collect_cpu_topology();
    let memory_total_bytes = collect_memory();
    let numa_nodes = collect_numa_nodes();
    let caches = collect_caches();
    let nics = collect_nics();
    let gpus = collect_gpus();
    let storage = crate::storage::collect(
        Path::new("/sys"),
        // Read as bytes: one mount path that is not UTF-8 would make
        // `read_to_string` fail and lose every mount.
        fs::read("/proc/self/mountinfo")
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .as_deref(),
    );

    SystemSummary {
        os: "linux".to_string(),
        kernel,
        arch: std::env::consts::ARCH.to_string(),
        hostname,
        cpu_model: cpu.model,
        cpu_vendor: cpu.vendor,
        cpus: cpu.cpus,
        cores: cpu.cores,
        packages: cpu.packages,
        smt: cpu.smt,
        memory_total_bytes,
        numa_nodes,
        cpu_topology,
        caches,
        nics,
        gpus,
        storage,
    }
}

/// What `collect_cpu_info` found, named.
///
/// This was a six-element tuple of mostly-`Option` — positional, so the call
/// site had to keep the order in its head and a mis-ordered `Option<usize>`
/// would have type-checked silently.
struct CpuInfo {
    model: Option<String>,
    vendor: Option<String>,
    cpus: usize,
    cores: Option<usize>,
    packages: Option<usize>,
    smt: Option<bool>,
}

fn collect_cpu_info() -> CpuInfo {
    let cpu_ids = read_list("/sys/devices/system/cpu/online").unwrap_or_default();
    let cpus = cpu_ids.len();

    let mut core_set = HashSet::new();
    let mut package_set = HashSet::new();

    for id in &cpu_ids {
        if let Ok(core_id) = read_usize(format!("/sys/devices/system/cpu/cpu{id}/topology/core_id"))
        {
            let pkg_id = read_usize(format!(
                "/sys/devices/system/cpu/cpu{id}/topology/physical_package_id"
            ))
            .unwrap_or(0);
            core_set.insert((pkg_id, core_id));
            package_set.insert(pkg_id);
        }
    }

    let cores = if core_set.is_empty() {
        None
    } else {
        Some(core_set.len())
    };
    let packages = if package_set.is_empty() {
        None
    } else {
        Some(package_set.len())
    };

    let smt = read_usize("/sys/devices/system/cpu/smt/active")
        .ok()
        .map(|v| v == 1);

    let (model, vendor) = read_cpuinfo();

    CpuInfo {
        model,
        vendor,
        cpus,
        cores,
        packages,
        smt,
    }
}

fn read_cpuinfo() -> (Option<String>, Option<String>) {
    let file = match fs::File::open("/proc/cpuinfo") {
        Ok(f) => f,
        Err(_) => return (None, None),
    };

    let reader = BufReader::new(file);
    let mut model = None;
    let mut vendor = None;

    for line in reader.lines().map_while(Result::ok) {
        let parts: Vec<&str> = line.split(':').map(|v| v.trim()).collect();
        if parts.len() != 2 {
            continue;
        }
        // Guards rather than nested ifs: first value wins for each key, and
        // /proc/cpuinfo repeats both once per logical CPU.
        match parts[0] {
            "model name" if model.is_none() => model = Some(parts[1].to_string()),
            "vendor_id" if vendor.is_none() => vendor = Some(parts[1].to_string()),
            _ => {}
        }
        if model.is_some() && vendor.is_some() {
            break;
        }
    }

    (model, vendor)
}

fn collect_memory() -> Option<u64> {
    let file = fs::File::open("/proc/meminfo").ok()?;
    let reader = BufReader::new(file);

    for line in reader.lines().map_while(Result::ok) {
        if line.starts_with("MemTotal:") {
            let mut parts = line.split_ascii_whitespace().skip(1);
            if let Some(value) = parts.next() {
                if let Ok(kb) = value.parse::<u64>() {
                    return Some(kb * 1024);
                }
            }
        }
    }

    None
}

fn collect_cpu_topology() -> Vec<CpuTopologyEntry> {
    let cpu_ids = match read_list("/sys/devices/system/cpu/online") {
        Ok(ids) => ids,
        Err(_) => return Vec::new(),
    };

    let numa_map = build_numa_map();

    let mut entries = Vec::with_capacity(cpu_ids.len());

    for id in cpu_ids {
        let core =
            read_usize(format!("/sys/devices/system/cpu/cpu{id}/topology/core_id")).unwrap_or(0);
        let package = read_usize(format!(
            "/sys/devices/system/cpu/cpu{id}/topology/physical_package_id"
        ))
        .unwrap_or(0);
        let die = read_usize(format!("/sys/devices/system/cpu/cpu{id}/topology/die_id"))
            .unwrap_or(package);
        let numa_node = numa_map.get(&id).copied();

        entries.push(CpuTopologyEntry {
            cpu: id,
            core,
            die,
            package,
            numa_node,
        });
    }

    entries
}

/// Build a map from CPU ID to NUMA node by reading sysfs node topology.
fn build_numa_map() -> std::collections::HashMap<usize, usize> {
    let mut map = std::collections::HashMap::new();

    let node_ids = match read_list("/sys/devices/system/node/online") {
        Ok(ids) => ids,
        Err(_) => return map,
    };

    for node_id in node_ids {
        if let Ok(cpus) = read_list(format!("/sys/devices/system/node/node{node_id}/cpulist")) {
            for cpu in cpus {
                map.insert(cpu, node_id);
            }
        }
    }

    map
}

fn collect_numa_nodes() -> Option<usize> {
    read_list("/sys/devices/system/node/online")
        .ok()
        .map(|nodes| nodes.len())
}

fn collect_caches() -> Vec<CacheSummary> {
    let cpu_ids = match read_list("/sys/devices/system/cpu/online") {
        Ok(ids) => ids,
        Err(_) => return Vec::new(),
    };

    let mut summaries = Vec::new();

    // Check cache indices 0-3 (L1i, L1d, L2, L3)
    for index in 0..4 {
        let mut count = 0usize;
        let mut size: Option<String> = None;
        let mut cache_type: Option<String> = None;
        let mut seen_leaders = HashSet::new();
        let mut shared_cpus = Vec::new();

        for cpu_id in &cpu_ids {
            let base = format!("/sys/devices/system/cpu/cpu{cpu_id}/cache/index{index}");

            if !Path::new(&base).exists() {
                continue;
            }

            // Deduplicate by shared_cpu_list leader
            let shared = read_list(format!("{base}/shared_cpu_list")).unwrap_or_default();
            let leader = shared.first().copied().unwrap_or(*cpu_id);
            if !seen_leaders.insert(leader) {
                continue;
            }

            count += 1;
            shared_cpus.push(shared);

            if size.is_none() {
                size = read_string(format!("{base}/size")).ok();
            }
            if cache_type.is_none() {
                cache_type = read_string(format!("{base}/type")).ok();
            }
        }

        if count == 0 {
            continue;
        }

        let level = match cache_type.as_deref() {
            Some("Data") => format!("L{}d", index_to_level(index)),
            Some("Instruction") => format!("L{}i", index_to_level(index)),
            _ => format!("L{}", index_to_level(index)),
        };

        summaries.push(CacheSummary {
            level,
            size,
            instances: count,
            shared_cpus,
        });
    }

    summaries
}

/// Map sysfs cache index to cache level.
/// Typically: index 0 = L1d, index 1 = L1i, index 2 = L2, index 3 = L3
/// but the actual level is in the `level` file.
fn index_to_level(index: usize) -> usize {
    // Try to read the actual level from sysfs for cpu0
    read_usize(format!(
        "/sys/devices/system/cpu/cpu0/cache/index{index}/level"
    ))
    .unwrap_or(index + 1)
}

fn collect_nics() -> Vec<NicSummary> {
    let net_dir = Path::new("/sys/class/net");
    if !net_dir.exists() {
        return Vec::new();
    }

    let mut nics = Vec::new();

    let entries = match fs::read_dir(net_dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();

        if name == "lo" {
            continue;
        }

        let operstate = match read_string(format!("/sys/class/net/{name}/operstate")) {
            Ok(s) => s,
            Err(_) => continue,
        };
        // `unknown` counts as present, and dropping it was a real gap: a tap
        // device reports `unknown` for its whole life, because there is no
        // carrier for the kernel to report on. So every VM tap (`vnetN`) and
        // every tun interface was missing from the inventory embedded in every
        // recording taken on a hypervisor or VPN host — precisely the hosts
        // whose network topology is worth recording.
        //
        // Per `Documentation/ABI/testing/sysfs-class-net`, `unknown` means the
        // driver does not report a link state. It is not a claim that the link
        // is down.
        //
        // `down` is still excluded: it means the kernel knows the link is not
        // carrying, and that interface has no telemetry to correlate with.
        // Whether a present-but-down NIC belongs in a hardware inventory is a
        // separate question — see the issue.
        if operstate != "up" && operstate != "unknown" {
            continue;
        }

        let speed = read_usize(format!("/sys/class/net/{name}/speed")).ok();
        let numa_node = read_usize(format!("/sys/class/net/{name}/device/numa_node")).ok();
        let driver = fs::read_link(format!("/sys/class/net/{name}/device/driver/module"))
            .ok()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()));

        nics.push(NicSummary {
            name,
            speed,
            numa_node,
            driver,
            operstate: Some(operstate),
        });
    }

    nics
}

fn collect_gpus() -> Vec<GpuSummary> {
    // Every backend lives in `hwinfo::gpu`, including NVIDIA's /proc fallback
    // for hosts without NVML — this is a straight projection, with no
    // vendor-specific rescue left at this layer.
    crate::hwinfo::gpu::get_gpus()
        .into_iter()
        .map(|g| GpuSummary {
            index: g.index,
            name: g.name,
            vendor: g.vendor,
            memory_bytes: g.memory_bytes,
            driver: g.driver,
            numa_node: g.numa_node,
            pci_bus_id: g.pci_bus_id,
            architecture: g.architecture,
            pcie_gen: g.pcie_gen,
            pcie_width: g.pcie_width,
            cores: g.cores,
        })
        .collect()
}

// Simple sysfs reading helpers (standalone, not using hwinfo::util to keep
// the summary module self-contained)

fn read_string(path: impl AsRef<Path>) -> Result<String, std::io::Error> {
    Ok(fs::read_to_string(path)?.trim().to_string())
}

fn read_usize(path: impl AsRef<Path>) -> Result<usize, Box<dyn std::error::Error>> {
    Ok(read_string(path)?.parse()?)
}

fn read_list(path: impl AsRef<Path>) -> Result<Vec<usize>, Box<dyn std::error::Error>> {
    let raw = read_string(path)?;
    let mut ret = Vec::new();

    for range in raw.split(',') {
        let mut parts = range.trim().split('-');
        let first: usize = parts.next().ok_or("empty range")?.parse()?;
        match parts.next() {
            Some(end) => {
                let last: usize = end.parse()?;
                ret.extend(first..=last);
            }
            None => ret.push(first),
        }
    }

    Ok(ret)
}
