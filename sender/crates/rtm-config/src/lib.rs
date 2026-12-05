//! Sender configuration. Agent `sender-core` owns this crate.
//! Field names are identical to the TOML keys; see the generated template for documentation.
//! Unknown keys are ignored (serde default), missing keys take defaults.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

/// Smallest accepted `general.interval_ms`.
pub const MIN_INTERVAL_MS: u64 = 100;
/// Largest accepted `general.interval_ms` (one hour).
pub const MAX_INTERVAL_MS: u64 = 3_600_000;
/// Accepted values of `metrics.gpu_backend`.
pub const GPU_BACKENDS: &[&str] = &["auto", "nvml", "amdgpu", "intel", "pdh", "none"];
/// Accepted values of `metrics.gpu_extra`.
pub const GPU_EXTRAS: &[&str] = &["discrete", "all", "none"];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub network: Network,
    pub metrics: Metrics,
    pub gui: Gui,
    pub viewer: Viewer,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct General {
    /// Empty = system hostname.
    pub host_name: String,
    pub interval_ms: u64,
    /// "auto" = generate a UUID v4 once and persist it back into the file.
    pub id: String,
    /// Leave device-identifying names out of packets: GPU adapter names become "GPU #N",
    /// disk names "disk0".., sensor names "sensor0..". Values and per-core arrays are kept.
    pub privacy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum BroadcastInterfaces {
    /// "all" | "default"
    Mode(String),
    Named(Vec<String>),
}

/// `Debug` is written by hand so that `shared_secret` never reaches a log line.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Network {
    pub udp_broadcast: bool,
    pub udp_port: u16,
    pub broadcast_interfaces: BroadcastInterfaces,
    pub skip_interface_prefixes: Vec<String>,
    pub udp_unicast: Vec<String>,
    pub tcp_unicast: Vec<String>,
    pub shared_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Metrics {
    pub enabled: Vec<String>,
    pub gpu_backend: String,
    /// Which GPU to report: "auto" (most dedicated VRAM), "#N" (detected index), or a
    /// case-insensitive part of the adapter name, e.g. "R9700".
    pub gpu_adapter: String,
    /// Other GPUs reported as `gpu2`, `gpu3`, ...: "discrete" (every other discrete GPU),
    /// "all" (integrated ones too) or "none". Needs gpu_backend auto or pdh.
    pub gpu_extra: String,
    /// Volumes counted by `disk`: whole disks (`nvme0n1`, which selects their partitions),
    /// partitions, `/dev/mapper/` names or mount points (`/`, `C:`). Empty = all.
    pub disk_include: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Gui {
    pub start_minimized: bool,
    pub autostart: bool,
    /// With `start_minimized`: show a short splash pointing at the tray icon on start.
    pub show_splash: bool,
}

/// The built-in viewer (GUI build only): listen for packets from other senders and show them,
/// together with this PC's own, in the viewer window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Viewer {
    /// Listen on `port` (UDP, and TCP when `tcp`) while the sender runs. Off: the viewer
    /// window shows this PC only.
    pub enabled: bool,
    pub port: u16,
    /// Also accept TCP connections (senders with `tcp_unicast` pointing here).
    pub tcp: bool,
    /// Show this PC's own card (fed in-process, no network needed).
    pub show_local: bool,
    /// Open the viewer window at launch instead of starting in the tray / settings window.
    pub open_on_start: bool,
    /// How the disk row is shown: `throughput` (MB/s) or `active` (active time %). A click
    /// on the row switches it.
    pub disk_view: String,
    /// How the network row is shown: `mbytes` (MB/s), `mbits` (Mbps) or `utilization` (%).
    pub net_view: String,
    /// How GPU rows are shown: `utilization` (%) or `memory` (VRAM in use, %).
    pub gpu_view: String,
    /// Show a host's GPUs as one row (average utilization).
    pub combine_gpus: bool,
}

/// Valid `[viewer] disk_view` values.
pub const DISK_VIEWS: &[&str] = &["throughput", "active"];
/// Valid `[viewer] net_view` values.
pub const NET_VIEWS: &[&str] = &["mbytes", "mbits", "utilization"];
/// Valid `[viewer] gpu_view` values.
pub const GPU_VIEWS: &[&str] = &["utilization", "memory"];

impl Default for Viewer {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 48000,
            tcp: true,
            show_local: true,
            open_on_start: false,
            disk_view: "throughput".into(),
            net_view: "mbytes".into(),
            gpu_view: "utilization".into(),
            combine_gpus: false,
        }
    }
}

impl Default for General {
    fn default() -> Self {
        Self {
            host_name: String::new(),
            interval_ms: 1000,
            id: "auto".into(),
            privacy: false,
        }
    }
}
impl Default for Network {
    fn default() -> Self {
        Self {
            udp_broadcast: true,
            udp_port: 48000,
            broadcast_interfaces: BroadcastInterfaces::Mode("all".into()),
            skip_interface_prefixes: ["docker", "br-", "veth", "virbr", "lo"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            udp_unicast: vec![],
            tcp_unicast: vec![],
            shared_secret: String::new(),
        }
    }
}
/// What `Debug` and `--print-config` show instead of a non-empty secret.
pub const SECRET_MASK: &str = "********";

impl std::fmt::Debug for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let secret = if self.shared_secret.is_empty() {
            ""
        } else {
            SECRET_MASK
        };
        f.debug_struct("Network")
            .field("udp_broadcast", &self.udp_broadcast)
            .field("udp_port", &self.udp_port)
            .field("broadcast_interfaces", &self.broadcast_interfaces)
            .field("skip_interface_prefixes", &self.skip_interface_prefixes)
            .field("udp_unicast", &self.udp_unicast)
            .field("tcp_unicast", &self.tcp_unicast)
            .field("shared_secret", &secret)
            .finish()
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            enabled: ["cpu", "gpu", "mem", "disk"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            gpu_backend: "auto".into(),
            gpu_adapter: "auto".into(),
            gpu_extra: "discrete".into(),
            disk_include: vec![],
        }
    }
}
impl Default for Gui {
    fn default() -> Self {
        Self {
            start_minimized: true,
            autostart: false,
            show_splash: true,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// Displayed with the value of any `shared_secret` line in the quoted source masked.
    #[error("parse: {}", redact_secret_lines(&.0.to_string()))]
    Parse(#[from] toml::de::Error),
    #[error("serialise: {0}")]
    Ser(#[from] toml::ser::Error),
    #[error("invalid config: {0}")]
    Invalid(String),
}

impl Config {
    /// Linux: ~/.config/rtm/sender.toml, Windows: %APPDATA%\rtm\sender.toml, macOS: ~/Library/Application Support/rtm/sender.toml
    pub fn default_path() -> PathBuf {
        match directories::ProjectDirs::from("", "", "rtm") {
            Some(d) => d.config_dir().join("sender.toml"),
            // No home directory (e.g. a stripped-down service account): use the CWD.
            None => PathBuf::from("sender.toml"),
        }
    }

    /// Parse a TOML string. Does not validate and does not resolve `id = "auto"`.
    pub fn from_toml(s: &str) -> Result<Config, ConfigError> {
        Ok(toml::from_str(s)?)
    }

    /// Load an existing file. Does not create it and does not resolve `id = "auto"`. Logs
    /// [`Config::warnings`].
    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let c = Self::from_toml(&std::fs::read_to_string(path)?)?;
        for w in c.warnings() {
            tracing::warn!("{}: {w}", path.display());
        }
        Ok(c)
    }

    /// Settings that are not valid but need not stop the sender: `[viewer]` display views
    /// with an unknown value (a typo, or written by a newer version). The viewer window
    /// shows the default view for them.
    pub fn warnings(&self) -> Vec<String> {
        let v = &self.viewer;
        [
            ("disk_view", &v.disk_view, DISK_VIEWS),
            ("net_view", &v.net_view, NET_VIEWS),
            ("gpu_view", &v.gpu_view, GPU_VIEWS),
        ]
        .into_iter()
        .filter(|(_, value, allowed)| !allowed.contains(&value.as_str()))
        .map(|(key, value, allowed)| {
            format!(
                "viewer.{key} = '{value}' is not one of {}; the default is shown",
                allowed.join(", ")
            )
        })
        .collect()
    }

    /// A copy for display (`--print-config`): a non-empty secret becomes `SECRET_MASK`.
    pub fn redacted(&self) -> Config {
        let mut c = self.clone();
        if !c.network.shared_secret.is_empty() {
            c.network.shared_secret = SECRET_MASK.into();
        }
        c
    }

    /// Load, or write defaults (with comments) and return them. Resolves `id = "auto"` (or an
    /// empty or missing id) to a UUID v4 and persists it back to the file, keeping the user's
    /// comments: the `id` line is replaced, or inserted under `[general]` when there is none.
    pub fn load_or_create(path: &Path) -> Result<Config, ConfigError> {
        if !path.exists() {
            let mut cfg = Config::default();
            cfg.general.id = uuid::Uuid::new_v4().to_string();
            write_atomic(path, &default_template(&cfg.general.id))?;
            tracing::info!(path = %path.display(), "created default config");
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(path)?;
        let mut cfg = Self::from_toml(&text)?;
        for w in cfg.warnings() {
            tracing::warn!("{}: {w}", path.display());
        }
        if cfg.secret().is_some() {
            tighten_permissions(path);
        }
        if cfg.id_is_auto() {
            cfg.general.id = uuid::Uuid::new_v4().to_string();
            let edited = replace_id_line(&text, &cfg.general.id)
                .or_else(|| insert_id_line(&text, &cfg.general.id))
                // Only keep a text edit that really yields the new id (dotted keys, inline
                // tables and the like fall back to a full rewrite).
                .filter(|t| Self::from_toml(t).is_ok_and(|c| c.general.id == cfg.general.id));
            match edited {
                Some(new_text) => write_atomic(path, &new_text)?,
                None => cfg.save(path)?,
            }
            tracing::info!(id = %cfg.general.id, "generated and persisted sender id");
        }
        Ok(cfg)
    }

    /// Write pretty TOML atomically (temp file + rename). Comments in an existing file are lost.
    /// On Unix the file is written with mode 0600 (it may hold the shared secret).
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        write_atomic(path, &toml::to_string_pretty(self)?)
    }

    /// Write this config where only `[viewer]`'s view keys (`disk_view`, `net_view`,
    /// `gpu_view`, `combine_gpus`) differ from the file at `path`: those lines are edited in
    /// place and everything else, comments included, is kept byte for byte. Falls back to
    /// [`Config::save`] when the file is missing or the edit does not read back as `self`.
    pub fn save_viewer_views(&self, path: &Path) -> Result<(), ConfigError> {
        let edited = std::fs::read_to_string(path).ok().and_then(|text| {
            let v = &self.viewer;
            let keys = [
                ("disk_view", toml_str(&v.disk_view)),
                ("net_view", toml_str(&v.net_view)),
                ("gpu_view", toml_str(&v.gpu_view)),
                ("combine_gpus", v.combine_gpus.to_string()),
            ];
            let out = set_keys_in_place(&text, "viewer", &keys)?;
            // Only if the edit means exactly this config (no surprises in odd files).
            (Config::from_toml(&out).ok().as_ref() == Some(self)).then_some(out)
        });
        match edited {
            Some(text) => write_atomic(path, &text),
            None => self.save(path),
        }
    }

    pub fn to_toml_string(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }

    fn id_is_auto(&self) -> bool {
        let id = self.general.id.trim();
        id.is_empty() || id.eq_ignore_ascii_case("auto")
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut errs = Vec::new();
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&self.general.interval_ms) {
            errs.push(format!(
                "general.interval_ms = {} (must be {MIN_INTERVAL_MS}..={MAX_INTERVAL_MS})",
                self.general.interval_ms
            ));
        }
        if self.network.udp_port == 0 {
            errs.push("network.udp_port must not be 0".into());
        }
        if self.viewer.port == 0 {
            errs.push("viewer.port must not be 0".into());
        }
        if let Err(e) = self.broadcast_interfaces() {
            errs.push(e);
        }
        for (key, list) in [
            ("udp_unicast", &self.network.udp_unicast),
            ("tcp_unicast", &self.network.tcp_unicast),
        ] {
            for a in list {
                if let Err(e) = parse_target_spec(a, self.network.udp_port) {
                    errs.push(format!("network.{key}: '{}': {e}", a.trim()));
                }
            }
        }
        if !GPU_BACKENDS.contains(&self.metrics.gpu_backend.to_ascii_lowercase().as_str()) {
            errs.push(format!(
                "metrics.gpu_backend = '{}' (expected one of {})",
                self.metrics.gpu_backend,
                GPU_BACKENDS.join("|")
            ));
        }
        if self
            .metrics
            .gpu_extra
            .parse::<rtm_collect::GpuExtra>()
            .is_err()
        {
            errs.push(format!(
                "metrics.gpu_extra = '{}' (expected one of {})",
                self.metrics.gpu_extra,
                GPU_EXTRAS.join("|")
            ));
        }
        for k in &self.metrics.enabled {
            if k.trim().is_empty() {
                errs.push("metrics.enabled contains an empty key".into());
            }
        }
        if let Err(e) = check_gpu_adapter(&self.metrics.gpu_adapter) {
            errs.push(format!(
                "metrics.gpu_adapter = '{}': {e}",
                self.metrics.gpu_adapter
            ));
        }
        if self
            .metrics
            .disk_include
            .iter()
            .any(|d| d.trim().is_empty())
        {
            errs.push("metrics.disk_include contains an empty entry".into());
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Invalid(errs.join("; ")))
        }
    }

    /// `general.host_name` if set, else the system hostname, else "unknown".
    pub fn effective_host_name(&self) -> String {
        let n = self.general.host_name.trim();
        if !n.is_empty() {
            return n.to_string();
        }
        hostname::get()
            .ok()
            .map(|h| h.to_string_lossy().trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "unknown".into())
    }

    /// The shared secret, or `None` when empty (auth disabled).
    pub fn secret(&self) -> Option<&str> {
        Some(self.network.shared_secret.as_str()).filter(|s| !s.is_empty())
    }

    pub fn to_collector_config(&self) -> rtm_collect::CollectorConfig {
        rtm_collect::CollectorConfig {
            enabled: self
                .metrics
                .enabled
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            gpu_backend: self.metrics.gpu_backend.parse().unwrap_or_default(),
            gpu_adapter: self.metrics.gpu_adapter.trim().to_string(),
            gpu_extra: self.metrics.gpu_extra.parse().unwrap_or_default(),
            disk_include: self.metrics.disk_include.clone(),
            net_skip_prefixes: self.network.skip_interface_prefixes.clone(),
        }
    }

    fn broadcast_interfaces(&self) -> Result<rtm_net::BroadcastInterfaces, String> {
        match &self.network.broadcast_interfaces {
            BroadcastInterfaces::Mode(m) => match m.to_ascii_lowercase().as_str() {
                "all" => Ok(rtm_net::BroadcastInterfaces::All),
                "default" => Ok(rtm_net::BroadcastInterfaces::Default),
                other => Err(format!(
                    "network.broadcast_interfaces = '{other}' (expected \"all\", \"default\" or a list of names)"
                )),
            },
            BroadcastInterfaces::Named(v) => Ok(rtm_net::BroadcastInterfaces::Named(v.clone())),
        }
    }

    /// The unicast targets as written (syntax checked, ports defaulted, names not resolved).
    /// Two configs with equal plans send to the same places, DNS aside.
    pub fn target_plan(&self) -> Result<TargetPlan, ConfigError> {
        let broadcast = if self.network.udp_broadcast {
            Some(rtm_net::Target::UdpBroadcast {
                port: self.network.udp_port,
                interfaces: self.broadcast_interfaces().map_err(ConfigError::Invalid)?,
                skip_prefixes: self.network.skip_interface_prefixes.clone(),
            })
        } else {
            None
        };
        let specs = |key: &str, list: &[String]| {
            list.iter()
                .map(|a| {
                    parse_target_spec(a, self.network.udp_port).map_err(|e| {
                        ConfigError::Invalid(format!("network.{key}: '{}': {e}", a.trim()))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(TargetPlan {
            broadcast,
            udp: specs("udp_unicast", &self.network.udp_unicast)?,
            tcp: specs("tcp_unicast", &self.network.tcp_unicast)?,
        })
    }

    /// Broadcast (if enabled) first, then UDP unicast, then TCP unicast, in file order.
    /// Never blocks: host names become `Target::UdpHost` / `Target::TcpHost` and are resolved
    /// by `rtm_net` off the sample thread (TCP before every connect, UDP every 60 s).
    pub fn to_targets(&self) -> Result<Vec<rtm_net::Target>, ConfigError> {
        let r = self.resolve_targets()?;
        for (spec, e) in &r.unresolved {
            tracing::warn!("target {spec} skipped: {e}");
        }
        Ok(r.targets)
    }

    /// Same as `to_targets`. Kept for source compatibility: since 1.0.1 names are resolved
    /// by `rtm_net` in the background, so `unresolved` is always empty.
    pub fn resolve_targets(&self) -> Result<ResolvedTargets, ConfigError> {
        let plan = self.target_plan()?;
        let mut out = ResolvedTargets::default();
        out.targets.extend(plan.broadcast);
        for (specs, tcp) in [(plan.udp, false), (plan.tcp, true)] {
            out.targets
                .extend(specs.into_iter().map(|spec| spec.to_target(tcp)));
        }
        Ok(out)
    }
}

/// See `Config::target_plan`.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetPlan {
    pub broadcast: Option<rtm_net::Target>,
    pub udp: Vec<TargetSpec>,
    pub tcp: Vec<TargetSpec>,
}

/// See `Config::resolve_targets`.
#[derive(Debug, Clone, Default)]
pub struct ResolvedTargets {
    pub targets: Vec<rtm_net::Target>,
    /// Always empty since 1.0.1 (names are resolved by `rtm_net`, see `Config::to_targets`).
    pub unresolved: Vec<(TargetSpec, String)>,
}

/// A unicast target after syntax checking: an address, or a host name still to be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetSpec {
    Addr(SocketAddr),
    Host(String, u16),
}

impl std::fmt::Display for TargetSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Addr(a) => write!(f, "{a}"),
            Self::Host(h, p) => write!(f, "{h}:{p}"),
        }
    }
}

impl TargetSpec {
    /// Resolve a host name now (first IPv4 address preferred); blocking, so not for the
    /// sample thread. Addresses are returned as is.
    pub fn resolve(&self) -> Result<SocketAddr, String> {
        match self {
            Self::Addr(a) => Ok(*a),
            Self::Host(h, p) => rtm_net::resolve_host(h, *p),
        }
    }

    /// The `rtm_net` target, without any lookup.
    pub fn to_target(&self, tcp: bool) -> rtm_net::Target {
        match (self, tcp) {
            (Self::Addr(a), false) => rtm_net::Target::UdpUnicast(*a),
            (Self::Addr(a), true) => rtm_net::Target::TcpUnicast(*a),
            (Self::Host(h, p), false) => rtm_net::Target::UdpHost {
                host: h.clone(),
                port: *p,
            },
            (Self::Host(h, p), true) => rtm_net::Target::TcpHost {
                host: h.clone(),
                port: *p,
            },
        }
    }
}

/// `metrics.gpu_adapter`: `auto`, `#N`, or a non-empty part of an adapter name / id.
pub fn check_gpu_adapter(s: &str) -> Result<(), String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty (use \"auto\", \"#N\" or part of the adapter name)".into());
    }
    if let Some(n) = t.strip_prefix('#') {
        if n.trim().parse::<usize>().is_err() {
            return Err("expected #N with N a number, e.g. #1".into());
        }
    }
    Ok(())
}

/// Parse a unicast target without resolving names. Accepts `ip`, `ip:port`, `[v6]`,
/// `[v6]:port`, bare `v6`, `host` and `host:port`; a missing port becomes `default_port`.
/// Error messages are short (they are shown next to an input row).
pub fn parse_target_spec(s: &str, default_port: u16) -> Result<TargetSpec, String> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty".into());
    }
    if let Ok(a) = t.parse::<SocketAddr>() {
        if a.port() == 0 {
            return Err("port must be 1-65535".into());
        }
        return Ok(TargetSpec::Addr(a));
    }
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Ok(TargetSpec::Addr(SocketAddr::new(ip, default_port)));
    }
    let port = |p: &str| match p.parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(format!("bad port '{p}' (1-65535)")),
    };
    if let Some(rest) = t.strip_prefix('[') {
        let (ip, after) = rest.split_once(']').ok_or("missing ']'")?;
        let ip: Ipv6Addr = ip.parse().map_err(|_| "bad IPv6 address")?;
        let p = match after {
            "" => default_port,
            _ => port(after.strip_prefix(':').ok_or("expected :port after ']'")?)?,
        };
        return Ok(TargetSpec::Addr(SocketAddr::new(IpAddr::V6(ip), p)));
    }
    let (host, p) = match t.rsplit_once(':') {
        Some((h, _)) if h.contains(':') => return Err("bad IPv6 address (use [addr]:port)".into()),
        Some((h, p)) => (h, port(p)?),
        None => (t, default_port),
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(TargetSpec::Addr(SocketAddr::new(ip, p)));
    }
    check_hostname(host)?;
    Ok(TargetSpec::Host(host.to_ascii_lowercase(), p))
}

/// Parse and resolve a unicast target (see `parse_target_spec`); host names are resolved
/// now, first IPv4 address preferred.
pub fn parse_target(s: &str, default_port: u16) -> Result<SocketAddr, String> {
    parse_target_spec(s, default_port)?.resolve()
}

/// RFC 1123 host name syntax, plus `_` (common in Windows/NetBIOS machine names and accepted
/// by most resolvers). A last label that is all digits is rejected, which catches mistyped
/// IPv4 addresses such as `192.168.1.300` or `10.0.0`.
fn check_hostname(h: &str) -> Result<(), String> {
    let h = h.strip_suffix('.').unwrap_or(h);
    let bad = || Err("not an IP address or host name".to_string());
    if h.is_empty() || h.len() > 253 {
        return bad();
    }
    for label in h.split('.') {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            return bad();
        }
    }
    if h.rsplit('.')
        .next()
        .is_some_and(|l| l.chars().all(|c| c.is_ascii_digit()))
    {
        return Err("not a valid IP address".into());
    }
    Ok(())
}

/// Replace the value of `id` inside `[general]` keeping everything else byte-for-byte.
/// Returns `None` when no such line exists (caller falls back to a full rewrite).
fn replace_id_line(text: &str, id: &str) -> Option<String> {
    let mut section = String::new();
    let mut done = false;
    let mut out = String::with_capacity(text.len() + 40);
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if let Some(name) = table_header(t) {
            section = name;
        } else if !done && section == "general" {
            if let Some((k, _)) = t.split_once('=') {
                if k.trim() == "id" {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    let nl = if line.ends_with("\r\n") {
                        "\r\n"
                    } else if line.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    out.push_str(&format!(
                        "{indent}id = \"{id}\"              # generated from \"auto\"; delete to regenerate{nl}"
                    ));
                    done = true;
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    done.then_some(out)
}

/// `s` as a TOML basic string.
fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// Sets `key = value` (value already TOML) for each of `keys` inside table `[section]`,
/// keeping everything else byte for byte: an existing line keeps its indent and trailing
/// comment, a missing key is added after the table's last key line, and a missing table is
/// appended. `None` when `[section]` appears more than once or a key line is not a plain
/// `key = value`.
fn set_keys_in_place(text: &str, section: &str, keys: &[(&str, String)]) -> Option<String> {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut current = String::new();
    let mut headers = 0;
    // Index after which missing keys go: the header, then each key line of the table.
    let mut insert_at: Option<usize> = None;
    let mut done = vec![false; keys.len()];
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + keys.len());
    for line in &lines {
        let t = line.trim();
        if let Some(name) = table_header(t) {
            current = name;
            if current == section && !t.starts_with("[[") {
                headers += 1;
                insert_at = Some(out.len());
            }
        } else if current == section && !t.is_empty() && !t.starts_with('#') {
            let (k, _) = t.split_once('=')?;
            let k = k.trim();
            if let Some(i) = keys.iter().position(|(key, _)| *key == k) {
                if done[i] {
                    return None;
                }
                out.push(with_value(line, &keys[i].1)?);
                done[i] = true;
                insert_at = Some(out.len());
                continue;
            }
            insert_at = Some(out.len() + 1);
        }
        out.push((*line).to_string());
    }
    if headers > 1 {
        return None;
    }
    let missing: Vec<String> = keys
        .iter()
        .zip(&done)
        .filter(|(_, d)| !**d)
        .map(|((k, v), _)| format!("{k} = {v}{nl}"))
        .collect();
    match insert_at {
        _ if missing.is_empty() => {}
        Some(at) => {
            if at > 0 && !out[at - 1].ends_with('\n') {
                out[at - 1].push_str(nl);
            }
            for (j, m) in missing.into_iter().enumerate() {
                out.insert(at + j, m);
            }
        }
        None => {
            if out.last().is_some_and(|l| !l.ends_with('\n')) {
                out.push(nl.to_string());
            }
            if !out.is_empty() {
                out.push(nl.to_string());
            }
            out.push(format!("[{section}]{nl}"));
            out.extend(missing);
        }
    }
    Some(out.concat())
}

/// `line` (`key = value  # comment`) with its value replaced by `value` (TOML), keeping
/// everything else: indent, spacing, and the comment's column where the new value fits.
fn with_value(line: &str, value: &str) -> Option<String> {
    let eq = line.find('=')?;
    let after = &line[eq + 1..];
    let start = eq + 1 + (after.len() - after.trim_start().len());
    let rest = &line[start..];
    let body = rest.trim_end_matches(['\r', '\n']);
    let tail = &rest[body.len()..]; // line ending
    let (old, comment) = match comment_of(body) {
        Some(c) => (body[..body.len() - c.len()].trim_end(), Some(c)),
        None => (body.trim_end(), None),
    };
    if old.is_empty() {
        return None;
    }
    if old == value {
        return Some(line.to_string());
    }
    let mut out = format!("{}{value}", &line[..start]);
    if let Some(c) = comment {
        // Spaces between the old value and the comment, minus the growth (at least one).
        let gap = body.len() - c.len() - old.len();
        let gap = (gap + old.len()).saturating_sub(value.len()).max(1);
        out.push_str(&" ".repeat(gap));
        out.push_str(c);
    }
    out.push_str(tail);
    Some(out)
}

/// The `# comment` after a TOML value (`rest` is the text after `=`), if any: the first
/// `#` outside a quoted string.
fn comment_of(rest: &str) -> Option<&str> {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in rest.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' => return Some(rest[i..].trim_end()),
            None => {}
        }
    }
    None
}

/// The table name of a `[name]` / `[[name]]` header line (comment allowed after it).
fn table_header(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix('[')?;
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    let (name, _) = rest.split_once(']')?;
    Some(name.trim().to_string())
}

/// Insert an `id` line right below the `[general]` header (or append a `[general]` table
/// when there is none), keeping everything else byte-for-byte. Used when the file has no
/// `id` line at all. Returns `None` when there are several `[general]` headers.
fn insert_id_line(text: &str, id: &str) -> Option<String> {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let id_line = format!("id = \"{id}\"              # generated; delete to regenerate{nl}");
    let mut out = String::with_capacity(text.len() + id_line.len() + 12);
    let mut found = 0;
    for line in text.split_inclusive('\n') {
        out.push_str(line);
        if table_header(line.trim()).as_deref() == Some("general") && !line.trim().starts_with("[[")
        {
            found += 1;
            if !line.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(&id_line);
        }
    }
    match found {
        0 => {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(nl);
            }
            if !out.is_empty() {
                out.push_str(nl);
            }
            out.push_str("[general]");
            out.push_str(nl);
            out.push_str(&id_line);
            Some(out)
        }
        1 => Some(out),
        _ => None,
    }
}

/// Create `dir` and any missing parents. On Unix the directories created here get mode 0700
/// (the config dir holds the shared secret and the log); directories that already exist are
/// left alone. On Windows this is `create_dir_all` (the profile ACLs already restrict it).
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// `OpenOptions` that create a new file readable by its owner only (mode 0600 on Unix; no
/// change on Windows).
pub fn private_open_options() -> std::fs::OpenOptions {
    #[allow(unused_mut)]
    let mut o = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

/// Unix: a config file holding a secret that group or others can read is set to 0600 (one
/// info line). Best effort: a failure (e.g. not the owner) is a warning. No-op on Windows.
fn tighten_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 == 0 {
            return;
        }
        match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                "config holds shared_secret but was readable by others (mode {mode:03o}); set to 600"
            ),
            Err(e) => tracing::warn!(
                path = %path.display(),
                "config holds shared_secret and is readable by others (mode {mode:03o}); cannot chmod 600: {e}"
            ),
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Mask the value on every line that mentions `shared_secret` (TOML parse errors quote the
/// offending source line).
fn redact_secret_lines(s: &str) -> String {
    s.split_inclusive('\n')
        .map(|line| match line.find("shared_secret") {
            Some(i) => {
                let nl = &line[line.trim_end_matches(['\r', '\n']).len()..];
                format!("{}shared_secret = {SECRET_MASK}{nl}", &line[..i])
            }
            None => line.to_string(),
        })
        .collect()
}

/// Write `contents` to a uniquely named temp file next to `path`, fsync it, then rename it
/// over `path`. Concurrent writers (tray and settings window, two processes) never share a
/// temp file, and a crash leaves either the old or the new file, never a truncated one.
fn write_atomic(path: &Path, contents: &str) -> Result<(), ConfigError> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    if let Some(dir) = dir {
        create_private_dir(dir)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp_name = format!(
        ".{}.{}.{}.{nanos}.tmp",
        name.as_deref().unwrap_or("config"),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    );
    let tmp = match dir {
        Some(d) => d.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };
    let result = (|| -> std::io::Result<()> {
        // 0600 on Unix: the file holds the shared secret, and the rename replaces any mode
        // the user set on the old file.
        let mut f = private_open_options()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(contents.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        // Persist the rename itself (directory entry). Not possible on Windows; best effort.
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(dir.unwrap_or(Path::new("."))) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(result?)
}

/// The commented default file written on first run. Must parse to `Config::default()` with
/// `general.id` replaced by `id`.
pub fn default_template(id: &str) -> String {
    format!(
        r#"# RTM sender configuration. Edits are picked up while the sender runs (hot reload).

[general]
host_name = ""            # empty = system hostname
interval_ms = 1000        # 100 | 200 | 1000 | 5000 | 15000 | 30000 (any value 100..=3600000 accepted)
id = "{id}"   # stable per-install id; "auto" = generate once and persist
privacy = false           # true = no GPU / disk / sensor names in packets ("GPU #0", "disk0", ...)

[network]
udp_broadcast = true
udp_port = 48000
broadcast_interfaces = "all"      # "all" | "default" | ["enp0s31f6", "wlan0"]
skip_interface_prefixes = ["docker", "br-", "veth", "virbr", "lo"]
udp_unicast = []                  # ["192.168.1.50", "viewer.lan:48001"]; no port = udp_port
tcp_unicast = []                  # ["192.168.1.50:48000"]; no port = udp_port
shared_secret = ""                # empty = no auth field

[metrics]
enabled = ["cpu", "gpu", "mem", "disk"]   # order is the display order hint; extras: net, temp, load, uptime
gpu_backend = "auto"                      # auto | nvml | amdgpu | intel | pdh | none
gpu_adapter = "auto"                      # auto (most VRAM) | an index like #1 | part of the name, e.g. R9700
gpu_extra = "discrete"                    # other GPUs, sent as gpu2, gpu3..: discrete | all (iGPUs too) | none
disk_include = []                         # empty = all; else disks (nvme0n1), partitions, /dev/mapper names or mount points (/, C:)

[gui]
start_minimized = true     # tray only at launch; false = open the settings window
autostart = false
show_splash = true         # with start_minimized: briefly point at the tray icon on start

[viewer]                   # GUI build only: this PC as a viewer too (tray menu -> Viewer)
enabled = false            # listen for other senders' packets on `port` (UDP, and TCP if `tcp`)
port = 48000
tcp = true
show_local = true          # show this PC's own card (no network needed)
open_on_start = false      # open the viewer window at launch
disk_view = "throughput"   # throughput (MB/s) | active (active time %); click the row to switch
net_view = "mbytes"        # mbytes (MB/s) | mbits (Mbps) | utilization (%); click the row to switch
gpu_view = "utilization"   # utilization (%) | memory (VRAM in use, %); click a GPU row to switch
combine_gpus = false       # show a host's GPUs as one row (average utilization)
"#
    )
}

#[cfg(test)]
mod tests;
