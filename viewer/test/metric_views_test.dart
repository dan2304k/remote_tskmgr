import 'package:flutter_test/flutter_test.dart';
import 'package:rtm_viewer/config/display_config.dart';
import 'package:rtm_viewer/core/host_registry.dart';
import 'package:rtm_viewer/core/metric_views.dart';
import 'package:rtm_viewer/core/packet.dart';

Metric gpu(double? v, {String? name, int? used, int? total}) => Metric(
  v: v,
  unit: '%',
  label: 'GPU',
  max: 100,
  detail: {'name': ?name, 'vram_used_mb': ?used, 'vram_total_mb': ?total},
);

Map<String, Metric> metrics({
  double disk = 10,
  double? active = 42.5,
  double net = 1.5,
  double? util = 12,
  Map<String, Metric> gpus = const {},
  int? memTotal = 32768,
}) => {
  ...gpus,
  'mem': Metric(
    v: 50,
    unit: '%',
    label: 'MEM',
    max: 100,
    detail: {'used_mb': 100, 'total_mb': ?memTotal},
  ),
  'disk': Metric(
    v: disk,
    unit: 'MB/s',
    label: 'DISK',
    detail: {'read_mbps': 1.0, 'write_mbps': 9.0, 'active_pct': ?active},
  ),
  'net': Metric(
    v: net,
    unit: 'MB/s',
    label: 'NET',
    detail: {'rx_mbps': 1.0, 'tx_mbps': 0.5, 'util_pct': ?util},
  ),
};

Packet pkt(int seq, Map<String, Metric> m) => Packet(
  v: 1,
  id: 'a',
  host: 'alpha',
  os: 'linux',
  ts: 1000000 + seq * 1000,
  seq: seq,
  intervalMs: 1000,
  metrics: m,
);

void main() {
  group('deriveSeries', () {
    test('disk active, net Mbps and utilization', () {
      final d = deriveSeries(metrics());
      expect(d[kDiskActiveSeries]!.v, 42.5);
      expect(d[kDiskActiveSeries]!.unit, '%');
      expect(d[kDiskActiveSeries]!.max, 100);
      expect(d[kNetMbitSeries]!.v, 12.0);
      expect(d[kNetMbitSeries]!.unit, 'Mbps');
      expect(d[kNetMbitSeries]!.max, isNull);
      expect(d[kNetUtilSeries]!.v, 12);
      expect(d.containsKey(kGpuAllSeries), isFalse, reason: 'no GPU');
    });

    test('older sender without the percentages: null values', () {
      final d = deriveSeries(metrics(active: null, util: null));
      expect(d[kDiskActiveSeries]!.v, isNull);
      expect(d[kNetUtilSeries]!.v, isNull);
    });

    test('GPUs combine to their mean, VRAM summed', () {
      final c = combineGpus({
        'gpu': gpu(60, name: 'A', used: 1000, total: 8000),
        'gpu2': gpu(20, name: 'B', used: 500, total: 4000),
        'gpu3': gpu(null, name: 'C', used: 0, total: 2000),
      })!;
      expect(c.v, 40, reason: 'null GPU left out of the mean');
      expect(c.label, 'GPU');
      expect(c.detail!['gpus'], 3);
      expect(c.detail!['vram_used_mb'], 1500);
      expect(c.detail!['vram_total_mb'], 14000);
      expect(c.detail!['gpu2'], {'util': 20.0, 'name': 'B'});
      expect(combineGpus({'gpu': gpu(5)}), isNull, reason: 'one GPU');
      expect(combineGpus({'gpu': gpu(null), 'gpu2': gpu(null)})!.v, isNull);
    });

    test('GPU memory: used / total, VRAM label, null without figures', () {
      final d = deriveSeries({
        'gpu': gpu(60, used: 2000, total: 8000),
        'gpu2': gpu(20, used: 1000, total: 4000),
        'gpu3': gpu(5),
      });
      expect(d['gpu#mem']!.v, 25);
      expect(d['gpu#mem']!.label, 'VRAM');
      expect(d['gpu#mem']!.max, 100);
      expect(d['gpu2#mem']!.v, 25);
      expect(d['gpu3#mem']!.v, isNull);
      expect(d.containsKey('gpu#all#mem'), isTrue);
      // gpu3 reports no VRAM: the others still give 3000 of 12000 MB.
      expect(d['gpu#all#mem']!.v, 25);
      expect(d['gpu#all']!.detail!['vram_gpus'], 2);
      final two = deriveSeries({
        'gpu': gpu(60, used: 2000, total: 8000),
        'gpu2': gpu(20, used: 2000, total: 2000),
      });
      expect(two['gpu#all#mem']!.v, 40, reason: '4000 of 10000 MB');
    });

    test('GPU series choice with and without combining', () {
      final all = {
        'gpu',
        'gpu#mem',
        'gpu2#mem',
        kGpuAllSeries,
        'gpu#all#mem',
      }.contains;
      const mem = MetricViews(gpu: GpuView.memory);
      expect(mem.seriesFor('gpu', all), 'gpu#mem');
      expect(mem.seriesFor('gpu2', all), 'gpu2#mem');
      expect(const MetricViews().seriesFor('gpu2', all), 'gpu2');
      const both = MetricViews(gpu: GpuView.memory, combineGpus: true);
      expect(both.seriesFor('gpu', all), 'gpu#all#mem');
      const combined = MetricViews(combineGpus: true);
      expect(combined.seriesFor('gpu', all), kGpuAllSeries);
    });

    test('extra GPU keys', () {
      expect(isExtraGpuKey('gpu2'), isTrue);
      expect(isExtraGpuKey('gpu12'), isTrue);
      for (final k in ['gpu', 'gpu1', 'gpu02', 'gpux', 'gpu2a', 'cpu2']) {
        expect(isExtraGpuKey(k), isFalse, reason: k);
      }
    });
  });

  group('StaticDetailCache', () {
    test('fills left-out static keys for 90 s, static keys first', () {
      final c = StaticDetailCache();
      final t0 = DateTime(2026);
      var m = c.apply(metrics(), t0);
      expect(m['mem']!.detail!.keys.first, 'total_mb');
      m = c.apply(metrics(memTotal: null), t0.add(const Duration(seconds: 89)));
      expect(m['mem']!.detail!['total_mb'], 32768);
      expect(m['mem']!.detail!.keys.toList(), ['total_mb', 'used_mb']);
      m = c.apply(metrics(memTotal: null), t0.add(const Duration(seconds: 91)));
      expect(
        m['mem']!.detail!.containsKey('total_mb'),
        isFalse,
        reason: 'expired',
      );
    });

    test('a newer value replaces the cached one', () {
      final c = StaticDetailCache();
      final t0 = DateTime(2026);
      c.apply(metrics(memTotal: 1), t0);
      c.apply(metrics(memTotal: 2), t0);
      final m = c.apply(metrics(memTotal: null), t0);
      expect(m['mem']!.detail!['total_mb'], 2);
    });
  });

  group('HostState views', () {
    late DateTime t;
    late HostRegistry reg;
    setUp(() {
      t = DateTime(2026, 11, 8, 12);
      reg = HostRegistry(now: () => t);
    });

    test('switching views keeps each series history', () {
      for (var i = 1; i <= 3; i++) {
        reg.ingest(pkt(i, metrics(disk: i.toDouble(), active: i * 10.0)));
        t = t.add(const Duration(seconds: 1));
      }
      final h = reg.hosts['a']!;
      expect(h.metrics['disk']!.unit, 'MB/s');
      expect(h.ring('disk')!.values, [1.0, 2.0, 3.0]);
      var notified = 0;
      h.changes.addListener(() => notified++);
      reg.views = const MetricViews(disk: DiskView.active);
      expect(notified, 1);
      expect(h.metrics['disk']!.unit, '%');
      expect(h.metrics['disk']!.v, 30);
      expect(h.ring('disk')!.values, [10.0, 20.0, 30.0]);
      reg.views = const MetricViews(net: NetView.megabits);
      expect(h.metrics['net']!.v, 12);
      expect(h.metrics['net']!.unit, 'Mbps');
    });

    test('combined GPUs fold the extras and come back apart', () {
      final gpus = {'gpu': gpu(60), 'gpu2': gpu(20)};
      reg.ingest(pkt(1, metrics(gpus: gpus)));
      final h = reg.hosts['a']!;
      expect(h.metrics.keys, containsAll(['gpu', 'gpu2']));
      expect(h.isFolded('gpu2'), isFalse);
      reg.views = const MetricViews(combineGpus: true);
      expect(h.metrics['gpu']!.v, 40);
      expect(h.isFolded('gpu2'), isTrue);
      expect(h.ring('gpu')!.values, [40.0]);
      // gpu2 missing for a packet: still combined, and the history has no gap.
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(2, metrics(gpus: {'gpu': gpu(70)})));
      expect(h.metrics['gpu']!.v, 70);
      expect(h.seriesKey('gpu'), kGpuAllSeries);
      expect(h.ring('gpu')!.values, [40.0, 70.0]);
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(3, metrics(gpus: gpus)));
      expect(h.isFolded('gpu2'), isTrue);
      expect(h.ring('gpu')!.values, [40.0, 70.0, 40.0]);
      // One GPU for longer than the static-detail TTL: a single-GPU host again.
      t = t.add(kStaticDetailTtl + const Duration(seconds: 1));
      reg.ingest(pkt(4, metrics(gpus: {'gpu': gpu(70)})));
      expect(h.seriesKey('gpu'), 'gpu');
      expect(h.isFolded('gpu2'), isFalse);
    });

    test('extras are not folded without the primary GPU', () {
      reg.views = const MetricViews(combineGpus: true);
      // gpu missing (its read failed): gpu2 and gpu3 keep their own tiles.
      reg.ingest(pkt(1, metrics(gpus: {'gpu2': gpu(20), 'gpu3': gpu(40)})));
      final h = reg.hosts['a']!;
      expect(h.isFolded('gpu2'), isFalse);
      expect(h.metrics['gpu2']!.v, 20);
      // gpu present but its tile hidden: the same.
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(2, metrics(gpus: {'gpu': gpu(60), 'gpu2': gpu(20)})));
      expect(h.isFolded('gpu2'), isTrue);
      expect(h.isFolded('gpu2', primaryShown: false), isFalse);
      expect(h.metrics['gpu2']!.v, 20, reason: 'kept for its own tile');
    });

    test('GPU secondary is the view not shown', () {
      reg.ingest(
        pkt(1, metrics(gpus: {'gpu': gpu(60, used: 2000, total: 8000)})),
      );
      final h = reg.hosts['a']!;
      expect(h.secondary('gpu')!.v, 25);
      expect(h.secondary('disk'), isNull);
      reg.views = const MetricViews(gpu: GpuView.memory);
      expect(h.metrics['gpu']!.v, 25);
      expect(h.secondary('gpu')!.v, 60);
      // No VRAM figures: no memory tick.
      reg.views = const MetricViews();
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(2, metrics(gpus: {'gpu': gpu(70)})));
      expect(h.secondary('gpu'), isNull);
    });

    test('combined GPU secondary uses the combined series', () {
      final gpus = {
        'gpu': gpu(60, used: 2000, total: 8000),
        'gpu2': gpu(20, used: 1000, total: 4000),
      };
      reg.ingest(pkt(1, metrics(gpus: gpus)));
      final h = reg.hosts['a']!;
      reg.views = const MetricViews(combineGpus: true);
      expect(h.metrics['gpu']!.v, 40);
      expect(h.secondary('gpu')!.v, 25);
      reg.views = const MetricViews(combineGpus: true, gpu: GpuView.memory);
      expect(h.metrics['gpu']!.v, 25);
      expect(h.secondary('gpu')!.v, 40);
    });

    test('static values left out of a packet stay in the detail', () {
      reg.ingest(pkt(1, metrics()));
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(2, metrics(memTotal: null)));
      expect(reg.hosts['a']!.metrics['mem']!.detail!['total_mb'], 32768);
    });

    test('derived series are pruned with their metric', () {
      reg.ingest(pkt(1, metrics()));
      final h = reg.hosts['a']!;
      expect(h.seriesHistory.containsKey(kDiskActiveSeries), isTrue);
      expect(h.history.containsKey(kDiskActiveSeries), isFalse);
      t = t.add(const Duration(seconds: 1));
      reg.ingest(pkt(2, {'cpu': const Metric(v: 1, unit: '%', label: 'CPU')}));
      t = t.add(const Duration(minutes: 5));
      reg.ingest(pkt(3, {'cpu': const Metric(v: 1, unit: '%', label: 'CPU')}));
      reg.tick(t);
      expect(h.history.containsKey('disk'), isFalse);
      expect(h.seriesHistory.containsKey(kDiskActiveSeries), isFalse);
    });
  });

  group('DisplayConfig views', () {
    test('cycle, persist, restore', () {
      final c = DisplayConfig();
      expect(c.views, const MetricViews());
      expect(c.cycleView('disk'), isTrue);
      expect(c.diskView, DiskView.active);
      expect(c.cycleView('disk'), isTrue);
      expect(c.diskView, DiskView.throughput);
      c.cycleView('net');
      expect(c.netView, NetView.megabits);
      c.cycleView('net');
      expect(c.netView, NetView.utilization);
      c.cycleView('net');
      expect(c.netView, NetView.megabytes);
      expect(c.cycleView('cpu'), isFalse);
      expect(c.cycleView('gpu2'), isTrue);
      expect(c.gpuView, GpuView.memory);
      expect(c.toJson()['gpuView'], 'memory');
      c.cycleView('gpu');
      expect(c.gpuView, GpuView.utilization);
      c
        ..diskView = DiskView.active
        ..netView = NetView.utilization
        ..combineGpus = true;
      final json = c.toJson();
      expect(json['diskView'], 'active');
      expect(json['netView'], 'utilization');
      expect(json['combineGpus'], isTrue);
    });
  });
}
