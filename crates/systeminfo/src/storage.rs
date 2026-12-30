//! Block device inventory read from sysfs: what `nvme list` and `lsblk` show.
//!
//! Everything here is read from files under a sysfs root passed in by the
//! caller (`/sys` on a host, a fixture directory in tests), and from the text
//! of a `mountinfo` file. No ioctl is issued, so nothing needs a capability:
//! a field sysfs does not expose (an NVMe namespace's LBA format index, for
//! instance) is not recorded.
//!
//! A field that cannot be read is `None` and is left out of the JSON, never
//! zero or an empty string, so a reader can tell "absent" from a real value.
//!
//! The code is plain `std::fs` and compiles on every platform, so the fixture
//! tests run anywhere; only the Linux summary calls it on a live system.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// sysfs reports `size` in 512-byte sectors whatever the device's logical
/// block size is (`Documentation/ABI/stable/sysfs-block`), so a 4K-native
/// device's size is still `size * 512`.
const SYSFS_SECTOR_BYTES: u64 = 512;

/// Name prefixes of virtual block devices left out of the inventory: loop
/// devices, the `brd` RAM disks and zram swap. None of them is storage
/// hardware, and a host can carry dozens of idle loop devices.
const EXCLUDED_PREFIXES: &[&str] = &["loop", "ram", "zram"];

/// One whole block device (a disk, an NVMe namespace, a device-mapper or md
/// device), with its partitions.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlockDeviceSummary {
    /// Kernel name, e.g. `nvme0n1`, `sda`, `dm-0`.
    pub name: String,
    /// The generic character device for the same device: `ng0n1` for an NVMe
    /// namespace, `sg0` for a SCSI disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generic: Option<String>,
    /// The device the block device hangs off: the NVMe controller (`nvme0`),
    /// NVMe subsystem for a multipath namespace (`nvme-subsys0`), or SCSI
    /// address (`0:0:0:0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller: Option<String>,
    /// NVMe transport (`pcie`, `tcp`, `rdma`, `fc`, `loop`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// SCSI vendor string (`ATA` for a SATA disk behind libata).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Serial number: the NVMe controller's, a virtio disk's, or a SCSI
    /// disk's unit serial number (VPD page 0x80).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Firmware revision (`firmware_rev` on NVMe, `rev` on SCSI).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// NVMe namespace id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nsid: Option<u32>,
    /// Capacity in bytes: sysfs `size` (512-byte sectors) times 512.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// `queue/logical_block_size`: the LBA data size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_block_size: Option<u64>,
    /// `queue/physical_block_size`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_block_size: Option<u64>,
    /// NVMe per-LBA metadata size in bytes, from the namespace's
    /// `metadata_bytes` attribute, which only newer kernels expose.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_bytes: Option<u64>,
    /// `queue/rotational`: true for a spinning disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotational: Option<bool>,
    /// The active I/O scheduler: the bracketed entry of `queue/scheduler`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<String>,
    /// `queue/nr_requests`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nr_requests: Option<u64>,
    /// `queue/max_sectors_kb`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_sectors_kb: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<PartitionSummary>,
    /// Mounts of the whole device (a filesystem with no partition table).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountSummary>,
}

/// A partition of a [`BlockDeviceSummary`].
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PartitionSummary {
    /// Kernel name, e.g. `nvme0n1p1`, `sda2`.
    pub name: String,
    /// Partition number (sysfs `partition`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// Offset from the start of the device in bytes (`start` * 512).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_bytes: Option<u64>,
    /// Size in bytes (`size` * 512).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountSummary>,
}

/// Where a block device or partition is mounted, as the recording process's
/// mount namespace sees it.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MountSummary {
    pub mountpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fstype: Option<String>,
}

/// Inventory the block devices under `<sysfs_root>/class/block`.
///
/// `mountinfo` is the text of a `/proc/<pid>/mountinfo` file, used to map
/// devices and partitions to mount points; `None` records no mounts.
/// Loop, RAM-disk and zram devices are left out ([`EXCLUDED_PREFIXES`]).
/// Devices are sorted by name, partitions by number.
pub fn collect(sysfs_root: &Path, mountinfo: Option<&str>) -> Vec<BlockDeviceSummary> {
    let class_block = sysfs_root.join("class/block");
    let entries = match fs::read_dir(&class_block) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };

    let mounts = mountinfo.map(parse_mountinfo).unwrap_or_default();

    let mut devices = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || EXCLUDED_PREFIXES.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let dir = class_block.join(&name);
        // A partition is listed in /sys/class/block too; it is recorded under
        // its disk instead, as a subdirectory of the disk's directory.
        if dir.join("partition").exists() {
            continue;
        }
        devices.push(read_device(sysfs_root, &dir, &name, &mounts));
    }

    devices.sort_by_key(|d| natural_key(&d.name));
    devices
}

fn read_device(sysfs_root: &Path, dir: &Path, name: &str, mounts: &[Mount]) -> BlockDeviceSummary {
    let device = dir.join("device");
    let queue = dir.join("queue");

    let nsid = read_parsed(dir.join("nsid"));
    let is_nvme = nsid.is_some() || name.starts_with("nvme");

    let controller = fs::read_link(&device)
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()));

    let generic = if is_nvme {
        nvme_generic_name(name).filter(|ng| sysfs_root.join("class/nvme-generic").join(ng).exists())
    } else {
        first_entry(&device.join("scsi_generic"))
    };

    let serial = read_text(device.join("serial"))
        .or_else(|| read_text(dir.join("serial")))
        .or_else(|| read_vpd_serial(&device.join("vpd_pg80")));

    let firmware = read_text(device.join("firmware_rev")).or_else(|| read_text(device.join("rev")));

    let dev_mounts = mounts_for(dir, name, mounts);

    let mut partitions: Vec<PartitionSummary> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("partition").exists())
        .map(|e| {
            let pname = e.file_name().to_string_lossy().to_string();
            let pdir = e.path();
            PartitionSummary {
                number: read_parsed(pdir.join("partition")),
                start_bytes: read_sectors(pdir.join("start")),
                size_bytes: read_sectors(pdir.join("size")),
                mounts: mounts_for(&pdir, &pname, mounts),
                name: pname,
            }
        })
        .collect();
    partitions.sort_by_key(|p| (p.number, natural_key(&p.name)));

    BlockDeviceSummary {
        name: name.to_string(),
        generic,
        controller,
        transport: read_text(device.join("transport")),
        vendor: read_text(device.join("vendor")),
        model: read_text(device.join("model")),
        serial,
        firmware,
        nsid,
        size_bytes: read_sectors(dir.join("size")),
        logical_block_size: read_parsed(queue.join("logical_block_size")),
        physical_block_size: read_parsed(queue.join("physical_block_size")),
        metadata_bytes: read_parsed(dir.join("metadata_bytes")),
        rotational: read_parsed::<u8>(queue.join("rotational")).map(|v| v != 0),
        scheduler: read_text(queue.join("scheduler")).and_then(|s| active_scheduler(&s)),
        nr_requests: read_parsed(queue.join("nr_requests")),
        max_sectors_kb: read_parsed(queue.join("max_sectors_kb")),
        partitions,
        mounts: dev_mounts,
    }
}

/// The generic node of an NVMe namespace block device: `nvme<X>n<Y>` has
/// `ng<X>n<Y>` (the kernel numbers both from the same controller or subsystem
/// instance and namespace head instance).
fn nvme_generic_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix("nvme")?;
    let (ctrl, ns) = rest.split_once('n')?;
    if ctrl.is_empty()
        || ns.is_empty()
        || !(ctrl.chars().chain(ns.chars())).all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(format!("ng{ctrl}n{ns}"))
}

/// The active entry of a `queue/scheduler` file, `mq-deadline kyber [none]`.
/// A device with no scheduler choice reads `none` with no brackets.
fn active_scheduler(raw: &str) -> Option<String> {
    if let Some(start) = raw.find('[') {
        let end = raw[start..].find(']')? + start;
        let s = raw[start + 1..end].trim();
        return (!s.is_empty()).then(|| s.to_string());
    }
    let mut words = raw.split_whitespace();
    match (words.next(), words.next()) {
        (Some(only), None) => Some(only.to_string()),
        _ => None,
    }
}

/// The serial number in a SCSI Unit Serial Number VPD page (0x80): a 4-byte
/// header (page code in byte 1, big-endian length in bytes 2-3), then ASCII.
fn read_vpd_serial(path: &Path) -> Option<String> {
    let raw = fs::read(path).ok()?;
    if raw.len() < 4 || raw[1] != 0x80 {
        return None;
    }
    let len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
    let body = raw.get(4..4 + len).unwrap_or(&raw[4..]);
    let text = String::from_utf8_lossy(body);
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    (!text.is_empty()).then(|| text.to_string())
}

fn first_entry(dir: &Path) -> Option<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names.into_iter().next()
}

/// A trimmed, non-empty file's text; `None` when unreadable or blank.
fn read_text(path: impl AsRef<Path>) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let s = raw.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn read_parsed<T: std::str::FromStr>(path: impl AsRef<Path>) -> Option<T> {
    read_text(path)?.parse().ok()
}

fn read_sectors(path: impl AsRef<Path>) -> Option<u64> {
    read_parsed::<u64>(path)?.checked_mul(SYSFS_SECTOR_BYTES)
}

/// Sort key that orders `nvme2n1` before `nvme10n1` and `sda` before `sdb`.
fn natural_key(s: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut digits = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            if !digits.is_empty() {
                out.push((
                    std::mem::take(&mut text),
                    digits.parse().unwrap_or(u64::MAX),
                ));
                digits.clear();
            }
            text.push(c);
        }
    }
    out.push((text, digits.parse().unwrap_or(0)));
    out
}

/// One line of a mountinfo file, the parts used here.
#[derive(Debug)]
struct Mount {
    dev: String,
    mountpoint: String,
    fstype: String,
    source: String,
}

/// Parse `/proc/<pid>/mountinfo` (`proc(5)`):
/// `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue`.
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (pre, post) = line.split_once(" - ")?;
            let pre: Vec<&str> = pre.split_whitespace().collect();
            let mut post = post.split_whitespace();
            Some(Mount {
                dev: pre.get(2)?.to_string(),
                mountpoint: unescape_octal(pre.get(4)?),
                fstype: post.next()?.to_string(),
                source: unescape_octal(post.next().unwrap_or("")),
            })
        })
        .collect()
}

/// mountinfo escapes space, tab, newline and backslash as `\ooo`.
fn unescape_octal(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 4 <= bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct
                .iter()
                .all(|b| (b'0'..=b'3').contains(&oct[0]) && (b'0'..=b'7').contains(b))
            {
                out.push((oct[0] - b'0') * 64 + (oct[1] - b'0') * 8 + (oct[2] - b'0'));
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mounts of the block device in `dir`, matched by its `dev` number
/// (`major:minor`) or, for a filesystem that reports an anonymous device
/// number (btrfs), by the mount source naming it (`/dev/<name>`, or
/// `/dev/mapper/<dm name>` for a device-mapper device).
fn mounts_for(dir: &Path, name: &str, mounts: &[Mount]) -> Vec<MountSummary> {
    if mounts.is_empty() {
        return Vec::new();
    }
    let dev = read_text(dir.join("dev"));
    let mut sources = vec![format!("/dev/{name}")];
    if let Some(dm) = read_text(dir.join("dm/name")) {
        sources.push(format!("/dev/mapper/{dm}"));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    mounts
        .iter()
        .filter(|m| dev.as_deref() == Some(m.dev.as_str()) || sources.contains(&m.source))
        .filter(|m| seen.insert(m.mountpoint.as_str()))
        .map(|m| MountSummary {
            mountpoint: m.mountpoint.clone(),
            fstype: (!m.fstype.is_empty()).then(|| m.fstype.clone()),
        })
        .collect()
}

#[cfg(test)]
mod tests;
