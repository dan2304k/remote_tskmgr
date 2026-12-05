//! `gpu`: utilisation with a runtime-selected backend.
//!
//! `GpuBackend::Auto` on Windows tries PDH (the counters Task Manager reads) and then NVML:
//! the counters come from the Windows graphics scheduler and never touch the GPU, whereas
//! every NVML query on a hybrid laptop makes the driver power up the sleeping NVIDIA GPU,
//! which blocks for hundreds of milliseconds and keeps a core busy inside the kernel.
//! Elsewhere it tries, in order: NVML (feature `nvml`; libnvidia-ml / nvml.dll is loaded
//! dynamically so its absence is a soft failure), then on Linux amdgpu sysfs, then Intel
//! sysfs (frequency only, `v: null`, `approx: true`). A candidate
//! that reports utilisation is chosen if its first read returns a value. If none does, the
//! first one that initialised is used and the others that initialised are kept as a reserve.
//!
//! Run-time rules (all backends except Intel sysfs, which is null by design):
//! * a null read repeats the last value if it is at most `HOLD` (3 s) old, so a single bad
//!   tick never shows as "-" whatever the interval;
//! * Auto only: a backend that has never produced a value is replaced by the reserve after
//!   `MAX_MISSES` null reads in a row. This happens at most once, never back, and never once
//!   the backend has produced any value (no flip-flopping between backends).
//!
//! Explicitly chosen backends never switch. If nothing initialises the metric is omitted.
//!
//! Several GPUs: `gpu` is the primary one (`gpu_adapter`). With `gpu_extra` (default
//! `discrete`), every other adapter it selects gets its own collector, reported as `gpu2`,
//! `gpu3`, ... in adapter-list order, each pinned to its adapter (`Ctx::exact`: a backend that
//! cannot serve exactly that adapter declines, so no GPU is ever reported twice). Extras need
//! `gpu_backend` `auto` or `pdh`; the vendor backends, when forced, serve their own default
//! device. The backends' selection diagnostics (`adapters`, `engines`, `adapter`,
//! `selected_by`, `backend`, ... see [`DIAGNOSTIC_KEYS`]) are not sent: they are logged at
//! debug level whenever they change (`rtm-sender -v`). Only the primary feeds the settings
//! window's "reporting now".

use crate::Collector;
use crate::{GpuBackend, GpuExtra};
use rtm_protocol::Metric;
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub mod adapters;
pub mod amdgpu;
#[cfg(windows)]
mod dxgi;
pub mod intel;
#[cfg(feature = "nvml")]
pub mod nvml;
#[cfg(windows)]
pub mod pdh;
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod pdh_parse;
pub(crate) mod sysfs;

/// Consecutive reads without a utilisation value after which Auto tries the reserve backend
/// (only if the current one has never produced a value).
pub const MAX_MISSES: u32 = 5;
/// How long the last good value is repeated over null reads.
pub const HOLD: Duration = Duration::from_secs(3);
/// Detail keys the backends produce for diagnosis (which adapter, why, which backend, every
/// adapter's and engine's load). Not sent on the wire (PROTOCOL.md: GPU detail keys); logged
/// at debug level when the selection changes. `adapter_index` stays in the metric for the
/// sender's privacy mode ("GPU #N") and is removed when the packet is built
/// ([`PACKET_ONLY_KEYS`]).
pub const DIAGNOSTIC_KEYS: &[&str] = &[
    "adapters",
    "engines",
    "adapter",
    "selected_by",
    "nvml_index",
    "card",
    "backend",
    "nvml_error",
];

/// GPU detail keys a collector returns for use inside the sender that the packet builder
/// removes before sending.
pub const PACKET_ONLY_KEYS: &[&str] = &["adapter_index"];

/// Most GPUs reported besides the primary (`gpu2` ..= `gpu8`): packet size, and the protocol
/// allows 32 metrics per packet.
pub const MAX_EXTRA_GPUS: usize = 7;

/// One GPU backend after successful initialisation.
pub(crate) trait GpuSource: Send {
    /// Wire name, e.g. "nvml", "amdgpu-sysfs", "intel-sysfs", "windows-pdh".
    fn backend(&self) -> &'static str;
    /// Utilisation 0..=100 (or `None`) and detail fields. `backend` is added by the caller if
    /// the source did not insert it.
    fn read(&mut self) -> (Option<f64>, Map<String, Value>);
    /// False for sources that never report utilisation (Intel sysfs); their `None` is not a
    /// failure.
    fn reports_utilisation(&self) -> bool {
        true
    }
}

/// What backends need to know to serve the right adapter.
#[derive(Debug, Clone, Default)]
pub(crate) struct Ctx {
    /// `adapters::list_adapters()` at construction.
    pub list: Vec<adapters::Adapter>,
    /// `gpu_adapter` resolved (pinned, or auto = largest VRAM); `None` if nothing detected.
    pub target: Option<adapters::Adapter>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pinned: bool,
    /// `metrics.gpu_adapter` as configured (PDH re-resolves it after a driver reset).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub pin: String,
    /// Auto: a backend that cannot serve `target` declines, so the next one gets it.
    /// Explicit backend: it serves its own default instead.
    pub strict: bool,
    /// Serve `target` and nothing else: no backend falls back to another adapter (used for
    /// `gpu2`.., which would otherwise duplicate another metric).
    pub exact: bool,
}

impl Ctx {
    /// `strict` and the target is known and not of this vendor family.
    fn declines(&self, serves: impl Fn(&adapters::Adapter) -> bool) -> bool {
        self.strict && self.target.as_ref().is_some_and(|t| !serves(t))
    }
}

/// Constructor for one backend; `None` when it is not usable here.
type Probe = fn(&Ctx) -> Option<Box<dyn GpuSource>>;

pub struct GpuCollector {
    /// Metric key and label: `gpu`/`GPU` for the primary, `gpu2`/`GPU2` ...
    key: String,
    label: String,
    /// The `gpu` metric (the others are extras).
    primary: bool,
    /// Send `detail.adapters`: the primary, when it is the only GPU reported.
    with_adapters: bool,
    src: Box<dyn GpuSource>,
    /// Auto only: the reserve, used at most once (cleared after a switch).
    rest: VecDeque<Probe>,
    ctx: Ctx,
    /// Consecutive null reads from `src`.
    misses: u32,
    /// `src` has produced a value at least once; it is then never replaced.
    proven: bool,
    /// Last good value and when it was read, repeated over null reads for up to `HOLD`.
    last: Option<(Instant, f64)>,
    /// The diagnostics last logged by `strip_diagnostics`, so each selection is logged once.
    logged_selection: Option<Map<String, Value>>,
}

impl GpuCollector {
    /// Initialise the requested backend (or the first working one for `Auto`) for the primary
    /// GPU only. `None` when no backend is usable or `GpuBackend::None` was requested.
    /// `adapter` is `metrics.gpu_adapter` (`auto`, `#N`, or part of a name).
    pub fn new(backend: GpuBackend, adapter: &str) -> Option<Self> {
        Self::new_set(backend, adapter, GpuExtra::None)
            .into_iter()
            .next()
    }

    /// The primary GPU (`gpu`) first, then one collector per extra GPU (`gpu2`, `gpu3`, ...).
    /// Empty when the primary cannot be served; an extra no backend can serve is left out (and
    /// the keys stay contiguous).
    pub fn new_set(backend: GpuBackend, adapter: &str, extra: GpuExtra) -> Vec<Self> {
        if backend == GpuBackend::None {
            return Vec::new();
        }
        let list = adapters::list_adapters();
        let (target, pinned) = adapters::resolve(&list, adapter);
        tracing::info!(
            detected = ?list.iter().map(adapters::Adapter::label).collect::<Vec<_>>(),
            target = ?target.as_ref().map(adapters::Adapter::label),
            pinned,
            "gpu adapters"
        );
        let ctx = Ctx {
            list: list.clone(),
            target: target.clone(),
            pinned,
            pin: adapter.to_string(),
            strict: backend == GpuBackend::Auto,
            exact: false,
        };
        let Some(primary) = Self::build(backend, ctx, 1) else {
            return Vec::new();
        };
        tracing::info!(backend = primary.backend(), "gpu collector initialised");
        let mut out = vec![primary];
        let extras = adapters::extras(&list, target.as_ref(), extra);
        if !matches!(backend, GpuBackend::Auto | GpuBackend::Pdh) {
            if !extras.is_empty() {
                tracing::info!(
                    gpu_backend = ?backend,
                    "gpu_extra needs gpu_backend auto or pdh; reporting one GPU"
                );
            }
            return out;
        }
        for a in extras {
            let n = out.len() + 1;
            let ctx = Ctx {
                list: list.clone(),
                target: Some(a.clone()),
                pinned: true,
                pin: format!("#{}", a.index),
                strict: true,
                exact: true,
            };
            match Self::build(backend, ctx, n) {
                Some(c) => {
                    tracing::info!(
                        metric = %c.key,
                        adapter = %a.label(),
                        backend = c.backend(),
                        "gpu collector initialised"
                    );
                    out.push(c);
                }
                None => tracing::info!(
                    adapter = %a.label(),
                    "gpu: no backend can read this GPU; not reported"
                ),
            }
        }
        out[0].with_adapters = out.len() == 1;
        out
    }

    /// The `n`-th GPU metric (1 = `gpu`, 2 = `gpu2`, ...) from `backend`'s candidates.
    fn build(backend: GpuBackend, ctx: Ctx, n: usize) -> Option<Self> {
        let cands: Vec<Probe> = match backend {
            GpuBackend::Nvml => vec![try_nvml],
            GpuBackend::Amdgpu => vec![try_amdgpu],
            GpuBackend::Intel => vec![try_intel],
            GpuBackend::Pdh => vec![try_pdh],
            _ if cfg!(windows) => vec![try_pdh, try_nvml],
            _ => vec![try_nvml, try_amdgpu, try_intel, try_pdh],
        };
        let c = Self::from_candidates(cands, backend == GpuBackend::Auto, ctx)?;
        Some(c.numbered(n))
    }

    /// Make this the `n`-th GPU metric (1 = the primary `gpu`).
    fn numbered(mut self, n: usize) -> Self {
        self.primary = n <= 1;
        self.with_adapters = self.primary;
        (self.key, self.label) = if self.primary {
            ("gpu".into(), "GPU".into())
        } else {
            (format!("gpu{n}"), format!("GPU{n}"))
        };
        self
    }

    /// `verify`: Auto behaviour (check the first read, fall back at run time).
    fn from_candidates(cands: Vec<Probe>, verify: bool, ctx: Ctx) -> Option<Self> {
        let mut rest: VecDeque<Probe> = cands.into();
        let (src, proven) = if verify {
            pick(&mut rest, &ctx)?
        } else {
            let s = rest.pop_front().and_then(|p| p(&ctx))?;
            rest.clear();
            (s, false)
        };
        Some(Self {
            key: "gpu".into(),
            label: "GPU".into(),
            primary: true,
            with_adapters: true,
            src,
            rest,
            ctx,
            misses: 0,
            proven,
            last: None,
            logged_selection: None,
        })
    }

    /// Name of the backend in use.
    pub fn backend(&self) -> &'static str {
        self.src.backend()
    }

    /// One read at `now`, with the Auto run-time fallback.
    fn read(&mut self, now: Instant) -> (Option<f64>, Map<String, Value>) {
        let (v, mut d) = self.src.read();
        // Name the backend that produced this reading (before a possible switch below).
        d.insert("backend".into(), Value::from(self.src.backend()));
        if !d.contains_key("adapter_index") {
            // An extra serves exactly its target; a name could be shared by identical cards.
            let found = if self.ctx.exact {
                self.ctx.target.as_ref()
            } else {
                d.get("name")
                    .and_then(Value::as_str)
                    .and_then(|n| self.ctx.list.iter().find(|a| a.name == n))
            };
            if let Some(a) = found {
                d.insert("adapter_index".into(), Value::from(a.index));
            }
        }
        if self.with_adapters {
            // Shows what was detected (`detail.adapters`), even with Intel sysfs.
            if !d.contains_key("adapters") && !self.ctx.list.is_empty() {
                let chosen = d
                    .get("adapter_index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize);
                d.insert(
                    "adapters".into(),
                    adapters::adapters_detail(&self.ctx.list, chosen, |_| Map::new()),
                );
            }
        } else {
            d.remove("adapters");
        }
        if !self.primary {
            // The LUID adds nothing to the name; `selected_by` would always say "gpu_adapter".
            d.remove("adapter");
            d.remove("selected_by");
        }
        let v = v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
        if !self.src.reports_utilisation() {
            return (v, d);
        }
        if let Some(v) = v {
            self.misses = 0;
            self.proven = true;
            self.last = Some((now, v));
            return (Some(v), d);
        }
        self.misses += 1;
        let held = self
            .last
            .filter(|(at, _)| now.saturating_duration_since(*at) <= HOLD)
            .map(|(_, v)| v);
        if !self.proven && self.misses >= MAX_MISSES && !self.rest.is_empty() {
            let from = self.src.backend();
            if let Some((next, proven)) = pick(&mut self.rest, &self.ctx) {
                tracing::info!(
                    from,
                    to = next.backend(),
                    "gpu: {from} never reported utilisation; switching (once)"
                );
                self.src = next;
                self.proven = proven;
                self.last = None;
            }
            self.rest.clear();
            self.misses = 0;
        }
        (held, d)
    }
}

/// Take candidates from the front of `rest` until one initialises and (if it reports
/// utilisation) returns a value on its first read; returns it with `true`. If none does,
/// return the first one that initialised with `false`, and leave in `rest` the other probes
/// that initialised (the reserve for a run-time switch).
fn pick(rest: &mut VecDeque<Probe>, ctx: &Ctx) -> Option<(Box<dyn GpuSource>, bool)> {
    let mut first = None;
    let mut reserve = VecDeque::new();
    while let Some(probe) = rest.pop_front() {
        let Some(mut s) = probe(ctx) else { continue };
        if !s.reports_utilisation() {
            return Some((s, false));
        }
        if s.read().0.is_some_and(f64::is_finite) {
            return Some((s, true));
        }
        tracing::info!(
            backend = s.backend(),
            "gpu: backend initialised but returned no utilisation; trying the next one"
        );
        if first.is_none() {
            first = Some(s);
        } else {
            reserve.push_back(probe);
        }
    }
    *rest = reserve;
    first.map(|s| (s, false))
}

impl Collector for GpuCollector {
    fn id(&self) -> &str {
        &self.key
    }

    fn sample(&mut self, _dt: Duration) -> Option<Metric> {
        self.sample_at(Instant::now())
    }
}

impl GpuCollector {
    fn sample_at(&mut self, now: Instant) -> Option<Metric> {
        let (v, d) = self.read(now);
        if self.primary {
            let name = d.get("name").and_then(Value::as_str).map(str::to_string);
            let index = d
                .get("adapter_index")
                .and_then(Value::as_u64)
                .map(|i| i as usize);
            adapters::set_current(name.map(|n| (index, n)));
        }
        Some(Metric::percent(&self.label, v).with_detail(self.strip_diagnostics(d)))
    }

    /// Takes the selection diagnostics ([`DIAGNOSTIC_KEYS`]) out of `d`: they are logged (at
    /// debug, when they change) instead of sent, to keep packets small.
    fn strip_diagnostics(&mut self, mut d: Map<String, Value>) -> Map<String, Value> {
        let mut diag = Map::new();
        for k in DIAGNOSTIC_KEYS {
            if let Some(v) = d.remove(*k) {
                diag.insert((*k).to_string(), v);
            }
        }
        // `adapters` and `engines` carry live loads; only the selection is worth a log line.
        let selection: Map<String, Value> = diag
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "adapters" | "engines"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if self.logged_selection.as_ref() != Some(&selection) {
            let diag = Value::Object(diag);
            tracing::debug!(metric = %self.key, diagnostics = %diag, "gpu selection");
            self.logged_selection = Some(selection);
        }
        d
    }
}

fn try_nvml(ctx: &Ctx) -> Option<Box<dyn GpuSource>> {
    if ctx.declines(adapters::Adapter::is_nvidia) {
        tracing::debug!("gpu: target is not an NVIDIA GPU; nvml skipped");
        return None;
    }
    #[cfg(feature = "nvml")]
    {
        match nvml::NvmlSource::new(ctx) {
            Ok(s) => return Some(Box::new(s)),
            Err(e) => tracing::debug!("gpu: nvml unavailable: {e}"),
        }
    }
    #[cfg(not(feature = "nvml"))]
    tracing::debug!("gpu: nvml support not compiled in");
    None
}

fn try_amdgpu(ctx: &Ctx) -> Option<Box<dyn GpuSource>> {
    if ctx.declines(|t| t.vendor == Some(sysfs::VENDOR_AMD)) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(s) = amdgpu::AmdGpu::probe(std::path::Path::new(sysfs::DRM_ROOT), ctx) {
            return Some(Box::new(s));
        }
        tracing::debug!("gpu: no amdgpu with gpu_busy_percent found");
    }
    None
}

fn try_intel(ctx: &Ctx) -> Option<Box<dyn GpuSource>> {
    if ctx.declines(|t| t.vendor == Some(sysfs::VENDOR_INTEL)) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let only = ctx
            .exact
            .then(|| ctx.target.as_ref().map(|t| t.id.as_str()))
            .flatten();
        if let Some(s) = intel::IntelGpu::probe(std::path::Path::new(sysfs::DRM_ROOT), only) {
            return Some(Box::new(s));
        }
        tracing::debug!("gpu: no intel gpu frequency files found");
    }
    None
}

fn try_pdh(ctx: &Ctx) -> Option<Box<dyn GpuSource>> {
    #[cfg(windows)]
    {
        // PDH sees every adapter, so it can always serve the target.
        // A registry-fallback target has no LUID, so PDH cannot match it: use the heuristics.
        let target = ctx.target.clone().filter(|t| t.id.starts_with("0x"));
        if ctx.exact && target.is_none() {
            // The heuristics would pick some other adapter, already reported as `gpu`.
            return None;
        }
        match pdh::PdhSource::new(ctx.list.clone(), target, ctx.pinned, ctx.pin.clone()) {
            Ok(s) => return Some(Box::new(s)),
            Err(e) => tracing::debug!("gpu: pdh unavailable: {e}"),
        }
    }
    let _ = ctx;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns `script` values in order, then `then` forever.
    struct Fake {
        name: &'static str,
        script: VecDeque<Option<f64>>,
        then: Option<f64>,
        util: bool,
    }

    impl GpuSource for Fake {
        fn backend(&self) -> &'static str {
            self.name
        }
        fn read(&mut self) -> (Option<f64>, Map<String, Value>) {
            (self.script.pop_front().unwrap_or(self.then), Map::new())
        }
        fn reports_utilisation(&self) -> bool {
            self.util
        }
    }

    fn fake(name: &'static str, script: &[Option<f64>], then: Option<f64>) -> Box<dyn GpuSource> {
        Box::new(Fake {
            name,
            script: script.iter().copied().collect(),
            then,
            util: true,
        })
    }

    /// NVML-like: initialises, every read fails.
    fn dead(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        Some(fake("dead", &[], None))
    }
    /// Works for the first read (the probe), then breaks.
    fn breaks(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        Some(fake("breaks", &[Some(10.0)], None))
    }
    fn good(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        Some(fake("good", &[], Some(42.0)))
    }
    fn absent(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        None
    }
    fn freq_only(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        Some(Box::new(Fake {
            name: "freq",
            script: VecDeque::new(),
            then: None,
            util: false,
        }))
    }

    thread_local! {
        /// Fake clock: every test sample is one second after the previous one.
        static CLOCK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    }

    fn sample(c: &mut GpuCollector) -> (Option<f64>, String) {
        let now = CLOCK.with(|t| {
            let n = t
                .get()
                .map_or_else(Instant::now, |p| p + Duration::from_secs(1));
            t.set(Some(n));
            n
        });
        // `read`, not `sample_at`: the packet's detail no longer names the backend.
        let (v, d) = c.read(now);
        let backend = d["backend"].as_str().unwrap().to_string();
        (v, backend)
    }

    /// First read (the probe) null, then 42: a backend that needs a warm-up tick.
    fn late(_: &Ctx) -> Option<Box<dyn GpuSource>> {
        Some(fake("late", &[None], Some(42.0)))
    }

    #[test]
    fn auto_skips_backend_whose_first_read_fails() {
        let mut c =
            GpuCollector::from_candidates(vec![absent, dead, good], true, Ctx::default()).unwrap();
        assert_eq!(c.backend(), "good");
        assert_eq!(sample(&mut c), (Some(42.0), "good".into()));
    }

    #[test]
    fn auto_keeps_first_initialised_if_none_reads() {
        let c = GpuCollector::from_candidates(vec![dead, absent], true, Ctx::default()).unwrap();
        assert_eq!(c.backend(), "dead");
        assert!(GpuCollector::from_candidates(vec![absent], true, Ctx::default()).is_none());
    }

    #[test]
    fn unproven_backend_is_replaced_once_by_the_reserve() {
        // NVML-like `dead` and PDH-like `late` both fail their first read: `dead` is kept,
        // `late` is the reserve.
        let mut c = GpuCollector::from_candidates(vec![dead, late], true, Ctx::default()).unwrap();
        assert_eq!(c.backend(), "dead");
        for _ in 0..MAX_MISSES {
            assert_eq!(sample(&mut c), (None, "dead".into()));
        }
        assert_eq!(c.backend(), "late");
        // Its null warm-up read was consumed when it was picked; it reports right away.
        assert_eq!(sample(&mut c), (Some(42.0), "late".into()));
    }

    #[test]
    fn switch_happens_at_most_once() {
        fn dead2(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            Some(fake("dead2", &[], None))
        }
        let c =
            GpuCollector::from_candidates(vec![dead, dead2, good], true, Ctx::default()).unwrap();
        assert_eq!(c.backend(), "good", "a working candidate wins at start");
        let mut c = GpuCollector::from_candidates(vec![dead, dead2], true, Ctx::default()).unwrap();
        for _ in 0..(10 * MAX_MISSES) {
            sample(&mut c);
        }
        assert_eq!(c.backend(), "dead2", "switched once and never back");
    }

    #[test]
    fn proven_backend_never_switches_and_holds_values() {
        let mut c =
            GpuCollector::from_candidates(vec![breaks, good], true, Ctx::default()).unwrap();
        assert_eq!(c.backend(), "breaks");
        // `breaks` produced 10.0 on its probe read and then only nulls. No first value has
        // reached the collector yet, so there is nothing to hold.
        for _ in 0..(3 * MAX_MISSES) {
            assert_eq!(sample(&mut c), (None, "breaks".into()));
        }
        assert_eq!(c.backend(), "breaks", "proven at the probe: never replaced");
    }

    #[test]
    fn null_reads_hold_the_last_value_for_three_seconds() {
        // One sample per (fake) second, so three null ticks are held and the fourth is not.
        fn blip(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            // probe, 0, then a 2-tick gap, 0, then a long gap
            Some(fake(
                "blip",
                &[
                    Some(0.0),
                    Some(0.0),
                    None,
                    None,
                    Some(7.0),
                    None,
                    None,
                    None,
                    None,
                ],
                None,
            ))
        }
        let mut c = GpuCollector::from_candidates(vec![blip], true, Ctx::default()).unwrap();
        let v: Vec<Option<f64>> = (0..9).map(|_| sample(&mut c).0).collect();
        assert_eq!(
            v,
            [
                Some(0.0),
                Some(0.0),
                Some(0.0),
                Some(7.0),
                Some(7.0),
                Some(7.0),
                Some(7.0),
                None,
                None
            ]
        );
    }

    #[test]
    fn alternating_zero_and_null_reports_zero() {
        fn flicker(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            let mut s = vec![Some(0.0)];
            for _ in 0..20 {
                s.extend([Some(0.0), None]);
            }
            Some(fake("flicker", &s, Some(0.0)))
        }
        let mut c =
            GpuCollector::from_candidates(vec![flicker, good], true, Ctx::default()).unwrap();
        for _ in 0..40 {
            assert_eq!(sample(&mut c), (Some(0.0), "flicker".into()));
        }
    }

    #[test]
    fn explicit_backend_never_switches() {
        let mut c = GpuCollector::from_candidates(vec![dead, good], false, Ctx::default()).unwrap();
        for _ in 0..(2 * MAX_MISSES) {
            assert_eq!(sample(&mut c), (None, "dead".into()));
        }
        assert!(GpuCollector::from_candidates(vec![absent, good], false, Ctx::default()).is_none());
    }

    #[test]
    fn frequency_only_source_is_not_a_failure() {
        let mut c =
            GpuCollector::from_candidates(vec![freq_only, good], true, Ctx::default()).unwrap();
        for _ in 0..(2 * MAX_MISSES) {
            assert_eq!(sample(&mut c).0, None);
        }
        assert_eq!(c.backend(), "freq");
    }

    #[test]
    fn hold_is_time_based_not_tick_based() {
        fn gap(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            Some(fake("gap", &[Some(1.0), Some(9.0)], None))
        }
        let mut c = GpuCollector::from_candidates(vec![gap], true, Ctx::default()).unwrap();
        let t0 = Instant::now();
        assert_eq!(c.read(t0).0, Some(9.0));
        // 250 ms ticks: twelve null ticks (3 s) are held, the next is not.
        for i in 1..=12 {
            assert_eq!(
                c.read(t0 + Duration::from_millis(250 * i)).0,
                Some(9.0),
                "tick {i}"
            );
        }
        assert_eq!(c.read(t0 + Duration::from_millis(3250)).0, None);
    }

    #[test]
    fn nvml_is_tried_when_auto_targets_an_nvidia_card() {
        let t = tempfile::tempdir().unwrap();
        adapters::tests::igpu_plus_nvidia(t.path(), "0x8086\n", None);
        let list = adapters::from_sysfs(t.path());
        let (target, pinned) = adapters::resolve(&list, "auto");
        let ctx = Ctx {
            list,
            target,
            pinned,
            strict: true,
            ..Ctx::default()
        };
        assert!(
            !ctx.declines(adapters::Adapter::is_nvidia),
            "nvml serves the target"
        );
        assert!(ctx.declines(|t| t.vendor == Some(sysfs::VENDOR_INTEL)));
    }

    #[test]
    fn extras_are_numbered_and_carry_no_adapter_list() {
        fn with_list(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            struct S;
            impl GpuSource for S {
                fn backend(&self) -> &'static str {
                    "s"
                }
                fn read(&mut self) -> (Option<f64>, Map<String, Value>) {
                    let mut d = Map::new();
                    d.insert("name".into(), Value::from("NVIDIA GeForce RTX 5070 Ti"));
                    d.insert("adapters".into(), Value::Object(Map::new()));
                    d.insert("adapter".into(), Value::from("0x00000000_0x00010c8a"));
                    d.insert("selected_by".into(), Value::from("gpu_adapter"));
                    (Some(5.0), d)
                }
            }
            Some(Box::new(S))
        }
        let ctx = Ctx {
            list: vec![
                adapters::fake(0, "AMD Radeon AI PRO R9700", "a", 0x1002, 32768),
                adapters::fake(1, "NVIDIA GeForce RTX 5070 Ti", "b", 0x10de, 16384),
            ],
            ..Ctx::default()
        };
        let mut c = GpuCollector::from_candidates(vec![with_list], true, ctx)
            .unwrap()
            .numbered(2);
        assert_eq!(c.id(), "gpu2");
        let (_, d) = c.read(Instant::now());
        assert_eq!(d["adapter_index"], 1, "found by name");
        let m = serde_json::to_value(c.sample_at(Instant::now()).unwrap()).unwrap();
        assert_eq!(m["detail"]["adapter_index"], 1, "kept for privacy mode");
        for gone in ["adapters", "adapter", "selected_by"] {
            assert!(d.get(gone).is_none(), "{gone}");
        }
        let m = serde_json::to_value(c.sample_at(Instant::now()).unwrap()).unwrap();
        assert_eq!(m["label"], "GPU2");
        assert_eq!(m["v"], 5.0);
        assert_eq!(m["detail"]["name"], "NVIDIA GeForce RTX 5070 Ti");
        for gone in DIAGNOSTIC_KEYS {
            assert!(m["detail"].get(*gone).is_none(), "{gone} is not sent");
        }
        let p = GpuCollector::from_candidates(vec![good], true, Ctx::default())
            .unwrap()
            .numbered(1);
        assert_eq!((p.id(), p.label.as_str()), ("gpu", "GPU"));
        assert!(p.with_adapters, "a lone primary lists the adapters");
    }

    #[test]
    fn values_are_clamped() {
        fn hot(_: &Ctx) -> Option<Box<dyn GpuSource>> {
            Some(fake("hot", &[], Some(140.0)))
        }
        let mut c = GpuCollector::from_candidates(vec![hot], true, Ctx::default()).unwrap();
        assert_eq!(sample(&mut c).0, Some(100.0));
    }
}
