// Alternative views of well-known metrics: disk as throughput or active time, network as
// MB/s, Mbps or utilization, GPUs as utilization or memory use, several GPUs combined
// into one. Every view is derived from
// each packet as it arrives (see HostRegistry.ingest), so switching views is instant and
// keeps the sparkline history. Agent viewer-core owns this file.
import 'packet.dart';

/// How the `disk` metric is shown.
enum DiskView {
  /// read + write MB/s (the metric's own value).
  throughput,

  /// Active time of the busiest physical disk, % (`detail.active_pct`).
  active;

  String get label => switch (this) {
    throughput => 'Throughput (MB/s)',
    active => 'Active time (%)',
  };

  DiskView get next => values[(index + 1) % values.length];
}

/// How the `net` metric is shown.
enum NetView {
  /// received + sent megabytes per second (the metric's own value).
  megabytes,

  /// received + sent megabits per second (MB/s x 8).
  megabits,

  /// Utilization of the busiest link, % of its link speed (`detail.util_pct`).
  utilization;

  String get label => switch (this) {
    megabytes => 'MB/s',
    megabits => 'Mbps',
    utilization => 'Utilization (%)',
  };

  NetView get next => values[(index + 1) % values.length];
}

/// How GPU metrics (`gpu`, `gpu2`, ..., and the combined one) are shown.
enum GpuView {
  /// Utilization % (the metric's own value).
  utilization,

  /// Dedicated memory in use, % of the total (`vram_used_mb` / `vram_total_mb`).
  memory;

  String get label => switch (this) {
    utilization => 'Utilization (%)',
    memory => 'Memory (%)',
  };

  GpuView get next => values[(index + 1) % values.length];
}

/// The chosen views. Immutable; compare with ==.
class MetricViews {
  const MetricViews({
    this.disk = DiskView.throughput,
    this.net = NetView.megabytes,
    this.gpu = GpuView.utilization,
    this.combineGpus = false,
  });

  final DiskView disk;
  final NetView net;
  final GpuView gpu;

  /// Show `gpu`, `gpu2`, `gpu3`, ... as one `gpu` item (mean utilization).
  final bool combineGpus;

  MetricViews copyWith({
    DiskView? disk,
    NetView? net,
    GpuView? gpu,
    bool? combineGpus,
  }) => MetricViews(
    disk: disk ?? this.disk,
    net: net ?? this.net,
    gpu: gpu ?? this.gpu,
    combineGpus: combineGpus ?? this.combineGpus,
  );

  /// The history series shown for metric [key]: [key] itself, or one of the derived
  /// series ([kDiskActiveSeries], ...). [available] says which derived series exist.
  String seriesFor(String key, bool Function(String series) available) {
    var base = key;
    if (key == 'gpu' && combineGpus && available(kGpuAllSeries)) {
      base = kGpuAllSeries;
    }
    final String? s = switch (key) {
      'disk' when disk == DiskView.active => kDiskActiveSeries,
      'net' when net == NetView.megabits => kNetMbitSeries,
      'net' when net == NetView.utilization => kNetUtilSeries,
      _ when isGpuKey(key) && gpu == GpuView.memory => gpuMemorySeries(base),
      _ => null,
    };
    return s != null && available(s) ? s : base;
  }

  @override
  bool operator ==(Object other) =>
      other is MetricViews &&
      other.disk == disk &&
      other.net == net &&
      other.gpu == gpu &&
      other.combineGpus == combineGpus;

  @override
  int get hashCode => Object.hash(disk, net, gpu, combineGpus);
}

/// Derived series keys. `#` keeps them apart from wire metric keys, which cannot hold it.
const String kDiskActiveSeries = 'disk#active';
const String kNetMbitSeries = 'net#mbit';
const String kNetUtilSeries = 'net#util';
const String kGpuAllSeries = 'gpu#all';

/// The GPU memory series of GPU metric or series [gpu] (`gpu2` -> `gpu2#mem`).
String gpuMemorySeries(String gpu) => '$gpu#mem';

/// Metric keys that have more than one view (tap a tile to cycle).
bool hasAlternateViews(String key) =>
    key == 'disk' || key == 'net' || isGpuKey(key);

/// `gpu`, `gpu2`, `gpu3`, ...
bool isGpuKey(String key) => key == 'gpu' || isExtraGpuKey(key);

/// Whether [key] names a further GPU: `gpu2`, `gpu3`, ...
bool isExtraGpuKey(String key) {
  if (!key.startsWith('gpu') || key.length < 4) return false;
  final n = int.tryParse(key.substring(3));
  return n != null && n >= 2 && key == 'gpu$n';
}

/// The base metric key of series [series] (`disk#active` -> `disk`).
String baseKeyOf(String series) {
  final i = series.indexOf('#');
  return i < 0 ? series : series.substring(0, i);
}

double? _num(Map<String, dynamic>? d, String key) {
  final v = d?[key];
  return v is num && v.isFinite ? v.toDouble() : null;
}

/// Every derived series of one packet's [metrics] (detail already merged with the
/// static-detail cache). Only series whose source metric is present are returned; a
/// value the sender does not report (an older sender has no `active_pct`) is null.
Map<String, Metric> deriveSeries(Map<String, Metric> metrics) {
  final out = <String, Metric>{};
  final disk = metrics['disk'];
  if (disk != null) {
    out[kDiskActiveSeries] = Metric(
      v: _num(disk.detail, 'active_pct'),
      unit: '%',
      label: disk.label,
      min: 0,
      max: 100,
      detail: disk.detail,
    );
  }
  final net = metrics['net'];
  if (net != null) {
    final v = net.v;
    out[kNetMbitSeries] = Metric(
      v: v == null ? null : v * 8,
      unit: 'Mbps',
      label: net.label,
      min: 0,
      max: null,
      detail: net.detail,
    );
    out[kNetUtilSeries] = Metric(
      v: _num(net.detail, 'util_pct'),
      unit: '%',
      label: net.label,
      min: 0,
      max: 100,
      detail: net.detail,
    );
  }
  // Derived for one GPU too, so the combined history has no gaps while a multi-GPU host
  // briefly reports fewer GPUs; HostState decides when it is shown.
  final combined = combineGpus(metrics, min: 1);
  if (combined != null) out[kGpuAllSeries] = combined;
  for (final e in [
    ...metrics.entries.where((e) => isGpuKey(e.key)),
    if (combined != null) MapEntry(kGpuAllSeries, combined),
  ]) {
    out[gpuMemorySeries(e.key)] = gpuMemory(e.value);
  }
  return out;
}

/// GPU metric [gpu] as its memory use: `vram_used_mb` / `vram_total_mb` in %, labelled
/// `VRAM` (`VRAM2`, ... for `GPU2`, ...). Null when the sender reports either figure
/// not (Intel sysfs, or a GPU asleep).
Metric gpuMemory(Metric gpu) {
  final used = _num(gpu.detail, 'vram_used_mb');
  final total = _num(gpu.detail, 'vram_total_mb');
  final label = gpu.label.startsWith('GPU')
      ? gpu.label.replaceFirst('GPU', 'VRAM')
      : 'VRAM';
  return Metric(
    v: used != null && total != null && total > 0
        ? (used / total * 100).clamp(0, 100).toDouble()
        : null,
    unit: '%',
    label: label,
    min: 0,
    max: 100,
    detail: gpu.detail,
  );
}

/// `gpu`, `gpu2`, ... as one metric, or null when the packet has fewer than [min] GPUs.
/// The value is the mean utilization of the GPUs that have one (null if none has);
/// `detail` lists each GPU's value and sums the VRAM figures of the GPUs that report
/// both used and total (`vram_gpus`: how many did).
Metric? combineGpus(Map<String, Metric> metrics, {int min = 2}) {
  final gpus = [
    for (final e in metrics.entries)
      if (e.key == 'gpu' || isExtraGpuKey(e.key)) e,
  ];
  if (gpus.isEmpty || gpus.length < min) return null;
  var sum = 0.0;
  var n = 0;
  final detail = <String, dynamic>{'gpus': gpus.length};
  // Only GPUs that report both figures, so used and total cover the same GPUs (an amdgpu
  // GPU asleep or an Intel one reports neither; the others still give a memory %).
  var used = 0.0;
  var total = 0.0;
  var withVram = 0;
  for (final g in gpus) {
    final u = _num(g.value.detail, 'vram_used_mb');
    final t = _num(g.value.detail, 'vram_total_mb');
    if (u == null || t == null) continue;
    used += u;
    total += t;
    withVram++;
  }
  if (withVram > 0) {
    detail['vram_used_mb'] = used.round();
    detail['vram_total_mb'] = total.round();
    detail['vram_gpus'] = withVram;
  }
  for (final g in gpus) {
    final v = g.value.v;
    if (v != null && v.isFinite) {
      sum += v;
      n++;
    }
    final name = g.value.detail?['name'];
    detail[g.key] = {
      'util': v,
      if (name is String && name.isNotEmpty) 'name': name,
    };
  }
  final first = metrics['gpu'] ?? gpus.first.value;
  return Metric(
    v: n == 0 ? null : sum / n,
    unit: '%',
    label: first.label,
    min: 0,
    max: 100,
    detail: Map<String, dynamic>.unmodifiable(detail),
  );
}

// ---------------------------------------------------------------------------------------
// Static detail cache (PROTOCOL.md "Static detail keys")

/// Detail keys a sender may send only every 30 s; the viewer keeps the last value.
const List<String> kStaticDetailKeys = [
  'name',
  'total_mb',
  'swap_total_mb',
  'vram_total_mb',
  'max_freq_mhz',
];

/// How long a cached static value is kept without being sent again (3 x the senders'
/// 30 s repeat period).
const Duration kStaticDetailTtl = Duration(seconds: 90);

/// Last value and time of every static detail key, per metric, of one host.
class StaticDetailCache {
  final Map<String, Map<String, (Object?, DateTime)>> _seen = {};

  /// [metrics] with cached static values filled into each metric's detail where the
  /// packet left them out. Records the static values the packet carries. Static keys are
  /// put first in a detail map, in [kStaticDetailKeys] order, whether they came in this
  /// packet or from the cache, so the detail table does not reorder between packets.
  Map<String, Metric> apply(Map<String, Metric> metrics, DateTime now) {
    final out = <String, Metric>{};
    metrics.forEach((key, m) {
      final d = m.detail;
      final cache = _seen.putIfAbsent(key, () => {});
      final statics = <String, dynamic>{};
      for (final k in kStaticDetailKeys) {
        if (d != null && d.containsKey(k)) {
          cache[k] = (d[k], now);
          statics[k] = d[k];
          continue;
        }
        final hit = cache[k];
        if (hit == null) continue;
        if (now.difference(hit.$2) > kStaticDetailTtl) {
          cache.remove(k);
          continue;
        }
        statics[k] = hit.$1;
      }
      if (statics.isEmpty) {
        out[key] = m;
        return;
      }
      final merged = <String, dynamic>{...statics};
      d?.forEach((k, v) => merged.putIfAbsent(k, () => v));
      out[key] = Metric(
        v: m.v,
        unit: m.unit,
        label: m.label,
        min: m.min,
        max: m.max,
        detail: Map<String, dynamic>.unmodifiable(merged),
      );
    });
    _seen.removeWhere((k, _) => !metrics.containsKey(k) && !_recent(k, now));
    return out;
  }

  bool _recent(String key, DateTime now) =>
      _seen[key]!.values.any((e) => now.difference(e.$2) <= kStaticDetailTtl);
}
