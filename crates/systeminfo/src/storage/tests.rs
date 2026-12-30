//! Fixture sysfs trees for the storage inventory.
//!
//! The layouts follow `Documentation/ABI/stable/sysfs-block`,
//! `Documentation/ABI/testing/sysfs-class-nvme` (where present), the NVMe and
//! SCSI drivers' attribute lists, and `proc(5)` for mountinfo. They were
//! written from that documentation, not captured from a host, and every model,
//! serial and firmware string is made up.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::*;

/// A sysfs tree under construction in a temporary directory.
struct Sysfs {
    dir: tempfile::TempDir,
}

impl Sysfs {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    /// Write `contents` (with the trailing newline sysfs adds) at `rel`.
    fn file(&self, rel: &str, contents: &str) -> &Self {
        self.bytes(rel, format!("{contents}\n").as_bytes())
    }

    fn bytes(&self, rel: &str, contents: &[u8]) -> &Self {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        self
    }

    fn dir(&self, rel: &str) -> &Self {
        fs::create_dir_all(self.root().join(rel)).unwrap();
        self
    }

    /// A symlink at `rel` pointing at `target` (relative to `rel`'s parent,
    /// as sysfs links are).
    fn link(&self, rel: &str, target: &str) -> &Self {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(target, path).unwrap();
        self
    }

    /// `class/block/<name>` linked to the device directory `devices/<path>`,
    /// as on a host.
    fn block(&self, name: &str, path: &str) -> PathBuf {
        let depth = "../../";
        self.dir(&format!("devices/{path}"));
        self.link(
            &format!("class/block/{name}"),
            &format!("{depth}devices/{path}"),
        );
        PathBuf::from(format!("devices/{path}"))
    }

    fn collect(&self, mountinfo: Option<&str>) -> Vec<BlockDeviceSummary> {
        collect(self.root(), mountinfo)
    }
}

fn rel(p: &Path, leaf: &str) -> String {
    format!("{}/{leaf}", p.display())
}

/// A PCIe NVMe controller `nvme0` with namespace 1, `nvme0n1`, in two
/// partitions. Returns the tree.
fn nvme_with_partitions() -> Sysfs {
    let s = Sysfs::new();
    let ctrl = "devices/pci0000:00/0000:00:01.0/0000:01:00.0/nvme/nvme0";
    s.file(
        &format!("{ctrl}/model"),
        "Example NVMe SSD 1TB                    ",
    )
    .file(&format!("{ctrl}/serial"), "EXAMPLESERIAL0001   ")
    .file(&format!("{ctrl}/firmware_rev"), "1.0.0   ")
    .file(&format!("{ctrl}/transport"), "pcie");
    let ns = s.block(
        "nvme0n1",
        "pci0000:00/0000:00:01.0/0000:01:00.0/nvme/nvme0/nvme0n1",
    );
    s.link(&rel(&ns, "device"), "../../nvme0")
        .file(&rel(&ns, "dev"), "259:0")
        .file(&rel(&ns, "nsid"), "1")
        .file(&rel(&ns, "size"), "1953525168")
        .file(&rel(&ns, "queue/logical_block_size"), "512")
        .file(&rel(&ns, "queue/physical_block_size"), "512")
        .file(&rel(&ns, "queue/rotational"), "0")
        .file(&rel(&ns, "queue/scheduler"), "[none] mq-deadline")
        .file(&rel(&ns, "queue/nr_requests"), "1023")
        .file(&rel(&ns, "queue/max_sectors_kb"), "128")
        .dir("class/nvme-generic/ng0n1");
    for (n, start, size, dev) in [
        (1, 2048, 1048576, "259:1"),
        (2, 1050624, 1952474511, "259:2"),
    ] {
        let p = format!("nvme0n1p{n}");
        let pdir = ns.join(&p);
        s.file(&rel(&pdir, "partition"), &n.to_string())
            .file(&rel(&pdir, "start"), &start.to_string())
            .file(&rel(&pdir, "size"), &size.to_string())
            .file(&rel(&pdir, "dev"), dev)
            .link(
                &format!("class/block/{p}"),
                &format!("../../{}", pdir.display()),
            );
    }
    s
}

const NVME_MOUNTINFO: &str = "\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
30 22 259:1 / /boot/efi rw,relatime shared:10 - vfat /dev/nvme0n1p1 rw,fmask=0077
31 22 259:2 /srv /srv/data\\040dir rw,relatime shared:11 - ext4 /dev/nvme0n1p2 rw
40 22 0:5 / /dev rw,nosuid shared:2 - devtmpfs udev rw
";

#[test]
fn an_nvme_namespace_records_what_nvme_list_shows() {
    let s = nvme_with_partitions();
    let devices = s.collect(Some(NVME_MOUNTINFO));
    assert_eq!(devices.len(), 1, "partitions are not devices: {devices:?}");
    let d = &devices[0];
    assert_eq!(d.name, "nvme0n1");
    assert_eq!(d.generic.as_deref(), Some("ng0n1"));
    assert_eq!(d.controller.as_deref(), Some("nvme0"));
    assert_eq!(d.transport.as_deref(), Some("pcie"));
    assert_eq!(d.model.as_deref(), Some("Example NVMe SSD 1TB"));
    assert_eq!(d.serial.as_deref(), Some("EXAMPLESERIAL0001"));
    assert_eq!(d.firmware.as_deref(), Some("1.0.0"));
    assert_eq!(d.nsid, Some(1));
    assert_eq!(d.size_bytes, Some(1953525168 * 512));
    assert_eq!(d.logical_block_size, Some(512));
    assert_eq!(d.physical_block_size, Some(512));
    assert_eq!(d.rotational, Some(false));
    assert_eq!(d.scheduler.as_deref(), Some("none"));
    assert_eq!(d.nr_requests, Some(1023));
    assert_eq!(d.max_sectors_kb, Some(128));
    assert_eq!(d.vendor, None, "an NVMe controller has no SCSI vendor");
    assert_eq!(
        d.metadata_bytes, None,
        "no metadata_bytes attribute in sysfs: absent, not 0"
    );
    assert!(d.mounts.is_empty(), "the whole namespace is not mounted");
}

#[test]
fn partitions_carry_their_sizes_and_mounts() {
    let s = nvme_with_partitions();
    let d = &s.collect(Some(NVME_MOUNTINFO))[0];
    let names: Vec<_> = d.partitions.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["nvme0n1p1", "nvme0n1p2"]);

    let p1 = &d.partitions[0];
    assert_eq!(p1.number, Some(1));
    assert_eq!(p1.start_bytes, Some(2048 * 512));
    assert_eq!(p1.size_bytes, Some(1048576 * 512));
    assert_eq!(
        p1.mounts,
        [MountSummary {
            mountpoint: "/boot/efi".into(),
            fstype: Some("vfat".into())
        }]
    );

    let p2 = &d.partitions[1];
    assert_eq!(p2.size_bytes, Some(1952474511 * 512));
    let points: Vec<_> = p2.mounts.iter().map(|m| m.mountpoint.as_str()).collect();
    assert_eq!(
        points,
        ["/", "/srv/data dir"],
        "a bind mount is listed too, and \\040 decodes to a space"
    );
}

#[test]
fn without_mountinfo_no_mounts_are_recorded() {
    let s = nvme_with_partitions();
    let d = &s.collect(None)[0];
    assert!(d.partitions.iter().all(|p| p.mounts.is_empty()));
}

/// A 4K-native namespace: sysfs `size` is still in 512-byte sectors, so the
/// capacity is `size * 512`, not `size * logical_block_size`.
#[test]
fn a_4k_native_device_counts_size_in_512_byte_sectors() {
    let s = Sysfs::new();
    let ns = s.block(
        "nvme1n1",
        "pci0000:00/0000:00:02.0/0000:02:00.0/nvme/nvme1/nvme1n1",
    );
    // A 4 TB (4000787030016-byte) namespace formatted with 4096-byte LBAs:
    // 976754646 LBAs, which sysfs reports as 7814037168 sectors of 512.
    s.file(&rel(&ns, "size"), "7814037168")
        .file(&rel(&ns, "nsid"), "1")
        .file(&rel(&ns, "metadata_bytes"), "8")
        .file(&rel(&ns, "queue/logical_block_size"), "4096")
        .file(&rel(&ns, "queue/physical_block_size"), "4096");
    let d = &s.collect(None)[0];
    assert_eq!(d.size_bytes, Some(4_000_787_030_016));
    assert_ne!(d.size_bytes, Some(7_814_037_168 * 4096));
    assert_eq!(d.logical_block_size, Some(4096));
    assert_eq!(
        d.metadata_bytes,
        Some(8),
        "recorded when the kernel exposes it"
    );
    assert_eq!(
        d.generic, None,
        "no ng1n1 under class/nvme-generic, so no generic node is claimed"
    );
}

#[test]
fn a_sata_disk_reads_scsi_identity_and_vpd_serial() {
    let s = Sysfs::new();
    let host = "devices/pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0";
    s.file(&format!("{host}/vendor"), "ATA     ")
        .file(&format!("{host}/model"), "Example HDD 8TB ")
        .file(&format!("{host}/rev"), "A1B2")
        .dir(&format!("{host}/scsi_generic/sg0"));
    // Unit Serial Number VPD page: 00 80 <len> then the serial, space padded.
    let serial = b"    EXAMPLE-HDD-0001";
    let mut page = vec![0x00, 0x80, 0x00, serial.len() as u8];
    page.extend_from_slice(serial);
    s.bytes(&format!("{host}/vpd_pg80"), &page);

    let disk = s.block(
        "sda",
        "pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0/block/sda",
    );
    s.link(&rel(&disk, "device"), "../../../0:0:0:0")
        .file(&rel(&disk, "size"), "15628053168")
        .file(&rel(&disk, "queue/logical_block_size"), "512")
        .file(&rel(&disk, "queue/physical_block_size"), "4096")
        .file(&rel(&disk, "queue/rotational"), "1")
        .file(
            &rel(&disk, "queue/scheduler"),
            "mq-deadline kyber [bfq] none",
        );

    let d = &s.collect(None)[0];
    assert_eq!(d.name, "sda");
    assert_eq!(d.controller.as_deref(), Some("0:0:0:0"));
    assert_eq!(d.generic.as_deref(), Some("sg0"));
    assert_eq!(d.vendor.as_deref(), Some("ATA"));
    assert_eq!(d.model.as_deref(), Some("Example HDD 8TB"));
    assert_eq!(d.firmware.as_deref(), Some("A1B2"));
    assert_eq!(d.serial.as_deref(), Some("EXAMPLE-HDD-0001"));
    assert_eq!(d.nsid, None);
    assert_eq!(d.size_bytes, Some(15628053168 * 512));
    assert_eq!(d.physical_block_size, Some(4096));
    assert_eq!(d.rotational, Some(true));
    assert_eq!(d.scheduler.as_deref(), Some("bfq"));
}

/// A device that exposes almost nothing: every unreadable field is absent,
/// never zero or empty, and absent from the JSON too.
#[test]
fn a_device_with_fields_missing_leaves_them_absent() {
    let s = Sysfs::new();
    let d = s.block("vdb", "pci0000:00/0000:00:05.0/virtio2/block/vdb");
    s.file(&rel(&d, "size"), "2097152")
        // Present but blank, as a virtio disk without a serial reads.
        .file(&rel(&d, "serial"), "")
        // Unparseable values are absent too.
        .file(&rel(&d, "queue/nr_requests"), "lots")
        .file(&rel(&d, "queue/scheduler"), "");
    let d = &s.collect(None)[0];
    assert_eq!(d.size_bytes, Some(2097152 * 512));
    assert_eq!(d.serial, None);
    assert_eq!(d.nr_requests, None);
    assert_eq!(d.scheduler, None);
    assert_eq!(d.controller, None);
    assert_eq!(d.logical_block_size, None);
    assert_eq!(d.rotational, None);

    let json = serde_json::to_value(d).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"name": "vdb", "size_bytes": 1073741824u64}),
        "absent fields are left out of the recorded JSON"
    );
}

#[test]
fn a_virtio_serial_on_the_disk_is_read() {
    let s = Sysfs::new();
    let d = s.block("vda", "pci0000:00/0000:00:04.0/virtio1/block/vda");
    s.file(&rel(&d, "serial"), "example-vol-1");
    assert_eq!(s.collect(None)[0].serial.as_deref(), Some("example-vol-1"));
}

#[test]
fn loop_ram_and_zram_devices_are_left_out() {
    let s = Sysfs::new();
    for name in ["loop0", "loop12", "ram0", "zram0"] {
        let d = s.block(name, &format!("virtual/block/{name}"));
        s.file(&rel(&d, "size"), "0");
    }
    let dm = s.block("dm-0", "virtual/block/dm-0");
    s.file(&rel(&dm, "size"), "8");
    let names: Vec<_> = s.collect(None).into_iter().map(|d| d.name).collect();
    assert_eq!(names, ["dm-0"]);
}

/// btrfs reports an anonymous device number in mountinfo, so the mount is
/// matched by its source: `/dev/mapper/<name>` for a device-mapper device.
#[test]
fn a_mount_is_matched_by_source_when_the_device_number_is_anonymous() {
    let s = Sysfs::new();
    let dm = s.block("dm-0", "virtual/block/dm-0");
    s.file(&rel(&dm, "dev"), "253:0")
        .file(&rel(&dm, "dm/name"), "vg0-data")
        .file(&rel(&dm, "size"), "8");
    let mountinfo =
        "50 1 0:45 / /data rw,relatime shared:5 - btrfs /dev/mapper/vg0-data rw,space_cache=v2\n";
    let d = &s.collect(Some(mountinfo))[0];
    assert_eq!(
        d.mounts,
        [MountSummary {
            mountpoint: "/data".into(),
            fstype: Some("btrfs".into())
        }]
    );
}

#[test]
fn devices_sort_in_natural_order() {
    let s = Sysfs::new();
    for name in ["nvme10n1", "sdb", "nvme2n1", "sda"] {
        s.block(name, &format!("virtual/block/{name}"));
    }
    let names: Vec<_> = s.collect(None).into_iter().map(|d| d.name).collect();
    assert_eq!(names, ["nvme2n1", "nvme10n1", "sda", "sdb"]);
}

#[test]
fn no_class_block_directory_is_an_empty_inventory() {
    let s = Sysfs::new();
    assert!(s.collect(None).is_empty());
}

#[test]
fn the_active_scheduler_is_the_bracketed_one() {
    assert_eq!(
        active_scheduler("[mq-deadline] none").as_deref(),
        Some("mq-deadline")
    );
    assert_eq!(active_scheduler("none").as_deref(), Some("none"));
    assert_eq!(active_scheduler("mq-deadline none"), None);
    assert_eq!(active_scheduler("[] none"), None);
}

#[test]
fn nvme_generic_names_follow_the_namespace_name() {
    assert_eq!(nvme_generic_name("nvme0n1").as_deref(), Some("ng0n1"));
    assert_eq!(nvme_generic_name("nvme12n3").as_deref(), Some("ng12n3"));
    assert_eq!(nvme_generic_name("nvme0c0n1"), None);
    assert_eq!(nvme_generic_name("sda"), None);
}
