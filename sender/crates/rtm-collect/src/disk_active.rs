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
//! With `disk_include` set, only physical disks that hold an included disk / partition /
//! volume count (Linux: by the disk's name, its partitions' names, or the device-mapper names
//! stacked on them; Windows: by the drive letters in the PhysicalDisk instance name).

/// Active time of the busiest included disk since the previous call, in % (0..=100), or
/// `None` when no physical disk is visible.
pub(crate) struct ActiveTime {
    #[cfg(target_os = "linux")]
    linux: linux::Ticks,
    #[cfg(windows)]
    pdh: Option<windows_pdh::IdleTime>,
}

impl ActiveTime {
    pub(crate) fn new(include: &[String]) -> Self {
        let _ = include;
        Self {
            #[cfg(target_os = "linux")]
            linux: linux::Ticks::new(std::path::Path::new("/"), include),
            #[cfg(windows)]
            pdh: windows_pdh::IdleTime::new(include)
                .map_err(|e| tracing::info!("disk: active time unavailable: {e}"))
                .ok(),
        }
    }

    /// `secs`: wall time since the previous call.
    pub(crate) fn sample(&mut self, secs: f64) -> Option<f64> {
        #[cfg(target_os = "linux")]
        let v = self.linux.sample(secs);
        #[cfg(windows)]
        let v = {
            let _ = secs;
            self.pdh.as_mut().and_then(|p| p.sample())
        };
        #[cfg(not(any(target_os = "linux", windows)))]
        let v = {
            let _ = secs;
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

/// Whether `include` names `candidates` (disk, partition or mapper names; drive letters).
/// Empty `include` counts every disk.
pub(crate) fn includes(include: &[String], candidates: &[String]) -> bool {
    include.is_empty()
        || include.iter().any(|i| {
            let i = i.trim().trim_start_matches("/dev/");
            let i = i.strip_prefix("mapper/").unwrap_or(i);
            let i = i.trim_end_matches(['\\', '/']);
            candidates.iter().any(|c| c.eq_ignore_ascii_case(i))
        })
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) mod linux {
    use super::{busy_pct, includes};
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

    /// Whole physical disks under `root/sys/block` that `include` selects.
    pub(crate) fn physical_disks(root: &Path, include: &[String]) -> Vec<String> {
        let block = root.join("sys/block");
        let Ok(rd) = std::fs::read_dir(&block) else {
            return Vec::new();
        };
        let mut out: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().join("device").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| includes(include, &names_of(&block, name)))
            .collect();
        out.sort();
        out
    }

    /// The disk's own name, its partitions, and the device-mapper names stacked on either.
    fn names_of(block: &Path, disk: &str) -> Vec<String> {
        let dir = block.join(disk);
        let mut nodes: Vec<PathBuf> = vec![dir.clone()];
        let mut names = vec![disk.to_string()];
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with(disk) {
                    names.push(n);
                    nodes.push(e.path());
                }
            }
        }
        for node in nodes {
            let Ok(rd) = std::fs::read_dir(node.join("holders")) else {
                continue;
            };
            for h in rd.flatten() {
                let dm = block.join(h.file_name()).join("dm/name");
                if let Ok(n) = std::fs::read_to_string(dm) {
                    names.push(n.trim().to_string());
                }
            }
        }
        names
    }

    /// How often the disk list is read again (hot-plug).
    const RELIST: std::time::Duration = std::time::Duration::from_secs(30);

    pub(crate) struct Ticks {
        root: PathBuf,
        include: Vec<String>,
        disks: Vec<String>,
        listed: std::time::Instant,
        prev: HashMap<String, u64>,
    }

    impl Ticks {
        pub(crate) fn new(root: &Path, include: &[String]) -> Self {
            let mut me = Self {
                root: root.to_path_buf(),
                include: include.to_vec(),
                disks: physical_disks(root, include),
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

        pub(crate) fn sample(&mut self, secs: f64) -> Option<f64> {
            if self.listed.elapsed() >= RELIST {
                self.disks = physical_disks(&self.root, &self.include);
                self.listed = std::time::Instant::now();
            }
            let now = self.read();
            let mut best: Option<f64> = None;
            for d in &self.disks {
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
        include: Vec<String>,
    }

    // SAFETY: PDH handles are opaque tokens owned exclusively by this struct and not tied to
    // the creating thread; the collector uses it from one thread at a time (`&mut self`).
    unsafe impl Send for IdleTime {}

    impl IdleTime {
        pub(crate) fn new(include: &[String]) -> Result<Self, String> {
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
                Ok(Self {
                    query,
                    counter,
                    include: include.to_vec(),
                })
            }
        }

        pub(crate) fn sample(&mut self) -> Option<f64> {
            if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS {
                return None;
            }
            let items = self.array()?;
            items
                .into_iter()
                .filter(|(name, _)| name != "_Total")
                .filter(|(name, _)| {
                    // "0 C: D:" -> ["0", "C:", "D:"]
                    let parts: Vec<String> = name.split_whitespace().map(str::to_string).collect();
                    super::includes(&self.include, &parts)
                })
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
    fn include_matching() {
        let c = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(includes(&[], &c(&["sda"])));
        assert!(includes(&c(&["/dev/sda1"]), &c(&["sda", "sda1"])));
        assert!(includes(
            &c(&["/dev/mapper/vg-root"]),
            &c(&["nvme0n1", "vg-root"])
        ));
        assert!(includes(&c(&["C:\\"]), &c(&["0", "C:", "D:"])));
        assert!(includes(&c(&["c:"]), &c(&["0", "C:"])));
        assert!(!includes(&c(&["sdb"]), &c(&["sda", "sda1"])));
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
        assert_eq!(linux::physical_disks(r, &[]), ["nvme0n1", "sda"]);
        assert_eq!(linux::physical_disks(r, &["vg-root".into()]), ["sda"]);

        let mut all = linux::Ticks::new(r, &[]);
        let mut nvme = linux::Ticks::new(r, &["nvme0n1".into()]);
        std::fs::write(r.join("proc/diskstats"), stats(1250, 900)).unwrap();
        assert_eq!(all.sample(1.0), Some(90.0), "busiest disk");
        assert_eq!(nvme.sample(1.0), Some(90.0));
        std::fs::write(r.join("proc/diskstats"), stats(1500, 900)).unwrap();
        assert_eq!(all.sample(1.0), Some(25.0));
        assert_eq!(linux::Ticks::new(r, &["sdz".into()]).sample(1.0), None);
    }
}
