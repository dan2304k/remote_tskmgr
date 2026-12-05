import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:rtm_viewer/config/display_config.dart';
import 'package:rtm_viewer/core/host_registry.dart';
import 'package:rtm_viewer/core/metric_views.dart';
import 'package:rtm_viewer/core/packet.dart';
import 'package:rtm_viewer/ui/dashboard_screen.dart';
import 'package:rtm_viewer/ui/host_detail_screen.dart';
import 'package:rtm_viewer/ui/widgets/host_card.dart';
import 'package:rtm_viewer/ui/widgets/gauge_arc.dart';

import 'ui_fixtures.dart';

void main() {
  testWidgets('empty state shows listening port and hint', (tester) async {
    setScreen(tester, 360, 780);
    final h = UiHarness();
    await tester.pumpWidget(h.app());
    await tester.pump();
    expect(find.textContaining('Listening on UDP 48000'), findsOneWidget);
    expect(find.textContaining('TCP 48000'), findsOneWidget);
    expect(find.text('no hosts yet'), findsOneWidget);
    expect(find.textContaining('Run rtm-sender'), findsOneWidget);
    expect(find.text('RTM'), findsOneWidget);
    expect(find.byType(HostCard), findsNothing);
  });

  testWidgets('three hosts render three cards with names', (tester) async {
    setScreen(tester, 360, 1400);
    final h = UiHarness(
      hosts: [
        makeHost('a', 'workstation'),
        makeHost('b', 'gamer', os: 'windows'),
        makeHost('c', 'nuc', metrics: standardMetrics(gpu: null)),
      ],
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    expect(find.byType(HostCard), findsNWidgets(3));
    for (final n in ['workstation', 'gamer', 'nuc']) {
      expect(find.text(n), findsOneWidget);
    }
    expect(find.text('CPU'), findsNWidgets(3));
    expect(find.text('23'), findsNWidgets(3)); // cpu 23.4 % -> "23"
    expect(find.text('–'), findsOneWidget); // nuc gpu null
    expect(find.byIcon(Icons.window), findsOneWidget);
    expect(find.textContaining('3 hosts'), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('first card sits just below the AppBar; tiles close to header', (
    tester,
  ) async {
    setScreen(tester, 360, 640);
    tester.view.padding = const FakeViewPadding(top: 72); // 24 dp status bar
    final h = UiHarness(hosts: [makeHost('a', 'workstation')]);
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final bar = tester.getRect(find.byType(AppBar));
    final card = tester.getRect(find.byKey(const ValueKey('host-card-a')));
    expect(card.top - bar.bottom, inInclusiveRange(4, 12));
    final name = tester.getRect(find.text('workstation'));
    final tile = tester.getRect(find.byKey(const ValueKey('tile-a-cpu')));
    expect(tile.top - name.bottom, lessThanOrEqualTo(14));
    expect(tester.takeException(), isNull);
  });

  testWidgets('4 tiles fit across one row on a 360 dp portrait phone', (
    tester,
  ) async {
    setScreen(tester, 360, 780);
    final h = UiHarness(hosts: [makeHost('a', 'workstation')]);
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final ys = [
      for (final k in ['cpu', 'gpu', 'mem', 'disk'])
        tester.getTopLeft(find.byKey(ValueKey('tile-a-$k'))).dy,
    ];
    expect(ys.toSet(), hasLength(1));
    expect(tester.takeException(), isNull);
  });

  Future<List<Offset>> cardOrigins(WidgetTester tester, UiHarness h) async {
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    return [
      for (final id in ['a', 'b'])
        tester.getTopLeft(find.byKey(ValueKey('host-card-$id'))),
    ];
  }

  testWidgets('portrait phone uses 1 column', (tester) async {
    setScreen(tester, 360, 780);
    final h = UiHarness(hosts: [makeHost('a', 'alpha'), makeHost('b', 'beta')]);
    final o = await cardOrigins(tester, h);
    expect(o[0].dx, o[1].dx);
    expect(o[1].dy, greaterThan(o[0].dy));
    expect(dashboardColumns(const Size(360, 780), Orientation.portrait), 1);
    expect(tester.takeException(), isNull);
  });

  testWidgets('landscape phone uses 2 columns', (tester) async {
    setScreen(tester, 780, 360);
    final h = UiHarness(hosts: [makeHost('a', 'alpha'), makeHost('b', 'beta')]);
    final o = await cardOrigins(tester, h);
    expect(o[0].dy, o[1].dy);
    expect(o[1].dx, greaterThan(o[0].dx));
    expect(tester.takeException(), isNull);
  });

  Map<String, Metric> fiveMetrics() => {
    ...standardMetrics(),
    'net': const Metric(v: 0.5, unit: 'MB/s', label: 'NET'),
  };

  testWidgets('landscape: a card with 5+ items gets a full-width row', (
    tester,
  ) async {
    // Tall enough for three rows; still 2 columns.
    setScreen(tester, 1000, 900);
    final h = UiHarness(
      hosts: [
        makeHost('a', 'alpha'),
        makeHost('b', 'beta', metrics: fiveMetrics()),
        makeHost('c', 'gamma'),
      ],
    );
    h.config.ensureSlot('net');
    h.config.setHostOrder(['a', 'b', 'c']);
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    Rect card(String id) =>
        tester.getRect(find.byKey(ValueKey('host-card-$id')));
    final full = card('b');
    // a stays column-width, alone in its row; b has its own full row; c follows.
    expect(card('a').width, lessThan(full.width / 2 + 1));
    expect(full.left, card('a').left);
    expect(full.top, greaterThan(card('a').bottom));
    expect(card('c').top, greaterThan(full.bottom));
    expect(card('c').width, card('a').width);
    expect(tester.takeException(), isNull);
  });

  testWidgets('landscape: two hosts with 5+ items are both full width', (
    tester,
  ) async {
    setScreen(tester, 780, 360);
    final h = UiHarness(
      hosts: [
        makeHost('a', 'alpha', metrics: fiveMetrics()),
        makeHost('b', 'beta', metrics: fiveMetrics()),
      ],
    );
    h.config.ensureSlot('net');
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final a = tester.getRect(find.byKey(const ValueKey('host-card-a')));
    final b = tester.getRect(find.byKey(const ValueKey('host-card-b')));
    expect(a.width, b.width);
    expect(a.left, b.left);
    expect(b.top, greaterThan(a.bottom));
    // The five tiles sit on one row.
    final ys = {
      for (final k in ['cpu', 'gpu', 'mem', 'disk', 'net'])
        tester.getTopLeft(find.byKey(ValueKey('tile-a-$k'))).dy,
    };
    expect(ys, hasLength(1));
    expect(tester.takeException(), isNull);
  });

  testWidgets('a card widens when a 5th item starts arriving', (tester) async {
    setScreen(tester, 780, 360);
    final h = UiHarness(hosts: [makeHost('a', 'alpha'), makeHost('b', 'beta')]);
    h.config.ensureSlot('net');
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    Rect card(String id) =>
        tester.getRect(find.byKey(ValueKey('host-card-$id')));
    expect(card('a').top, card('b').top, reason: 'side by side');

    final b = h.registry.hosts['b']!;
    b.latest.metrics['net'] = const Metric(v: 0.5, unit: 'MB/s', label: 'NET');
    b.metricLastSeen['net'] = b.lastSeen;
    b.notifyChanged();
    await tester.pump();
    expect(card('b').top, greaterThan(card('a').bottom));
    expect(card('b').width, greaterThan(card('a').width * 1.5));
    expect(tester.takeException(), isNull);
  });

  testWidgets('portrait phone ignores wide cards', (tester) async {
    setScreen(tester, 360, 1200);
    final h = UiHarness(
      hosts: [
        makeHost('a', 'alpha', metrics: fiveMetrics()),
        makeHost('b', 'beta'),
      ],
    );
    h.config.ensureSlot('net');
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final a = tester.getRect(find.byKey(const ValueKey('host-card-a')));
    final b = tester.getRect(find.byKey(const ValueKey('host-card-b')));
    expect(a.width, b.width);
    expect(tester.takeException(), isNull);
  });

  test('gridRows keeps order and gives wide ids their own row', () {
    String flat(List<List<String>> g) => g.map((r) => r.join()).join('|');
    expect(flat(gridRows(['a', 'b', 'c'], 2, {})), 'ab|c');
    expect(flat(gridRows(['a', 'b', 'c'], 2, {'b'})), 'a|b|c');
    expect(flat(gridRows(['a', 'b', 'c', 'd'], 2, {'a'})), 'a|bc|d');
    expect(flat(gridRows(['a', 'b'], 1, {'a', 'b'})), 'a|b');
  });

  test('tablet columns scale with width', () {
    expect(dashboardColumns(const Size(800, 1280), Orientation.portrait), 2);
    expect(dashboardColumns(const Size(1280, 800), Orientation.landscape), 3);
  });

  testWidgets('stale card is dimmed, offline card collapses and is removable', (
    tester,
  ) async {
    setScreen(tester, 360, 1000);
    final h = UiHarness(
      hosts: [
        makeHost('a', 'alpha', status: HostStatus.stale),
        makeHost(
          'b',
          'beta',
          status: HostStatus.offline,
          lastSeen: DateTime.now().subtract(const Duration(minutes: 2)),
        ),
      ],
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final op = tester.widget<AnimatedOpacity>(
      find.descendant(
        of: find.byKey(const ValueKey('host-card-a')),
        matching: find.byType(AnimatedOpacity),
      ),
    );
    expect(op.opacity, 0.5);
    expect(find.byKey(const ValueKey('tile-b-cpu')), findsNothing);
    expect(find.text('2m ago'), findsOneWidget);
    await tester.tap(find.text('Remove'));
    await tester.pump();
    expect(find.text('beta'), findsNothing);
    expect(h.registry.hosts.containsKey('b'), isFalse);
  });

  testWidgets(
    'recently seen slot missing from the packet is a dim placeholder',
    (tester) async {
      setScreen(tester, 360, 780);
      final host = makeHost(
        'a',
        'alpha',
        metrics: {...standardMetrics()}..remove('gpu'),
      );
      host.metricLastSeen['gpu'] = DateTime.now();
      final h = UiHarness(hosts: [host]);
      await tester.pumpWidget(h.app());
      await tester.pump(const Duration(seconds: 1));
      final ph = tester.widget<Opacity>(
        find.byKey(const ValueKey('missing-gpu')),
      );
      expect(ph.opacity, lessThan(0.5));
      expect(find.text('GPU'), findsOneWidget);
    },
  );

  testWidgets('tapping a card opens the detail screen', (tester) async {
    setScreen(tester, 360, 780);
    final h = UiHarness(hosts: [makeHost('a', 'workstation')]);
    await tester.pumpWidget(h.app());
    await tester.pump();
    await tester.tap(find.text('workstation'));
    await tester.pumpAndSettle();
    expect(find.byType(HostDetailScreen), findsOneWidget);
  });

  for (final (w, hgt) in [
    (320.0, 640.0),
    (360.0, 780.0),
    (640.0, 360.0),
    (780.0, 360.0),
    (800.0, 1280.0),
    (1280.0, 800.0),
  ]) {
    testWidgets('no overflow at ${w}x$hgt with every style and sparklines', (
      tester,
    ) async {
      setScreen(tester, w, hgt);
      final metrics = {
        ...standardMetrics(),
        'net': const Metric(v: 0.84, unit: 'MB/s', label: 'NET'),
        'uptime': const Metric(v: 123456, unit: 's', label: 'UP'),
      };
      final h = UiHarness(
        hosts: [
          makeHost('a', 'a-very-long-hostname-for-overflow', metrics: metrics),
          makeHost('b', 'beta', metrics: metrics),
          makeHost('c', 'gamma', metrics: metrics, status: HostStatus.offline),
        ],
      );
      h.config.showDetails = true;
      h.config.ensureSlot('net');
      h.config.ensureSlot('uptime');
      h.config.setSlotStyle('mem', TileStyle.bar);
      h.config.setSlotStyle('disk', TileStyle.sparkline);
      for (final d in GridDensity.values) {
        h.config.density = d;
        await tester.pumpWidget(h.app());
        await tester.pump(const Duration(seconds: 1));
        expect(tester.takeException(), isNull, reason: '$d');
      }
      tester
          .state<NavigatorState>(find.byType(Navigator))
          .pushNamed('/settings');
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull, reason: 'settings');
      tester
          .state<NavigatorState>(find.byType(Navigator))
          .pushReplacementNamed('/host', arguments: 'a');
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull, reason: 'detail');
    });
  }

  testWidgets('tapping the disk / net dial cycles its view; cpu opens detail', (
    tester,
  ) async {
    setScreen(tester, 360, 780);
    final h = UiHarness();
    h.config
      ..smoothAnimation = false
      ..ensureSlots(['cpu', 'disk', 'net']);
    h.registry.ingest(
      Packet(
        v: 1,
        id: 'a',
        host: 'workstation',
        os: 'linux',
        ts: DateTime.now().millisecondsSinceEpoch,
        seq: 1,
        intervalMs: 1000,
        metrics: const {
          'cpu': Metric(v: 23.4, unit: '%', label: 'CPU', max: 100),
          'disk': Metric(
            v: 14.2,
            unit: 'MB/s',
            label: 'DISK',
            detail: {'active_pct': 37.0},
          ),
          'net': Metric(
            v: 2.5,
            unit: 'MB/s',
            label: 'NET',
            detail: {'util_pct': 8.0},
          ),
        },
      ),
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final disk = find.byKey(const ValueKey('tile-a-disk'));
    final net = find.byKey(const ValueKey('tile-a-net'));
    expect(
      find.descendant(of: disk, matching: find.text('14.2')),
      findsOneWidget,
    );

    await tester.tap(disk);
    await tester.pump(const Duration(seconds: 1));
    expect(h.config.diskView, DiskView.active);
    expect(
      find.descendant(of: disk, matching: find.text('37')),
      findsOneWidget,
    );
    expect(
      find.byType(HostDetailScreen),
      findsNothing,
      reason: 'no navigation',
    );

    await tester.tap(net);
    await tester.pump(const Duration(seconds: 1));
    expect(h.config.netView, NetView.megabits);
    expect(find.descendant(of: net, matching: find.text('20')), findsOneWidget);
    expect(
      find.descendant(of: net, matching: find.text('Mbps')),
      findsOneWidget,
    );
    await tester.tap(net);
    await tester.pump(const Duration(seconds: 1));
    expect(h.config.netView, NetView.utilization);
    expect(find.descendant(of: net, matching: find.text('8')), findsOneWidget);

    await tester.tap(find.byKey(const ValueKey('tile-a-cpu')));
    await tester.pumpAndSettle(const Duration(milliseconds: 100));
    expect(find.byType(HostDetailScreen), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('combined GPUs show one GPU tile', (tester) async {
    setScreen(tester, 360, 780);
    final h = UiHarness();
    h.config
      ..smoothAnimation = false
      ..ensureSlots(['cpu', 'gpu', 'gpu2']);
    h.registry.ingest(
      Packet(
        v: 1,
        id: 'a',
        host: 'workstation',
        os: 'windows',
        ts: DateTime.now().millisecondsSinceEpoch,
        seq: 1,
        intervalMs: 1000,
        metrics: const {
          'gpu': Metric(
            v: 60,
            unit: '%',
            label: 'GPU',
            max: 100,
            detail: {'vram_used_mb': 2000, 'vram_total_mb': 8000},
          ),
          'gpu2': Metric(
            v: 20,
            unit: '%',
            label: 'GPU2',
            max: 100,
            detail: {'vram_used_mb': 1000, 'vram_total_mb': 4000},
          ),
        },
      ),
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    expect(find.byKey(const ValueKey('tile-a-gpu2')), findsOneWidget);
    h.config.combineGpus = true;
    await tester.pump(const Duration(seconds: 1));
    expect(find.byKey(const ValueKey('tile-a-gpu2')), findsNothing);
    final gpu = find.byKey(const ValueKey('tile-a-gpu'));
    expect(find.descendant(of: gpu, matching: find.text('40')), findsOneWidget);
    // A tap shows memory: (2000 + 1000) of (8000 + 4000) MB = 25 %.
    await tester.tap(gpu);
    await tester.pump(const Duration(seconds: 1));
    expect(h.config.gpuView, GpuView.memory);
    expect(find.descendant(of: gpu, matching: find.text('25')), findsOneWidget);
    expect(
      find.descendant(of: gpu, matching: find.text('VRAM')),
      findsOneWidget,
    );
    // Hiding the GPU tile gives gpu2 its own tile back.
    h.config.setSlotVisible('gpu', false);
    await tester.pump(const Duration(seconds: 1));
    expect(find.byKey(const ValueKey('tile-a-gpu')), findsNothing);
    expect(find.byKey(const ValueKey('tile-a-gpu2')), findsOneWidget);
    expect(tester.takeException(), isNull);
  });

  testWidgets('a GPU dial ticks the view it does not show', (tester) async {
    setScreen(tester, 360, 780);
    final h = UiHarness();
    h.config
      ..smoothAnimation = false
      ..ensureSlots(['gpu']);
    h.registry.ingest(
      Packet(
        v: 1,
        id: 'a',
        host: 'workstation',
        os: 'windows',
        ts: DateTime.now().millisecondsSinceEpoch,
        seq: 1,
        intervalMs: 1000,
        metrics: const {
          'gpu': Metric(
            v: 60,
            unit: '%',
            label: 'GPU',
            max: 100,
            detail: {'vram_used_mb': 2000, 'vram_total_mb': 8000},
          ),
        },
      ),
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final gpu = find.byKey(const ValueKey('tile-a-gpu'));
    GaugeArc dial() => tester.widget<GaugeArc>(
      find.descendant(of: gpu, matching: find.byType(GaugeArc)),
    );
    expect(dial().value, 60);
    expect(dial().secondary, 25);
    await tester.tap(gpu);
    await tester.pump(const Duration(seconds: 1));
    expect(dial().value, 25);
    expect(dial().secondary, 60);
    expect(tester.takeException(), isNull);
  });

  testWidgets('switching view snaps to the new value with smoothing on', (
    tester,
  ) async {
    setScreen(tester, 360, 780);
    final h = UiHarness();
    h.config
      ..smoothAnimation = true
      ..ensureSlots(['disk']);
    h.registry.ingest(
      Packet(
        v: 1,
        id: 'a',
        host: 'workstation',
        os: 'linux',
        ts: DateTime.now().millisecondsSinceEpoch,
        seq: 1,
        intervalMs: 1000,
        metrics: const {
          'disk': Metric(
            v: 300,
            unit: 'MB/s',
            label: 'DISK',
            detail: {'read_mbps': 200, 'write_mbps': 100, 'active_pct': 10},
          ),
        },
      ),
    );
    await tester.pumpWidget(h.app());
    await tester.pump(const Duration(seconds: 1));
    final disk = find.byKey(const ValueKey('tile-a-disk'));
    GaugeArc dial() => tester.widget<GaugeArc>(
      find.descendant(of: disk, matching: find.byType(GaugeArc)),
    );
    expect(dial().value, 300);
    await tester.tap(disk);
    await tester.pump(const Duration(milliseconds: 100));
    expect(dial().unit, '%');
    expect(dial().value, 10, reason: 'no glide from 300 under the new unit');
    expect(tester.takeException(), isNull);
  });
}
