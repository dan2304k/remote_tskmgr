//! Untrusted bytes in, checked packet out. Enforces the "Viewer limits" of PROTOCOL.md, the
//! optional shared-secret auth and its replay rules. No I/O and no clock of its own: callers
//! pass the wall-clock time, so everything here is unit tested.

use rtm_protocol::serde_json::{self, Value};
use rtm_protocol::{Metric, Packet, ProtocolError};

/// Largest datagram / TCP line accepted.
pub const MAX_PACKET_BYTES: usize = 8192;
/// Deepest JSON nesting accepted (the packet object is depth 1).
pub const MAX_DEPTH: usize = 16;
/// Most metrics in one packet.
pub const MAX_METRICS: usize = 32;
/// Longest `id` / `host`, in characters.
pub const MAX_ID_LEN: usize = 64;
/// Longest metric `label` / `unit`, in characters.
pub const MAX_LABEL_LEN: usize = 12;
pub const MAX_UNIT_LEN: usize = 8;
/// With a secret set, a signed packet whose `ts` is further than this from our clock is
/// rejected ("stale timestamp").
pub const AUTH_CLOCK_WINDOW_MS: u64 = 5 * 60 * 1000;

/// Why a packet was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// Too large, not UTF-8 / JSON, too deep, or breaks a structural limit.
    Parse(String),
    /// Protocol version other than 1.
    Version(u32),
    /// A secret is set and `auth` is missing, wrong, stale or replayed.
    Auth(String),
}

impl std::fmt::Display for Reject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reject::Parse(s) | Reject::Auth(s) => f.write_str(s),
            Reject::Version(v) => write!(f, "incompatible sender (protocol version {v})"),
        }
    }
}

/// A metric key the viewer keeps: `^[a-z][a-z0-9_]{0,31}$`.
pub fn valid_metric_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// Whether the JSON text nests no deeper than `max` (objects and arrays; strings skipped).
/// Runs before decoding so a hostile packet cannot make the parser recurse deeply.
pub fn depth_ok(text: &str, max: usize) -> bool {
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    for &c in text.as_bytes() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// Strip control characters and Unicode bidi overrides/isolates from a string for display.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
        })
        .collect()
}

/// A number no verifier can re-serialise byte for byte: an integer outside the signed 64-bit
/// range (PROTOCOL.md, Auth). `-0` already fails the HMAC (serde_json reads it as `0`).
fn auth_unsafe_number(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_u64().is_some_and(|u| u > i64::MAX as u64),
        Value::Array(a) => a.iter().any(auth_unsafe_number),
        Value::Object(o) => o.values().any(auth_unsafe_number),
        _ => false,
    }
}

/// Decode and structurally check one packet (size, UTF-8, depth, JSON, version, metric
/// shapes, length limits). Metric keys outside the allowed pattern are kept here (the HMAC
/// covers them) and dropped by [`displayable_metrics`].
pub fn parse(bytes: &[u8]) -> Result<Packet, Reject> {
    if bytes.len() > MAX_PACKET_BYTES {
        return Err(Reject::Parse(format!(
            "packet larger than {MAX_PACKET_BYTES} bytes ({})",
            bytes.len()
        )));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|e| Reject::Parse(format!("not valid UTF-8 ({e})")))?;
    let text = text.trim_end_matches(['\r', '\n']);
    if !depth_ok(text, MAX_DEPTH) {
        return Err(Reject::Parse(format!(
            "JSON nested deeper than {MAX_DEPTH}"
        )));
    }
    let p = match Packet::from_json(text) {
        Ok(p) => p,
        Err(ProtocolError::Version(v)) => return Err(Reject::Version(v)),
        Err(e) => return Err(Reject::Parse(e.to_string())),
    };
    if p.id.trim().is_empty() {
        return Err(Reject::Parse("empty id".into()));
    }
    if p.id.chars().count() > MAX_ID_LEN || p.host.chars().count() > MAX_ID_LEN {
        return Err(Reject::Parse(format!(
            "id or host longer than {MAX_ID_LEN} characters"
        )));
    }
    if p.metrics.len() > MAX_METRICS {
        return Err(Reject::Parse(format!(
            "{} metrics (at most {MAX_METRICS})",
            p.metrics.len()
        )));
    }
    for (k, m) in &p.metrics {
        let label = m.get("label").and_then(Value::as_str).unwrap_or("");
        let unit = m.get("unit").and_then(Value::as_str).unwrap_or("");
        if label.chars().count() > MAX_LABEL_LEN || unit.chars().count() > MAX_UNIT_LEN {
            return Err(Reject::Parse(format!("metric {k}: label or unit too long")));
        }
    }
    Ok(p)
}

/// The packet's metrics in packet order, typed, with invalid keys dropped and label/unit
/// cleaned for display.
pub fn displayable_metrics(p: &Packet) -> Vec<(String, Metric)> {
    p.metrics
        .iter()
        .filter(|(k, _)| valid_metric_key(k))
        .filter_map(|(k, v)| {
            let mut m: Metric = serde_json::from_value(v.clone()).ok()?;
            m.label = clean(&m.label);
            m.unit = clean(&m.unit);
            m.v = m.v.filter(|v| v.is_finite());
            Some((k.clone(), m))
        })
        .collect()
}

/// Auth check for a parsed packet when a secret is set: HMAC first, then the clock window.
/// The replay rule (strictly increasing `ts` per id) needs per-host state and lives in
/// [`crate::Hub`].
pub fn check_auth(p: &Packet, secret: &str, now_ms: u64) -> Result<(), Reject> {
    let host = clean(&p.host);
    if p.auth.is_none() {
        return Err(Reject::Auth(format!(
            "packet from \"{host}\" has no auth but a shared secret is set"
        )));
    }
    let whole = serde_json::to_value(p).map_err(|e| Reject::Parse(e.to_string()))?;
    if auth_unsafe_number(&whole) {
        return Err(Reject::Auth(format!(
            "packet from \"{host}\" cannot be verified: integer outside the 64-bit range"
        )));
    }
    if !p.verify(secret) {
        return Err(Reject::Auth(format!(
            "auth mismatch for \"{host}\" (check the shared secret)"
        )));
    }
    let skew = p.ts as i128 - now_ms as i128;
    if skew.unsigned_abs() > AUTH_CLOCK_WINDOW_MS as u128 {
        return Err(Reject::Auth(format!(
            "stale timestamp from \"{host}\" ({} s off this PC's clock)",
            skew / 1000
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet_json(extra_metrics: &str) -> String {
        format!(
            r#"{{"v":1,"id":"abc","host":"box","os":"linux","ts":1000,"seq":1,"interval_ms":1000,
            "metrics":{{"cpu":{{"v":12.5,"unit":"%","label":"CPU","max":100}}{extra_metrics}}}}}"#
        )
    }

    #[test]
    fn golden_examples() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../protocol/examples");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let bytes = std::fs::read(&path).unwrap();
            let res = parse(&bytes);
            if name.starts_with("valid_") {
                assert!(res.is_ok(), "{name}: {res:?}");
            } else if name.starts_with("invalid_") {
                assert!(res.is_err(), "{name}");
            }
            n += 1;
        }
        assert!(n >= 8);
        let signed = parse(&std::fs::read(dir.join("valid_with_auth.json")).unwrap()).unwrap();
        // The HMAC is good; only the clock window would reject this old test vector.
        assert!(check_auth(&signed, "correct horse", signed.ts + 1000).is_ok());
        assert!(matches!(
            check_auth(&signed, "wrong", signed.ts),
            Err(Reject::Auth(m)) if m.contains("mismatch")
        ));
        assert!(matches!(
            check_auth(&signed, "correct horse", signed.ts + AUTH_CLOCK_WINDOW_MS + 1),
            Err(Reject::Auth(m)) if m.contains("stale")
        ));
    }

    #[test]
    fn limits() {
        assert!(parse(packet_json("").as_bytes()).is_ok());
        let big = vec![b' '; MAX_PACKET_BYTES + 1];
        assert!(matches!(parse(&big), Err(Reject::Parse(m)) if m.contains("larger")));
        assert!(parse(&[0xff, 0xfe]).is_err());
        let deep = format!(
            r#","x":{{"v":1,"unit":"","label":"X","detail":{{"a":{}1{}}}}}"#,
            "[".repeat(20),
            "]".repeat(20)
        );
        assert!(
            matches!(parse(packet_json(&deep).as_bytes()), Err(Reject::Parse(m)) if m.contains("deeper"))
        );
        let many: String = (0..32)
            .map(|i| format!(r#","m{i}":{{"v":1,"unit":"","label":"M"}}"#))
            .collect();
        assert!(parse(packet_json(&many).as_bytes()).is_err(), "33 metrics");
        let long_label = r#","x":{"v":1,"unit":"","label":"ABCDEFGHIJKLM"}"#;
        assert!(parse(packet_json(long_label).as_bytes()).is_err());
        let long_id = packet_json("").replace("\"abc\"", &format!("\"{}\"", "i".repeat(65)));
        assert!(parse(long_id.as_bytes()).is_err());
        let v2 = packet_json("").replace("\"v\":1,", "\"v\":2,");
        assert_eq!(parse(v2.as_bytes()).unwrap_err(), Reject::Version(2));
        // A trailing newline (TCP framing) is fine.
        assert!(parse(format!("{}\n", packet_json("")).as_bytes()).is_ok());
    }

    #[test]
    fn bad_keys_are_dropped_for_display_only() {
        let p =
            parse(packet_json(r#","Bad-Key":{"v":1,"unit":"","label":"B"}"#).as_bytes()).unwrap();
        assert_eq!(p.metrics.len(), 2, "kept for the HMAC");
        let shown: Vec<String> = displayable_metrics(&p)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(shown, ["cpu"]);
        assert!(valid_metric_key("cpu_2"));
        assert!(
            !valid_metric_key("2cpu")
                && !valid_metric_key("")
                && !valid_metric_key(&"a".repeat(33))
        );
    }

    #[test]
    fn depth_ignores_brackets_in_strings() {
        assert!(depth_ok(r#"{"a":"[[[[[[\"[[[["}"#, 1));
        assert!(!depth_ok("[[[]]]", 2));
        assert!(depth_ok("[[[]]]", 3));
    }

    #[test]
    fn clean_strips_controls_and_bidi() {
        assert_eq!(clean("a\u{202E}b\u{0007}c\u{2066}d"), "abcd");
        assert_eq!(clean("Wärme °C"), "Wärme °C");
    }

    #[test]
    fn signed_round_trip_and_missing_auth() {
        let mut p = parse(packet_json("").as_bytes()).unwrap();
        let now = p.ts;
        assert!(matches!(check_auth(&p, "s", now), Err(Reject::Auth(m)) if m.contains("no auth")));
        p.sign("s");
        let text = p.to_json().unwrap();
        let back = parse(text.as_bytes()).unwrap();
        assert!(check_auth(&back, "s", now).is_ok());
        let mut huge = back.clone();
        huge.extra.insert("n".into(), Value::from(u64::MAX));
        huge.sign("s");
        assert!(
            matches!(check_auth(&huge, "s", now), Err(Reject::Auth(m)) if m.contains("64-bit"))
        );
    }
}
