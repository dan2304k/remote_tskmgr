// Host registry: every sender heard so far, with status and sample history.
// Agent viewer-core owns this file.
import 'dart:collection';

import 'package:flutter/foundation.dart';

import 'metric_views.dart';
import 'packet.dart';

enum HostStatus { live, stale, offline }

/// Samples kept per metric for sparklines.
const int kHistoryLength = 120;

/// A host goes offline after this long without a packet (or 6 x interval, if longer; see
/// [HostState.offlineAfter]).
const Duration kOfflineAfter = Duration(seconds: 30);

/// Floor for [HostState.staleAfter]; see PROTOCOL.md "Host lifecycle".
const Duration kMinStaleAfter = Duration(seconds: 2);

/// A packet whose seq is not newer than the latest one is dropped as a duplicate or
/// reordered datagram, unless its ts is this far from the latest ts (daemon restarted).
const Duration kReorderWindow = Duration(seconds: 5);

/// A metric a host stops sending is hidden after this long (or 5 x interval, if
/// longer; see [HostState.metricWindow]).
const Duration kMetricWindow = Duration(seconds: 10);

/// Averaging window for [HostRegistry.packetRate].
const Duration kRateWindow = Duration(seconds: 5);

/// A seq below the previous one is a sender restart (accepted at once) when it is below
/// this, or when it is more than [kSeqRestartGap] below the previous seq.
const int kSeqRestartBelow = 10;
const int kSeqRestartGap = 1000;

/// History and metricLastSeen keys a host has not reported for this many
/// [HostState.metricWindow]s are pruned.
const int kMetricPruneWindows = 10;

/// Hosts offline for longer than this are removed automatically.
const Duration kAutoRemoveOfflineAfter = Duration(hours: 24);

/// Bounds for the sender-claimed `interval_ms` wherever the viewer derives a timing
/// from it (staleness, offline, metric window, smoothing, TCP idle timeout). A bogus
/// huge value would otherwise keep a spoofed host "live" for ever.
const int kMinIntervalMs = 100;
const int kMaxIntervalMs = 60000;

/// [intervalMs] clamped to [kMinIntervalMs]..[kMaxIntervalMs].
int clampIntervalMs(int intervalMs) =>
    intervalMs.clamp(kMinIntervalMs, kMaxIntervalMs);

/// Most hosts tracked at once; see [HostRegistry.ingest] for what happens when full.
const int kMaxHosts = 64;

/// Most metric keys with history kept per host.
const int kMaxMetricKeysPerHost = 32;

/// Fixed-capacity ring of recent samples for sparklines. Oldest first in [values].
class RingBuffer {
  RingBuffer(this.capacity);
  final int capacity;
  final ListQueue<double?> _q = ListQueue();
  void add(double? v) {
    if (_q.length == capacity) _q.removeFirst();
    _q.addLast(v);
  }

  Iterable<double?> get values => _q;
  int get length => _q.length;

  /// Most recent sample, or null when empty (also null when the last sample was null).
  double? get last => _q.isEmpty ? null : _q.last;

  /// Largest non-null sample, or null if there is none. Handy for auto-scaling (max: null).
  double? get maxValue {
    double? m;
    for (final v in _q) {
      if (v != null && (m == null || v > m)) m = v;
    }
    return m;
  }
}

class HostState {
  HostState({required this.id, required this.latest, required this.lastSeen});
  final String id;

  final _HostNotifier _changes = _HostNotifier();

  /// Notifies when this host's data changes: every accepted packet, its status, or its
  /// recently reported metric set. Widgets that show one host listen here rather than
  /// to the whole [HostRegistry], so a packet for host A does not rebuild host B.
  Listenable get changes => _changes;

  /// Notifies [changes] listeners. The registry calls this; tests that mutate a host
  /// directly may too.
  void notifyChanged() => _changes.notify();
  Packet latest;
  DateTime lastSeen;
  HostStatus status = HostStatus.live;

  /// One ring per metric key; created on first sight. 120 samples. Use [ring] to get
  /// the one the current [views] show for a metric.
  final Map<String, RingBuffer> history = {};

  /// One ring per derived series (`disk#active`, `gpu#mem`, ... see
  /// metric_views.dart), kept apart from [history] so that holds wire keys only.
  final Map<String, RingBuffer> seriesHistory = {};

  /// The views (disk / net mode, combined GPUs) [metrics] and [ring] follow. Set by
  /// [HostRegistry.views].
  MetricViews views = const MetricViews();

  /// Remembers static detail values (totals, names) senders repeat only every 30 s.
  final StaticDetailCache _staticDetail = StaticDetailCache();

  /// [latest]'s metrics with the static detail cache applied, and the derived series of
  /// that packet, as of the packet they were computed for.
  Packet? _mergedFor;
  Map<String, Metric> _merged = const {};
  Map<String, Metric> _derived = const {};

  void _setMerged(Packet p, Map<String, Metric> merged) {
    _mergedFor = p;
    _merged = merged;
    _derived = deriveSeries(merged);
  }

  /// When a packet last carried two or more GPUs.
  DateTime? _multiGpuAt;

  /// Whether `gpu` shows the combined GPUs now: Combine GPUs is on and the host reported
  /// several GPUs within [kStaticDetailTtl] (a GPU missing from a few packets does not
  /// switch the view back and forth).
  bool get _combining {
    final at = _multiGpuAt;
    return views.combineGpus &&
        at != null &&
        lastSeen.difference(at) <= kStaticDetailTtl &&
        identical(_mergedFor, latest) &&
        _derived.containsKey(kGpuAllSeries);
  }

  /// The latest metrics as the current [views] show them, in the sender's order: `disk`
  /// and `net` in the chosen unit, and with combined GPUs `gpu` as the combined metric
  /// (mean utilization). `gpu2`, `gpu3`, ... stay in the map; [isFolded] says whether
  /// they get a tile. Static detail values the sender left out of this packet are filled
  /// in from earlier packets.
  Map<String, Metric> get metrics {
    final fresh = identical(_mergedFor, latest);
    final base = fresh ? _merged : latest.metrics;
    final derived = fresh ? _derived : const <String, Metric>{};
    return {
      for (final e in base.entries) e.key: derived[seriesKey(e.key)] ?? e.value,
    };
  }

  /// The history key the current [views] show for metric [key]: [key], or a derived
  /// series when the latest packet produced it.
  String seriesKey(String key) => _seriesUnder(views, key);

  /// [seriesKey] under views [v]: the combined GPU series only while [_combining].
  String _seriesUnder(MetricViews v, String key) {
    final derived = identical(_mergedFor, latest) ? _derived : const {};
    final combining = _combining;
    return v.seriesFor(
      key,
      (s) =>
          derived.containsKey(s) && (combining || !s.startsWith(kGpuAllSeries)),
    );
  }

  /// The history ring shown for metric [key] under the current [views].
  RingBuffer? ring(String key) {
    final s = seriesKey(key);
    return s == key ? history[key] : seriesHistory[s];
  }

  /// The value shown as a tick beside metric [key]'s main value, or null: for a GPU, the
  /// view not chosen (memory % on a load dial, load % on a memory dial). Both are 0..100
  /// %, so the tick shares the main value's scale. Null when the sender has no value
  /// for it (no VRAM figures).
  Metric? secondary(String key) {
    if (!isGpuKey(key) || !identical(_mergedFor, latest)) return null;
    final s = _seriesUnder(views.copyWith(gpu: views.gpu.next), key);
    if (s == seriesKey(key)) return null;
    final m = _derived[s] ?? _merged[s];
    final v = m?.v;
    return v != null && v.isFinite ? m : null;
  }

  /// Whether metric [key] is folded into `gpu` by the current [views] (`gpu2`, `gpu3`,
  /// ... while GPUs are combined), so it gets no tile of its own. Only while `gpu` itself
  /// is in the latest packet and [primaryShown] (its tile is on the card): otherwise the
  /// combined figure would have nowhere to show and the GPUs would vanish.
  bool isFolded(String key, {bool primaryShown = true}) =>
      primaryShown &&
      isExtraGpuKey(key) &&
      _combining &&
      _merged.containsKey('gpu');

  /// Source address string of the last packet, for diagnostics ("192.168.1.10:51234 udp").
  String? lastSource;

  /// When each metric key last appeared in an accepted packet (null value included).
  final Map<String, DateTime> metricLastSeen = {};

  /// Recent-key set as of the last [HostRegistry.tick], to notify when it changes.
  Set<String> _recentAtTick = const {};

  /// How long a metric may be absent before the UI drops it: 10 s or 5 x interval.
  Duration get metricWindow {
    final five = interval * 5;
    return five > kMetricWindow ? five : kMetricWindow;
  }

  /// Whether [key] was reported within [metricWindow]. Measured from [now] while the
  /// host is live; once it is stale/offline, from [lastSeen], so a silent host keeps
  /// its last layout instead of emptying out.
  bool isMetricRecent(String key, DateTime now) {
    final seen = metricLastSeen[key];
    if (seen == null) return false;
    final ref = statusAt(now) == HostStatus.live ? now : lastSeen;
    return ref.difference(seen) <= metricWindow;
  }

  /// Keys passing [isMetricRecent] at [now].
  Set<String> recentMetricKeys(DateTime now) => {
    for (final k in metricLastSeen.keys)
      if (isMetricRecent(k, now)) k,
  };

  /// Display name from the latest packet.
  String get host => latest.host;

  /// The sender's current interval, clamped to [kMinIntervalMs]..[kMaxIntervalMs]
  /// against bogus values.
  Duration get interval =>
      Duration(milliseconds: clampIntervalMs(latest.intervalMs));

  /// No packet for this long -> stale: 3 x interval, but never under [kMinStaleAfter] so
  /// that fast senders (100-200 ms) do not flicker to stale on ordinary Wi-Fi jitter.
  Duration get staleAfter {
    final three = interval * 3;
    return three < kMinStaleAfter ? kMinStaleAfter : three;
  }

  /// No packet for this long -> offline: 30 s, or 6 x interval for slow senders so that a
  /// 15 s / 30 s sender is stale before it is offline.
  Duration get offlineAfter {
    final six = interval * 6;
    return six > kOfflineAfter ? six : kOfflineAfter;
  }

  /// Drops [history] / [metricLastSeen] entries for keys not reported for
  /// [kMetricPruneWindows] x [metricWindow], measured from [lastSeen] (so a silent
  /// host keeps its last layout).
  void _pruneMetrics() {
    final cutoff = lastSeen.subtract(metricWindow * kMetricPruneWindows);
    final gone = [
      for (final e in metricLastSeen.entries)
        if (e.value.isBefore(cutoff)) e.key,
    ];
    for (final k in gone) {
      metricLastSeen.remove(k);
      history.remove(k);
    }
    // Derived series go with their metric.
    seriesHistory.removeWhere(
      (k, _) => !metricLastSeen.containsKey(baseKeyOf(k)),
    );
  }

  /// Status implied by the clock alone.
  HostStatus statusAt(DateTime now) {
    final age = now.difference(lastSeen);
    if (age > offlineAfter) return HostStatus.offline;
    if (age > staleAfter) return HostStatus.stale;
    return HostStatus.live;
  }
}

class _HostNotifier extends ChangeNotifier {
  void notify() => notifyListeners();
}

/// All hosts heard so far, keyed by packet id. Notifies when the host set changes, a
/// host is renamed, or a status changes (a timer re-evaluates staleness every second).
/// Per-packet updates go to each host's [HostState.changes] instead.
class HostRegistry extends ChangeNotifier {
  HostRegistry({DateTime Function()? now}) : _now = now ?? DateTime.now;

  final DateTime Function() _now;

  /// The clock this registry stamps packets with (injectable for tests).
  DateTime Function() get clock => _now;
  final Map<String, HostState> hosts = {};
  final ListQueue<DateTime> _recent = ListQueue();
  DateTime? _firstAccepted;

  MetricViews _views = const MetricViews();

  /// The views every host's [HostState.metrics] follow (disk / net mode, combined GPUs).
  /// Setting a different value re-renders every host; histories are kept, so the new
  /// view shows its full sparkline at once.
  MetricViews get views => _views;
  set views(MetricViews v) {
    if (v == _views) return;
    _views = v;
    for (final h in hosts.values) {
      h.views = v;
      h.notifyChanged();
    }
    notifyListeners();
  }

  /// Packets dropped as duplicates / out of order since start (diagnostics).
  int droppedOutOfOrder = 0;

  /// Packets from new host ids ignored because [kMaxHosts] live hosts were already
  /// tracked (diagnostics).
  int rejectedHosts = 0;

  /// Hosts in a stable order: live first, then stale, then offline; ties by host name.
  List<HostState> get ordered {
    final list = hosts.values.toList();
    list.sort((a, b) {
      final s = a.status.index.compareTo(b.status.index);
      if (s != 0) return s;
      final n = a.host.toLowerCase().compareTo(b.host.toLowerCase());
      if (n != 0) return n;
      return a.id.compareTo(b.id);
    });
    return list;
  }

  /// Whether [seq] after [prev] looks like a restarted sender (seq reset) rather than a
  /// reordered datagram: it went backwards to near zero, or by more than
  /// [kSeqRestartGap].
  static bool isSeqRestart(int seq, int prev) =>
      seq < prev && (seq < kSeqRestartBelow || prev - seq > kSeqRestartGap);

  /// Accepts [p] unless it is a duplicate or reordered packet from a known host. Returns
  /// whether it was accepted.
  ///
  /// Notifies the host's own [HostState.changes] on every accepted packet; the registry
  /// itself notifies only when the host set, a host's name or its status changes (what
  /// the dashboard order depends on).
  bool ingest(Packet p, {String? source}) {
    final now = _now();
    final existing = hosts[p.id];
    final HostState state;
    var structural = false;
    if (existing == null) {
      if (hosts.length >= kMaxHosts && !_evictOneNonLive(now)) {
        rejectedHosts++;
        return false;
      }
      state = HostState(id: p.id, latest: p, lastSeen: now)..views = _views;
      hosts[p.id] = state;
      structural = true;
    } else {
      final prev = existing.latest;
      final sameRun = (p.ts - prev.ts).abs() <= kReorderWindow.inMilliseconds;
      if (p.seq <= prev.seq && sameRun && !isSeqRestart(p.seq, prev.seq)) {
        droppedOutOfOrder++;
        return false;
      }
      if (existing.status != HostStatus.live || prev.host != p.host) {
        structural = true;
      }
      state = existing
        ..latest = p
        ..lastSeen = now;
    }
    state.status = HostStatus.live;
    state.lastSource = source;
    if (p.metrics.keys.where(isGpuKey).length >= 2) state._multiGpuAt = now;
    p.metrics.forEach((key, m) {
      if (!state.metricLastSeen.containsKey(key) &&
          state.metricLastSeen.length >= kMaxMetricKeysPerHost) {
        _evictOldestKey(state, p.metrics);
      }
      state.history.putIfAbsent(key, () => RingBuffer(kHistoryLength)).add(m.v);
      state.metricLastSeen[key] = now;
    });
    state._setMerged(p, state._staticDetail.apply(p.metrics, now));
    state._derived.forEach((key, m) {
      state.seriesHistory
          .putIfAbsent(key, () => RingBuffer(kHistoryLength))
          .add(m.v);
    });
    state._recentAtTick = state.recentMetricKeys(now);
    _firstAccepted ??= now;
    _recent.addLast(now);
    _pruneRecent(now);
    state.notifyChanged();
    if (structural) notifyListeners();
    return true;
  }

  /// Drops the non-live host heard from longest ago to make room. Returns false when
  /// every host is live.
  bool _evictOneNonLive(DateTime now) {
    HostState? oldest;
    for (final h in hosts.values) {
      if (h.statusAt(now) == HostStatus.live) continue;
      if (oldest == null || h.lastSeen.isBefore(oldest.lastSeen)) oldest = h;
    }
    if (oldest == null) return false;
    hosts.remove(oldest.id);
    return true;
  }

  /// Frees one of [state]'s [kMaxMetricKeysPerHost] key slots: the key seen longest
  /// ago that is not in [current].
  static void _evictOldestKey(HostState state, Map<String, Metric> current) {
    String? oldest;
    DateTime? at;
    for (final e in state.metricLastSeen.entries) {
      if (current.containsKey(e.key)) continue;
      if (at == null || e.value.isBefore(at)) {
        oldest = e.key;
        at = e.value;
      }
    }
    if (oldest == null) return;
    state.metricLastSeen.remove(oldest);
    state.history.remove(oldest);
    final gone = oldest;
    state.seriesHistory.removeWhere((k, _) => baseKeyOf(k) == gone);
  }

  /// Removes any host, live or not. A live host reappears with its next packet.
  void remove(String id) {
    if (hosts.remove(id) != null) notifyListeners();
  }

  /// Re-evaluate statuses and recently reported metrics from the clock, prune metric
  /// keys a host stopped sending long ago, and drop hosts offline for longer than
  /// [kAutoRemoveOfflineAfter]. Called by a periodic timer in NetController.
  void tick(DateTime now) {
    var changed = false;
    final expired = <String>[];
    for (final h in hosts.values) {
      if (now.difference(h.lastSeen) >
          h.offlineAfter + kAutoRemoveOfflineAfter) {
        expired.add(h.id);
        continue;
      }
      var hostChanged = false;
      final s = h.statusAt(now);
      if (s != h.status) {
        h.status = s;
        changed = true;
        hostChanged = true;
      }
      h._pruneMetrics();
      final recent = h.recentMetricKeys(now);
      if (!setEquals(recent, h._recentAtTick)) {
        h._recentAtTick = recent;
        hostChanged = true;
      }
      if (hostChanged) h.notifyChanged();
    }
    for (final id in expired) {
      hosts.remove(id);
      changed = true;
    }
    _pruneRecent(now);
    if (changed) notifyListeners();
  }

  /// Accepted packets per second, averaged over the last [kRateWindow] (or since the
  /// first packet plus 1 s, if shorter) so a 1 Hz sender sampled by a
  /// 1 Hz timer reads a steady 1 instead of flickering between 0 and 2.
  double get packetRate {
    final now = _now();
    _pruneRecent(now);
    if (_recent.isEmpty) return 0;
    // +1 s: samples at both ends of [first, now] are counted.
    var window = now.difference(_firstAccepted!) + const Duration(seconds: 1);
    if (window > kRateWindow) window = kRateWindow;
    return _recent.length * 1000 / window.inMilliseconds;
  }

  /// [packetRate] rounded, for the diagnostics row ("12 pkts/s from 3 hosts").
  int get packetsPerSecond => packetRate.round();

  void _pruneRecent(DateTime now) {
    final cutoff = now.subtract(kRateWindow);
    while (_recent.isNotEmpty && !_recent.first.isAfter(cutoff)) {
      _recent.removeFirst();
    }
  }
}
