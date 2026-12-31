//! Fixture sysfs trees for the storage inventory.
//!
//! The layouts follow `Documentation/ABI/stable/sysfs-block`, the attribute
//! lists in the kernel's NVMe (`drivers/nvme/host/sysfs.c`), SCSI
//! (`drivers/scsi/scsi_sysfs.c`), MMC (`drivers/mmc/core/mmc.c`) and
//! device-mapper sources, and `proc(5)` for mountinfo. They were written from
//! those sources, not captured from a host, and every model, serial and
//! firmware string is made up.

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
31 22 259:2 /srv /srv/bound rw,relatime shared:11 - ext4 /dev/nvme0n1p2 rw
32 22 259:2 / /srv/data\\040dir\\134x rw,relatime shared:12 - ext4 /dev/nvme0n1p2 rw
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
        ["/", "/srv/data dir\\x"],
        "the bind mount of /srv is left out; \\040 decodes to a space and \\134 to a backslash"
    );
    assert_eq!(p2.mounts_omitted, None);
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
    s.file(&format!("{host}/scsi_level"), "8")
        .file(&format!("{host}/vendor"), "ATA     ")
        .file(&format!("{host}/model"), "Example HDD 8TB ")
        .file(&format!("{host}/rev"), "A1B2")
        .file(&format!("{host}/transport"), "sata")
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
    assert_eq!(
        d.logical_block_size,
        Some(512),
        "a 512e disk: 512-byte logical blocks on 4096-byte physical ones"
    );
    assert_eq!(d.physical_block_size, Some(4096));
    assert_eq!(d.rotational, Some(true));
    assert_eq!(d.transport, None, "transport is read on NVMe only");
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

/// A virtio disk: the serial is on the disk, and the virtio device's
/// `vendor` (the virtio vendor id) and `device` attributes are not a drive
/// identity.
#[test]
fn a_virtio_disk_reads_its_serial_and_no_bus_ids() {
    let s = Sysfs::new();
    let virtio = "devices/pci0000:00/0000:00:04.0/virtio1";
    s.file(&format!("{virtio}/vendor"), "0x1af4")
        .file(&format!("{virtio}/device"), "0x0002")
        // Not an NVMe transport; read on NVMe only.
        .file(&format!("{virtio}/transport"), "virtio");
    let d = s.block("vda", "pci0000:00/0000:00:04.0/virtio1/block/vda");
    s.link(&rel(&d, "device"), "../../../virtio1")
        .file(&rel(&d, "serial"), "example-vol-1");
    let d = &s.collect(None)[0];
    assert_eq!(d.serial.as_deref(), Some("example-vol-1"));
    assert_eq!(d.controller.as_deref(), Some("virtio1"));
    assert_eq!(d.vendor, None, "0x1af4 is the virtio vendor id");
    assert_eq!(d.model, None);
    assert_eq!(d.firmware, None);
    assert_eq!(d.generic, None);
    assert_eq!(d.transport, None);
}

/// An eMMC card: the model is the card's product `name` and the firmware its
/// `fwrev`; `rev` is the EXT_CSD revision and is not read.
#[test]
fn an_emmc_card_reads_name_and_fwrev() {
    let s = Sysfs::new();
    let card = "devices/platform/soc/fe320000.mmc/mmc_host/mmc0/mmc0:0001";
    s.file(&format!("{card}/type"), "MMC")
        .file(&format!("{card}/name"), "EX32G")
        .file(&format!("{card}/fwrev"), "0x2")
        .file(&format!("{card}/rev"), "0x8")
        .file(&format!("{card}/serial"), "0x00000001");
    let d = s.block(
        "mmcblk0",
        "platform/soc/fe320000.mmc/mmc_host/mmc0/mmc0:0001/block/mmcblk0",
    );
    s.link(&rel(&d, "device"), "../../../mmc0:0001")
        .file(&rel(&d, "size"), "61071360");
    let d = &s.collect(None)[0];
    assert_eq!(d.model.as_deref(), Some("EX32G"));
    assert_eq!(d.firmware.as_deref(), Some("0x2"));
    assert_eq!(d.serial.as_deref(), Some("0x00000001"));
    assert_eq!(d.vendor, None);
    assert_eq!(d.controller.as_deref(), Some("mmc0:0001"));
}

/// Native NVMe multipath: the namespace head `nvme0n1` hangs off the
/// subsystem, and each path is a hidden disk `nvme0c<C>n1` that is listed in
/// /sys/class/block too. Only the head is recorded.
#[test]
fn hidden_multipath_paths_are_left_out() {
    let s = Sysfs::new();
    let head = s.block("nvme0n1", "virtual/nvme-subsystem/nvme-subsys0/nvme0n1");
    s.file(&rel(&head, "nsid"), "1")
        .file(&rel(&head, "hidden"), "0")
        .file(&rel(&head, "size"), "8");
    for c in 0..2 {
        let ctrl = format!("devices/pci0000:00/0000:00:0{c}.0/nvme/nvme{c}");
        s.file(&format!("{ctrl}/transport"), "pcie");
        let p = s.block(
            &format!("nvme0c{c}n1"),
            &format!("pci0000:00/0000:00:0{c}.0/nvme/nvme{c}/nvme0c{c}n1"),
        );
        s.link(&rel(&p, "device"), &format!("../../nvme{c}"))
            .file(&rel(&p, "nsid"), "1")
            .file(&rel(&p, "hidden"), "1")
            .file(&rel(&p, "size"), "8");
    }
    let devices = s.collect(None);
    let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["nvme0n1"]);
    assert_eq!(
        devices[0].transport, None,
        "the head's transport is not taken from a path"
    );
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

/// LVM and dm-crypt devices record their device-mapper name and the devices
/// under them, and so does md, so `dm-0` can be traced to a drive.
#[test]
fn dm_and_md_devices_record_their_names_and_slaves() {
    let s = Sysfs::new();
    let dm = s.block("dm-0", "virtual/block/dm-0");
    s.file(&rel(&dm, "dm/name"), "vg0-data")
        .dir(&rel(&dm, "slaves/nvme0n1p3"))
        .dir(&rel(&dm, "slaves/nvme1n1p3"));
    let md = s.block("md0", "virtual/block/md0");
    s.dir(&rel(&md, "slaves/sdb1"))
        .dir(&rel(&md, "slaves/sda1"));
    let devices = s.collect(None);
    assert_eq!(devices[0].name, "dm-0");
    assert_eq!(devices[0].dm_name.as_deref(), Some("vg0-data"));
    assert_eq!(devices[0].slaves, ["nvme0n1p3", "nvme1n1p3"]);
    assert_eq!(devices[1].name, "md0");
    assert_eq!(devices[1].dm_name, None);
    assert_eq!(devices[1].slaves, ["sda1", "sdb1"]);
}

/// A disk with one partition `sda1` (dev `8:1`), for the mount tests.
fn sata_with_partition() -> Sysfs {
    let s = Sysfs::new();
    let disk = s.block("sda", "virtual/block/sda");
    s.file(&rel(&disk, "dev"), "8:0");
    let p = disk.join("sda1");
    s.file(&rel(&p, "partition"), "1")
        .file(&rel(&p, "dev"), "8:1")
        .link("class/block/sda1", &format!("../../{}", p.display()));
    s
}

fn partition_mounts(s: &Sysfs, mountinfo: &str) -> PartitionSummary {
    s.collect(Some(mountinfo))[0].partitions[0].clone()
}

/// The root filesystem's source is often `/dev/root`, which names no device:
/// the mount is matched by its device number.
#[test]
fn a_dev_root_mount_is_matched_by_number() {
    let s = sata_with_partition();
    let p = partition_mounts(&s, "22 1 8:1 / / rw - ext4 /dev/root rw\n");
    assert_eq!(p.mounts.len(), 1, "{p:?}");
    assert_eq!(p.mounts[0].mountpoint, "/");
}

/// An anonymous device number (`0:<n>`) is matched by the source naming
/// the partition.
#[test]
fn an_anonymous_device_number_is_matched_by_source() {
    let s = sata_with_partition();
    let p = partition_mounts(&s, "50 1 0:45 / /data rw - btrfs /dev/sda1 rw\n");
    assert_eq!(p.mounts.len(), 1, "{p:?}");
    assert_eq!(p.mounts[0].mountpoint, "/data");
    // Neither the number nor the source: not this partition's.
    let p = partition_mounts(&s, "50 1 0:45 / /data rw - btrfs /dev/sdb1 rw\n");
    assert!(p.mounts.is_empty(), "{p:?}");
}

/// A bind mount of a subdirectory is left out; on btrfs every subvolume
/// mount has a root other than `/`, and each is kept.
#[test]
fn bind_mounts_are_left_out_but_btrfs_subvolumes_are_kept() {
    let s = sata_with_partition();
    let ext4 = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
60 22 8:1 /var/lib/app /srv/app rw - ext4 /dev/sda1 rw
";
    let p = partition_mounts(&s, ext4);
    let points: Vec<_> = p.mounts.iter().map(|m| m.mountpoint.as_str()).collect();
    assert_eq!(points, ["/"]);

    let btrfs = "\
22 1 0:30 /@ / rw - btrfs /dev/sda1 rw,subvol=/@
23 22 0:30 /@home /home rw - btrfs /dev/sda1 rw,subvol=/@home
";
    let p = partition_mounts(&s, btrfs);
    let points: Vec<_> = p.mounts.iter().map(|m| m.mountpoint.as_str()).collect();
    assert_eq!(points, ["/", "/home"]);
}

/// More than [`MAX_MOUNTS`] mounts of one partition: `/` first, the rest in
/// order of mount point, and the number left out recorded.
#[test]
fn mounts_past_the_cap_are_counted_not_listed() {
    let s = sata_with_partition();
    let mut mountinfo = String::new();
    for i in (0..20).rev() {
        mountinfo.push_str(&format!(
            "{} 22 8:1 / /var/lib/containers/c{i:02} rw - ext4 /dev/sda1 rw\n",
            100 + i
        ));
    }
    mountinfo.push_str("22 1 8:1 / / rw - ext4 /dev/sda1 rw\n");
    let p = partition_mounts(&s, &mountinfo);
    assert_eq!(p.mounts.len(), MAX_MOUNTS);
    assert_eq!(p.mounts[0].mountpoint, "/");
    assert_eq!(p.mounts[1].mountpoint, "/var/lib/containers/c00");
    assert_eq!(p.mounts[15].mountpoint, "/var/lib/containers/c14");
    assert_eq!(p.mounts_omitted, Some(5));

    let json = serde_json::to_value(&p).unwrap();
    assert_eq!(json["mounts_omitted"], 5);

    // At the cap exactly, nothing is omitted and the field is absent.
    let few: String = (0..MAX_MOUNTS)
        .map(|i| format!("{i} 1 8:1 / /m{i:02} rw - ext4 /dev/sda1 rw\n"))
        .collect();
    let p = partition_mounts(&s, &few);
    assert_eq!(p.mounts.len(), MAX_MOUNTS);
    assert_eq!(p.mounts_omitted, None);
    assert!(serde_json::to_value(&p)
        .unwrap()
        .get("mounts_omitted")
        .is_none());
}

/// Fields are split on the ASCII space only; any other byte, a non-breaking
/// space included, is part of the path.
#[test]
fn mountinfo_fields_split_on_ascii_space_only() {
    let s = sata_with_partition();
    let p = partition_mounts(&s, "22 1 8:1 / /mnt/a\u{a0}b rw - ext4 /dev/sda1 rw\n");
    assert_eq!(p.mounts[0].mountpoint, "/mnt/a\u{a0}b");
}

/// The JSON keys are the recording's format: a rename breaks every reader.
#[test]
fn the_recorded_json_keys_are_stable() {
    let s = nvme_with_partitions();
    let json = serde_json::to_value(&s.collect(Some(NVME_MOUNTINFO))[0]).unwrap();
    for key in [
        "name",
        "generic",
        "controller",
        "transport",
        "model",
        "serial",
        "firmware",
        "nsid",
        "size_bytes",
        "logical_block_size",
        "physical_block_size",
        "rotational",
        "scheduler",
        "nr_requests",
        "max_sectors_kb",
        "partitions",
    ] {
        assert!(json.get(key).is_some(), "missing {key}: {json}");
    }
    assert_eq!(json["nsid"], 1);
    let p = &json["partitions"][0];
    for key in ["name", "number", "start_bytes", "size_bytes", "mounts"] {
        assert!(p.get(key).is_some(), "missing partition {key}: {p}");
    }
    assert_eq!(p["mounts"][0]["mountpoint"], "/boot/efi");
    assert_eq!(p["mounts"][0]["fstype"], "vfat");
}

/// A `vpd_pg80` whose page code is not 0x80 (here the device identification
/// page, 0x83) holds no unit serial number and is not read as one.
#[test]
fn a_vpd_page_with_another_page_code_is_not_a_serial() {
    let s = Sysfs::new();
    let host = "devices/virtual/host0/target0:0:0/0:0:0:0";
    s.file(&format!("{host}/scsi_level"), "8");
    let body = b"EXAMPLE-NOT-SERIAL";
    let mut page = vec![0x00, 0x83, 0x00, body.len() as u8];
    page.extend_from_slice(body);
    s.bytes(&format!("{host}/vpd_pg80"), &page);
    let disk = s.block("sda", "virtual/host0/target0:0:0/0:0:0:0/block/sda");
    s.link(&rel(&disk, "device"), "../../../0:0:0:0");
    assert_eq!(s.collect(None)[0].serial, None);
}

/// Partitions sort by number, not by name (`p10` after `p9`) nor in the
/// order the directory lists them.
#[test]
fn partitions_sort_by_number() {
    let s = Sysfs::new();
    let disk = s.block("vda", "virtual/block/vda");
    // Created out of order, and enough of them that a directory listed in
    // any other order is all but certain to differ from the sorted one.
    for n in [12, 3, 10, 1, 7, 2, 11, 9, 5, 8, 4, 6] {
        let p = disk.join(format!("vda{n}"));
        s.file(&rel(&p, "partition"), &n.to_string());
    }
    let numbers: Vec<_> = s.collect(None)[0]
        .partitions
        .iter()
        .map(|p| p.number.unwrap())
        .collect();
    assert_eq!(numbers, (1..=12).collect::<Vec<u32>>());
}

/// One mount point mounted over twice (an overmount) is listed once.
#[test]
fn a_mount_point_mounted_twice_is_listed_once() {
    let s = sata_with_partition();
    let mountinfo = "\
22 1 8:1 / /data rw - ext4 /dev/sda1 rw
23 22 8:1 / /data rw - ext4 /dev/sda1 rw
";
    let p = partition_mounts(&s, mountinfo);
    let points: Vec<_> = p.mounts.iter().map(|m| m.mountpoint.as_str()).collect();
    assert_eq!(points, ["/data"]);
}

/// The keys only some devices carry: a SCSI disk's `vendor`, a namespace's
/// `metadata_bytes`, a device-mapper device's `dm_name` and `slaves`.
#[test]
fn the_recorded_json_keys_of_optional_fields_are_stable() {
    let s = Sysfs::new();
    let host = "devices/virtual/host0/target0:0:0/0:0:0:0";
    s.file(&format!("{host}/scsi_level"), "8")
        .file(&format!("{host}/vendor"), "ATA");
    let sda = s.block("sda", "virtual/host0/target0:0:0/0:0:0:0/block/sda");
    s.link(&rel(&sda, "device"), "../../../0:0:0:0");
    let ns = s.block("nvme0n1", "virtual/block/nvme0n1");
    s.file(&rel(&ns, "nsid"), "1")
        .file(&rel(&ns, "metadata_bytes"), "8");
    let dm = s.block("dm-0", "virtual/block/dm-0");
    s.file(&rel(&dm, "dm/name"), "vg0-data")
        .dir(&rel(&dm, "slaves/sda"));

    let json = serde_json::to_value(s.collect(None)).unwrap();
    assert_eq!(json[0]["name"], "dm-0");
    assert_eq!(json[0]["dm_name"], "vg0-data");
    assert_eq!(json[0]["slaves"], serde_json::json!(["sda"]));
    assert_eq!(json[1]["name"], "nvme0n1");
    assert_eq!(json[1]["metadata_bytes"], 8);
    assert_eq!(json[2]["name"], "sda");
    assert_eq!(json[2]["vendor"], "ATA");
}

fn new_flag() -> &'static AtomicBool {
    Box::leak(Box::new(AtomicBool::new(false)))
}

#[test]
fn run_limited_returns_the_result_and_clears_busy() {
    let busy = new_flag();
    assert_eq!(run_limited(busy, Duration::from_secs(10), || 7), Ok(7));
    assert!(!busy.load(Ordering::Acquire));
    // And runs again.
    assert_eq!(run_limited(busy, Duration::from_secs(10), || 8), Ok(8));
}

/// Work that does not finish in time yields no result, and while it is still
/// stuck a second call waits out its own limit and starts nothing; once the
/// work returns, calls run again.
#[test]
fn run_limited_times_out_and_starts_no_second_run_while_stuck() {
    let busy = new_flag();
    let (release, stuck) = mpsc::channel::<()>();
    let started = std::time::Instant::now();
    let first = run_limited(busy, Duration::from_millis(50), move || {
        let _ = stuck.recv();
        1
    });
    assert_eq!(first, Err(Limited::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(5));

    let ran = std::sync::Arc::new(AtomicBool::new(false));
    let ran2 = ran.clone();
    let waited = std::time::Instant::now();
    let second = run_limited(busy, Duration::from_millis(50), move || {
        ran2.store(true, Ordering::Release);
        2
    });
    assert_eq!(second, Err(Limited::Busy));
    let waited = waited.elapsed();
    assert!(
        waited >= Duration::from_millis(50) && waited < Duration::from_secs(5),
        "a busy call waits for its limit, then gives up: {waited:?}"
    );
    assert!(!ran.load(Ordering::Acquire), "a busy call starts no work");

    release.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while busy.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < deadline, "busy never cleared");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(run_limited(busy, Duration::from_secs(10), || 3), Ok(3));
}

/// Work that panics clears `busy`, so storage is not lost for good.
#[test]
fn run_limited_clears_busy_when_the_work_panics() {
    let busy = new_flag();
    let r: Result<u8, _> = run_limited(busy, Duration::from_secs(10), || panic!("stuck read"));
    assert_eq!(r, Err(Limited::Panicked));
    assert!(!busy.load(Ordering::Acquire));
}

/// Two calls that overlap, as a recorder and hindsight asking for
/// `/systeminfo` together do, both get a result: the second waits for the
/// first's work to end instead of answering without one.
#[test]
fn run_limited_overlapping_calls_both_return_the_result() {
    let busy = new_flag();
    let (entered_tx, entered) = mpsc::channel::<()>();
    let first = std::thread::spawn(move || {
        run_limited(busy, Duration::from_secs(10), move || {
            let _ = entered_tx.send(());
            std::thread::sleep(Duration::from_millis(20));
            1
        })
    });
    // The first call's work is running, so `busy` is set.
    entered.recv().unwrap();
    assert!(busy.load(Ordering::Acquire));
    let second = run_limited(busy, Duration::from_secs(10), || 2);
    assert_eq!(second, Ok(2));
    assert_eq!(first.join().unwrap(), Ok(1));
}
