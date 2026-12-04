//! The dashboard: one card per host in a responsive grid, each metric a bar with its recent
//! history drawn over it, details on demand. Draws from a snapshot of the [`Hub`], so the
//! listener threads are never blocked by painting.

use crate::format::{self, Level};
use crate::listen::ListenStatus;
use crate::registry::{Host, HostStatus};
use crate::views::{self, DiskView, GpuView, NetView, Views};
use crate::SharedHub;
use egui::{Align, Align2, Color32, FontId, Layout, RichText, Sense, Stroke, Vec2};
use std::collections::HashSet;
use std::time::Instant;

/// Narrowest card; the column count follows the window width.
const CARD_MIN_WIDTH: f32 = 300.0;
const ROW_HEIGHT: f32 = 22.0;
const LABEL_WIDTH: f32 = 46.0;
const VALUE_WIDTH: f32 = 86.0;

/// What the user asked for from the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    /// "Listen for other PCs" was clicked while not listening.
    StartListening,
    OpenSettings,
    /// A disk / network row was clicked or "Combine GPUs" toggled: [`Dashboard::views`]
    /// changed (the caller may persist it).
    ViewsChanged,
}

#[derive(Default)]
pub struct Dashboard {
    expanded: HashSet<String>,
    /// Disk / network units and GPU combining. Set it from the saved settings; clicking a
    /// disk or network row cycles it ([`Action::ViewsChanged`]).
    pub views: Views,
}

struct Snapshot {
    hosts: Vec<Host>,
    rate: f64,
    errors: u64,
    last_error: Option<String>,
    rejected_hosts: u64,
}

fn snapshot(hub: &SharedHub, now: Instant) -> Snapshot {
    let mut h = hub.lock();
    h.registry.tick(now);
    Snapshot {
        hosts: h.registry.ordered(now).into_iter().cloned().collect(),
        rate: h.packet_rate(now),
        errors: h.error_count(),
        last_error: h.last_error(now).map(str::to_string),
        rejected_hosts: h.registry.rejected_hosts,
    }
}

fn status_color(s: HostStatus) -> Color32 {
    match s {
        HostStatus::Live => Color32::from_rgb(70, 190, 110),
        HostStatus::Stale => Color32::from_rgb(230, 170, 50),
        HostStatus::Offline => Color32::from_gray(130),
    }
}

fn level_color(ui: &egui::Ui, l: Level) -> Color32 {
    match l {
        Level::Normal => Color32::from_rgb(70, 170, 110),
        Level::Warn => Color32::from_rgb(225, 160, 40),
        Level::Hot => Color32::from_rgb(220, 70, 60),
        Level::Neutral => ui.visuals().selection.bg_fill,
    }
}

impl Dashboard {
    /// A dashboard showing `views` (from the saved settings).
    pub fn with_views(views: Views) -> Self {
        Self {
            views,
            ..Self::default()
        }
    }

    /// Draw everything. `listening` is `None` while the network listener is off.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        hub: &SharedHub,
        listening: Option<&ListenStatus>,
    ) -> Action {
        let now = Instant::now();
        let snap = snapshot(hub, now);
        let mut action = Action::None;

        ui.horizontal_wrapped(|ui| {
            match listening {
                Some(l) => {
                    let text = format!("Listening on {}", l.describe());
                    if l.has_error() {
                        ui.colored_label(ui.visuals().error_fg_color, text);
                    } else {
                        ui.label(text);
                    }
                }
                None => {
                    ui.label("Not listening for other PCs.");
                    if ui.button("Listen for other PCs").clicked() {
                        action = Action::StartListening;
                    }
                }
            }
            ui.weak(format!(
                "· {} host{} · {:.1} packets/s",
                snap.hosts.len(),
                if snap.hosts.len() == 1 { "" } else { "s" },
                snap.rate
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Settings").clicked() {
                    action = Action::OpenSettings;
                }
                if snap
                    .hosts
                    .iter()
                    .any(|h| h.derived.iter().any(|(k, _)| k == views::GPU_ALL))
                    && ui
                        .checkbox(&mut self.views.combine_gpus, "Combine GPUs")
                        .on_hover_text("Show a host's GPUs as one row (average utilization)")
                        .changed()
                {
                    action = Action::ViewsChanged;
                }
            });
        });
        if snap.errors > 0 || snap.rejected_hosts > 0 {
            let mut t = format!("{} packet(s) rejected", snap.errors);
            if snap.rejected_hosts > 0 {
                t.push_str(&format!(
                    ", {} from new hosts (table full)",
                    snap.rejected_hosts
                ));
            }
            if let Some(e) = &snap.last_error {
                t.push_str(&format!(" · last: {e}"));
            }
            ui.add(
                egui::Label::new(RichText::new(t).small().color(ui.visuals().warn_fg_color)).wrap(),
            );
        }
        ui.separator();

        if snap.hosts.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.heading("No hosts yet");
                ui.add_space(6.0);
                let hint = if listening.is_some() {
                    "Senders on this LAN appear within one interval. On another subnet, or on \
                     Wi-Fi that drops broadcasts, add this PC's address to their UDP or TCP \
                     unicast targets. A firewall may need to allow the port (UDP and TCP)."
                } else {
                    "Turn on \"Show this PC\" or listen for other PCs."
                };
                ui.add(egui::Label::new(RichText::new(hint).weak()).wrap());
            });
            return action;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let cols = ((ui.available_width() / CARD_MIN_WIDTH).floor() as usize).clamp(1, 6);
                ui.columns(cols, |columns| {
                    for (i, h) in snap.hosts.iter().enumerate() {
                        let col = &mut columns[i % cols];
                        if self.card(col, hub, h, now) {
                            action = Action::ViewsChanged;
                        }
                        col.add_space(8.0);
                    }
                });
            });
        action
    }

    /// Draws one host card. True when a click changed [`Dashboard::views`].
    fn card(&mut self, ui: &mut egui::Ui, hub: &SharedHub, h: &Host, now: Instant) -> bool {
        let status = h.status_at(now);
        let expanded = self.expanded.contains(&h.id);
        let mut views_changed = false;
        egui::Frame::group(ui.style())
            .inner_margin(10.0)
            .corner_radius(8.0)
            .fill(ui.visuals().faint_bg_color)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if status != HostStatus::Live {
                    ui.multiply_opacity(0.6);
                }
                // Header: status dot, name, OS, tags, remove.
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter()
                        .circle_filled(dot.center(), 4.5, status_color(status));
                    ui.add(egui::Label::new(RichText::new(&h.name).strong().size(15.0)).truncate())
                        .on_hover_text(format!("id {}\nfrom {}", h.id, h.source));
                    ui.weak(&h.os);
                    if h.local {
                        ui.label(
                            RichText::new("this PC")
                                .small()
                                .color(ui.visuals().selection.bg_fill),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !h.local
                            && ui
                                .small_button("x")
                                .on_hover_text(
                                    "Remove (a live host comes back with its next packet)",
                                )
                                .clicked()
                        {
                            hub.lock().registry.remove(&h.id);
                        }
                        let age = now.saturating_duration_since(h.last_seen);
                        match status {
                            HostStatus::Live => {
                                ui.weak(format!("every {}", format::interval(h.interval())));
                            }
                            HostStatus::Stale => {
                                ui.colored_label(
                                    status_color(status),
                                    format!("stale · {}", format::ago(age)),
                                );
                            }
                            HostStatus::Offline => {
                                ui.weak(format!("offline · {}", format::ago(age)));
                            }
                        }
                    });
                });
                if status == HostStatus::Offline {
                    return; // collapsed to the header
                }
                ui.add_space(4.0);
                let shown = h.shown_with(&self.views);
                if shown.is_empty() {
                    ui.weak("No metrics in the packets.");
                }
                for (key, m) in &shown {
                    let series = h.series_key(key, &self.views);
                    let hint = next_view_hint(key, &self.views);
                    let row = Row {
                        key,
                        series: &series,
                        secondary: h.secondary(key, &self.views),
                        hint,
                    };
                    if metric_row(ui, h, &row, m.as_ref()) && self.views.cycle(key) {
                        views_changed = true;
                    }
                }
                let has_detail = h
                    .metrics
                    .iter()
                    .any(|(_, m)| m.detail.as_ref().is_some_and(|d| !d.is_empty()));
                if has_detail {
                    ui.add_space(2.0);
                    if ui.link(if expanded { "Less" } else { "Details" }).clicked() {
                        if expanded {
                            self.expanded.remove(&h.id);
                        } else {
                            self.expanded.insert(h.id.clone());
                        }
                    }
                }
                if expanded {
                    details(ui, h);
                }
            });
        views_changed
    }
}

/// What a click on a disk / network row switches to, for its hover text.
fn next_view_hint(key: &str, v: &Views) -> &'static str {
    match key {
        "disk" => match v.disk.next() {
            DiskView::Throughput => "Click: show MB/s",
            DiskView::Active => "Click: show active time %",
        },
        "net" => match v.net.next() {
            NetView::Megabytes => "Click: show MB/s",
            NetView::Megabits => "Click: show Mbps",
            NetView::Utilization => "Click: show utilization %",
        },
        k if views::is_gpu(k) => match v.gpu.next() {
            GpuView::Utilization => "Click: show GPU load %",
            GpuView::Memory => "Click: show GPU memory %",
        },
        _ => "",
    }
}

/// What one metric row shows besides the metric itself.
struct Row<'a> {
    key: &'a str,
    /// History series of the chosen view.
    series: &'a str,
    /// Second value drawn as a tick on the bar (see `Host::secondary`), same scale.
    secondary: Option<f64>,
    /// Tooltip text naming the view a click switches to; empty = not clickable.
    hint: &'a str,
}

/// Tick colour of a row's second value: apart from the green / amber / red of the bar.
const SECONDARY_COLOR: Color32 = Color32::from_rgb(170, 130, 245);

/// One metric as a bar with its history (`row.series`: the history key the current view
/// shows). Returns true when a row with alternate views was clicked.
fn metric_row(ui: &mut egui::Ui, h: &Host, row: &Row, m: Option<&rtm_protocol::Metric>) -> bool {
    let Row {
        key,
        series,
        secondary,
        hint,
    } = *row;
    let width = ui.available_width();
    let cyclable = views::has_alternate_views(key) && m.is_some() && !hint.is_empty();
    let sense = if cyclable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(width, ROW_HEIGHT), sense);
    if cyclable {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let clicked = resp.clicked();
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    let label = m.map_or_else(|| key.to_uppercase(), |m| m.label.clone());
    painter.text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        &label,
        FontId::proportional(12.0),
        visuals.weak_text_color(),
    );
    let value = m.map_or_else(|| "–".to_string(), |m| format::value(m.v, &m.unit));
    painter.text(
        rect.right_center(),
        Align2::RIGHT_CENTER,
        &value,
        FontId::monospace(13.0),
        if m.is_some() {
            visuals.strong_text_color()
        } else {
            visuals.weak_text_color()
        },
    );
    let bar = egui::Rect::from_min_max(
        egui::pos2(rect.left() + LABEL_WIDTH, rect.top() + 3.0),
        egui::pos2(rect.right() - VALUE_WIDTH, rect.bottom() - 3.0),
    );
    if bar.width() < 20.0 {
        return clicked;
    }
    if m.is_some_and(|m| m.unit == "s") {
        return clicked; // a plain number (uptime): no bar, no history
    }
    painter.rect_filled(bar, 3.0, visuals.extreme_bg_color);
    let Some(m) = m else { return clicked };
    let hist_max = h.history_max(series);
    let color = level_color(ui, format::level(m));
    if let Some(f) = format::fraction(m, hist_max) {
        let mut fill = bar;
        fill.set_width(bar.width() * f);
        painter.rect_filled(fill, 3.0, color.gamma_multiply(0.55));
    }
    let tick = rtm_protocol::Metric {
        v: secondary,
        ..m.clone()
    };
    if let (Some(_), Some(f)) = (secondary, format::fraction(&tick, hist_max)) {
        let x = bar.left() + bar.width() * f;
        painter.line_segment(
            [
                egui::pos2(x, bar.top() - 2.0),
                egui::pos2(x, bar.bottom() + 2.0),
            ],
            Stroke::new(2.5, SECONDARY_COLOR),
        );
    }
    // History over the bar, oldest at the left, same scale as the bar.
    if let Some(hist) = h.history.get(series) {
        let n = crate::registry::HISTORY_LEN as f32;
        let min = m.min.unwrap_or(0.0);
        let max = m.max.or(hist_max).unwrap_or(1.0);
        let span = if max > min { max - min } else { 1.0 };
        let start = n - hist.len() as f32;
        let mut seg: Vec<egui::Pos2> = Vec::new();
        let stroke = Stroke::new(1.2, visuals.text_color().gamma_multiply(0.7));
        for (i, v) in hist.iter().enumerate() {
            match v {
                Some(v) => {
                    let x = bar.left() + bar.width() * (start + i as f32) / (n - 1.0);
                    let t = ((v - min) / span).clamp(0.0, 1.0) as f32;
                    let y = bar.bottom() - 1.0 - t * (bar.height() - 2.0);
                    seg.push(egui::pos2(x, y));
                }
                None => {
                    if seg.len() > 1 {
                        painter.line(std::mem::take(&mut seg), stroke);
                    }
                    seg.clear();
                }
            }
        }
        if seg.len() > 1 {
            painter.line(seg, stroke);
        }
    }
    if let Some(max) = m.max.or(hist_max) {
        resp.on_hover_text(format!(
            "{key}: {} (scale {} – {}{}){}{}{hint}",
            format::value(m.v, &m.unit),
            format::number(m.min.unwrap_or(0.0)),
            format::number(max),
            if m.max.is_none() { ", auto" } else { "" },
            secondary.map_or_else(String::new, |v| format!(
                "\nViolet tick: {} {}",
                if m.label.starts_with("VRAM") {
                    "load"
                } else {
                    "memory"
                },
                format::value(Some(v), "%")
            )),
            if hint.is_empty() { "" } else { "\n" },
        ));
    }
    clicked
}

fn details(ui: &mut egui::Ui, h: &Host) {
    for (key, m) in &h.metrics {
        let Some(d) = m.detail.as_ref().filter(|d| !d.is_empty()) else {
            continue;
        };
        ui.add_space(4.0);
        ui.label(RichText::new(&m.label).small().strong());
        ui.spacing_mut().interact_size.y = 14.0; // compact rows
        egui::Grid::new(("detail", &h.id, key))
            .num_columns(2)
            .spacing([12.0, 2.0])
            .show(ui, |ui| {
                for (k, v) in format::detail_rows(d) {
                    ui.label(RichText::new(k).small().weak());
                    ui.add(egui::Label::new(RichText::new(v).small()).wrap());
                    ui.end_row();
                }
            });
    }
    ui.add_space(2.0);
    ui.label(
        RichText::new(format!(
            "from {} · seq {} · {} packets",
            h.source, h.seq, h.packets
        ))
        .small()
        .weak(),
    );
}
