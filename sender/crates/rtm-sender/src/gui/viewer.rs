//! The viewer window: the `rtm_viewer` dashboard over this sender's viewer service. It holds
//! no state worth keeping, so closing it loses nothing (the listener and the host table live
//! on in the service while the sender runs).

use super::{icon, Ctl, GuiEvent, Outcome, Window};
use crossbeam_channel::Receiver;
use eframe::egui;
use rtm_viewer::ui::{Action, Dashboard};
use rtm_viewer::views::{DiskView, GpuView, NetView, Views};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

/// How often the window redraws without input (values move once per sender interval).
const REFRESH: Duration = Duration::from_millis(250);

/// Open the window and block until it is closed.
pub fn show(ctl: &Ctl, events: &Receiver<GuiEvent>) -> anyhow::Result<Outcome> {
    let outcome = Rc::new(Cell::new(Outcome::Closed));
    let (rgba, width, height) = icon::rgba(64, false);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RTM viewer")
            .with_app_id("rtm-sender-viewer")
            .with_inner_size([960.0, 600.0])
            .with_min_inner_size([340.0, 240.0])
            .with_icon(egui::IconData {
                rgba,
                width,
                height,
            }),
        renderer: eframe::Renderer::Glow,
        run_and_return: true,
        ..Default::default()
    };
    let app = ViewerApp {
        ctl: ctl.clone(),
        events: events.clone(),
        outcome: outcome.clone(),
        dashboard: Dashboard::with_views(views_of(&ctl.cfg.read().viewer)),
        error: None,
    };
    eframe::run_native(
        "rtm-sender-viewer",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(outcome.get())
}

/// The saved `[viewer]` views.
fn views_of(v: &rtm_config::Viewer) -> Views {
    Views {
        disk: DiskView::parse(&v.disk_view),
        net: NetView::parse(&v.net_view),
        gpu: GpuView::parse(&v.gpu_view),
        combine_gpus: v.combine_gpus,
    }
}

struct ViewerApp {
    ctl: Ctl,
    events: Receiver<GuiEvent>,
    outcome: Rc<Cell<Outcome>>,
    dashboard: Dashboard,
    /// Why "Listen for other PCs" failed to save.
    error: Option<String>,
}

impl ViewerApp {
    fn close_with(&self, ctx: &egui::Context, o: Outcome) {
        self.outcome.set(o);
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

impl eframe::App for ViewerApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                GuiEvent::OpenViewer => ctx.send_viewport_cmd(egui::ViewportCommand::Focus),
                GuiEvent::OpenSettings => self.close_with(ctx, Outcome::Open(Window::Settings)),
                GuiEvent::Quit | GuiEvent::DaemonExited => self.close_with(ctx, Outcome::Quit),
            }
        }
        ctx.request_repaint_after(REFRESH);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            let listening = self.ctl.viewer.listen_status();
            match self
                .dashboard
                .ui(ui, self.ctl.viewer.hub(), listening.as_ref())
            {
                Action::None => {}
                Action::OpenSettings => self.close_with(ui.ctx(), Outcome::Open(Window::Settings)),
                Action::ViewsChanged => {
                    self.error = self
                        .ctl
                        .save_viewer_views(&self.dashboard.views)
                        .err()
                        .map(|e| format!("Could not save the view: {e:#}"));
                }
                Action::StartListening => {
                    self.error = self
                        .ctl
                        .enable_viewer_listening()
                        .err()
                        .map(|e| format!("Could not turn on listening: {e:#}"));
                }
            }
        });
    }
}
