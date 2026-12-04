//! A desktop RTM viewer: receive packets from senders on the LAN (UDP and TCP, like the phone
//! app) and keep the host table the dashboard draws. Used by `rtm-sender --features gui` so a
//! PC that sends can also watch itself and the other PCs.
//!
//! * [`intake`]: untrusted bytes to a checked packet (PROTOCOL.md "Viewer limits", auth).
//! * [`registry`]: hosts, history, live/stale/offline.
//! * [`listen`]: the UDP/TCP sockets and their threads.
//! * [`Hub`]: intake + registry + counters behind one lock; [`Service`] starts, restarts and
//!   stops the listener when the settings change.
//! * `ui` (feature `ui`): the egui dashboard.

pub mod format;
pub mod intake;
pub mod listen;
pub mod registry;
#[cfg(feature = "ui")]
pub mod ui;
pub mod views;

use intake::Reject;
use parking_lot::Mutex;
use registry::Registry;
use rtm_protocol::{Metric, Packet};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the last rejection stays visible.
pub const ERROR_TTL: Duration = Duration::from_secs(30);
/// Window for [`Hub::packet_rate`].
pub const RATE_WINDOW: Duration = Duration::from_secs(5);

/// A packet checked and decoded without holding the hub lock (see [`prepare`]).
#[derive(Debug)]
pub struct Prepared {
    packet: Packet,
    metrics: Vec<(String, Metric)>,
    /// The secret the auth check used ("" = none). [`Hub::commit`] re-checks if it changed.
    secret: Arc<str>,
}

/// The expensive, lock-free part of receiving a packet: size and structure limits, JSON
/// decoding, HMAC and clock window (when `secret` is set), and decoding the metrics for
/// display. The replay check and the host table need the hub; [`Hub::commit`] does those.
pub fn prepare(bytes: &[u8], secret: Arc<str>, now_ms: u64) -> Result<Prepared, Reject> {
    let packet = intake::parse(bytes)?;
    if !secret.is_empty() {
        intake::check_auth(&packet, &secret, now_ms)?;
    }
    let metrics = intake::displayable_metrics(&packet);
    Ok(Prepared {
        packet,
        metrics,
        secret,
    })
}

/// Receive one datagram or TCP line into `hub`: [`prepare`] with no lock held, then a short
/// [`Hub::commit`]. A flood of packets therefore never holds the lock the window draws from
/// for longer than a table update. Returns whether a packet was accepted.
pub fn receive(hub: &SharedHub, bytes: &[u8], source: &str) -> bool {
    let secret = hub.lock().secret();
    let prepared = prepare(bytes, secret, rtm_protocol::now_ms());
    hub.lock()
        .commit(prepared, source, Instant::now(), rtm_protocol::now_ms())
}

/// Everything received so far, shared by the listener threads and the window.
#[derive(Debug, Default)]
pub struct Hub {
    pub registry: Registry,
    secret: Arc<str>,
    show_local: bool,
    /// This PC's sender id, learnt from its first in-process packet (also while its card is
    /// hidden), so its own broadcasts looping back are never shown as another host.
    local_id: Option<String>,
    /// Last accepted signed (ts, seq) per id, for replay rejection.
    last_signed: HashMap<String, (u64, u64)>,
    pub accepted: u64,
    pub parse_errors: u64,
    pub auth_failures: u64,
    pub incompatible: u64,
    last_error: Option<(String, Instant)>,
    recent: VecDeque<Instant>,
}

pub type SharedHub = Arc<Mutex<Hub>>;

impl Hub {
    /// Empty = accept unsigned packets. A change forgets the replay table.
    pub fn set_secret(&mut self, secret: &str) {
        if *self.secret != *secret {
            self.secret = secret.into();
            self.last_signed.clear();
        }
    }

    /// The current secret (cheap to clone), for [`prepare`].
    pub fn secret(&self) -> Arc<str> {
        self.secret.clone()
    }

    pub fn show_local(&self) -> bool {
        self.show_local
    }

    pub fn set_show_local(&mut self, on: bool) {
        self.show_local = on;
        if !on {
            self.registry.remove_local();
        }
    }

    /// Count a rejected packet and make it the last error.
    pub fn record_reject(&mut self, r: Reject, source: &str, now: Instant) {
        match r {
            Reject::Parse(_) => self.parse_errors += 1,
            Reject::Version(_) => self.incompatible += 1,
            Reject::Auth(_) => self.auth_failures += 1,
        }
        self.last_error = Some((format!("{source}: {r}"), now));
    }

    /// One datagram or TCP line from `source` ("ip:port udp"). `now_ms` is the wall clock
    /// (for the auth time window). Returns whether a packet was accepted.
    /// Does all the work under this lock; the listener uses [`receive`] instead.
    pub fn ingest_bytes(&mut self, bytes: &[u8], source: &str, now: Instant, now_ms: u64) -> bool {
        let prepared = prepare(bytes, self.secret(), now_ms);
        self.commit(prepared, source, now, now_ms)
    }

    /// The locked part of receiving: record a rejection, or run the replay check and update
    /// the host table. If the secret changed since [`prepare`], the auth check is redone.
    pub fn commit(
        &mut self,
        prepared: Result<Prepared, Reject>,
        source: &str,
        now: Instant,
        now_ms: u64,
    ) -> bool {
        let Prepared {
            packet: p, metrics, ..
        } = match prepared {
            Ok(pr) if *pr.secret != *self.secret && !self.secret.is_empty() => {
                if let Err(r) = intake::check_auth(&pr.packet, &self.secret, now_ms) {
                    self.record_reject(r, source, now);
                    return false;
                }
                pr
            }
            Ok(pr) => pr,
            Err(r) => {
                self.record_reject(r, source, now);
                return false;
            }
        };
        if !self.secret.is_empty() {
            if let Some(&(ts, seq)) = self.last_signed.get(&p.id) {
                if p.ts <= ts {
                    if p.ts == ts && p.seq == seq {
                        self.registry.duplicates += 1; // same packet via another interface
                    } else {
                        let host = intake::clean(&p.host);
                        self.record_reject(
                            Reject::Auth(format!(
                                "replayed or out-of-order timestamp from \"{host}\""
                            )),
                            source,
                            now,
                        );
                    }
                    return false;
                }
            }
        }
        // Our own broadcasts loop back: the in-process copy is the truth, and with "Show this
        // PC" off they must not turn up as another host either.
        if self.local_id.as_deref() == Some(p.id.as_str()) {
            self.registry.duplicates += 1;
            return false;
        }
        self.accept(&p, metrics, source, false, now)
    }

    /// This PC's own packet, straight from the sender loop (trusted, never signed-checked).
    pub fn ingest_local(&mut self, p: &Packet, now: Instant) -> bool {
        if self.local_id.as_deref() != Some(p.id.as_str()) {
            // First packet, or the sender id was changed in the config.
            if let Some(old) = self.local_id.replace(p.id.clone()) {
                self.registry.remove(&old);
            }
            // A copy that arrived over the network before we knew the id.
            self.registry.remove(&p.id);
        }
        if !self.show_local {
            return false;
        }
        self.accept(p, intake::displayable_metrics(p), "this PC", true, now)
    }

    fn accept(
        &mut self,
        p: &Packet,
        metrics: Vec<(String, Metric)>,
        source: &str,
        local: bool,
        now: Instant,
    ) -> bool {
        if !self.registry.ingest_with(p, metrics, source, local, now) {
            return false;
        }
        if !self.secret.is_empty() {
            if self.last_signed.len() >= 4 * registry::MAX_HOSTS {
                let reg = &self.registry;
                self.last_signed.retain(|id, _| reg.get(id).is_some());
            }
            self.last_signed.insert(p.id.clone(), (p.ts, p.seq));
        }
        self.accepted += 1;
        self.recent.push_back(now);
        self.prune_recent(now);
        true
    }

    fn prune_recent(&mut self, now: Instant) {
        while self
            .recent
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > RATE_WINDOW)
        {
            self.recent.pop_front();
        }
    }

    /// Accepted packets per second over the last [`RATE_WINDOW`].
    pub fn packet_rate(&mut self, now: Instant) -> f64 {
        self.prune_recent(now);
        self.recent.len() as f64 / RATE_WINDOW.as_secs_f64()
    }

    /// The most recent rejection, for [`ERROR_TTL`].
    pub fn last_error(&self, now: Instant) -> Option<&str> {
        self.last_error
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < ERROR_TTL)
            .map(|(e, _)| e.as_str())
    }

    pub fn error_count(&self) -> u64 {
        self.parse_errors + self.auth_failures + self.incompatible
    }
}

/// What the viewer should be doing; [`Service::apply`] makes it so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerSettings {
    /// Listen on the network at all.
    pub enabled: bool,
    pub port: u16,
    pub tcp: bool,
    pub show_local: bool,
    /// Shared secret (empty = no auth). `Debug` would print it: do not log this struct.
    pub secret: String,
}

/// The hub plus the listener that feeds it.
pub struct Service {
    hub: SharedHub,
    state: Mutex<ServiceState>,
}

#[derive(Default)]
struct ServiceState {
    applied: Option<ViewerSettings>,
    listener: Option<listen::Listener>,
}

impl Default for Service {
    fn default() -> Self {
        Self {
            hub: Arc::new(Mutex::new(Hub {
                show_local: true,
                ..Default::default()
            })),
            state: Mutex::default(),
        }
    }
}

impl Service {
    pub fn hub(&self) -> &SharedHub {
        &self.hub
    }

    /// Start, restart or stop the listener to match `s`. Cheap when nothing changed, so it
    /// can be called on every config poll.
    pub fn apply(&self, s: &ViewerSettings) {
        let mut st = self.state.lock();
        if st.applied.as_ref() == Some(s) {
            return;
        }
        {
            let mut hub = self.hub.lock();
            hub.set_secret(&s.secret);
            hub.set_show_local(s.show_local);
        }
        let old = st.applied.as_ref();
        let restart = old.is_none_or(|o| (o.enabled, o.port, o.tcp) != (s.enabled, s.port, s.tcp));
        if restart {
            if let Some(l) = st.listener.take() {
                l.stop();
            }
            if s.enabled {
                st.listener = Some(listen::Listener::start(self.hub.clone(), s.port, s.tcp));
            }
        }
        st.applied = Some(s.clone());
    }

    /// Where the listener is bound, or why not; `None` while not listening.
    pub fn listen_status(&self) -> Option<listen::ListenStatus> {
        self.state.lock().listener.as_ref().map(|l| l.status())
    }

    pub fn stop(&self) {
        let mut st = self.state.lock();
        if let Some(l) = st.listener.take() {
            l.stop();
        }
        st.applied = None;
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtm_protocol::{serde_json::Map, Metric};

    fn pkt(id: &str, seq: u64, ts: u64) -> Packet {
        let mut p = Packet {
            v: 1,
            id: id.into(),
            host: "box".into(),
            os: "linux".into(),
            ts,
            seq,
            interval_ms: 1000,
            metrics: Map::new(),
            auth: None,
            extra: Map::new(),
        };
        p.set_metric("cpu", Metric::percent("CPU", Some(5.0)));
        p
    }

    #[test]
    fn auth_and_replay() {
        let t = Instant::now();
        let mut hub = Hub::default();
        hub.set_secret("s");
        let now_ms = 1_000_000;
        let unsigned = pkt("a", 1, now_ms).to_json().unwrap();
        assert!(!hub.ingest_bytes(unsigned.as_bytes(), "1.2.3.4:5 udp", t, now_ms));
        assert_eq!(hub.auth_failures, 1);
        assert!(hub
            .last_error(t)
            .unwrap()
            .starts_with("1.2.3.4:5 udp: packet from"));
        assert!(hub.last_error(t + ERROR_TTL).is_none());

        let mut p = pkt("a", 1, now_ms);
        p.sign("s");
        let signed = p.to_json().unwrap();
        assert!(hub.ingest_bytes(signed.as_bytes(), "x", t, now_ms));
        assert!(
            !hub.ingest_bytes(signed.as_bytes(), "x", t, now_ms),
            "exact repeat"
        );
        assert_eq!(
            hub.auth_failures, 1,
            "a repeat is a duplicate, not an auth failure"
        );
        let mut old = pkt("a", 2, now_ms - 1);
        old.sign("s");
        assert!(!hub.ingest_bytes(old.to_json().unwrap().as_bytes(), "x", t, now_ms));
        assert_eq!(
            hub.auth_failures, 2,
            "older ts with a newer seq is a replay"
        );
        assert_eq!(hub.accepted, 1);
        assert!(hub.packet_rate(t) > 0.0);
        assert_eq!(hub.packet_rate(t + RATE_WINDOW * 2), 0.0);
    }

    #[test]
    fn local_host_and_its_looped_broadcast() {
        let t = Instant::now();
        let mut hub = Hub {
            show_local: true,
            ..Default::default()
        };
        assert!(hub.ingest_local(&pkt("me", 1, 1000), t));
        // Our own broadcast arriving over the network: ignored (the local copy is the truth).
        let looped = pkt("me", 2, 2000).to_json().unwrap();
        assert!(!hub.ingest_bytes(looped.as_bytes(), "x", t, 2000));
        assert!(hub.registry.get("me").unwrap().local);
        hub.set_show_local(false);
        assert!(hub.registry.get("me").is_none());
        assert!(!hub.ingest_local(&pkt("me", 3, 3000), t));
        // "Show this PC" off: our looped broadcast must not come back as another host.
        let looped = pkt("me", 4, 4000).to_json().unwrap();
        assert!(!hub.ingest_bytes(looped.as_bytes(), "x", t, 4000));
        assert!(hub.registry.get("me").is_none());
        let other = pkt("b", 1, 1000).to_json().unwrap();
        assert!(hub.ingest_bytes(other.as_bytes(), "x", t, 1000));
        assert_eq!(hub.error_count(), 0);
    }

    #[test]
    fn local_id_learnt_while_hidden_and_followed_when_changed() {
        let t = Instant::now();
        let mut hub = Hub::default(); // show_local off
                                      // Our broadcast heard before the first in-process packet: shown for now...
        let early = pkt("me", 1, 1000).to_json().unwrap();
        assert!(hub.ingest_bytes(early.as_bytes(), "x", t, 1000));
        // ...and dropped as soon as the sender loop tells us our id.
        assert!(!hub.ingest_local(&pkt("me", 2, 2000), t));
        assert!(hub.registry.is_empty());
        let looped = pkt("me", 3, 3000).to_json().unwrap();
        assert!(!hub.ingest_bytes(looped.as_bytes(), "x", t, 3000));
        // The id changed in the config: the old one is an ordinary host again.
        hub.set_show_local(true);
        assert!(hub.ingest_local(&pkt("new-me", 1, 4000), t));
        let old = pkt("me", 9, 5000).to_json().unwrap();
        assert!(hub.ingest_bytes(old.as_bytes(), "x", t, 5000));
        assert!(!hub.registry.get("me").unwrap().local);
        assert!(hub.registry.get("new-me").unwrap().local);
    }

    #[test]
    fn receive_prepares_outside_the_lock_and_rechecks_a_changed_secret() {
        let hub: SharedHub = Default::default();
        let mut p = pkt("a", 1, rtm_protocol::now_ms());
        p.sign("old");
        let bytes = p.to_json().unwrap();
        hub.lock().set_secret("old");
        assert!(receive(&hub, bytes.as_bytes(), "x"));
        // Prepared under the old secret, committed after it changed: rejected.
        let mut p2 = pkt("a", 2, rtm_protocol::now_ms() + 1);
        p2.sign("old");
        let prepared = prepare(
            p2.to_json().unwrap().as_bytes(),
            hub.lock().secret(),
            rtm_protocol::now_ms(),
        );
        assert!(prepared.is_ok());
        let mut h = hub.lock();
        h.set_secret("new");
        assert!(!h.commit(prepared, "x", Instant::now(), rtm_protocol::now_ms()));
        assert_eq!(h.auth_failures, 1);
        // A parse failure from prepare is recorded by commit.
        let bad = prepare(b"{", h.secret(), 0);
        assert!(!h.commit(bad, "x", Instant::now(), 0));
        assert_eq!(h.parse_errors, 1);
    }

    #[test]
    fn service_applies_settings() {
        let svc = Service::default();
        let mut s = ViewerSettings {
            enabled: false,
            port: 0,
            tcp: true,
            show_local: false,
            secret: "k".into(),
        };
        svc.apply(&s);
        assert!(svc.listen_status().is_none());
        assert!(!svc.hub().lock().show_local());
        s.enabled = true; // port 0: an ephemeral port, so the test never clashes
        svc.apply(&s);
        let st = svc.listen_status().unwrap();
        assert!(st.udp.is_ok(), "{st:?}");
        svc.apply(&s); // unchanged: no restart
        s.enabled = false;
        svc.apply(&s);
        assert!(svc.listen_status().is_none());
    }
}
