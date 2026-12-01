//! Text and scaling for the dashboard. Pure functions, tested without a GUI.

use crate::intake::clean;
use rtm_protocol::serde_json::{Map, Value};
use rtm_protocol::Metric;
use std::time::Duration;

/// "23 %", "1.25 MB/s", "3d 4h", "61 °C", "–" for no value.
pub fn value(v: Option<f64>, unit: &str) -> String {
    let Some(v) = v.filter(|v| v.is_finite()) else {
        return "–".into();
    };
    match unit {
        "%" => format!("{v:.0} %"),
        "s" => uptime(v),
        "°C" => format!("{v:.0} °C"),
        "" => number(v),
        u => format!("{} {u}", number(v)),
    }
}

/// Two significant decimals for small values, fewer as they grow.
pub fn number(v: f64) -> String {
    let a = v.abs();
    if a == 0.0 || a >= 100.0 {
        format!("{v:.0}")
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// Seconds as "45 s", "12 min", "4 h 12 min", "3 d 4 h".
pub fn uptime(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{s} s")
    }
}

/// A sender interval: "1 s", "15 s", "200 ms", "2 min".
pub fn interval(d: Duration) -> String {
    let ms = d.as_millis() as u64;
    if ms < 1000 || !ms.is_multiple_of(1000) {
        format!("{ms} ms")
    } else if ms < 120_000 {
        format!("{} s", ms / 1000)
    } else {
        format!("{} min", ms / 60_000)
    }
}

/// "just now", "12 s ago", "3 min ago", "2 h ago".
pub fn ago(d: Duration) -> String {
    let s = d.as_secs();
    if s < 2 {
        "just now".into()
    } else if s < 120 {
        format!("{s} s ago")
    } else if s < 7200 {
        format!("{} min ago", s / 60)
    } else {
        format!("{} h ago", s / 3600)
    }
}

/// How full a bar is (0..=1), or `None` for metrics drawn as a plain number (uptime). With
/// `max` absent the scale is the largest recent sample (`hist_max`).
pub fn fraction(m: &Metric, hist_max: Option<f64>) -> Option<f32> {
    if m.unit == "s" {
        return None;
    }
    let min = m.min.unwrap_or(0.0);
    let max = m.max.or(hist_max).filter(|x| x.is_finite())?;
    let v = m.v?;
    if max <= min {
        return Some(if v > min { 1.0 } else { 0.0 });
    }
    Some(((v - min) / (max - min)).clamp(0.0, 1.0) as f32)
}

/// Warning level for colouring: percentages and temperatures only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Normal,
    Warn,
    Hot,
    /// Not a load-like unit: one neutral colour.
    Neutral,
}

pub fn level(m: &Metric) -> Level {
    let Some(v) = m.v else { return Level::Neutral };
    let (warn, hot) = match m.unit.as_str() {
        "%" => (60.0, 85.0),
        "°C" => (70.0, 85.0),
        _ => return Level::Neutral,
    };
    if v >= hot {
        Level::Hot
    } else if v >= warn {
        Level::Warn
    } else {
        Level::Normal
    }
}

/// Most rows a detail table shows per metric.
pub const MAX_DETAIL_ROWS: usize = 24;
/// Most list items shown inline ("12, 44, 8, …").
const MAX_LIST_ITEMS: usize = 16;

fn scalar(v: &Value) -> String {
    match v {
        Value::Null => "–".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if n.is_f64() => n.as_f64().map(number).unwrap_or_default(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => clean(s).chars().take(64).collect(),
        Value::Array(a) => {
            let mut s: Vec<String> = a.iter().take(MAX_LIST_ITEMS).map(scalar).collect();
            if a.len() > MAX_LIST_ITEMS {
                s.push("…".into());
            }
            s.join(", ")
        }
        Value::Object(_) => "{…}".into(),
    }
}

/// `detail` flattened to (key, text) rows: nested objects become "disks.sda.read_mbps".
/// Keys are cleaned; at most [`MAX_DETAIL_ROWS`].
pub fn detail_rows(detail: &Map<String, Value>) -> Vec<(String, String)> {
    fn walk(prefix: &str, m: &Map<String, Value>, out: &mut Vec<(String, String)>, depth: usize) {
        for (k, v) in m {
            if out.len() >= MAX_DETAIL_ROWS {
                return;
            }
            let key = if prefix.is_empty() {
                clean(k)
            } else {
                format!("{prefix}.{}", clean(k))
            };
            match v {
                Value::Object(o) if depth < 3 => walk(&key, o, out, depth + 1),
                _ => out.push((key, scalar(v))),
            }
        }
    }
    let mut out = Vec::new();
    walk("", detail, &mut out, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtm_protocol::serde_json::json;

    #[test]
    fn values() {
        assert_eq!(value(Some(23.4), "%"), "23 %");
        assert_eq!(value(None, "%"), "–");
        assert_eq!(value(Some(f64::NAN), "%"), "–");
        assert_eq!(value(Some(1.254), "MB/s"), "1.25 MB/s");
        assert_eq!(value(Some(14.2), "MB/s"), "14.2 MB/s");
        assert_eq!(value(Some(250.0), "MB/s"), "250 MB/s");
        assert_eq!(value(Some(0.0), "MB/s"), "0 MB/s");
        assert_eq!(value(Some(61.4), "°C"), "61 °C");
        assert_eq!(value(Some(1.5), ""), "1.50");
        assert_eq!(value(Some(3.0 * 86400.0 + 4.0 * 3600.0), "s"), "3 d 4 h");
        assert_eq!(uptime(4.0 * 3600.0 + 12.0 * 60.0), "4 h 12 min");
        assert_eq!(uptime(59.0), "59 s");
        assert_eq!(interval(Duration::from_millis(100)), "100 ms");
        assert_eq!(interval(Duration::from_millis(1500)), "1500 ms");
        assert_eq!(interval(Duration::from_secs(30)), "30 s");
        assert_eq!(interval(Duration::from_secs(600)), "10 min");
        assert_eq!(ago(Duration::from_secs(1)), "just now");
        assert_eq!(ago(Duration::from_secs(90)), "90 s ago");
        assert_eq!(ago(Duration::from_secs(600)), "10 min ago");
    }

    #[test]
    fn fractions_and_levels() {
        let mut m = Metric::percent("CPU", Some(50.0));
        assert_eq!(fraction(&m, None), Some(0.5));
        assert_eq!(level(&m), Level::Normal);
        m.v = Some(90.0);
        assert_eq!(level(&m), Level::Hot);
        m.v = Some(150.0);
        assert_eq!(fraction(&m, None), Some(1.0));
        let mut r = Metric::rate_mbps("DISK", Some(5.0));
        assert_eq!(fraction(&r, None), None, "auto scale with no history yet");
        assert_eq!(fraction(&r, Some(20.0)), Some(0.25));
        assert_eq!(level(&r), Level::Neutral);
        r.v = Some(0.0);
        assert_eq!(fraction(&r, Some(0.0)), Some(0.0));
        let up = Metric {
            v: Some(100.0),
            unit: "s".into(),
            label: "UP".into(),
            min: None,
            max: None,
            detail: None,
        };
        assert_eq!(fraction(&up, Some(100.0)), None);
    }

    #[test]
    fn details_flatten() {
        let d = json!({
            "cores": (0..20).collect::<Vec<i32>>(),
            "freq_mhz": 3800,
            "name": "GPU\u{202E}x",
            "disks": {"sda": {"read_mbps": 1.5, "write_mbps": 0}},
        });
        let rows = detail_rows(d.as_object().unwrap());
        let get = |k: &str| rows.iter().find(|(r, _)| r == k).map(|(_, v)| v.as_str());
        assert!(get("cores").unwrap().ends_with("15, …"));
        assert_eq!(get("freq_mhz"), Some("3800"));
        assert_eq!(get("name"), Some("GPUx"));
        assert_eq!(get("disks.sda.read_mbps"), Some("1.50"));
        let many: Map<String, Value> = (0..50).map(|i| (format!("k{i}"), json!(i))).collect();
        assert_eq!(detail_rows(&many).len(), MAX_DETAIL_ROWS);
    }
}
