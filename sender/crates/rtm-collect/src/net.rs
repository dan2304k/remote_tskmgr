//! `net`: received + transmitted MB/s over physical-ish interfaces.
//!
//! Loopback and the configured prefixes (default `docker*`, `br-*`, `veth*`, `virbr*`, `lo*`,
//! matched like `rtm_net`'s broadcast selection, see `skip_interface`) are skipped, otherwise
//! container traffic would be counted twice. Counters are differenced against our own
//! baseline: a newly appearing interface contributes 0 on its first tick.
//!
//! `detail.util_pct` is the network utilization the way Task Manager computes it per adapter:
//! (received + sent bits/s) / link speed, capped at 100, for the busiest interface whose link
//! speed the OS reports (Linux: `/sys/class/net/*/speed`, Windows: the adapter's link speed).
//! It is left out when no counted interface reports a link speed (e.g. most Wi-Fi on Linux).
//! Only physical links count for it (see [`physical_link`]): VPN and other virtual adapters
//! report made-up speeds (a Linux `tun` says 10 Mbit/s), so 1.25 MB/s through a VPN would
//! read 100 % while the real link carrying it is nearly idle. Their traffic still counts in
//! the MB/s.

use crate::util::{detail, mbps, num, round, Hold, Stopwatch, MIN_WINDOW};
use crate::Collector;
use rtm_protocol::Metric;
use std::collections::HashMap;
use std::time::Duration;
use sysinfo::Networks;

/// Loopback (always; sysinfo has no loopback flag, so by name) or a name matched by one of
/// `prefixes`, with the same rule as `rtm_net::iface::skipped_by_prefix`: a plain
/// case-sensitive prefix match (`br-` matches `br-d902...`, `lo` does not match
/// "Local Area Connection").
pub(crate) fn skip_interface(name: &str, prefixes: &[String]) -> bool {
    name == "lo"
        || name.to_ascii_lowercase().contains("loopback")
        || prefixes
            .iter()
            .map(|p| p.trim())
            .any(|p| !p.is_empty() && name.starts_with(p))
}

/// Whether interface `name` is a physical link whose speed means something for
/// utilization. Linux: it has a `device` in sysfs (`/sys/class/net/<name>/device`), which
/// tun / tap / WireGuard / bridges / bonds do not. Elsewhere: its name does not look like a
/// VPN or virtual adapter ([`looks_virtual`]).
pub(crate) fn physical_link(name: &str) -> bool {
    #[cfg(target_os = "linux")]
    return physical_link_in(std::path::Path::new("/"), name);
    #[allow(unreachable_code)]
    !looks_virtual(name)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn physical_link_in(root: &std::path::Path, name: &str) -> bool {
    !name.contains('/')
        && root
            .join("sys/class/net")
            .join(name)
            .join("device")
            .exists()
}

/// Words that mark a VPN or virtual adapter in an interface name (Windows friendly names
/// such as "OpenVPN TAP-Windows6", "Tailscale", "vEthernet (Default Switch)").
const VIRTUAL_WORDS: &[&str] = &[
    "tap",
    "tun",
    "utun",
    "wg",
    "vpn",
    "openvpn",
    "wireguard",
    "wintun",
    "tailscale",
    "zerotier",
    "nordlynx",
    "virtual",
    "vethernet",
    "hyper",
    "vmware",
    "virtualbox",
    "npcap",
    "teredo",
    "isatap",
];

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn looks_virtual(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vpn")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .any(|w| {
                VIRTUAL_WORDS.iter().any(|v| {
                    w == *v
                        || (w.starts_with(v) && w[v.len()..].bytes().all(|b| b.is_ascii_digit()))
                })
            })
}

pub struct NetCollector {
    nets: Networks,
    skip: Vec<String>,
    prev: HashMap<String, (u64, u64)>,
    clock: Stopwatch,
    /// Last reading, repeated for ticks closer than `MIN_WINDOW` to it.
    hold: Hold<Metric>,
}

impl NetCollector {
    pub fn new(skip_prefixes: &[String]) -> Option<Self> {
        let nets = Networks::new_with_refreshed_list().ok()?;
        let mut me = Self {
            nets,
            skip: skip_prefixes.to_vec(),
            prev: HashMap::new(),
            clock: Stopwatch::new(),
            hold: Hold::new(),
        };
        me.prev = me.counters();
        Some(me)
    }

    fn counters(&self) -> HashMap<String, (u64, u64)> {
        self.totals()
            .into_iter()
            .map(|(k, (r, t, _))| (k, (r, t)))
            .collect()
    }

    /// name -> (received, transmitted, link speed in bits/s if known).
    fn totals(&self) -> HashMap<String, (u64, u64, Option<u64>)> {
        self.nets
            .iter()
            .filter_map(|(name, data)| {
                let name = name.to_string_lossy();
                (!skip_interface(&name, &self.skip)).then(|| {
                    let speed = data
                        .receive_link_speed()
                        .max(data.transmit_link_speed())
                        .filter(|&s| s > 0 && physical_link(&name));
                    (
                        name.into_owned(),
                        (data.total_received(), data.total_transmitted(), speed),
                    )
                })
            })
            .collect()
    }
}

/// Utilization in % of one interface that moved `bytes` (both directions) in `secs` over a
/// link of `speed_bps` bits/s, capped at 100.
pub(crate) fn utilization(bytes: u64, secs: f64, speed_bps: u64) -> f64 {
    if secs <= 0.0 || speed_bps == 0 {
        return 0.0;
    }
    (bytes as f64 * 8.0 / secs / speed_bps as f64 * 100.0).clamp(0.0, 100.0)
}

/// One tick over counters `totals` (name -> received, sent, link speed) against `prev`:
/// bytes received and sent since then, and the utilization of the busiest interface with a
/// link speed. An interface not in `prev` (new) contributes nothing yet.
fn step(
    prev: &HashMap<String, (u64, u64)>,
    totals: &HashMap<String, (u64, u64, Option<u64>)>,
    secs: f64,
) -> (u64, u64, Option<f64>) {
    let (mut rx, mut tx) = (0u64, 0u64);
    let mut util: Option<f64> = None;
    for (k, (r, t, speed)) in totals {
        let Some((pr, pt)) = prev.get(k) else {
            continue;
        };
        let (dr, dt) = (r.saturating_sub(*pr), t.saturating_sub(*pt));
        rx += dr;
        tx += dt;
        if let Some(s) = speed {
            let u = utilization(dr + dt, secs, *s);
            util = Some(util.map_or(u, |m: f64| m.max(u)));
        }
    }
    (rx, tx, util)
}

impl Collector for NetCollector {
    fn id(&self) -> &str {
        "net"
    }

    fn sample(&mut self, dt: Duration) -> Option<Metric> {
        // Below MIN_WINDOW since the last reading, repeat it: the counters keep accumulating
        // and the next real reading covers the whole interval (no spikes at 10/s).
        let now = std::time::Instant::now();
        if let Some(m) = self.hold.recent(now, MIN_WINDOW) {
            return Some(m);
        }
        self.nets.refresh(true);
        let secs = self.clock.lap(dt);
        let totals = self.totals();
        let (rx, tx, util) = step(&self.prev, &totals, secs);
        self.prev = totals
            .into_iter()
            .map(|(k, (r, t, _))| (k, (r, t)))
            .collect();
        let rx = round(mbps(rx, secs), 3);
        let tx = round(mbps(tx, secs), 3);
        let mut d = detail();
        d.insert("rx_mbps".into(), num(rx));
        d.insert("tx_mbps".into(), num(tx));
        if let Some(u) = util {
            d.insert("util_pct".into(), num(round(u, 1)));
        }
        let m = Metric::rate_mbps("NET", Some(round(rx + tx, 3))).with_detail(d);
        self.hold.store(now, m.clone());
        Some(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_filter() {
        let skip: Vec<String> = crate::DEFAULT_NET_SKIP_PREFIXES
            .iter()
            .map(|s| s.to_string())
            .collect();
        for n in [
            "lo",
            "docker0",
            "br-1a2b3c",
            "veth12ab",
            "virbr0",
            "Loopback Pseudo-Interface 1",
        ] {
            assert!(skip_interface(n, &skip), "{n}");
        }
        for n in ["enp0s31f6", "wlan0", "eth0", "Ethernet"] {
            assert!(!skip_interface(n, &skip), "{n}");
        }
        for n in ["lo0", "br-1ee4", "br-d902716df028", "vetha1b2c3d"] {
            assert!(skip_interface(n, &skip), "{n}");
        }
        for n in ["Local Area Connection", "vEthernet (External)", "Docker1"] {
            assert!(!skip_interface(n, &skip), "{n}");
        }
        // Configured prefixes are case-sensitive; loopback is skipped even with an empty list.
        let custom = vec!["wlan".to_string(), "".to_string()];
        assert!(skip_interface("wlan0", &custom));
        assert!(!skip_interface("WLAN0", &custom));
        assert!(!skip_interface("docker0", &custom));
        assert!(skip_interface("lo", &[]));
        assert!(skip_interface("Loopback Pseudo-Interface 1", &[]));
    }

    #[test]
    fn utilization_of_a_link() {
        // 1 Gbit/s link, 62.5 MB in 1 s both ways together = 500 Mbit/s = 50 %.
        assert_eq!(utilization(62_500_000, 1.0, 1_000_000_000), 50.0);
        assert_eq!(
            utilization(1_000_000_000, 1.0, 1_000_000_000),
            100.0,
            "capped"
        );
        assert_eq!(utilization(5, 0.0, 1_000), 0.0);
        assert_eq!(utilization(5, 1.0, 0), 0.0);
    }

    #[test]
    fn tick_sums_and_busiest_link() {
        let prev: HashMap<String, (u64, u64)> = [
            ("eth0".to_string(), (0, 0)),
            ("wlan0".to_string(), (0, 0)),
            ("tun0".to_string(), (0, 0)),
        ]
        .into();
        let gbit = Some(1_000_000_000);
        let totals: HashMap<String, (u64, u64, Option<u64>)> = [
            // 12.5 MB in 1 s on a 1 Gbit/s link: 10 %.
            ("eth0".to_string(), (10_000_000, 2_500_000, gbit)),
            // Busier, but no link speed (Wi-Fi on Linux): MB/s only.
            ("wlan0".to_string(), (50_000_000, 0, None)),
            // Virtual: its speed was already dropped by `totals`.
            ("tun0".to_string(), (1_250_000, 0, None)),
            // New this tick: nothing yet.
            ("eth1".to_string(), (999_999_999, 0, gbit)),
        ]
        .into();
        let (rx, tx, util) = step(&prev, &totals, 1.0);
        assert_eq!((rx, tx), (61_250_000, 2_500_000));
        assert_eq!(util, Some(10.0));
        let no_speed: HashMap<String, (u64, u64, Option<u64>)> =
            [("wlan0".to_string(), (5, 5, None))].into();
        assert_eq!(step(&prev, &no_speed, 1.0).2, None, "no link speed: no %");
        assert_eq!(
            step(&HashMap::new(), &totals, 1.0),
            (0, 0, None),
            "first tick"
        );
    }

    #[test]
    fn virtual_links_have_no_utilization() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("sys/class/net/enp5s0/device")).unwrap();
        std::fs::create_dir_all(r.join("sys/class/net/tun0")).unwrap();
        assert!(physical_link_in(r, "enp5s0"));
        assert!(!physical_link_in(r, "tun0"));
        assert!(!physical_link_in(r, "missing"));
        assert!(!physical_link_in(r, "../x"));
        for n in [
            "OpenVPN TAP-Windows6",
            "Tailscale",
            "wg0",
            "tun0",
            "NordLynx",
            "vEthernet (Default Switch)",
            "Hyper-V Virtual Ethernet Adapter",
            "ProtonVPN TUN",
            "ZeroTier One [8056c2e21c000001]",
        ] {
            assert!(looks_virtual(n), "{n}");
        }
        for n in [
            "Ethernet",
            "Ethernet 2",
            "Wi-Fi",
            "eth0",
            "enp0s31f6",
            "Startup",
        ] {
            assert!(!looks_virtual(n), "{n}");
        }
    }
}
