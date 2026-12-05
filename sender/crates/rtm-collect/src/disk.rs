//! `disk`: read + write throughput in MB/s summed over physical disks, plus
//! `detail.active_pct`, the active time of the busiest physical disk (see `disk_active`).
//!
//! sysinfo lists mounted filesystems. We drop pseudo / virtual filesystems, dedupe by device
//! name (bind mounts and btrfs subvolumes show the same device several times; on Windows,
//! where the "name" is the volume label, by mount point instead), and difference
//! the cumulative `total_read_bytes` / `total_written_bytes` counters ourselves. A device seen
//! for the first time contributes 0 on that tick, so the first sample after construction (and
//! after a disk is hot-plugged) is 0, never a spike; deltas use `saturating_sub` so a counter
//! reset can never yield a negative rate.

use crate::disk_active::ActiveTime;
use crate::util::{detail, mbps, num, round, Hold, Stopwatch, MIN_WINDOW};
use crate::Collector;
use rtm_protocol::Metric;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use sysinfo::{DiskRefreshKind, Disks};

/// Filesystems that never correspond to a physical block device.
const PSEUDO_FS: &[&str] = &[
    "tmpfs",
    "devtmpfs",
    "ramfs",
    "overlay",
    "overlayfs",
    "squashfs",
    "proc",
    "sysfs",
    "cgroup",
    "cgroup2",
    "devpts",
    "autofs",
    "fuse.portal",
    "fuse.gvfsd-fuse",
    "nsfs",
    "efivarfs",
    "tracefs",
    "debugfs",
    "zram",
];

pub struct DiskCollector {
    disks: Disks,
    include: Vec<String>,
    /// key -> (total_read, total_written) at the previous tick.
    prev: HashMap<String, (u64, u64)>,
    clock: Stopwatch,
    /// Last reading, repeated for ticks closer than `MIN_WINDOW` to it.
    hold: Hold<Metric>,
    /// When the volume list was last enumerated.
    listed: Instant,
    active: ActiveTime,
    /// `physical_of` per (name, mount), cleared every `RESOLVE` (sysfs walks are not free).
    physical: HashMap<(String, String), Vec<String>>,
    resolved: Instant,
}

/// How long the physical disks found under a volume are reused.
const RESOLVE: Duration = Duration::from_secs(30);

/// One tick's counters: key -> (read, written), and the physical disks of the included
/// volumes (for active time).
struct Totals {
    bytes: BTreeMap<String, (u64, u64)>,
    physical: Vec<String>,
}

/// Windows: how often the volume list is enumerated again. Enumerating asks the mount
/// manager and every file system about each volume, so between enumerations a tick only
/// reads the I/O counters of the volumes already known. A volume that appears is picked up
/// (and one that disappeared dropped) at the next enumeration.
const RELIST: Duration = Duration::from_secs(30);

fn refresh_kind() -> DiskRefreshKind {
    DiskRefreshKind::nothing().with_io_usage()
}

/// Display / dedupe key for a disk: device name without `/dev/`, or the mount point when the
/// platform gives no name. On Windows always the mount point (`C:`): sysinfo's name there is
/// the volume label, and two volumes labelled e.g. "Data" must not collapse into one.
pub(crate) fn disk_key(name: &str, mount: &str) -> String {
    disk_key_for(name, mount, cfg!(windows))
}

pub(crate) fn disk_key_for(name: &str, mount: &str, by_mount: bool) -> String {
    let m = mount.trim().trim_end_matches(['\\', '/']);
    if by_mount && !m.is_empty() {
        return m.to_string();
    }
    let n = name.trim();
    let n = n.strip_prefix("/dev/").unwrap_or(n);
    let n = n.strip_prefix("mapper/").unwrap_or(n);
    if n.is_empty() {
        m.to_string()
    } else {
        n.to_string()
    }
}

pub(crate) fn is_pseudo(fs: &str, name: &str) -> bool {
    let fs = fs.to_ascii_lowercase();
    PSEUDO_FS.contains(&fs.as_str())
        || name.starts_with("/dev/loop")
        || name.starts_with("/dev/ram")
        || name.starts_with("/dev/zram")
}

/// Whether `disk_include` selects the volume `key` / `name` / `mount`, whose physical disks
/// are `whole` (Linux: `nvme0n1` selects its partitions too). Empty `include` selects all.
pub(crate) fn included(
    include: &[String],
    key: &str,
    name: &str,
    mount: &str,
    whole: &[String],
) -> bool {
    // "/home/" and "/home", "C:\\" and "C:" are the same mount; "/" stays "/".
    let trim = |s: &str| {
        let s = s.trim();
        let t = s.trim_end_matches(['\\', '/']);
        if t.is_empty() { s } else { t }.to_string()
    };
    let mount = trim(mount);
    include.is_empty()
        || include.iter().any(|i| {
            let dev = i.trim().trim_start_matches("/dev/");
            i == key
                || i == name
                || (!mount.is_empty() && same_mount(&trim(i), &mount))
                || dev == key
                || dev.strip_prefix("mapper/") == Some(key)
                || whole.iter().any(|w| w == dev)
        })
}

/// Mount points compare case-insensitively on Windows (`c:` is `C:`), exactly elsewhere.
fn same_mount(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The physical disks behind volume `name` / `mount`, for `disk_include` and active time:
/// Linux whole-disk names (see `disk_active::linux::whole_disks_of`); Windows the drive
/// letter (`C:`), which the PhysicalDisk instance names list.
fn physical_of(name: &str, mount: &str) -> Vec<String> {
    if cfg!(windows) {
        let m = mount.trim().trim_end_matches(['\\', '/']);
        return if m.is_empty() {
            Vec::new()
        } else {
            vec![m.to_string()]
        };
    }
    #[cfg(target_os = "linux")]
    {
        use crate::disk_active::linux::{device_of_mount, whole_disks_by_number, whole_disks_of};
        let root = std::path::Path::new("/");
        let by_name = whole_disks_of(root, name);
        if !by_name.is_empty() || mount.trim().is_empty() {
            return by_name;
        }
        // A name sysfs does not know (`/dev/root`): by the mounted file system's device.
        return device_of_mount(mount)
            .map(|(major, minor)| whole_disks_by_number(root, major, minor))
            .unwrap_or_default();
    }
    #[allow(unreachable_code)]
    {
        let _ = name;
        Vec::new()
    }
}

impl DiskCollector {
    pub fn new(include: &[String]) -> Option<Self> {
        let disks = Disks::new_with_refreshed_list_specifics(
            DiskRefreshKind::nothing().with_kind().with_io_usage(),
        )
        .ok()?;
        let mut me = Self {
            disks,
            include: include.to_vec(),
            prev: HashMap::new(),
            clock: Stopwatch::new(),
            hold: Hold::new(),
            listed: Instant::now(),
            active: ActiveTime::new(),
            physical: HashMap::new(),
            resolved: Instant::now(),
        };
        // Baseline the counters so the first real sample has something to diff against.
        let totals = me.totals();
        me.prev = totals.bytes.into_iter().collect();
        Some(me)
    }

    fn totals(&mut self) -> Totals {
        if self.resolved.elapsed() >= RESOLVE {
            self.physical.clear();
            self.resolved = Instant::now();
        }
        let mut bytes = BTreeMap::new();
        let mut physical = Vec::new();
        for d in self.disks.iter() {
            let name = d.name().to_string_lossy().into_owned();
            let fs = d.file_system().to_string_lossy();
            let mount = d.mount_point().to_string_lossy().into_owned();
            if is_pseudo(&fs, &name) {
                continue;
            }
            let key = disk_key(&name, &mount);
            if key.is_empty() {
                continue;
            }
            let whole = self
                .physical
                .entry((name.clone(), mount.clone()))
                .or_insert_with(|| physical_of(&name, &mount));
            if !included(&self.include, &key, &name, &mount, whole) {
                continue;
            }
            physical.extend(whole.iter().cloned());
            let u = d.usage();
            bytes
                .entry(key)
                .or_insert((u.total_read_bytes, u.total_written_bytes));
        }
        physical.sort();
        physical.dedup();
        Totals { bytes, physical }
    }
}

impl Collector for DiskCollector {
    fn id(&self) -> &str {
        "disk"
    }

    fn sample(&mut self, dt: Duration) -> Option<Metric> {
        // Below MIN_WINDOW since the last reading, repeat it: the counters keep accumulating
        // and the next real reading covers the whole interval (no spikes at 10/s).
        let now = Instant::now();
        if let Some(m) = self.hold.recent(now, MIN_WINDOW) {
            return Some(m);
        }
        if cfg!(windows) && now.duration_since(self.listed) < RELIST {
            for d in self.disks.iter_mut() {
                d.refresh_specifics(refresh_kind());
            }
        } else {
            // `true` drops unmounted disks; new mounts are picked up by the list refresh.
            self.disks.refresh_specifics(true, refresh_kind());
            self.listed = now;
        }
        let secs = self.clock.lap(dt);
        let totals = self.totals();

        let mut sum_r = 0u64;
        let mut sum_w = 0u64;
        for (k, (r, w)) in &totals.bytes {
            if let Some((pr, pw)) = self.prev.get(k) {
                sum_r += r.saturating_sub(*pr);
                sum_w += w.saturating_sub(*pw);
            }
        }
        self.prev = totals.bytes.into_iter().collect();

        let read = round(mbps(sum_r, secs), 2);
        let write = round(mbps(sum_w, secs), 2);

        let mut d = detail();
        d.insert("read_mbps".into(), num(read));
        d.insert("write_mbps".into(), num(write));
        // Active time follows `disk_include` through the volumes it selected.
        let only = (!self.include.is_empty()).then_some(totals.physical.as_slice());
        if let Some(a) = self.active.sample(secs, only) {
            d.insert("active_pct".into(), num(round(a, 1)));
        }
        let m = Metric::rate_mbps("DISK", Some(round(read + write, 2))).with_detail(d);
        self.hold.store(now, m.clone());
        Some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_filters() {
        #[cfg(not(windows))]
        assert_eq!(disk_key("/dev/nvme0n1p2", "/boot"), "nvme0n1p2");
        assert_eq!(disk_key_for("/dev/mapper/vg-root", "/", false), "vg-root");
        assert_eq!(disk_key_for("", "C:\\", false), "C:");
        // Windows: two volumes with the same label stay apart; label-less ones too.
        assert_eq!(disk_key_for("Data", "D:\\", true), "D:");
        assert_eq!(disk_key_for("Data", "E:\\", true), "E:");
        assert_eq!(disk_key_for("", "C:\\", true), "C:");
        assert_eq!(disk_key_for("Data", "", true), "Data");
        assert!(is_pseudo("tmpfs", "tmpfs"));
        assert!(is_pseudo("squashfs", "/dev/loop3"));
        assert!(!is_pseudo("ext4", "/dev/sda1"));
        let none: &[String] = &[];
        let sda = &["sda".to_string()];
        let inc = vec!["sda1".to_string()];
        assert!(included(&inc, "sda1", "/dev/sda1", "/x", sda));
        assert!(!included(&inc, "sdb1", "/dev/sdb1", "/y", none));
        assert!(included(&[], "sdb1", "/dev/sdb1", "/y", none));
        let inc = vec!["/dev/sda1".to_string()];
        assert!(included(&inc, "sda1", "/dev/sda1", "/x", sda));
        // By mount point, with or without a trailing slash; "/" is the root.
        let inc = vec!["/".to_string(), "/home/".to_string()];
        assert!(included(&inc, "vg-root", "/dev/mapper/vg-root", "/", none));
        assert!(included(&inc, "sdb1", "/dev/sdb1", "/home", none));
        assert!(!included(&inc, "sdc1", "/dev/sdc1", "/srv", none));
        // A whole disk selects its partitions; mapper names match their key.
        let inc = vec!["nvme0n1".to_string()];
        let nvme = &["nvme0n1".to_string()];
        assert!(included(&inc, "nvme0n1p2", "/dev/nvme0n1p2", "/", nvme));
        assert!(!included(&inc, "sda1", "/dev/sda1", "/", sda));
        let inc = vec!["/dev/mapper/vg-root".to_string()];
        assert!(included(&inc, "vg-root", "/dev/mapper/vg-root", "/", nvme));
    }
}
