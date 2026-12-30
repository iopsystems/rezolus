//! Block device inventory read from sysfs: what `nvme list` shows except
//! namespace usage, and the disks, partitions and mounts `lsblk` shows.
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// sysfs reports `size` in 512-byte sectors whatever the device's logical
/// block size is (`part_size_show` in the kernel's `block/genhd.c` prints
/// `bdev_nr_sectors`, for a disk and a partition alike), so a 4K-native
/// device's size is still `size * 512`.
const SYSFS_SECTOR_BYTES: u64 = 512;

/// Name prefixes of virtual block devices left out of the inventory: loop
/// devices, the `brd` RAM disks and zram swap. None of them is storage
/// hardware, and a host can carry dozens of idle loop devices.
const EXCLUDED_PREFIXES: &[&str] = &["loop", "ram", "zram"];

/// The most mounts recorded for one device or partition. A container host can
/// mount one filesystem hundreds of times; past this many the rest are
/// counted in `mounts_omitted` instead.
pub const MAX_MOUNTS: usize = 16;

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
    /// SCSI vendor string (`ATA` for a SATA disk behind libata). Read only
    /// for a SCSI device: other buses' `vendor` attributes are bus ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// Model: NVMe and SCSI `model`, an MMC card's product `name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Serial number: the NVMe controller's, a virtio disk's, or a SCSI
    /// disk's unit serial number (VPD page 0x80).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    /// Firmware revision (`firmware_rev` on NVMe, `rev` on SCSI, `fwrev` on
    /// MMC).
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
    /// A device-mapper device's name (`dm/name`), e.g. `vg0-data` for LVM or
    /// `luks-<uuid>` for dm-crypt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dm_name: Option<String>,
    /// The devices a device-mapper or md device is built on: the entries of
    /// its sysfs `slaves/` directory (`nvme0n1p3`, `sda`, `dm-1`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slaves: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<PartitionSummary>,
    /// Mounts of the whole device (a filesystem with no partition table), at
    /// most [`MAX_MOUNTS`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountSummary>,
    /// How many further mounts were left out of `mounts`; absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounts_omitted: Option<u64>,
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
    /// At most [`MAX_MOUNTS`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<MountSummary>,
    /// How many further mounts were left out of `mounts`; absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounts_omitted: Option<u64>,
}

/// Where a block device or partition is mounted, as the recording process's
/// mount namespace sees it. Only mounts of the filesystem's root are listed
/// (mountinfo's root field `/`), so a bind mount of a subdirectory is not;
/// on btrfs, whose subvolume mounts have another root, every mount is.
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
/// Loop, RAM-disk and zram devices are left out ([`EXCLUDED_PREFIXES`]), and
/// so are hidden devices (`hidden` reads 1): the per-path disks of a native
/// NVMe multipath namespace, `nvme<S>c<C>n<N>`, as `lsblk` does;
/// the namespace head is recorded.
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
        if read_parsed::<u8>(dir.join("hidden")) == Some(1) {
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

    // `vendor`, `model` and `rev` mean the SCSI identity only on a SCSI
    // device (which has `scsi_level`): a virtio device's `vendor` is the
    // virtio vendor id, an eMMC card's `rev` its EXT_CSD revision.
    let is_scsi = device.join("scsi_level").exists();
    let is_mmc = name.starts_with("mmcblk");

    let generic = if is_nvme {
        nvme_generic_name(name).filter(|ng| sysfs_root.join("class/nvme-generic").join(ng).exists())
    } else if is_scsi {
        first_entry(&device.join("scsi_generic"))
    } else {
        None
    };

    let serial = read_text(device.join("serial"))
        .or_else(|| read_text(dir.join("serial")))
        .or_else(|| read_vpd_serial(&device.join("vpd_pg80")));

    let (vendor, model, firmware) = if is_nvme {
        (
            None,
            read_text(device.join("model")),
            read_text(device.join("firmware_rev")),
        )
    } else if is_scsi {
        (
            read_text(device.join("vendor")),
            read_text(device.join("model")),
            read_text(device.join("rev")),
        )
    } else if is_mmc {
        (
            None,
            read_text(device.join("name")),
            read_text(device.join("fwrev")),
        )
    } else {
        (None, None, None)
    };

    let (dev_mounts, dev_omitted) = mounts_for(dir, name, mounts);

    let mut slaves: Vec<String> = fs::read_dir(dir.join("slaves"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    slaves.sort_by_key(|n| natural_key(n));

    let mut partitions: Vec<PartitionSummary> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("partition").exists())
        .map(|e| {
            let pname = e.file_name().to_string_lossy().to_string();
            let pdir = e.path();
            let (mounts, mounts_omitted) = mounts_for(&pdir, &pname, mounts);
            PartitionSummary {
                number: read_parsed(pdir.join("partition")),
                start_bytes: read_sectors(pdir.join("start")),
                size_bytes: read_sectors(pdir.join("size")),
                mounts,
                mounts_omitted,
                name: pname,
            }
        })
        .collect();
    partitions.sort_by_key(|p| (p.number, natural_key(&p.name)));

    BlockDeviceSummary {
        name: name.to_string(),
        generic,
        controller,
        transport: if is_nvme {
            read_text(device.join("transport"))
        } else {
            None
        },
        vendor,
        model,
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
        dm_name: read_text(dir.join("dm/name")),
        slaves,
        partitions,
        mounts: dev_mounts,
        mounts_omitted: dev_omitted,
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
    /// The root of the mount within its filesystem: `/` for a mount of the
    /// whole filesystem, a subdirectory for a bind mount.
    root: String,
    mountpoint: String,
    fstype: String,
    source: String,
}

/// Parse `/proc/<pid>/mountinfo` (`proc(5)`):
/// `36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 - ext3 /dev/root rw,errors=continue`.
///
/// Fields are separated by the ASCII space only: the kernel escapes space,
/// tab, newline and backslash in paths, and leaves every other byte as is.
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (pre, post) = line.split_once(" - ")?;
            let pre: Vec<&str> = pre.split(' ').filter(|f| !f.is_empty()).collect();
            let mut post = post.split(' ').filter(|f| !f.is_empty());
            Some(Mount {
                dev: pre.get(2)?.to_string(),
                root: unescape_octal(pre.get(3)?),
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
///
/// Only mounts of the filesystem's root are kept, or every mount on btrfs
/// (see [`MountSummary`]). They are sorted with `/` first and then by mount
/// point, and cut at [`MAX_MOUNTS`]; the second value counts the rest, `None`
/// when there are none.
fn mounts_for(dir: &Path, name: &str, mounts: &[Mount]) -> (Vec<MountSummary>, Option<u64>) {
    if mounts.is_empty() {
        return (Vec::new(), None);
    }
    let dev = read_text(dir.join("dev"));
    let mut sources = vec![format!("/dev/{name}")];
    if let Some(dm) = read_text(dir.join("dm/name")) {
        sources.push(format!("/dev/mapper/{dm}"));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut matched: Vec<MountSummary> = mounts
        .iter()
        .filter(|m| dev.as_deref() == Some(m.dev.as_str()) || sources.contains(&m.source))
        .filter(|m| m.root == "/" || m.fstype == "btrfs")
        .filter(|m| seen.insert(m.mountpoint.as_str()))
        .map(|m| MountSummary {
            mountpoint: m.mountpoint.clone(),
            fstype: (!m.fstype.is_empty()).then(|| m.fstype.clone()),
        })
        .collect();
    matched.sort_by(|a, b| {
        (a.mountpoint != "/", &a.mountpoint).cmp(&(b.mountpoint != "/", &b.mountpoint))
    });
    let omitted = matched.len().saturating_sub(MAX_MOUNTS);
    matched.truncate(MAX_MOUNTS);
    (matched, (omitted > 0).then_some(omitted as u64))
}

/// Why [`run_limited`] returned no result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limited {
    /// The work did not finish within the limit. It goes on running on its
    /// own thread, and `busy` stays set until it returns.
    TimedOut,
    /// An earlier call's work was still running when the limit ran out, so
    /// this call started none.
    Busy,
    /// No thread could be started.
    NoThread,
    /// The work panicked.
    Panicked,
}

/// Run `work` on a thread of its own and wait at most `limit` for its result.
///
/// Reading sysfs can wait on a stuck device (a virtio disk's `serial` sends
/// the device a request that has no timeout), and a thread blocked in the
/// kernel cannot be cancelled. So the work is left running past the limit,
/// and `busy` keeps a second call from starting another: while it is set, a
/// call waits for it within the same `limit`, then returns
/// [`Limited::Busy`], and at most one thread per `busy` flag is ever stuck.
/// The whole call takes at most about `limit`. `busy` is cleared when `work` returns or
/// panics.
pub fn run_limited<T, F>(busy: &'static AtomicBool, limit: Duration, work: F) -> Result<T, Limited>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    // A read already running is usually another request's and ends in
    // milliseconds, so wait for it rather than answer without a result.
    let deadline = Instant::now() + limit;
    while busy.swap(true, Ordering::AcqRel) {
        if Instant::now() >= deadline {
            return Err(Limited::Busy);
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    /// Clears the flag when the work returns or unwinds.
    struct Clear(&'static AtomicBool);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("systeminfo-storage".into())
        .spawn(move || {
            let clear = Clear(busy);
            let result = work();
            // Cleared before the result is sent, so a caller that has the
            // result can start the next run at once.
            drop(clear);
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        busy.store(false, Ordering::Release);
        return Err(Limited::NoThread);
    }
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => Limited::TimedOut,
            mpsc::RecvTimeoutError::Disconnected => Limited::Panicked,
        })
}

/// How long [`collect_limited`] waits for the block device inventory.
pub const COLLECT_LIMIT: Duration = Duration::from_secs(1);

/// The host's block device inventory ([`collect`] over `/sys` and
/// `/proc/self/mountinfo`), or none when it took longer than
/// [`COLLECT_LIMIT`] (an earlier read still running counts against it);
/// that is logged as a warning, so a missing inventory is not read as a host without disks.
/// The rest of the system summary does not wait on a stuck device.
pub fn collect_limited() -> Vec<BlockDeviceSummary> {
    static BUSY: AtomicBool = AtomicBool::new(false);
    let work = || {
        // Read as bytes: one mount path that is not UTF-8 would make
        // `read_to_string` fail and lose every mount.
        let mountinfo = fs::read("/proc/self/mountinfo")
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        collect(Path::new("/sys"), mountinfo.as_deref())
    };
    match run_limited(&BUSY, COLLECT_LIMIT, work) {
        Ok(devices) => devices,
        Err(Limited::TimedOut) => {
            warn!(
                "block device inventory took longer than {COLLECT_LIMIT:?}; \
                 the system summary leaves out storage"
            );
            Vec::new()
        }
        Err(Limited::Busy) => {
            warn!(
                "an earlier block device inventory was still running after \
                 {COLLECT_LIMIT:?}; the system summary leaves out storage"
            );
            Vec::new()
        }
        Err(Limited::NoThread) => {
            warn!(
                "no thread for the block device inventory; the system summary leaves out storage"
            );
            Vec::new()
        }
        Err(Limited::Panicked) => {
            warn!("the block device inventory panicked; the system summary leaves out storage");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests;
