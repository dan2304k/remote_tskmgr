//! The sockets: UDP (IPv4, plus IPv6 when available) and an optional TCP listener taking
//! newline-delimited JSON, as the phone viewer does. Every received packet goes into the
//! shared [`Hub`]. Threads poll a stop flag every [`POLL`], so [`Listener::stop`] returns
//! within about that long.

use crate::intake::{Reject, MAX_PACKET_BYTES};
use crate::SharedHub;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{ErrorKind, Read};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often blocked threads look at the stop flag.
pub const POLL: Duration = Duration::from_millis(250);
/// Most TCP connections at once, and per remote IP.
pub const MAX_TCP_CONNS: usize = 32;
pub const MAX_TCP_PER_IP: usize = 4;
/// A TCP connection with no data for this long is closed (senders send at least every 1 h,
/// but a 60 s interval is the most a viewer honours).
pub const TCP_IDLE: Duration = Duration::from_secs(180);

/// Where the listener is bound. Errors are short, for the window's status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenStatus {
    pub udp: Result<u16, String>,
    /// `None`: TCP not wanted.
    pub tcp: Option<Result<u16, String>>,
}

impl ListenStatus {
    /// "UDP 48000 · TCP 48000", "UDP 48000 · TCP: port in use", ...
    pub fn describe(&self) -> String {
        let one = |name: &str, r: &Result<u16, String>| match r {
            Ok(p) => format!("{name} {p}"),
            Err(e) => format!("{name}: {e}"),
        };
        let mut s = one("UDP", &self.udp);
        if let Some(t) = &self.tcp {
            s.push_str(" · ");
            s.push_str(&one("TCP", t));
        }
        s
    }

    pub fn has_error(&self) -> bool {
        self.udp.is_err() || self.tcp.as_ref().is_some_and(|t| t.is_err())
    }
}

pub struct Listener {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    status: ListenStatus,
}

fn bind_error(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::AddrInUse => "port in use".into(),
        ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

fn udp_socket(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let s = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    // Lets another local listener (a second viewer, tools/udp-listen.py) share the port;
    // broadcasts reach every socket bound this way.
    s.set_reuse_address(true)?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.bind(&addr.into())?;
    s.set_read_timeout(Some(POLL))?;
    Ok(s.into())
}

fn tcp_listener(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let s = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    // Unix: rebind past TIME_WAIT after a restart. Not on Windows, where it would let a
    // second process bind the same port.
    #[cfg(unix)]
    s.set_reuse_address(true)?;
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    s.bind(&addr.into())?;
    s.listen(16)?;
    s.set_nonblocking(true)?;
    Ok(s.into())
}

impl Listener {
    /// Bind and start the threads. Bind failures are reported in [`Listener::status`]; the
    /// parts that did bind keep running.
    pub fn start(hub: SharedHub, port: u16, tcp: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(f)
                .map_err(|e| tracing::error!("spawning {name}: {e}"))
                .ok()
        };

        let udp = match udp_socket(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))) {
            Ok(s4) => {
                let bound = s4.local_addr().map(|a| a.port()).unwrap_or(port);
                let (h, st) = (hub.clone(), stop.clone());
                threads.extend(spawn(
                    "rtm-view-udp4",
                    Box::new(move || udp_loop(s4, h, st)),
                ));
                // IPv6 senders (UDP unicast to a v6 address) are rare; best effort.
                match udp_socket(SocketAddr::from((Ipv6Addr::UNSPECIFIED, bound))) {
                    Ok(s6) => {
                        let (h, st) = (hub.clone(), stop.clone());
                        threads.extend(spawn(
                            "rtm-view-udp6",
                            Box::new(move || udp_loop(s6, h, st)),
                        ));
                    }
                    Err(e) => tracing::debug!("viewer: no IPv6 UDP on {bound}: {e}"),
                }
                Ok(bound)
            }
            Err(e) => {
                tracing::warn!("viewer: cannot listen on UDP {port}: {e}");
                Err(bind_error(&e))
            }
        };

        let tcp = tcp.then(|| {
            let mut listeners = Vec::new();
            let r = match tcp_listener(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))) {
                Ok(l) => {
                    let bound = l.local_addr().map(|a| a.port()).unwrap_or(port);
                    listeners.push(l);
                    if let Ok(l6) = tcp_listener(SocketAddr::from((Ipv6Addr::UNSPECIFIED, bound))) {
                        listeners.push(l6);
                    }
                    Ok(bound)
                }
                Err(e) => {
                    tracing::warn!("viewer: cannot listen on TCP {port}: {e}");
                    Err(bind_error(&e))
                }
            };
            if !listeners.is_empty() {
                let (h, st) = (hub.clone(), stop.clone());
                threads.extend(spawn(
                    "rtm-view-tcp",
                    Box::new(move || tcp_accept_loop(listeners, h, st)),
                ));
            }
            r
        });

        let status = ListenStatus { udp, tcp };
        tracing::info!("viewer listening: {}", status.describe());
        Self {
            stop,
            threads,
            status,
        }
    }

    pub fn status(&self) -> ListenStatus {
        self.status.clone()
    }

    /// Stop every thread and close the sockets. Blocks for at most about [`POLL`].
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Windows reports a datagram larger than the buffer as an error (WSAEMSGSIZE) instead of
/// truncating it.
fn is_msg_too_big(e: &std::io::Error) -> bool {
    cfg!(windows) && e.raw_os_error() == Some(10040)
}

fn udp_loop(sock: UdpSocket, hub: SharedHub, stop: Arc<AtomicBool>) {
    // One byte more than allowed, so an oversized datagram shows as truncated-to-too-long.
    let mut buf = vec![0u8; MAX_PACKET_BYTES + 1];
    while !stop.load(Ordering::SeqCst) {
        match sock.recv_from(&mut buf) {
            Ok((n, src)) => {
                let source = format!("{src} udp");
                hub.lock()
                    .ingest_bytes(&buf[..n], &source, Instant::now(), rtm_protocol::now_ms());
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if is_msg_too_big(&e) => hub.lock().record_reject(
                Reject::Parse(format!("packet larger than {MAX_PACKET_BYTES} bytes")),
                "udp",
                Instant::now(),
            ),
            // Windows: ICMP "port unreachable" for an earlier send surfaces here; harmless.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
            Err(e) => {
                tracing::debug!("viewer: udp receive: {e}");
                std::thread::sleep(POLL);
            }
        }
    }
}

struct Conn {
    id: u64,
    ip: IpAddr,
    /// Milliseconds since the listener started, at the last received byte.
    last: Arc<AtomicU64>,
    stream: TcpStream,
}

/// Which connection to close to make room for a new one from `ip`: the idle-longest of that
/// IP's connections when it already has [`MAX_TCP_PER_IP`], else the idle-longest overall
/// when [`MAX_TCP_CONNS`] are open. Indexes into `conns`.
fn victim(conns: &[(IpAddr, u64)], ip: IpAddr) -> Option<usize> {
    let oldest = |same_ip: bool| {
        conns
            .iter()
            .enumerate()
            .filter(|(_, (i, _))| !same_ip || *i == ip)
            .min_by_key(|(_, (_, last))| *last)
            .map(|(n, _)| n)
    };
    if conns.iter().filter(|(i, _)| *i == ip).count() >= MAX_TCP_PER_IP {
        oldest(true)
    } else if conns.len() >= MAX_TCP_CONNS {
        oldest(false)
    } else {
        None
    }
}

fn tcp_accept_loop(listeners: Vec<TcpListener>, hub: SharedHub, stop: Arc<AtomicBool>) {
    let epoch = Instant::now();
    let conns: Arc<parking_lot::Mutex<Vec<Conn>>> = Arc::default();
    let mut readers: Vec<JoinHandle<()>> = Vec::new();
    let mut next_id = 0u64;
    while !stop.load(Ordering::SeqCst) {
        let mut accepted_any = false;
        for l in &listeners {
            let (stream, peer) = match l.accept() {
                Ok(x) => x,
                Err(e) if e.kind() == ErrorKind::WouldBlock => continue,
                Err(e) => {
                    tracing::debug!("viewer: tcp accept: {e}");
                    continue;
                }
            };
            accepted_any = true;
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            if stream.set_nonblocking(false).is_err()
                || stream.set_read_timeout(Some(POLL)).is_err()
            {
                continue;
            }
            let now_ms = epoch.elapsed().as_millis() as u64;
            let last = Arc::new(AtomicU64::new(now_ms));
            {
                let mut list = conns.lock();
                let view: Vec<(IpAddr, u64)> = list
                    .iter()
                    .map(|c| (c.ip, c.last.load(Ordering::Relaxed)))
                    .collect();
                if let Some(i) = victim(&view, peer.ip()) {
                    let old = list.remove(i);
                    tracing::debug!(peer = %peer, "viewer: too many TCP connections; closing an idle one");
                    let _ = old.stream.shutdown(Shutdown::Both);
                }
                list.push(Conn {
                    id: next_id,
                    ip: peer.ip(),
                    last: last.clone(),
                    stream: clone,
                });
            }
            let (id, h, st, cs) = (next_id, hub.clone(), stop.clone(), conns.clone());
            next_id += 1;
            let spawned = std::thread::Builder::new()
                .name("rtm-view-conn".into())
                .spawn(move || {
                    tcp_read_loop(stream, peer, &h, &st, &last, epoch);
                    cs.lock().retain(|c| c.id != id);
                });
            match spawned {
                Ok(t) => readers.push(t),
                Err(e) => {
                    tracing::warn!("viewer: spawning a TCP reader: {e}");
                    conns.lock().retain(|c| c.id != id);
                }
            }
        }
        readers.retain(|t| !t.is_finished());
        if !accepted_any {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    for c in conns.lock().iter() {
        let _ = c.stream.shutdown(Shutdown::Both);
    }
    for t in readers {
        let _ = t.join();
    }
}

fn tcp_read_loop(
    mut stream: TcpStream,
    peer: SocketAddr,
    hub: &SharedHub,
    stop: &AtomicBool,
    last: &AtomicU64,
    epoch: Instant,
) {
    let source = format!("{peer} tcp");
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let mut idle_since = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let n = match stream.read(&mut chunk) {
            Ok(0) => return, // closed by the sender (or shut down to make room)
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if idle_since.elapsed() > TCP_IDLE {
                    tracing::debug!(%peer, "viewer: idle TCP connection closed");
                    return;
                }
                continue;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        idle_since = Instant::now();
        last.store(epoch.elapsed().as_millis() as u64, Ordering::Relaxed);
        buf.extend_from_slice(&chunk[..n]);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = &line[..line.len() - 1];
            if line.len() > MAX_PACKET_BYTES {
                too_long(hub, &source);
                return;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            hub.lock()
                .ingest_bytes(line, &source, Instant::now(), rtm_protocol::now_ms());
        }
        if buf.len() > MAX_PACKET_BYTES {
            too_long(hub, &source);
            return;
        }
    }
}

fn too_long(hub: &SharedHub, source: &str) {
    hub.lock().record_reject(
        Reject::Parse(format!(
            "line longer than {MAX_PACKET_BYTES} bytes; connection dropped"
        )),
        source,
        Instant::now(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hub;
    use rtm_protocol::{serde_json::Map, Metric, Packet};
    use std::io::Write;

    fn packet(id: &str, seq: u64) -> String {
        let mut p = Packet {
            v: 1,
            id: id.into(),
            host: id.into(),
            os: "linux".into(),
            ts: rtm_protocol::now_ms(),
            seq,
            interval_ms: 1000,
            metrics: Map::new(),
            auth: None,
            extra: Map::new(),
        };
        p.set_metric("cpu", Metric::percent("CPU", Some(42.0)));
        p.to_json().unwrap()
    }

    fn wait_for(hub: &SharedHub, cond: impl Fn(&Hub) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cond(&hub.lock()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn receives_udp_and_tcp_on_loopback() {
        let hub: SharedHub = Default::default();
        let l = Listener::start(hub.clone(), 0, true);
        let st = l.status();
        let udp_port = st.udp.clone().unwrap();
        let tcp_port = st.tcp.clone().unwrap().unwrap();
        assert!(!st.has_error());

        let u = UdpSocket::bind("127.0.0.1:0").unwrap();
        u.send_to(packet("udp-host", 1).as_bytes(), ("127.0.0.1", udp_port))
            .unwrap();
        assert!(wait_for(&hub, |h| h.registry.get("udp-host").is_some()));
        let src = hub.lock().registry.get("udp-host").unwrap().source.clone();
        assert!(src.ends_with(" udp"), "{src}");

        let mut t = TcpStream::connect(("127.0.0.1", tcp_port)).unwrap();
        // Two lines in one write, the second split across writes.
        let (a, b) = (packet("tcp-host", 1), packet("tcp-host", 2));
        t.write_all(format!("{a}\n{}", &b[..10]).as_bytes())
            .unwrap();
        t.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        t.write_all(format!("{}\n", &b[10..]).as_bytes()).unwrap();
        assert!(wait_for(&hub, |h| h
            .registry
            .get("tcp-host")
            .is_some_and(|x| x.seq == 2)));

        // An over-long line drops the connection and is counted.
        t.write_all(&vec![b'x'; MAX_PACKET_BYTES + 10]).unwrap();
        assert!(wait_for(&hub, |h| h.parse_errors == 1));
        l.stop();
    }

    #[test]
    fn second_tcp_bind_is_reported() {
        let hub: SharedHub = Default::default();
        let l = Listener::start(hub.clone(), 0, true);
        let port = l.status().tcp.unwrap().unwrap();
        // A plain listener on the same TCP port: our bind must fail with a readable reason.
        drop(l);
        let blocker = TcpListener::bind(("0.0.0.0", port)).unwrap();
        let l2 = Listener::start(hub, port, true);
        let st = l2.status();
        assert!(st.has_error());
        assert!(st.describe().contains("TCP: "), "{}", st.describe());
        drop(blocker);
    }

    #[test]
    fn connection_limits() {
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let mut conns: Vec<(IpAddr, u64)> = (0..MAX_TCP_PER_IP as u64)
            .map(|t| (ip(1), 10 + t))
            .collect();
        conns[2].1 = 1; // idle longest
        assert_eq!(victim(&conns, ip(1)), Some(2));
        assert_eq!(victim(&conns, ip(2)), None);
        let full: Vec<(IpAddr, u64)> = (0..MAX_TCP_CONNS as u64)
            .map(|n| (ip(n as u8 + 10), 100 - n))
            .collect();
        assert_eq!(victim(&full, ip(1)), Some(MAX_TCP_CONNS - 1));
    }

    #[test]
    fn status_text() {
        let s = ListenStatus {
            udp: Ok(48000),
            tcp: Some(Err("port in use".into())),
        };
        assert_eq!(s.describe(), "UDP 48000 · TCP: port in use");
        assert!(s.has_error());
        let s = ListenStatus {
            udp: Ok(1),
            tcp: None,
        };
        assert_eq!(s.describe(), "UDP 1");
    }
}
