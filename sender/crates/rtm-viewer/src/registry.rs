//! Every host heard so far, with its latest packet, per-metric history and lifecycle state.
//! Mirrors the phone viewer's rules (PROTOCOL.md "Host lifecycle"). Time is passed in.

use crate::intake::{clean, displayable_metrics};
use crate::views::{self, derive_series, StaticDetail, Views};
use rtm_protocol::{Metric, Packet};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Samples kept per metric for sparklines.
pub const HISTORY_LEN: usize = 120;
/// Most hosts tracked at once.
pub const MAX_HOSTS: usize = 64;
/// Bounds for the sender-claimed interval wherever a timing is derived from it.
pub const MIN_INTERVAL_MS: u64 = 100;
pub const MAX_INTERVAL_MS: u64 = 60_000;
/// Floor for the stale timeout, so 100 ms senders do not flicker on Wi-Fi jitter.
pub const MIN_STALE_AFTER: Duration = Duration::from_secs(2);
/// Floor for the offline timeout.
pub const OFFLINE_AFTER: Duration = Duration::from_secs(30);
/// A seq that is not newer is a duplicate unless the ts is this far away (sender restart).
pub const REORDER_WINDOW_MS: u64 = 5000;
/// Hosts offline for longer than this are forgotten.
pub const AUTO_REMOVE_AFTER: Duration = Duration::from_secs(24 * 3600);
/// A metric the host stopped sending is hidden after max(this, 5 x interval).
pub const METRIC_WINDOW: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HostStatus {
    Live,
    Stale,
    Offline,
}

#[derive(Debug, Clone)]
pub struct Host {
    pub id: String,
    /// Display name, cleaned.
    pub name: String,
    pub os: String,
    pub interval_ms: u64,
    /// Metrics of the latest packet in packet order (invalid keys dropped), with static
    /// detail values the packet left out filled in from earlier packets.
    pub metrics: Vec<(String, Metric)>,
    /// The derived series of the latest packet (`disk#active`, ... see `views`).
    pub derived: Vec<(String, Metric)>,
    /// Oldest first; `None` where the sender had no value. Derived series included.
    pub history: HashMap<String, VecDeque<Option<f64>>>,
    static_detail: StaticDetail,
    metric_seen: HashMap<String, Instant>,
    pub last_seen: Instant,
    pub seq: u64,
    pub ts: u64,
    /// "192.168.1.10:51234 udp", or "this PC".
    pub source: String,
    /// Fed in-process by this PC's own sender.
    pub local: bool,
    pub packets: u64,
    /// When a packet last carried two or more GPUs.
    multi_gpu_at: Option<Instant>,
}

impl Host {
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.interval_ms.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS))
    }
    pub fn stale_after(&self) -> Duration {
        (self.interval() * 3).max(MIN_STALE_AFTER)
    }
    pub fn offline_after(&self) -> Duration {
        (self.interval() * 6).max(OFFLINE_AFTER)
    }
    pub fn status_at(&self, now: Instant) -> HostStatus {
        let age = now.saturating_duration_since(self.last_seen);
        if age > self.offline_after() {
            HostStatus::Offline
        } else if age > self.stale_after() {
            HostStatus::Stale
        } else {
            HostStatus::Live
        }
    }
    fn metric_window(&self) -> Duration {
        (self.interval() * 5).max(METRIC_WINDOW)
    }
    /// The metrics to draw: the latest packet's, plus keys reported recently but missing from
    /// it (shown as placeholders so a flapping metric does not reshuffle the card).
    pub fn shown_metrics(&self) -> Vec<(String, Option<Metric>)> {
        let mut out: Vec<(String, Option<Metric>)> = self
            .metrics
            .iter()
            .map(|(k, m)| (k.clone(), Some(m.clone())))
            .collect();
        let mut extra: Vec<(&String, &Instant)> = self
            .metric_seen
            .iter()
            .filter(|(k, t)| {
                !self.metrics.iter().any(|(m, _)| m == *k)
                    && self.last_seen.saturating_duration_since(**t) <= self.metric_window()
            })
            .collect();
        extra.sort();
        out.extend(extra.into_iter().map(|(k, _)| (k.clone(), None)));
        out
    }
    /// Whether `gpu` shows the combined GPUs: Combine GPUs is on and the host reported several
    /// GPUs within [`views::STATIC_DETAIL_TTL`] (a GPU missing from a few packets does not
    /// switch the row back and forth).
    fn combining(&self, views: &Views) -> bool {
        views.combine_gpus && self.has_several_gpus()
    }

    /// Whether the host reported two or more GPUs within [`views::STATIC_DETAIL_TTL`] (so
    /// Combine GPUs means something for it).
    pub fn has_several_gpus(&self) -> bool {
        self.multi_gpu_at.is_some_and(|at| {
            self.last_seen.saturating_duration_since(at) <= views::STATIC_DETAIL_TTL
        }) && self.derived.iter().any(|(k, _)| k == views::GPU_ALL)
    }

    /// The history key `views` show for metric `key`.
    pub fn series_key(&self, key: &str, views: &Views) -> String {
        let combining = self.combining(views);
        views.series_for(key, |s| {
            self.derived.iter().any(|(k, _)| k == s)
                && (combining || !s.starts_with(views::GPU_ALL))
        })
    }

    /// [`Host::shown_metrics`] as `views` show them: `disk` / `net` in the chosen unit, and
    /// with combined GPUs one `gpu` (mean utilization) instead of `gpu`, `gpu2`, ... The key
    /// stays the metric key; use [`Host::series_key`] for its history. The other GPUs are
    /// folded into `gpu` only while `gpu` itself is in the latest packet.
    pub fn shown_with(&self, views: &Views) -> Vec<(String, Option<Metric>)> {
        let fold = self.combining(views) && self.metrics.iter().any(|(k, _)| k == "gpu");
        self.shown_metrics()
            .into_iter()
            .filter(|(k, _)| !(fold && views::is_extra_gpu(k)))
            .map(|(k, m)| {
                let s = self.series_key(&k, views);
                let m = m.map(|m| {
                    self.derived
                        .iter()
                        .find(|(d, _)| *d == s)
                        .map_or(m, |(_, d)| d.clone())
                });
                (k, m)
            })
            .collect()
    }

    /// The value drawn as a tick beside metric `key`'s main value, if any: for a GPU, the
    /// view not chosen (memory % on a load row, load % on a memory row). Both are 0..100 %,
    /// so the tick shares the row's scale. `None` when the sender has no value for it.
    pub fn secondary(&self, key: &str, views: &Views) -> Option<f64> {
        if !views::is_gpu(key) {
            return None;
        }
        let other = Views {
            gpu: views.gpu.next(),
            ..*views
        };
        let s = self.series_key(key, &other);
        if s == self.series_key(key, views) {
            return None;
        }
        self.derived
            .iter()
            .chain(self.metrics.iter())
            .find(|(k, _)| *k == s)
            .and_then(|(_, m)| m.v)
            .filter(|v| v.is_finite())
    }

    /// Largest sample in the history (auto-scaling for `max: null`).
    pub fn history_max(&self, key: &str) -> Option<f64> {
        self.history
            .get(key)?
            .iter()
            .flatten()
            .copied()
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
    }
}

#[derive(Debug, Default)]
pub struct Registry {
    hosts: HashMap<String, Host>,
    /// Packets dropped as duplicates / reordered.
    pub duplicates: u64,
    /// Packets from new ids ignored because every slot held a live host.
    pub rejected_hosts: u64,
}

/// Whether `seq` after `prev` looks like a restarted sender rather than a reordered datagram.
pub fn is_seq_restart(seq: u64, prev: u64) -> bool {
    seq < prev && (seq < 10 || prev - seq > 1000)
}

impl Registry {
    /// Accept `p` unless it is a duplicate / reordered packet from a known host, or the host
    /// table is full of live hosts. Returns whether it was accepted.
    pub fn ingest(&mut self, p: &Packet, source: &str, local: bool, now: Instant) -> bool {
        self.ingest_with(p, displayable_metrics(p), source, local, now)
    }

    /// [`Registry::ingest`] with the metrics already decoded by [`displayable_metrics`]
    /// (done before taking the hub lock).
    pub fn ingest_with(
        &mut self,
        p: &Packet,
        mut metrics: Vec<(String, Metric)>,
        source: &str,
        local: bool,
        now: Instant,
    ) -> bool {
        if let Some(h) = self.hosts.get(&p.id) {
            let same_run = p.ts.abs_diff(h.ts) <= REORDER_WINDOW_MS;
            if p.seq <= h.seq && same_run && !is_seq_restart(p.seq, h.seq) {
                self.duplicates += 1;
                return false;
            }
        } else if self.hosts.len() >= MAX_HOSTS && !self.evict_one_non_live(now) {
            self.rejected_hosts += 1;
            return false;
        }
        let h = self.hosts.entry(p.id.clone()).or_insert_with(|| Host {
            id: p.id.clone(),
            name: String::new(),
            os: String::new(),
            interval_ms: p.interval_ms,
            metrics: vec![],
            derived: vec![],
            history: HashMap::new(),
            static_detail: StaticDetail::default(),
            metric_seen: HashMap::new(),
            last_seen: now,
            seq: 0,
            ts: 0,
            source: String::new(),
            local,
            packets: 0,
            multi_gpu_at: None,
        });
        h.name = clean(&p.host);
        h.os = clean(&p.os).chars().take(16).collect();
        h.interval_ms = p.interval_ms;
        h.last_seen = now;
        h.seq = p.seq;
        h.ts = p.ts;
        h.source = source.to_string();
        h.local = local;
        h.packets += 1;
        if metrics.iter().filter(|(k, _)| views::is_gpu(k)).count() >= 2 {
            h.multi_gpu_at = Some(now);
        }
        for (k, m) in &metrics {
            let ring = h.history.entry(k.clone()).or_default();
            if ring.len() == HISTORY_LEN {
                ring.pop_front();
            }
            ring.push_back(m.v);
            h.metric_seen.insert(k.clone(), now);
        }
        h.static_detail.apply(&mut metrics, now);
        let derived = derive_series(&metrics);
        for (k, m) in &derived {
            let ring = h.history.entry(k.clone()).or_default();
            if ring.len() == HISTORY_LEN {
                ring.pop_front();
            }
            ring.push_back(m.v);
        }
        // Forget keys not reported for 10 metric windows (derived series with their metric).
        let cutoff = h.metric_window() * 10;
        h.metric_seen
            .retain(|_, t| now.saturating_duration_since(*t) <= cutoff);
        let seen = &h.metric_seen;
        h.history
            .retain(|k, _| seen.contains_key(views::base_key(k)));
        h.metrics = metrics;
        h.derived = derived;
        true
    }

    fn evict_one_non_live(&mut self, now: Instant) -> bool {
        let oldest = self
            .hosts
            .values()
            .filter(|h| h.status_at(now) != HostStatus::Live)
            .min_by_key(|h| h.last_seen)
            .map(|h| h.id.clone());
        match oldest {
            Some(id) => {
                self.hosts.remove(&id);
                true
            }
            None => false,
        }
    }

    /// Drop hosts offline for longer than [`AUTO_REMOVE_AFTER`].
    pub fn tick(&mut self, now: Instant) {
        self.hosts.retain(|_, h| {
            now.saturating_duration_since(h.last_seen) <= h.offline_after() + AUTO_REMOVE_AFTER
        });
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.hosts.remove(id).is_some()
    }

    pub fn remove_local(&mut self) {
        self.hosts.retain(|_, h| !h.local);
    }

    pub fn get(&self, id: &str) -> Option<&Host> {
        self.hosts.get(id)
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// This PC first, then live, stale, offline; ties by name (case-insensitive), then id.
    pub fn ordered(&self, now: Instant) -> Vec<&Host> {
        let mut v: Vec<&Host> = self.hosts.values().collect();
        v.sort_by_cached_key(|h| {
            (
                !h.local,
                h.status_at(now),
                h.name.to_lowercase(),
                h.id.clone(),
            )
        });
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtm_protocol::serde_json::Map;

    fn pkt(id: &str, seq: u64, ts: u64, metrics: &[(&str, Option<f64>)]) -> Packet {
        let mut p = Packet {
            v: 1,
            id: id.into(),
            host: format!("host-{id}"),
            os: "linux".into(),
            ts,
            seq,
            interval_ms: 1000,
            metrics: Map::new(),
            auth: None,
            extra: Map::new(),
        };
        for (k, v) in metrics {
            p.set_metric(k, Metric::percent(&k.to_uppercase(), *v));
        }
        p
    }

    #[test]
    fn views_switch_without_losing_history() {
        use crate::views::{DiskView, Views};
        use rtm_protocol::serde_json::json;
        let t = Instant::now();
        let mut r = Registry::default();
        for i in 1..=3u64 {
            let mut p = pkt(
                "a",
                i,
                10_000 + i * 1000,
                &[("gpu", Some(60.0)), ("gpu2", Some(20.0))],
            );
            let mut disk = Metric::rate_mbps("DISK", Some(i as f64));
            disk.detail = json!({"active_pct": i as f64 * 10.0}).as_object().cloned();
            p.set_metric("disk", disk);
            assert!(r.ingest(&p, "x", false, t));
        }
        let h = r.get("a").unwrap();
        let plain = Views::default();
        let keys: Vec<String> = h.shown_with(&plain).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["gpu", "gpu2", "disk"]);
        let v = Views {
            disk: DiskView::Active,
            combine_gpus: true,
            ..Views::default()
        };
        let shown = h.shown_with(&v);
        let keys: Vec<&str> = shown.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["gpu", "disk"], "gpu2 folded into gpu");
        assert_eq!(shown[0].1.as_ref().unwrap().v, Some(40.0));
        assert_eq!(shown[1].1.as_ref().unwrap().unit, "%");
        let series = h.series_key("disk", &v);
        let hist: Vec<Option<f64>> = h.history[&series].iter().copied().collect();
        assert_eq!(hist, [Some(10.0), Some(20.0), Some(30.0)]);
    }

    #[test]
    fn combined_gpus_ride_out_a_missing_gpu() {
        use crate::views::Views;
        let t = Instant::now();
        let mut r = Registry::default();
        let v = Views {
            combine_gpus: true,
            ..Views::default()
        };
        let two = [("gpu", Some(60.0)), ("gpu2", Some(20.0))];
        assert!(r.ingest(&pkt("a", 1, 10_000, &two), "x", false, t));
        // gpu2 missing for a packet: still combined, no gap in the history.
        let t1 = t + Duration::from_secs(1);
        assert!(r.ingest(&pkt("a", 2, 11_000, &[("gpu", Some(70.0))]), "x", false, t1));
        let h = r.get("a").unwrap();
        assert!(h.has_several_gpus());
        assert_eq!(h.series_key("gpu", &v), "gpu#all");
        let hist: Vec<Option<f64>> = h.history["gpu#all"].iter().copied().collect();
        assert_eq!(hist, [Some(40.0), Some(70.0)]);
        // A single-GPU host again once the static-detail TTL has passed.
        let t2 = t1 + crate::views::STATIC_DETAIL_TTL + Duration::from_secs(1);
        assert!(r.ingest(&pkt("a", 3, 12_000, &[("gpu", Some(70.0))]), "x", false, t2));
        assert_eq!(r.get("a").unwrap().series_key("gpu", &v), "gpu");
        assert!(
            !r.get("a").unwrap().has_several_gpus(),
            "no Combine GPUs checkbox"
        );
    }

    #[test]
    fn extras_are_not_folded_without_the_primary_gpu() {
        use crate::views::Views;
        let t = Instant::now();
        let mut r = Registry::default();
        let v = Views {
            combine_gpus: true,
            ..Views::default()
        };
        let p = pkt(
            "a",
            1,
            10_000,
            &[("gpu2", Some(20.0)), ("gpu3", Some(40.0))],
        );
        assert!(r.ingest(&p, "x", false, t));
        let keys: Vec<String> = r
            .get("a")
            .unwrap()
            .shown_with(&v)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys, ["gpu2", "gpu3"]);
    }

    #[test]
    fn gpu_secondary_is_the_view_not_shown() {
        use crate::views::{GpuView, Views};
        use rtm_protocol::serde_json::json;
        let t = Instant::now();
        let mut r = Registry::default();
        let mut p = pkt("a", 1, 10_000, &[("cpu", Some(5.0))]);
        let mut gpu = Metric::percent("GPU", Some(60.0));
        gpu.detail = json!({"vram_used_mb": 2000, "vram_total_mb": 8000})
            .as_object()
            .cloned();
        p.set_metric("gpu", gpu);
        assert!(r.ingest(&p, "x", false, t));
        let h = r.get("a").unwrap();
        let load = Views::default();
        assert_eq!(h.secondary("gpu", &load), Some(25.0));
        assert_eq!(h.secondary("cpu", &load), None);
        let mem = Views {
            gpu: GpuView::Memory,
            ..Views::default()
        };
        assert_eq!(h.secondary("gpu", &mem), Some(60.0));
        // No VRAM figures: no memory tick.
        let p = pkt("a", 2, 11_000, &[("gpu", Some(70.0))]);
        assert!(r.ingest(&p, "x", false, t));
        assert_eq!(r.get("a").unwrap().secondary("gpu", &load), None);
    }

    #[test]
    fn duplicates_restarts_and_history() {
        let t = Instant::now();
        let mut r = Registry::default();
        assert!(r.ingest(&pkt("a", 50, 10_000, &[("cpu", Some(1.0))]), "x", false, t));
        assert!(
            !r.ingest(&pkt("a", 50, 10_000, &[("cpu", Some(2.0))]), "x", false, t),
            "same seq"
        );
        assert!(
            !r.ingest(&pkt("a", 49, 9_000, &[]), "x", false, t),
            "reordered"
        );
        assert!(r.ingest(&pkt("a", 51, 11_000, &[("cpu", None)]), "x", false, t));
        assert!(
            r.ingest(&pkt("a", 0, 12_000, &[("cpu", Some(3.0))]), "x", false, t),
            "restart"
        );
        assert!(
            r.ingest(&pkt("a", 0, 100_000, &[("cpu", Some(4.0))]), "x", false, t),
            "new run"
        );
        assert_eq!(r.duplicates, 2);
        let h = r.get("a").unwrap();
        let hist: Vec<Option<f64>> = h.history["cpu"].iter().copied().collect();
        assert_eq!(hist, [Some(1.0), None, Some(3.0), Some(4.0)]);
        assert_eq!(h.history_max("cpu"), Some(4.0));
        for i in 1..=200 {
            r.ingest(
                &pkt("a", i, 100_000 + i * 1000, &[("cpu", Some(1.0))]),
                "x",
                false,
                t,
            );
        }
        assert_eq!(r.get("a").unwrap().history["cpu"].len(), HISTORY_LEN);
    }

    #[test]
    fn lifecycle_and_order() {
        let t = Instant::now();
        let mut r = Registry::default();
        r.ingest(&pkt("b", 1, 1, &[]), "x", false, t);
        r.ingest(
            &pkt("a", 1, 1, &[]),
            "x",
            false,
            t + Duration::from_secs(10),
        );
        r.ingest(&pkt("me", 1, 1, &[]), "this PC", true, t);
        let h = r.get("b").unwrap();
        assert_eq!(h.status_at(t + Duration::from_secs(2)), HostStatus::Live);
        assert_eq!(
            h.status_at(t + Duration::from_millis(3001)),
            HostStatus::Stale
        );
        assert_eq!(
            h.status_at(t + Duration::from_secs(31)),
            HostStatus::Offline
        );
        let names: Vec<&str> = r
            .ordered(t + Duration::from_secs(10))
            .iter()
            .map(|h| h.id.as_str())
            .collect();
        assert_eq!(
            names,
            ["me", "a", "b"],
            "local first, then live before stale"
        );
        r.tick(t + Duration::from_secs(10) + AUTO_REMOVE_AFTER + Duration::from_secs(31));
        assert!(r.is_empty());
    }

    #[test]
    fn full_table_evicts_oldest_non_live() {
        let t = Instant::now();
        let mut r = Registry::default();
        for i in 0..MAX_HOSTS {
            r.ingest(&pkt(&format!("h{i}"), 1, 1, &[]), "x", false, t);
        }
        assert!(!r.ingest(&pkt("new", 1, 1, &[]), "x", false, t), "all live");
        assert_eq!(r.rejected_hosts, 1);
        let later = t + Duration::from_secs(5);
        for i in 1..MAX_HOSTS {
            r.ingest(&pkt(&format!("h{i}"), 2, 2, &[]), "x", false, later);
        }
        assert!(r.ingest(&pkt("new", 1, 1, &[]), "x", false, later));
        assert!(r.get("h0").is_none(), "h0 was the stale one");
        assert_eq!(r.len(), MAX_HOSTS);
    }

    #[test]
    fn missing_metric_stays_as_placeholder_for_a_while() {
        let t = Instant::now();
        let mut r = Registry::default();
        r.ingest(
            &pkt("a", 1, 1000, &[("cpu", Some(1.0)), ("gpu", Some(2.0))]),
            "x",
            false,
            t,
        );
        r.ingest(
            &pkt("a", 2, 2000, &[("cpu", Some(1.0))]),
            "x",
            false,
            t + Duration::from_secs(1),
        );
        let shown = r.get("a").unwrap().shown_metrics();
        assert_eq!(shown.len(), 2);
        assert!(shown[1].0 == "gpu" && shown[1].1.is_none());
        r.ingest(
            &pkt("a", 3, 3000, &[("cpu", Some(1.0))]),
            "x",
            false,
            t + Duration::from_secs(12),
        );
        assert_eq!(r.get("a").unwrap().shown_metrics().len(), 1);
    }
}
