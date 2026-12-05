//! Disk active time for `disk.detail.active_pct`: the share of wall time a physical disk was
//! busy with at least one I/O, the figure Task Manager shows as a disk's "Active time". The
//! host value is the busiest physical disk (the summed throughput already covers the others),
//! so one disk pegged at 100 % shows as 100 % however many idle disks the host has.
//!
//! * Linux: `/proc/diskstats` field 13 (`io_ticks`, milliseconds spent doing I/O), differenced
//!   per tick, for whole physical disks: entries of `/sys/block` with a `device` link, which
//!   leaves out loop, ram, zram, device-mapper and md devices.
//! * Windows: PDH `\PhysicalDisk(*)\% Idle Time`; active = 100 - idle. `_Total` is skipped.
//! * Elsewhere: not available (`None`, the key is left out).
//!
//! `disk_include` is applied by the disk collector, the same way as for throughput: it passes
//! the physical disks under the included volumes (Linux: whole-disk names found by walking
//! partitions and device-mapper / md stacks down in sysfs, see [`linux::whole_disks_of`];
//! Windows: the volumes' drive letters, matched against the PhysicalDisk instance names).

/// Active time of the busiest included disk since the previous call, in % (0..=100), or
/// `None` when no physical disk is visible.
pub(crate) struct ActiveTime {
    #[cfg(target_os = "linux")]
    linux: linux::Ticks,
    #[cfg(windows)]
    pdh: Option<windows_pdh::IdleTime>,
}

impl ActiveTime {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            linux: linux::Ticks::new(std::path::Path::new("/")),
            #[cfg(windows)]
            pdh: windows_pdh::IdleTime::new()
                .map_err(|e| tracing::info!("disk: active time unavailable: {e}"))
                .ok(),
        }
    }

    /// `secs`: wall time since the previous call. `only`: the disks to count (Linux: whole
    /// disk names; Windows: drive letters such as `C:`), or `None` for every physical disk.
    pub(crate) fn sample(&mut self, secs: f64, only: Option<&[String]>) -> Option<f64> {
        #[cfg(target_os = "linux")]
        let v = self.linux.sample(secs, only);
        #[cfg(windows)]
        let v = {
            let _ = secs;
            self.pdh.as_mut().and_then(|p| p.sample(only))
        };
        #[cfg(not(any(target_os = "linux", windows)))]
        let v = {
            let _ = (secs, only);
            None
        };
        v
    }
}

/// Busy percentage for `busy_ms` of I/O time in `secs` of wall time, capped at 100.
pub(crate) fn busy_pct(busy_ms: u64, secs: f64) -> f64 {
    if secs <= 0.0 {
        return 0.0;
    }
    (busy_ms as f64 / (secs * 1000.0) * 100.0).clamp(0.0, 100.0)
}

/// Whether a disk named by any of `names` (a whole-disk name; or the parts of a Windows
/// PhysicalDisk instance name such as `0 C: D:`) is one of `only`. `None` selects all.
pub(crate) fn selected(only: Option<&[String]>, names: &[&str]) -> bool {
    only.is_none_or(|only| {
        only.iter()
            .any(|o| names.iter().any(|n| n.eq_ignore_ascii_case(o)))
    })
}

/// Whether the PhysicalDisk counter instance `name` (`0 C: D:`: the disk number, then its
/// drive letters) counts under `only` (drive letters). `_Total` never does.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn instance_selected(name: &str, only: Option<&[String]>) -> bool {
    if name == "_Total" {
        return false;
    }
    let parts: Vec<&str> = name.split_whitespace().collect();
    selected(only, &parts)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) mod linux {
    use super::{busy_pct, selected};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    /// `io_ticks` per device name from the text of `/proc/diskstats`.
    pub(crate) fn parse_diskstats(text: &str) -> HashMap<String, u64> {
        text.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                Some((f.get(2)?.to_string(), f.get(12)?.parse().ok()?))
            })
            .collect()
    }

    /// Whole physical disks under `root/sys/block`: entries with a `device` link.
    pub(crate) fn physical_disks(root: &Path) -> Vec<String> {
        let block = root.join("sys/block");
        let Ok(rd) = std::fs::read_dir(&block) else {
            return Vec::new();
        };
        let mut out: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().join("device").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        out.sort();
        out
    }

    /// The whole physical disks under block device `dev` (`/dev/nvme0n1p2`, `sda`,
    /// `/dev/mapper/vgubuntu-root`, `dm-1`, `md0`): a partition's disk, and for device-mapper
    /// or md devices the disks under every layer of `slaves/` (LUKS on LVM, LVM on RAID, ...).
    /// Empty when `dev` is not found in sysfs.
    pub(crate) fn whole_disks_of(root: &Path, dev: &str) -> Vec<String> {
        let block = root.join("sys/block");
        let dev = dev.trim();
        let dev = dev.strip_prefix("/dev/").unwrap_or(dev);
        let node = match dev.strip_prefix("mapper/") {
            Some(name) => dm_node(&block, name),
            None => Some(dev.to_string()),
        };
        let mut out = Vec::new();
        if let Some(n) = node {
            walk(&block, &n, 0, &mut out);
        }
        out.sort();
        out.dedup();
        out
    }

    /// [`whole_disks_of`] for the block device with number `major:minor`, found through
    /// `sys/dev/block/<major>:<minor>` (a link into the device tree ending in the device's
    /// name). For volumes whose name is not in sysfs, such as `/dev/root`.
    pub(crate) fn whole_disks_by_number(root: &Path, major: u64, minor: u64) -> Vec<String> {
        let link = root.join(format!("sys/dev/block/{major}:{minor}"));
        let Ok(target) = std::fs::read_link(&link) else {
            return Vec::new();
        };
        match target.file_name().and_then(|n| n.to_str()) {
            Some(name) => whole_disks_of(root, name),
            None => Vec::new(),
        }
    }

    /// The device number (major, minor) of the file system mounted at `mount`.
    pub(crate) fn device_of_mount(mount: &str) -> Option<(u64, u64)> {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let dev = std::fs::metadata(mount).ok()?.dev();
            // glibc's major() / minor() encoding.
            let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
            let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
            Some((major, minor))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = mount;
            None
        }
    }

    /// The `dm-N` entry whose `dm/name` is `name`.
    fn dm_node(block: &Path, name: &str) -> Option<String> {
        std::fs::read_dir(block).ok()?.flatten().find_map(|e| {
            let n = std::fs::read_to_string(e.path().join("dm/name")).ok()?;
            (n.trim() == name).then(|| e.file_name().to_string_lossy().into_owned())
        })
    }

    fn walk(block: &Path, node: &str, depth: u32, out: &mut Vec<String>) {
        if depth > 8 || node.is_empty() || node.contains('/') {
            return;
        }
        let dir = block.join(node);
        if dir.is_dir() {
            if dir.join("device").exists() {
                out.push(node.to_string());
                return;
            }
            if let Ok(rd) = std::fs::read_dir(dir.join("slaves")) {
                for s in rd.flatten() {
                    walk(block, &s.file_name().to_string_lossy(), depth + 1, out);
                }
            }
            return;
        }
        // A partition: `sys/block/<disk>/<partition>`.
        let Ok(rd) = std::fs::read_dir(block) else {
            return;
        };
        for e in rd.flatten() {
            if e.path().join(node).is_dir() {
                walk(block, &e.file_name().to_string_lossy(), depth + 1, out);
                return;
            }
        }
    }

    /// How often the disk list is read again (hot-plug).
    const RELIST: std::time::Duration = std::time::Duration::from_secs(30);

    pub(crate) struct Ticks {
        root: PathBuf,
        disks: Vec<String>,
        listed: std::time::Instant,
        prev: HashMap<String, u64>,
    }

    impl Ticks {
        pub(crate) fn new(root: &Path) -> Self {
            let mut me = Self {
                root: root.to_path_buf(),
                disks: physical_disks(root),
                listed: std::time::Instant::now(),
                prev: HashMap::new(),
            };
            me.prev = me.read();
            me
        }

        fn read(&self) -> HashMap<String, u64> {
            std::fs::read_to_string(self.root.join("proc/diskstats"))
                .map(|t| parse_diskstats(&t))
                .unwrap_or_default()
        }

        pub(crate) fn sample(&mut self, secs: f64, only: Option<&[String]>) -> Option<f64> {
            if self.listed.elapsed() >= RELIST {
                self.disks = physical_disks(&self.root);
                self.listed = std::time::Instant::now();
            }
            let now = self.read();
            let mut best: Option<f64> = None;
            for d in self.disks.iter().filter(|d| selected(only, &[d.as_str()])) {
                let (Some(t), Some(p)) = (now.get(d), self.prev.get(d)) else {
                    continue;
                };
                let pct = busy_pct(t.saturating_sub(*p), secs);
                best = Some(best.map_or(pct, |b| b.max(pct)));
            }
            self.prev = now;
            best
        }
    }
}

#[cfg(windows)]
mod windows_pdh {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
        PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };

    const ERROR_SUCCESS: u32 = 0;

    pub(crate) struct IdleTime {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }

    // SAFETY: PDH handles are opaque tokens owned exclusively by this struct and not tied to
    // the creating thread; the collector uses it from one thread at a time (`&mut self`).
    unsafe impl Send for IdleTime {}

    impl IdleTime {
        pub(crate) fn new() -> Result<Self, String> {
            unsafe {
                let mut query = PDH_HQUERY::default();
                let st = PdhOpenQueryW(PCWSTR::null(), 0, &mut query);
                if st != ERROR_SUCCESS {
                    return Err(format!("PdhOpenQueryW failed: 0x{st:08x}"));
                }
                let mut counter = PDH_HCOUNTER::default();
                let st = PdhAddEnglishCounterW(
                    query,
                    w!("\\PhysicalDisk(*)\\% Idle Time"),
                    0,
                    &mut counter,
                );
                if st != ERROR_SUCCESS {
                    PdhCloseQuery(query);
                    return Err(format!("PhysicalDisk counter unavailable: 0x{st:08x}"));
                }
                // Baseline: the first `sample` then has an interval to compute over.
                let _ = PdhCollectQueryData(query);
                Ok(Self { query, counter })
            }
        }

        pub(crate) fn sample(&mut self, only: Option<&[String]>) -> Option<f64> {
            if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
                return None;
            }
            let items = self.array()?;
            items
                .into_iter()
                .filter(|(name, _)| super::instance_selected(name, only))
                .map(|(_, idle)| (100.0 - idle).clamp(0.0, 100.0))
                .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
        }

        fn array(&self) -> Option<Vec<(String, f64)>> {
            for _ in 0..3 {
                let mut size: u32 = 0;
                let mut count: u32 = 0;
                let st = unsafe {
                    PdhGetFormattedCounterArrayW(
                        self.counter,
                        PDH_FMT_DOUBLE,
                        &mut size,
                        &mut count,
                        None,
                    )
                };
                if st != PDH_MORE_DATA {
                    return None;
                }
                let item = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                let mut buf =
                    vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (size as usize).div_ceil(item)];
                let st = unsafe {
                    PdhGetFormattedCounterArrayW(
                        self.counter,
                        PDH_FMT_DOUBLE,
                        &mut size,
                        &mut count,
                        Some(buf.as_mut_ptr()),
                    )
                };
                if st == PDH_MORE_DATA {
                    continue;
                }
                if st != ERROR_SUCCESS {
                    return None;
                }
                let n = (count as usize).min(buf.len());
                return Some(
                    buf[..n]
                        .iter()
                        .filter(|it| {
                            it.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA
                                || it.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA
                        })
                        .map(|it| {
                            // SAFETY: szName points into `buf`, NUL-terminated, written by PDH;
                            // the union holds a double because we asked for PDH_FMT_DOUBLE.
                            let name = unsafe { it.szName.to_string() }.unwrap_or_default();
                            let v = unsafe { it.FmtValue.Anonymous.doubleValue };
                            (name, v)
                        })
                        .collect(),
                );
            }
            None
        }
    }

    impl Drop for IdleTime {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_percentages() {
        assert_eq!(busy_pct(500, 1.0), 50.0);
        assert_eq!(busy_pct(1500, 1.0), 100.0, "capped");
        assert_eq!(busy_pct(10, 0.0), 0.0);
    }

    #[test]
    fn selection() {
        let c = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(selected(None, &["sda"]));
        assert!(selected(Some(&c(&["sda"])), &["sda"]));
        assert!(!selected(Some(&c(&["sdb"])), &["sda"]));
        assert!(selected(Some(&c(&["c:"])), &["0", "C:", "D:"]));
        assert!(
            !selected(Some(&[]), &["sda"]),
            "empty selection counts nothing"
        );
    }

    #[test]
    fn diskstats_and_sysfs() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let mk = |p: &str| std::fs::create_dir_all(r.join(p)).unwrap();
        mk("proc");
        // sda: physical with a partition held by dm-0 ("vg-root"); loop0: virtual.
        mk("sys/block/sda/device");
        mk("sys/block/sda/sda2/holders/dm-0");
        mk("sys/block/dm-0/dm");
        mk("sys/block/dm-0/slaves/sda2");
        std::fs::write(r.join("sys/block/dm-0/dm/name"), "vg-root\n").unwrap();
        mk("sys/block/loop0");
        mk("sys/block/nvme0n1/device");
        let stats = |sda: u64, nvme: u64| {
            format!(
                "   8       0 sda 1 2 3 4 5 6 7 8 0 {sda} 0\n\
                 7       0 loop0 1 2 3 4 5 6 7 8 0 99999 0\n\
                 259     0 nvme0n1 1 2 3 4 5 6 7 8 0 {nvme} 0\n"
            )
        };
        std::fs::write(r.join("proc/diskstats"), stats(1000, 0)).unwrap();
        assert_eq!(
            linux::parse_diskstats(&stats(1000, 7)).get("nvme0n1"),
            Some(&7)
        );
        assert_eq!(linux::physical_disks(r), ["nvme0n1", "sda"]);
        assert_eq!(linux::whole_disks_of(r, "/dev/mapper/vg-root"), ["sda"]);

        let mut all = linux::Ticks::new(r);
        let mut nvme = linux::Ticks::new(r);
        let only = vec!["nvme0n1".to_string()];
        std::fs::write(r.join("proc/diskstats"), stats(1250, 900)).unwrap();
        assert_eq!(all.sample(1.0, None), Some(90.0), "busiest disk");
        assert_eq!(nvme.sample(1.0, Some(&only)), Some(90.0));
        std::fs::write(r.join("proc/diskstats"), stats(1500, 900)).unwrap();
        assert_eq!(all.sample(1.0, None), Some(25.0));
        let none = vec!["sdz".to_string()];
        assert_eq!(linux::Ticks::new(r).sample(1.0, Some(&none)), None);
    }

    #[test]
    fn whole_disks_through_stacks() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let mk = |p: &str| std::fs::create_dir_all(r.join(p)).unwrap();
        let name = |dm: &str, n: &str| {
            mk(&format!("sys/block/{dm}/dm"));
            std::fs::write(r.join(format!("sys/block/{dm}/dm/name")), format!("{n}\n")).unwrap();
        };
        // Ubuntu's encrypted default: nvme0n1p3 -> dm-0 (LUKS) -> dm-1 (LVM root).
        mk("sys/block/nvme0n1/device");
        mk("sys/block/nvme0n1/nvme0n1p3");
        mk("sys/block/dm-0/slaves/nvme0n1p3");
        name("dm-0", "nvme0n1p3_crypt");
        mk("sys/block/dm-1/slaves/dm-0");
        name("dm-1", "vgubuntu-root");
        // LVM on md RAID1 over two disks.
        mk("sys/block/sda/device");
        mk("sys/block/sda/sda1");
        mk("sys/block/sdb/device");
        mk("sys/block/sdb/sdb1");
        mk("sys/block/md0/slaves/sda1");
        mk("sys/block/md0/slaves/sdb1");
        mk("sys/block/dm-2/slaves/md0");
        name("dm-2", "vgdata-home");

        let w = |d: &str| linux::whole_disks_of(r, d);
        assert_eq!(w("/dev/mapper/vgubuntu-root"), ["nvme0n1"]);
        assert_eq!(w("/dev/dm-1"), ["nvme0n1"]);
        assert_eq!(w("/dev/nvme0n1p3"), ["nvme0n1"]);
        assert_eq!(w("nvme0n1"), ["nvme0n1"]);
        assert_eq!(w("/dev/mapper/vgdata-home"), ["sda", "sdb"]);
        assert_eq!(w("/dev/md0"), ["sda", "sdb"]);
        assert!(w("/dev/mapper/missing").is_empty());
        assert!(w("tmpfs").is_empty());

        // `/dev/root` (Raspberry Pi): not in sysfs by name, found by device number.
        assert!(w("/dev/root").is_empty());
        mk("sys/block/mmcblk0/device");
        mk("sys/block/mmcblk0/mmcblk0p2");
        mk("sys/dev/block");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            "../../devices/platform/mmc/block/mmcblk0/mmcblk0p2",
            r.join("sys/dev/block/179:2"),
        )
        .unwrap();
        #[cfg(unix)]
        assert_eq!(linux::whole_disks_by_number(r, 179, 2), ["mmcblk0"]);
        assert!(linux::whole_disks_by_number(r, 8, 1).is_empty());
    }
}
