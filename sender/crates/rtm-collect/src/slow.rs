//! Static detail values (totals and names that rarely change) are sent only every
//! [`SLOW_EVERY`], and whenever they change, instead of in every packet (PROTOCOL.md: static
//! detail keys). Viewers keep the last value they saw.

use rtm_protocol::{Metric, Packet};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Detail keys treated as static, in any metric.
pub const STATIC_DETAIL_KEYS: &[&str] = &[
    "name",
    "total_mb",
    "swap_total_mb",
    "vram_total_mb",
    "max_freq_mhz",
];

/// How often a static value is repeated when it has not changed. Viewers keep a value for
/// three times this long (PROTOCOL.md).
pub const SLOW_EVERY: Duration = Duration::from_secs(30);

/// Remembers when each `(metric, key)` static value was last sent.
#[derive(Debug, Default)]
pub struct SlowDetail {
    sent: HashMap<(String, String), (Instant, Value)>,
}

/// The static values a [`SlowDetail::strip`] left in a tick's metrics: recorded as sent by
/// [`SlowDetail::record`] once the packet has gone out.
#[derive(Debug, Default)]
#[must_use = "pass to SlowDetail::record once the packet is sent"]
pub struct Kept(Vec<((String, String), Value)>);

impl SlowDetail {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes from `metrics` the static values that were sent, unchanged, less than
    /// [`SLOW_EVERY`] before `now`. Returns the ones left in, which count as sent only when
    /// [`SlowDetail::record`] finds them in the packet that went out.
    pub fn strip(&self, now: Instant, metrics: &mut [(String, Metric)]) -> Kept {
        let mut kept = Vec::new();
        for (key, m) in metrics.iter_mut() {
            let Some(d) = m.detail.as_mut() else { continue };
            for k in STATIC_DETAIL_KEYS {
                let Some(v) = d.get(*k) else { continue };
                let id = (key.clone(), (*k).to_string());
                let fresh = self
                    .sent
                    .get(&id)
                    .is_some_and(|(at, old)| old == v && now.duration_since(*at) < SLOW_EVERY);
                if fresh {
                    d.remove(*k);
                } else {
                    kept.push((id, v.clone()));
                }
            }
            if d.is_empty() {
                m.detail = None;
            }
        }
        Kept(kept)
    }

    /// Records as sent at `now` the values of `kept` that are still in `packet`: the packet
    /// may have been trimmed to fit (a value left out then is offered again next tick).
    /// Call only for a packet that was sent.
    pub fn record(&mut self, now: Instant, kept: Kept, packet: &Packet) {
        for ((metric, key), v) in kept.0 {
            let in_packet = packet
                .metrics
                .get(&metric)
                .and_then(|m| m.get("detail"))
                .and_then(|d| d.get(&key))
                .is_some();
            if in_packet {
                self.sent.insert((metric, key), (now, v));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mem(total: u64) -> Vec<(String, Metric)> {
        let d = json!({"used_mb": 10, "total_mb": total});
        vec![(
            "mem".into(),
            Metric::percent("MEM", Some(1.0)).with_detail(d.as_object().unwrap().clone()),
        )]
    }

    fn packet(metrics: &[(String, Metric)]) -> Packet {
        let mut p = Packet {
            v: 1,
            id: "a".into(),
            host: "h".into(),
            os: "linux".into(),
            ts: 0,
            seq: 0,
            interval_ms: 1000,
            metrics: Default::default(),
            auth: None,
            extra: Default::default(),
        };
        for (k, m) in metrics {
            p.set_metric(k, m.clone());
        }
        p
    }

    /// One tick: strip, "send" the packet, record.
    fn tick(s: &mut SlowDetail, at: Instant, m: &mut [(String, Metric)]) {
        let kept = s.strip(at, m);
        let p = packet(m);
        s.record(at, kept, &p);
    }

    #[test]
    fn static_values_are_sent_first_on_change_and_every_period() {
        let mut s = SlowDetail::new();
        let t0 = Instant::now();
        let has = |m: &[(String, Metric)]| m[0].1.detail.as_ref().unwrap().contains_key("total_mb");
        let mut m = mem(100);
        tick(&mut s, t0, &mut m);
        assert!(has(&m), "first packet");
        let mut m = mem(100);
        tick(&mut s, t0 + Duration::from_secs(1), &mut m);
        assert!(!has(&m), "unchanged, recently sent");
        assert!(m[0].1.detail.as_ref().unwrap().contains_key("used_mb"));
        let mut m = mem(200);
        tick(&mut s, t0 + Duration::from_secs(2), &mut m);
        assert!(has(&m), "changed");
        let mut m = mem(200);
        tick(&mut s, t0 + Duration::from_secs(2) + SLOW_EVERY, &mut m);
        assert!(has(&m), "period elapsed");
    }

    #[test]
    fn values_not_sent_are_offered_again() {
        let mut s = SlowDetail::new();
        let t0 = Instant::now();
        let has = |m: &[(String, Metric)]| m[0].1.detail.as_ref().unwrap().contains_key("total_mb");
        // Never sent (no sender): nothing recorded.
        let mut m = mem(100);
        let _unsent = s.strip(t0, &mut m);
        assert!(has(&m));
        let mut m = mem(100);
        let kept = s.strip(t0 + Duration::from_secs(1), &mut m);
        assert!(has(&m), "not recorded, so sent again");
        // Sent, but trimmed out of the packet: offered again.
        let mut trimmed = packet(&m);
        trimmed.metrics["mem"]
            .as_object_mut()
            .unwrap()
            .remove("detail");
        s.record(t0 + Duration::from_secs(1), kept, &trimmed);
        let mut m = mem(100);
        let kept = s.strip(t0 + Duration::from_secs(2), &mut m);
        assert!(has(&m), "trimmed out, so sent again");
        s.record(t0 + Duration::from_secs(2), kept, &packet(&m));
        let mut m = mem(100);
        let _ = s.strip(t0 + Duration::from_secs(3), &mut m);
        assert!(!has(&m), "sent whole, so held back");
    }
}
