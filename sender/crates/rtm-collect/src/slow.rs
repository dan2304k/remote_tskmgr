//! Static detail values (totals and names that rarely change) are sent only every
//! [`SLOW_EVERY`], and whenever they change, instead of in every packet (PROTOCOL.md: static
//! detail keys). Viewers keep the last value they saw.

use rtm_protocol::Metric;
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

impl SlowDetail {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes from `metrics` the static values that were sent, unchanged, less than
    /// [`SLOW_EVERY`] before `now`; records the ones that stay.
    pub fn apply(&mut self, now: Instant, metrics: &mut [(String, Metric)]) {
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
                    self.sent.insert(id, (now, v.clone()));
                }
            }
            if d.is_empty() {
                m.detail = None;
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

    #[test]
    fn static_values_are_sent_first_on_change_and_every_period() {
        let mut s = SlowDetail::new();
        let t0 = Instant::now();
        let has = |m: &[(String, Metric)]| m[0].1.detail.as_ref().unwrap().contains_key("total_mb");
        let mut m = mem(100);
        s.apply(t0, &mut m);
        assert!(has(&m), "first packet");
        let mut m = mem(100);
        s.apply(t0 + Duration::from_secs(1), &mut m);
        assert!(!has(&m), "unchanged, recently sent");
        assert!(m[0].1.detail.as_ref().unwrap().contains_key("used_mb"));
        let mut m = mem(200);
        s.apply(t0 + Duration::from_secs(2), &mut m);
        assert!(has(&m), "changed");
        let mut m = mem(200);
        s.apply(t0 + Duration::from_secs(2) + SLOW_EVERY, &mut m);
        assert!(has(&m), "period elapsed");
    }
}
