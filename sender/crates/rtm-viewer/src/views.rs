//! Alternative views of well-known metrics, as in the phone viewer: disk as throughput or
//! active time, network as MB/s, Mbps or utilization, several GPUs combined into one. Every
//! view is derived from each packet as it arrives (see `Registry::ingest_with`), so switching
//! views is instant and keeps the history. Also the static-detail cache (PROTOCOL.md "Static
//! detail keys").

use rtm_protocol::serde_json::{Map, Value};
use rtm_protocol::Metric;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiskView {
    /// read + write MB/s (the metric's own value).
    #[default]
    Throughput,
    /// Active time of the busiest physical disk, % (`detail.active_pct`).
    Active,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetView {
    /// received + sent MB/s (the metric's own value).
    #[default]
    Megabytes,
    /// received + sent Mbps (MB/s x 8).
    Megabits,
    /// Utilization of the busiest link, % of its link speed (`detail.util_pct`).
    Utilization,
}

impl DiskView {
    pub fn next(self) -> Self {
        match self {
            Self::Throughput => Self::Active,
            Self::Active => Self::Throughput,
        }
    }
    /// Config spelling (`[viewer] disk_view`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Throughput => "throughput",
            Self::Active => "active",
        }
    }
    /// From the config spelling; anything else is the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "active" => Self::Active,
            _ => Self::Throughput,
        }
    }
}

impl NetView {
    pub fn next(self) -> Self {
        match self {
            Self::Megabytes => Self::Megabits,
            Self::Megabits => Self::Utilization,
            Self::Utilization => Self::Megabytes,
        }
    }
    /// Config spelling (`[viewer] net_view`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Megabytes => "mbytes",
            Self::Megabits => "mbits",
            Self::Utilization => "utilization",
        }
    }
    /// From the config spelling; anything else is the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "mbits" => Self::Megabits,
            "utilization" => Self::Utilization,
            _ => Self::Megabytes,
        }
    }
}

/// How GPU rows (`gpu`, `gpu2`, ..., and the combined one) are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuView {
    /// Utilization % (the metric's own value).
    #[default]
    Utilization,
    /// Dedicated memory in use, % of the total (`vram_used_mb` / `vram_total_mb`).
    Memory,
}

impl GpuView {
    pub fn next(self) -> Self {
        match self {
            Self::Utilization => Self::Memory,
            Self::Memory => Self::Utilization,
        }
    }
    /// Config spelling (`[viewer] gpu_view`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Utilization => "utilization",
            Self::Memory => "memory",
        }
    }
    /// From the config spelling; anything else is the default.
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "memory" => Self::Memory,
            _ => Self::Utilization,
        }
    }
}

/// The chosen views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Views {
    pub disk: DiskView,
    pub net: NetView,
    pub gpu: GpuView,
    /// Show `gpu`, `gpu2`, ... as one `gpu` item (mean utilization).
    pub combine_gpus: bool,
}

impl Views {
    /// Switch `key` to its next view (a click on a disk, network or GPU row; one GPU view
    /// for every GPU). False for a key with a single view.
    pub fn cycle(&mut self, key: &str) -> bool {
        match key {
            "disk" => self.disk = self.disk.next(),
            "net" => self.net = self.net.next(),
            k if is_gpu(k) => self.gpu = self.gpu.next(),
            _ => return false,
        }
        true
    }

    /// The history series shown for metric `key`: `key`, or a derived one in `available`.
    pub fn series_for(&self, key: &str, available: impl Fn(&str) -> bool) -> String {
        let base = if key == "gpu" && self.combine_gpus && available(GPU_ALL) {
            GPU_ALL
        } else {
            key
        };
        let s = match key {
            "disk" if self.disk == DiskView::Active => DISK_ACTIVE.to_string(),
            "net" if self.net == NetView::Megabits => NET_MBIT.to_string(),
            "net" if self.net == NetView::Utilization => NET_UTIL.to_string(),
            k if is_gpu(k) && self.gpu == GpuView::Memory => gpu_memory_series(base),
            _ => return base.to_string(),
        };
        if available(&s) {
            s
        } else {
            base.to_string()
        }
    }
}

/// Derived series keys. `#` keeps them apart from wire metric keys, which cannot hold it.
pub const DISK_ACTIVE: &str = "disk#active";
pub const NET_MBIT: &str = "net#mbit";
pub const NET_UTIL: &str = "net#util";
pub const GPU_ALL: &str = "gpu#all";

/// The GPU memory series of GPU metric or series `gpu` (`gpu2` -> `gpu2#mem`).
pub fn gpu_memory_series(gpu: &str) -> String {
    format!("{gpu}#mem")
}

/// Metric keys that have more than one view (click a row to cycle).
pub fn has_alternate_views(key: &str) -> bool {
    key == "disk" || key == "net" || is_gpu(key)
}

/// `gpu`, `gpu2`, `gpu3`, ...
pub fn is_gpu(key: &str) -> bool {
    key == "gpu" || is_extra_gpu(key)
}

/// `gpu2`, `gpu3`, ...
pub fn is_extra_gpu(key: &str) -> bool {
    key.strip_prefix("gpu")
        .and_then(|n| n.parse::<u32>().ok().filter(|&n| n >= 2).map(|n| (n, key)))
        .is_some_and(|(n, key)| key == format!("gpu{n}"))
}

/// The metric key of a series (`disk#active` -> `disk`).
pub fn base_key(series: &str) -> &str {
    series.split('#').next().unwrap_or(series)
}

fn num(d: Option<&Map<String, Value>>, key: &str) -> Option<f64> {
    d?.get(key)?.as_f64().filter(|v| v.is_finite())
}

fn derived(v: Option<f64>, unit: &str, from: &Metric, max: Option<f64>) -> Metric {
    Metric {
        v,
        unit: unit.into(),
        label: from.label.clone(),
        min: Some(0.0),
        max,
        detail: from.detail.clone(),
    }
}

/// Every derived series of one packet's metrics (detail already merged with the static
/// cache). A value the sender does not report (older sender) is `None`.
pub fn derive_series(metrics: &[(String, Metric)]) -> Vec<(String, Metric)> {
    let get = |k: &str| metrics.iter().find(|(m, _)| m == k).map(|(_, m)| m);
    let mut out = Vec::new();
    if let Some(d) = get("disk") {
        let v = num(d.detail.as_ref(), "active_pct");
        out.push((DISK_ACTIVE.into(), derived(v, "%", d, Some(100.0))));
    }
    if let Some(n) = get("net") {
        out.push((
            NET_MBIT.into(),
            derived(n.v.map(|v| v * 8.0), "Mbps", n, None),
        ));
        let v = num(n.detail.as_ref(), "util_pct");
        out.push((NET_UTIL.into(), derived(v, "%", n, Some(100.0))));
    }
    // Derived for one GPU too, so the combined history has no gaps while a multi-GPU host
    // briefly reports fewer GPUs; `Host` decides when it is shown.
    let combined = combine_gpus_min(metrics, 1);
    for (k, m) in metrics.iter().filter(|(k, _)| is_gpu(k)) {
        out.push((gpu_memory_series(k), gpu_memory(m)));
    }
    if let Some(g) = combined {
        out.push((gpu_memory_series(GPU_ALL), gpu_memory(&g)));
        out.push((GPU_ALL.into(), g));
    }
    out
}

/// GPU metric `gpu` as its memory use: `vram_used_mb` / `vram_total_mb` in %, labelled
/// `VRAM` (`VRAM2`, ... for `GPU2`, ...). `None` when either figure is not reported.
pub fn gpu_memory(gpu: &Metric) -> Metric {
    let d = gpu.detail.as_ref();
    let v = match (num(d, "vram_used_mb"), num(d, "vram_total_mb")) {
        (Some(u), Some(t)) if t > 0.0 => Some((u / t * 100.0).clamp(0.0, 100.0)),
        _ => None,
    };
    let label = match gpu.label.strip_prefix("GPU") {
        Some(rest) => format!("VRAM{rest}"),
        None => "VRAM".into(),
    };
    Metric {
        v,
        unit: "%".into(),
        label,
        min: Some(0.0),
        max: Some(100.0),
        detail: gpu.detail.clone(),
    }
}

/// `gpu`, `gpu2`, ... as one metric (mean utilization of those with a value, VRAM summed),
/// or `None` with fewer than two GPUs.
pub fn combine_gpus(metrics: &[(String, Metric)]) -> Option<Metric> {
    combine_gpus_min(metrics, 2)
}

/// [`combine_gpus`] for packets with at least `min` GPUs.
fn combine_gpus_min(metrics: &[(String, Metric)], min: usize) -> Option<Metric> {
    let gpus: Vec<&(String, Metric)> = metrics
        .iter()
        .filter(|(k, _)| k == "gpu" || is_extra_gpu(k))
        .collect();
    if gpus.is_empty() || gpus.len() < min {
        return None;
    }
    let mut d = Map::new();
    d.insert("gpus".into(), Value::from(gpus.len()));
    // VRAM of the GPUs that report both figures, so used and total cover the same GPUs (an
    // amdgpu GPU asleep or an Intel one reports neither; the others still give a memory %).
    let vram: Vec<(f64, f64)> = gpus
        .iter()
        .filter_map(|(_, m)| {
            let d = m.detail.as_ref();
            Some((num(d, "vram_used_mb")?, num(d, "vram_total_mb")?))
        })
        .collect();
    if !vram.is_empty() {
        let used: f64 = vram.iter().map(|v| v.0).sum();
        let total: f64 = vram.iter().map(|v| v.1).sum();
        d.insert("vram_used_mb".into(), Value::from(used.round() as u64));
        d.insert("vram_total_mb".into(), Value::from(total.round() as u64));
        d.insert("vram_gpus".into(), Value::from(vram.len()));
    }
    let vals: Vec<f64> = gpus
        .iter()
        .filter_map(|(_, m)| m.v.filter(|v| v.is_finite()))
        .collect();
    for (k, m) in &gpus {
        let mut e = Map::new();
        e.insert(
            "util".into(),
            m.v.map_or(Value::Null, |v| {
                rtm_protocol::serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
            }),
        );
        if let Some(n) = m
            .detail
            .as_ref()
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
        {
            e.insert("name".into(), Value::from(n));
        }
        d.insert(k.clone(), Value::Object(e));
    }
    let first = gpus
        .iter()
        .find(|(k, _)| k == "gpu")
        .unwrap_or(&gpus[0])
        .1
        .label
        .clone();
    Some(Metric {
        v: (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64),
        unit: "%".into(),
        label: first,
        min: Some(0.0),
        max: Some(100.0),
        detail: Some(d),
    })
}

/// Detail keys a sender may send only every 30 s; the viewer keeps the last value.
pub const STATIC_DETAIL_KEYS: &[&str] = &[
    "name",
    "total_mb",
    "swap_total_mb",
    "vram_total_mb",
    "max_freq_mhz",
];

/// How long a cached static value is kept (3 x the senders' 30 s repeat period).
pub const STATIC_DETAIL_TTL: Duration = Duration::from_secs(90);

/// Last value and time of every static detail key, per metric, of one host.
#[derive(Debug, Clone, Default)]
pub struct StaticDetail {
    seen: HashMap<String, HashMap<&'static str, (Value, Instant)>>,
}

impl StaticDetail {
    /// Fill static values the packet left out from earlier packets (for [`STATIC_DETAIL_TTL`])
    /// and record the ones it carries. Static keys come first in a detail map, so the
    /// details do not reorder between packets.
    pub fn apply(&mut self, metrics: &mut [(String, Metric)], now: Instant) {
        for (key, m) in metrics.iter_mut() {
            let cache = self.seen.entry(key.clone()).or_default();
            let mut statics = Map::new();
            for k in STATIC_DETAIL_KEYS {
                if let Some(v) = m.detail.as_ref().and_then(|d| d.get(*k)) {
                    cache.insert(k, (v.clone(), now));
                    statics.insert((*k).into(), v.clone());
                    continue;
                }
                match cache.get(k) {
                    Some((v, at)) if now.saturating_duration_since(*at) <= STATIC_DETAIL_TTL => {
                        statics.insert((*k).into(), v.clone());
                    }
                    Some(_) => {
                        cache.remove(k);
                    }
                    None => {}
                }
            }
            if statics.is_empty() {
                continue;
            }
            if let Some(d) = m.detail.take() {
                for (k, v) in d {
                    statics.entry(k).or_insert(v);
                }
            }
            m.detail = Some(statics);
        }
        let keys: Vec<&String> = metrics.iter().map(|(k, _)| k).collect();
        self.seen.retain(|k, c| {
            keys.contains(&k)
                || c.values()
                    .any(|(_, at)| now.saturating_duration_since(*at) <= STATIC_DETAIL_TTL)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtm_protocol::serde_json::json;

    fn m(v: Option<f64>, unit: &str, label: &str, detail: Value) -> Metric {
        Metric {
            v,
            unit: unit.into(),
            label: label.into(),
            min: None,
            max: None,
            detail: detail.as_object().cloned(),
        }
    }

    fn sample(mem_total: Option<u64>) -> Vec<(String, Metric)> {
        let mut mem = json!({"used_mb": 10});
        if let Some(t) = mem_total {
            mem["total_mb"] = json!(t);
        }
        vec![
            ("mem".into(), m(Some(5.0), "%", "MEM", mem)),
            (
                "disk".into(),
                m(Some(10.0), "MB/s", "DISK", json!({"active_pct": 42.5})),
            ),
            (
                "net".into(),
                m(Some(1.5), "MB/s", "NET", json!({"util_pct": 12.0})),
            ),
            (
                "gpu".into(),
                m(
                    Some(60.0),
                    "%",
                    "GPU",
                    json!({"name": "A", "vram_total_mb": 8000}),
                ),
            ),
            (
                "gpu2".into(),
                m(
                    Some(20.0),
                    "%",
                    "GPU2",
                    json!({"name": "B", "vram_total_mb": 4000}),
                ),
            ),
            (
                "gpu3".into(),
                m(None, "%", "GPU3", json!({"vram_total_mb": 2000})),
            ),
        ]
    }

    #[test]
    fn series() {
        let d: HashMap<String, Metric> = derive_series(&sample(None)).into_iter().collect();
        assert_eq!(d[DISK_ACTIVE].v, Some(42.5));
        assert_eq!(d[DISK_ACTIVE].unit, "%");
        assert_eq!(d[NET_MBIT].v, Some(12.0));
        assert_eq!(d[NET_MBIT].unit, "Mbps");
        assert_eq!(d[NET_UTIL].v, Some(12.0));
        let g = &d[GPU_ALL];
        assert_eq!(g.v, Some(40.0), "null GPU left out of the mean");
        let gd = g.detail.as_ref().unwrap();
        assert_eq!(gd["gpus"], 3);
        assert!(
            gd.get("vram_total_mb").is_none() && gd.get("vram_used_mb").is_none(),
            "no GPU reports both figures"
        );
        assert_eq!(gd["gpu2"]["name"], "B");
        assert!(combine_gpus(&sample(None)[..4]).is_none(), "one GPU");
    }

    #[test]
    fn gpu_memory_series() {
        let d: HashMap<String, Metric> = derive_series(&sample(None)).into_iter().collect();
        let mut s = sample(None);
        for (k, m) in s.iter_mut().filter(|(k, _)| k.starts_with("gpu")) {
            let used = if k == "gpu3" { None } else { Some(2000) };
            if let (Some(u), Some(d)) = (used, m.detail.as_mut()) {
                d.insert("vram_used_mb".into(), json!(u));
            }
        }
        let with_used: HashMap<String, Metric> = derive_series(&s).into_iter().collect();
        assert_eq!(d["gpu#mem"].v, None, "no vram_used_mb");
        assert_eq!(with_used["gpu#mem"].v, Some(25.0));
        assert_eq!(with_used["gpu#mem"].label, "VRAM");
        assert_eq!(with_used["gpu2#mem"].label, "VRAM2");
        assert_eq!(with_used["gpu2#mem"].v, Some(50.0));
        assert_eq!(with_used["gpu3#mem"].v, None);
        // gpu3 reports no used figure: the others give 4000 of 12000 MB.
        let all_mem = with_used["gpu#all#mem"].v.unwrap();
        assert!((all_mem - 100.0 / 3.0).abs() < 1e-9, "{all_mem}");
        assert_eq!(with_used[GPU_ALL].detail.as_ref().unwrap()["vram_gpus"], 2);
        let v = Views {
            gpu: GpuView::Memory,
            combine_gpus: true,
            ..Views::default()
        };
        let all = |_: &str| true;
        assert_eq!(v.series_for("gpu", all), "gpu#all#mem");
        assert_eq!(v.series_for("gpu2", all), "gpu2#mem");
        let mut c = Views::default();
        assert!(c.cycle("gpu2"));
        assert_eq!(c.gpu, GpuView::Memory);
        for g in ["utilization", "memory"] {
            assert_eq!(GpuView::parse(g).as_str(), g);
        }
    }

    #[test]
    fn view_cycling_and_series_choice() {
        let mut v = Views::default();
        assert_eq!(v.series_for("disk", |_| true), "disk");
        assert!(v.cycle("disk"));
        assert_eq!(v.series_for("disk", |_| true), DISK_ACTIVE);
        assert_eq!(v.series_for("disk", |_| false), "disk", "series missing");
        assert!(v.cycle("net") && v.cycle("net"));
        assert_eq!(v.net, NetView::Utilization);
        assert!(v.cycle("net"));
        assert_eq!(v.net, NetView::Megabytes);
        assert!(!v.cycle("cpu"));
        for s in ["active", "throughput"] {
            assert_eq!(DiskView::parse(s).as_str(), s);
        }
        for s in ["mbytes", "mbits", "utilization"] {
            assert_eq!(NetView::parse(s).as_str(), s);
        }
        assert_eq!(NetView::parse("bogus"), NetView::Megabytes);
    }

    #[test]
    fn extra_gpu_keys() {
        assert!(is_extra_gpu("gpu2") && is_extra_gpu("gpu12"));
        for k in ["gpu", "gpu1", "gpu02", "gpux", "cpu2"] {
            assert!(!is_extra_gpu(k), "{k}");
        }
        assert_eq!(base_key("disk#active"), "disk");
        assert_eq!(base_key("cpu"), "cpu");
    }

    #[test]
    fn static_values_are_kept_for_a_while() {
        let mut c = StaticDetail::default();
        let t0 = Instant::now();
        let mut a = sample(Some(32768));
        c.apply(&mut a, t0);
        let mut b = sample(None);
        c.apply(&mut b, t0 + Duration::from_secs(89));
        let d = b[0].1.detail.as_ref().unwrap();
        assert_eq!(d["total_mb"], 32768);
        assert_eq!(d.keys().next().unwrap(), "total_mb", "static keys first");
        let mut b = sample(None);
        c.apply(&mut b, t0 + Duration::from_secs(200));
        assert!(b[0].1.detail.as_ref().unwrap().get("total_mb").is_none());
    }
}
