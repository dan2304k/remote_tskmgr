import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:provider/provider.dart';

import '../config/display_config.dart';
import '../core/host_registry.dart';
import '../net/net_controller.dart';
import 'host_detail_screen.dart';
import 'host_order.dart';
import 'settings_screen.dart';
import 'theme.dart';
import 'widgets/host_card.dart';

/// In a multi-column grid, a card showing at least this many items gets a full-width
/// row of its own; fewer fit a column-width card on one line.
const int kWideCardMinItems = 5;

/// Whether [host]'s card takes a full row in a multi-column grid: it is not offline and
/// shows at least [kWideCardMinItems] items.
bool isWideCard(DisplayConfig config, HostState host, DateTime now) =>
    host.status != HostStatus.offline &&
    visibleSlots(config, host, now: now).length >= kWideCardMinItems;

/// Splits [ids] into grid rows of up to [cols] cards; with more than one column, each id
/// in [wide] gets a row of its own. Order is kept, so a narrow card before a wide one
/// may be left alone in its row.
List<List<String>> gridRows(List<String> ids, int cols, Set<String> wide) {
  final rows = <List<String>>[];
  var pending = <String>[];
  void flush() {
    if (pending.isNotEmpty) rows.add(pending);
    pending = [];
  }

  for (final id in ids) {
    if (cols > 1 && wide.contains(id)) {
      flush();
      rows.add([id]);
    } else {
      pending.add(id);
      if (pending.length >= cols) flush();
    }
  }
  flush();
  return rows;
}

/// Column count for the host grid. Phones (shortest side < 600): 1 in portrait,
/// 2 in landscape. Tablets: one column per ~420 dp, 2..3.
int dashboardColumns(Size size, Orientation o) {
  if (size.shortestSide < 600) return o == Orientation.portrait ? 1 : 2;
  return (size.width / 420).floor().clamp(2, 3);
}

class DashboardScreen extends StatefulWidget {
  const DashboardScreen({super.key});

  static const route = '/';

  @override
  State<DashboardScreen> createState() => _DashboardScreenState();
}

class _DashboardScreenState extends State<DashboardScreen> {
  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(
        // Compact toolbar: the default 64 dp bar reads as empty space above the cards.
        toolbarHeight: 44,
        title: const Text('RTM'),
        actions: [
          const _StatsChip(),
          const LayoutCycleButton(),
          IconButton(
            tooltip: 'Settings',
            icon: const Icon(Icons.settings_outlined),
            onPressed: () =>
                Navigator.of(context).pushNamed(SettingsScreen.route),
          ),
        ],
      ),
      body: const Column(
        children: [
          _ErrorBanner(),
          Expanded(child: _HostGrid()),
        ],
      ),
    );
  }
}

/// Icon for each card layout (shared by the AppBar button and Settings).
IconData cardLayoutIcon(CardLayout l) => switch (l) {
  CardLayout.dials => Icons.speed,
  CardLayout.bars => Icons.align_horizontal_left,
  CardLayout.barTiles => Icons.grid_view,
  CardLayout.lines => Icons.show_chart,
  CardLayout.custom => Icons.dashboard_customize_outlined,
};

/// Cycles the card layout dials -> bars -> bar tiles -> lines -> custom -> dials and flashes the new
/// mode's name in a SnackBar.
class LayoutCycleButton extends StatelessWidget {
  const LayoutCycleButton({super.key});

  @override
  Widget build(BuildContext context) {
    final config = context.watch<DisplayConfig>();
    final mode = config.cardLayout;
    return IconButton(
      key: const ValueKey('layout-cycle'),
      tooltip: 'Layout: ${mode.label} (tap for ${mode.next.label})',
      icon: Icon(cardLayoutIcon(mode)),
      onPressed: () {
        final next = config.cardLayout.next;
        config.cardLayout = next;
        final messenger = ScaffoldMessenger.maybeOf(context);
        messenger
          ?..hideCurrentSnackBar()
          ..showSnackBar(
            SnackBar(
              key: const ValueKey('layout-snack'),
              content: Row(
                children: [
                  Icon(
                    cardLayoutIcon(next),
                    size: 18,
                    color: Theme.of(context).colorScheme.onInverseSurface,
                  ),
                  const SizedBox(width: 10),
                  Text(next.label),
                ],
              ),
              behavior: SnackBarBehavior.floating,
              duration: const Duration(milliseconds: 1200),
            ),
          );
      },
    );
  }
}

class _StatsChip extends StatelessWidget {
  const _StatsChip();

  @override
  Widget build(BuildContext context) {
    // NetController refreshes its counters once a second, so the chip decays to 0
    // when packets stop.
    final net = context.watch<NetController>();
    final c = RtmColors.of(context);
    final n = net.hostCount;
    final narrow = MediaQuery.sizeOf(context).width < 360;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 2),
      child: Chip(
        key: const ValueKey('stats-chip'),
        visualDensity: VisualDensity.compact,
        padding: const EdgeInsets.symmetric(horizontal: 2),
        labelPadding: const EdgeInsets.symmetric(horizontal: 6),
        side: BorderSide.none,
        backgroundColor: Theme.of(context).colorScheme.surfaceContainerHigh,
        label: Text(
          // Below 360 dp the AppBar is tight: drop "pkt".
          '${net.packetsPerSecond}${narrow ? '/s' : ' pkt/s'} · '
          '$n ${n == 1 ? 'host' : 'hosts'}',
          style: numberStyle(
            context,
            size: 12,
            weight: FontWeight.w500,
            color: c.muted,
          ),
        ),
      ),
    );
  }
}

class _ErrorBanner extends StatelessWidget {
  const _ErrorBanner();

  @override
  Widget build(BuildContext context) {
    final net = context.watch<NetController>();
    // Only bind failures: per-packet rejections are transient and live in the
    // Settings diagnostics row, where they expire.
    final err = net.bindError;
    if (err == null) return const SizedBox.shrink();
    final scheme = Theme.of(context).colorScheme;
    return MaterialBanner(
      key: const ValueKey('error-banner'),
      backgroundColor: scheme.errorContainer,
      leading: Icon(Icons.error_outline, color: scheme.onErrorContainer),
      content: Text(err, style: TextStyle(color: scheme.onErrorContainer)),
      actions: [
        TextButton(
          onPressed: () => unawaited(_restart(net)),
          child: const Text('Retry'),
        ),
      ],
    );
  }

  static Future<void> _restart(NetController net) async {
    try {
      await net.restart();
    } catch (e) {
      debugPrint('rtm: restart failed: $e');
    }
  }
}

class _HostGrid extends StatefulWidget {
  const _HostGrid();

  @override
  State<_HostGrid> createState() => _HostGridState();
}

/// Host cards in a 1..3 column grid. Long-press a card to lift it, drop it on another
/// card to take that card's slot; the result is saved as [DisplayConfig.hostOrder].
/// Dragging near the top/bottom edge scrolls the list.
class _HostGridState extends State<_HostGrid> {
  final _scroll = ScrollController();
  final _viewportKey = GlobalKey();
  Timer? _autoScroll;
  double _autoScrollStep = 0;

  /// Height of the edge band that triggers auto-scroll while dragging.
  static const double _edge = 72;

  late final _WideCards _wide;

  @override
  void initState() {
    super.initState();
    _wide = _WideCards(
      context.read<HostRegistry>(),
      context.read<DisplayConfig>(),
    );
  }

  @override
  void dispose() {
    _wide.dispose();
    _autoScroll?.cancel();
    _scroll.dispose();
    super.dispose();
  }

  void _onDragUpdate(DragUpdateDetails d) {
    final box = _viewportKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return;
    final y = box.globalToLocal(d.globalPosition).dy;
    final h = box.size.height;
    double step = 0;
    if (y < _edge) {
      step = -12 * (1 - (y / _edge).clamp(0.0, 1.0));
    } else if (y > h - _edge) {
      step = 12 * (1 - ((h - y) / _edge).clamp(0.0, 1.0));
    }
    _autoScrollStep = step;
    if (step == 0) {
      _stopAutoScroll();
    } else {
      _autoScroll ??= Timer.periodic(const Duration(milliseconds: 16), (_) {
        if (!_scroll.hasClients) return;
        final pos = _scroll.position;
        final next = (pos.pixels + _autoScrollStep).clamp(
          pos.minScrollExtent,
          pos.maxScrollExtent,
        );
        if (next != pos.pixels) _scroll.jumpTo(next);
      });
    }
  }

  void _stopAutoScroll() {
    _autoScroll?.cancel();
    _autoScroll = null;
  }

  static void _haptic() {
    try {
      unawaited(HapticFeedback.mediumImpact().catchError((Object _) {}));
    } catch (_) {}
  }

  @override
  Widget build(BuildContext context) {
    final config = context.watch<DisplayConfig>();
    final order = config.hostOrder;
    // Rebuild the grid only when the set/order of hosts changes; each card listens
    // to the registry on its own for value updates.
    final ids = context.select<HostRegistry, _Ids>(
      (r) => _Ids(orderHosts(r.ordered, order).map((h) => h.id).toList()),
    );
    if (ids.list.isEmpty) return const _EmptyState();
    final size = MediaQuery.sizeOf(context);
    final orientation = MediaQuery.orientationOf(context);
    final cols = dashboardColumns(size, orientation);
    final phoneLandscape =
        size.shortestSide < 600 && orientation == Orientation.landscape;
    final compact = phoneLandscape || config.density == GridDensity.compact;
    final gap = compact ? 8.0 : 12.0;

    return KeyedSubtree(
      key: _viewportKey,
      child: ValueListenableBuilder<Set<String>>(
        valueListenable: _wide,
        builder: (context, wide, _) {
          final rows = gridRows(ids.list, cols, wide);
          return _list(rows, cols, ids.list, compact, gap);
        },
      ),
    );
  }

  Widget _list(
    List<List<String>> rows,
    int cols,
    List<String> ids,
    bool compact,
    double gap,
  ) {
    return ListView.separated(
      key: const ValueKey('host-grid'),
      controller: _scroll,
      // 4 dp below the compact AppBar, whatever the density.
      padding: EdgeInsets.fromLTRB(gap, 4, gap, gap * 2),
      itemCount: rows.length,
      separatorBuilder: (_, _) => SizedBox(height: gap),
      itemBuilder: (context, r) {
        final row = rows[r];
        // A wide card (see isWideCard) has the row to itself.
        if (cols > 1 && row.length == 1 && _wide.value.contains(row.first)) {
          return _cell(context, ids, row.first, compact);
        }
        final cells = <Widget>[];
        for (var c = 0; c < cols; c++) {
          if (c > 0) cells.add(SizedBox(width: gap));
          cells.add(
            Expanded(
              child: c < row.length
                  ? _cell(context, ids, row[c], compact)
                  : const SizedBox.shrink(),
            ),
          );
        }
        return Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: cells,
        );
      },
    );
  }

  Widget _cell(
    BuildContext context,
    List<String> ids,
    String id,
    bool compact,
  ) {
    final accent = RtmColors.of(context).accent;
    Widget card({Key? key}) => HostCard(
      key: key,
      hostId: id,
      compact: compact,
      onTap: () =>
          Navigator.of(context)
              .pushNamed(HostDetailScreen.route, arguments: id),
    );
    return LayoutBuilder(
      builder: (context, box) => DragTarget<String>(
        key: ValueKey('drop-$id'),
        onWillAcceptWithDetails: (d) => d.data != id,
        onAcceptWithDetails: (d) {
          _stopAutoScroll();
          context.read<DisplayConfig>().setHostOrder(dropInto(ids, d.data, id));
        },
        builder: (context, candidates, _) => DecoratedBox(
          position: DecorationPosition.foreground,
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(16),
            border: candidates.isEmpty
                ? null
                : Border.all(color: accent, width: 2),
          ),
          child: LongPressDraggable<String>(
            data: id,
            onDragStarted: _haptic,
            onDragUpdate: _onDragUpdate,
            onDragEnd: (_) => _stopAutoScroll(),
            onDraggableCanceled: (_, _) => _stopAutoScroll(),
            feedback: Material(
              type: MaterialType.transparency,
              child: Opacity(
                opacity: 0.75,
                child: Transform.scale(
                  scale: 0.92,
                  child: SizedBox(width: box.maxWidth, child: card()),
                ),
              ),
            ),
            childWhenDragging: Opacity(
              opacity: 0.3,
              child: card(key: ValueKey('host-card-$id')),
            ),
            child: card(key: ValueKey('host-card-$id')),
          ),
        ),
      ),
    );
  }
}

/// Ids of the hosts whose cards are wide ([isWideCard]). Recomputed on every host,
/// registry or config change, but notifies only when the set itself changes, so the
/// grid does not rebuild for each packet.
class _WideCards extends ValueNotifier<Set<String>> {
  _WideCards(this._registry, this._config) : super(const {}) {
    _registry.addListener(_onRegistry);
    _config.addListener(_update);
    _onRegistry();
  }

  final HostRegistry _registry;
  final DisplayConfig _config;
  final Map<String, (HostState, Listenable)> _watched = {};

  void _onRegistry() {
    // Follow the host set: hosts come and go, and a re-heard host is a new object.
    for (final id in _watched.keys.toList()) {
      final (host, l) = _watched[id]!;
      if (!identical(_registry.hosts[id], host)) {
        l.removeListener(_update);
        _watched.remove(id);
      }
    }
    for (final h in _registry.hosts.values) {
      if (_watched.containsKey(h.id)) continue;
      h.changes.addListener(_update);
      _watched[h.id] = (h, h.changes);
    }
    _update();
  }

  void _update() {
    final now = _registry.clock();
    final next = {
      for (final h in _registry.hosts.values)
        if (isWideCard(_config, h, now)) h.id,
    };
    if (!setEquals(next, value)) value = next;
  }

  @override
  void dispose() {
    _registry.removeListener(_onRegistry);
    _config.removeListener(_update);
    for (final (_, l) in _watched.values) {
      l.removeListener(_update);
    }
    super.dispose();
  }
}

/// Value-equal id list so `select` only rebuilds on real changes.
class _Ids {
  _Ids(this.list);
  final List<String> list;

  @override
  bool operator ==(Object other) =>
      other is _Ids && listEquals(other.list, list);

  @override
  int get hashCode => Object.hashAll(list);
}

class _EmptyState extends StatelessWidget {
  const _EmptyState();

  @override
  Widget build(BuildContext context) {
    final config = context.watch<DisplayConfig>();
    final net = context.watch<NetController>();
    final c = RtmColors.of(context);
    final theme = Theme.of(context);
    final incompatible = net.incompatiblePackets;
    final tcp = config.tcpEnabled ? ' · TCP ${config.tcpPort}' : '';
    return Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(32),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(Icons.wifi_tethering, size: 56, color: c.accent),
            const SizedBox(height: 20),
            Text(
              'Listening on UDP ${config.udpPort}$tcp …',
              textAlign: TextAlign.center,
              style: theme.textTheme.titleMedium,
            ),
            const SizedBox(height: 4),
            Text(
              'no hosts yet',
              style: theme.textTheme.titleMedium?.copyWith(color: c.muted),
            ),
            const SizedBox(height: 16),
            Text(
              'Run rtm-sender on your PCs, with this device on the same Wi-Fi network.',
              textAlign: TextAlign.center,
              style: theme.textTheme.bodyMedium?.copyWith(color: c.muted),
            ),
            if (incompatible > 0) ...[
              const SizedBox(height: 16),
              Text(
                'Ignored $incompatible packets from an incompatible sender'
                '${net.lastIncompatibleSource != null ? ' (${net.lastIncompatibleSource})' : ''}. '
                'Update rtm-sender.',
                key: const ValueKey('incompatible-hint'),
                textAlign: TextAlign.center,
                style: theme.textTheme.bodyMedium?.copyWith(color: c.warn),
              ),
            ],
          ],
        ),
      ),
    );
  }
}
