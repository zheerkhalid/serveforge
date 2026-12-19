//! The Services page, the home page: what runs, what failed and why, and the
//! quick ways into the stack.
//!
//! Everything slow (finding a free port, checking which configuration files
//! the user edited, looking for the Visual C++ runtime) runs on a thread. The
//! page itself only reads the controller's latest statuses.

pub(crate) mod ports;

use crate::paths::fmt_bytes;
use crate::services::{self as svc, Kind, Service, StartError};
use crate::settings::Ports;
use crate::ui::control::{Controller, Problem, Status};
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, Ui,
};
use ports::{field_for, fmt_ports, ports_after, PortField};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Microsoft's page for the Visual C++ redistributable.
const VC_URL: &str = "https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist";
const ROW_H: f32 = 54.0;
const ACTIONS_W: f32 = 176.0;
const TILE_H: f32 = 84.0;

/// A free port found for a busy one: the new value of the settings field.
type FixKey = (String, u16);

pub struct ServicesPage {
    /// Services whose configuration file the user changed by hand.
    edited: HashSet<String>,
    edited_task: Option<Task<HashSet<String>>>,
    edited_at: Option<Instant>,
    /// None until checked.
    vc_ok: Option<bool>,
    vc_task: Option<Task<bool>>,
    /// Free replacement for a busy port, per (service, port). None = none found.
    fixes: HashMap<FixKey, Option<u16>>,
    fix_tasks: Vec<(FixKey, Task<Option<u16>>)>,
    demo_seeded: bool,
}

impl ServicesPage {
    pub fn new(sh: &Shared) -> Self {
        ServicesPage {
            edited: HashSet::new(),
            edited_task: None,
            edited_at: None,
            vc_ok: if sh.demo { Some(true) } else { None },
            vc_task: None,
            fixes: HashMap::new(),
            fix_tasks: Vec::new(),
            demo_seeded: false,
        }
    }

    /// Starts and collects the background checks.
    fn background(&mut self, ctx: &egui::Context, sh: &Shared, ctl: &Controller) {
        if sh.demo {
            return;
        }
        if self.vc_ok.is_none() && self.vc_task.is_none() {
            self.vc_task = Some(Task::spawn(ctx, crate::sys::vc_runtime_installed));
        }
        if let Some(ok) = task::poll(&mut self.vc_task) {
            self.vc_ok = Some(ok);
        }
        if let Some(set) = task::poll(&mut self.edited_task) {
            self.edited = set;
        }
        let due = self.edited_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10));
        if due && self.edited_task.is_none() {
            self.edited_at = Some(Instant::now());
            let layout = ctl.layout().clone();
            let files: Vec<(String, std::path::PathBuf)> = ctl
                .services
                .iter()
                // PostgreSQL writes its own configuration; ServeForge does not track it.
                .filter(|s| !matches!(s.kind, Kind::Postgres | Kind::Mail))
                .filter_map(|s| svc::config_file(&layout, s).map(|p| (s.id.clone(), p)))
                .collect();
            self.edited_task = Some(Task::spawn(ctx, move || {
                let reg = crate::generated::Registry::open(&layout.etc());
                files
                    .into_iter()
                    .filter(|(_, p)| p.exists() && reg.is_user_edited(p))
                    .map(|(id, _)| id)
                    .collect()
            }));
        }
        // Free ports for busy ones.
        let mut i = 0;
        while i < self.fix_tasks.len() {
            if let Some(v) = self.fix_tasks[i].1.take() {
                let (key, _) = self.fix_tasks.remove(i);
                self.fixes.insert(key, v);
            } else {
                i += 1;
            }
        }
        for p in &ctl.problems {
            let StartError::PortBusy { port, .. } = &p.error else { continue };
            let key = (p.service.clone(), *port);
            if self.fixes.contains_key(&key) || self.fix_tasks.iter().any(|(k, _)| *k == key) {
                continue;
            }
            let Some(s) = ctl.services.iter().find(|s| s.id == p.service) else { continue };
            let Some((field, _)) = field_for(&sh.settings.ports, &s.id, *port) else {
                self.fixes.insert(key, None);
                continue;
            };
            let ports = sh.settings.ports.clone();
            let (id, list) = (s.id.clone(), s.ports.clone());
            self.fix_tasks.push((key, Task::spawn(ctx, move || find_fix(&ports, field, &id, &list))));
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared, ctl: &mut Controller) {
        let _ = sh.take_focus();
        if sh.demo && !self.demo_seeded {
            // The demo shows an edited configuration and how a busy port is explained.
            self.demo_seeded = true;
            self.edited.insert("mariadb".into());
            if ctl.services.iter().any(|s| s.id == "redis") && !ctl.is_running("redis") {
                ctl.problems.push(Problem {
                    service: "redis".into(),
                    error: StartError::PortBusy { port: 6379, pid: 5512, program: "memurai.exe".into() },
                });
                self.fixes.insert(("redis".into(), 6379), Some(6380));
            }
        }
        self.background(ui.ctx(), sh, ctl);
        let total = ctl.services.len();
        let running = ctl.services.iter().filter(|s| ctl.is_running(&s.id)).count();
        let auto = ctl.group_ids(&sh.settings.autostart);
        let can_start = auto.iter().any(|id| !ctl.is_running(id) && !ctl.busy.contains_key(id));
        let can_stop = running > 0;

        let mut start_all = false;
        let mut stop_all = false;
        let subtitle = if sh.settings.lan_access {
            "Start and stop your local servers. Other devices on your network can reach the sites."
        } else {
            "Start and stop your local servers. They answer on this PC only."
        };
        widgets::page_header(ui, "Services", subtitle, |ui| {
            start_all = widgets::primary_button(ui, &Icon::PLAY.with("Start all"), can_start)
                .on_hover_text(format!("Starts: {}", group_names(&sh.settings.autostart)))
                .clicked();
            stop_all = widgets::ghost_button_enabled(ui, &Icon::STOP.with("Stop all"), can_stop).clicked();
        });
        if start_all {
            ctl.start_all(&sh.settings);
        }
        if stop_all {
            ctl.stop_all();
        }

        egui::ScrollArea::vertical()
            .id_salt("services-page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 12.0;
                self.tiles(ui, sh, ctl, running, total);
                if self.vc_ok == Some(false) {
                    vc_card(ui, sh);
                }
                self.problems(ui, sh, ctl);
                let nothing = ctl.services.iter().all(|s| matches!(s.kind, Kind::Mail));
                if nothing {
                    empty_card(ui, sh);
                }
                self.table(ui, sh, ctl);
                links_card(ui, sh, ctl);
                ui.add_space(4.0);
            });
    }

    // ----------------------------------------------------------------------------------
    // Summary tiles
    // ----------------------------------------------------------------------------------

    fn tiles(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &Controller, running: usize, total: usize) {
        let p = pal(ui);
        let sites = ctl.plan.sites.len();
        let https = ctl.plan.sites.iter().filter(|s| s.https).count();
        let php: Vec<String> = ctl.plan.pools.iter().map(|x| crate::catalog::major_minor(&x.version).to_string()).collect();
        let root = ctl.layout().root.display().to_string();
        let tiles: [(Icon, Color32, &str, String, String, &str); 4] = [
            (
                Icon::SERVER,
                if running == total && total > 0 { p.accent } else { p.info },
                "Running",
                format!("{running} of {total}"),
                if total == 0 {
                    "Nothing installed yet".into()
                } else if running == total {
                    "Everything is running".into()
                } else if running == 0 {
                    "All stopped".into()
                } else {
                    format!("{} stopped", total - running)
                },
                "",
            ),
            (
                Icon::GLOBE,
                p.info,
                "Sites",
                sites.to_string(),
                if sites == 0 { "Add a folder to start".into() } else { format!("{https} with HTTPS") },
                "sites",
            ),
            (
                Icon::CODE,
                p.udp,
                "PHP versions",
                php.len().to_string(),
                if php.is_empty() { "None installed".into() } else { php.join(", ") },
                "php",
            ),
            (Icon::FOLDER, p.warn, "Stack folder", root.clone(), "Open in File Explorer".into(), "folder"),
        ];
        let gap = 12.0;
        let w = ((ui.available_width() - gap * 3.0) / 4.0).floor();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (icon, color, caption, value, sub, target) in tiles {
                let sense = if target.is_empty() { Sense::hover() } else { Sense::click() };
                let (rect, resp) = ui.allocate_exact_size(vec2(w, TILE_H), sense);
                let hovered = resp.hovered() && !target.is_empty();
                ui.painter().rect(
                    rect,
                    CornerRadius::same(12),
                    if hovered { p.hover } else { p.card },
                    Stroke::new(1.0_f32, p.border),
                    StrokeKind::Inside,
                );
                let inner = rect.shrink2(vec2(16.0, 12.0));
                let icon_rect = Rect::from_min_size(inner.min, vec2(28.0, 28.0));
                ui.painter().circle_filled(icon_rect.center(), 14.0, color.gamma_multiply(0.15));
                ui.painter().text(icon_rect.center(), Align2::CENTER_CENTER, icon.glyph(), regular(13.0), color);
                let text_left = icon_rect.right() + 10.0;
                let cap = Rect::from_min_max(pos2(text_left, inner.top()), pos2(inner.right(), inner.top() + 16.0));
                widgets::text_in(ui, cap, caption, regular(12.5), p.muted);
                let big = target == "folder";
                let val = Rect::from_min_max(pos2(text_left, cap.bottom() + 2.0), pos2(inner.right(), cap.bottom() + 28.0));
                let cut = widgets::text_in(ui, val, &value, if big { semibold(14.5) } else { semibold(21.0) }, p.text);
                let subr = Rect::from_min_max(pos2(text_left, val.bottom() + 1.0), pos2(inner.right(), inner.bottom()));
                widgets::text_in(ui, subr, &sub, regular(12.0), if hovered { p.accent } else { p.faint });
                let resp = if cut { resp.on_hover_text(&value) } else { resp };
                if resp.clicked() {
                    match target {
                        "folder" => open_folder(sh, &ctl.layout().root),
                        t => sh.go(t),
                    }
                }
            }
        });
    }

    // ----------------------------------------------------------------------------------
    // Problems
    // ----------------------------------------------------------------------------------

    fn problems(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        if ctl.problems.is_empty() {
            return;
        }
        let p = pal(ui);
        enum Act {
            Fix(String, PortField, u16),
            Retry(String),
            Log(String),
            Dismiss(String),
            Go(&'static str),
        }
        let mut act = None;
        for prob in ctl.problems.clone() {
            let label = ctl.label(&prob.service);
            problem_frame(ui, p.danger, |ui| {
                match &prob.error {
                    StartError::PortBusy { port, pid, program } => {
                        heading(ui, Icon::PLUG, p.danger, &format!("{label} could not start: port {port} is taken"));
                        widgets::para(
                            ui,
                            &format!(
                                "{program} (PID {pid}) already uses port {port}. It is another program on this PC, \
                                 so ServeForge leaves it alone. Give {label} a different port instead."
                            ),
                        );
                        ui.add_space(4.0);
                        let key = (prob.service.clone(), *port);
                        let field = field_for(&sh.settings.ports, &prob.service, *port);
                        ui.horizontal(|ui| {
                            match (field, self.fixes.get(&key)) {
                                (Some((f, off)), Some(Some(v))) => {
                                    let text = if f == PortField::PhpBase {
                                        format!("Move PHP to ports from {v}")
                                    } else {
                                        format!("Use port {} instead", v.saturating_add(off))
                                    };
                                    if widgets::primary_button(ui, &text, true)
                                        .on_hover_text(format!("Saves the new port in Settings and starts {label} again."))
                                        .clicked()
                                    {
                                        act = Some(Act::Fix(prob.service.clone(), f, *v));
                                    }
                                }
                                (Some(_), None) => {
                                    if sh.screenshot {
                                        ui.label(RichText::new("Looking for a free port…").color(p.muted));
                                    } else {
                                        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                                        ui.label(RichText::new("Looking for a free port…").color(p.muted));
                                    }
                                }
                                _ => {
                                    ui.label(RichText::new("No free port was found nearby.").color(p.muted));
                                }
                            }
                            if widgets::ghost_button(ui, "Change ports in Settings").clicked() {
                                act = Some(Act::Go("settings:ports"));
                            }
                            if widgets::ghost_button(ui, "Dismiss").clicked() {
                                act = Some(Act::Dismiss(prob.service.clone()));
                            }
                        });
                    }
                    StartError::NotInstalled(msg) => {
                        heading(ui, Icon::PACKAGE, p.warn, &format!("{label} is not installed"));
                        widgets::para(ui, msg);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if widgets::primary_button(ui, "Open Components", true).clicked() {
                                act = Some(Act::Go("components"));
                            }
                            if widgets::ghost_button(ui, "Dismiss").clicked() {
                                act = Some(Act::Dismiss(prob.service.clone()));
                            }
                        });
                    }
                    StartError::Failed(msg) => {
                        heading(ui, Icon::ERROR, p.danger, &format!("{label} could not start"));
                        ui.add(egui::Label::new(RichText::new(msg).color(p.muted)).wrap().selectable(true));
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if widgets::primary_button(ui, &Icon::LOG.with("Show log"), true).clicked() {
                                act = Some(Act::Log(prob.service.clone()));
                            }
                            if widgets::ghost_button(ui, "Try again").clicked() {
                                act = Some(Act::Retry(prob.service.clone()));
                            }
                            if widgets::ghost_button(ui, "Dismiss").clicked() {
                                act = Some(Act::Dismiss(prob.service.clone()));
                            }
                        });
                    }
                }
            });
        }
        match act {
            Some(Act::Fix(id, field, v)) => self.apply_fix(sh, ctl, &id, field, v),
            Some(Act::Retry(id)) => {
                ctl.problems.retain(|x| x.service != id);
                ctl.start(&[id]);
            }
            Some(Act::Log(id)) => sh.go(format!("logs:{id}")),
            Some(Act::Dismiss(id)) => ctl.problems.retain(|x| x.service != id),
            Some(Act::Go(t)) => sh.go(t),
            None => {}
        }
    }

    /// Saves the free port, rebuilds the plan and starts the service again.
    /// Running services whose ports move with the same setting are restarted.
    fn apply_fix(&mut self, sh: &mut Shared, ctl: &mut Controller, id: &str, field: PortField, v: u16) {
        if sh.demo {
            sh.toast("The demo does not change ports.", false);
            return;
        }
        let old = sh.settings.ports.clone();
        let mut new = old.clone();
        field.set(&mut new, v);
        let affected: Vec<String> = ctl
            .services
            .iter()
            .filter(|s| s.id != id && ctl.is_running(&s.id))
            .filter(|s| ports_after(&s.id, &s.ports, &old, &new) != s.ports)
            .map(|s| s.id.clone())
            .collect();
        sh.settings.ports = new;
        sh.touch_settings();
        ctl.refresh_plan(&sh.settings);
        ctl.problems.retain(|x| x.service != id);
        self.fixes.retain(|k, _| k.0 != id);
        let label = ctl.label(id);
        let port = ctl.services.iter().find(|s| s.id == id).and_then(|s| s.ports.first().copied());
        ctl.start(&[id.to_string()]);
        if !affected.is_empty() {
            ctl.restart(&affected);
        }
        let what = match (field, port) {
            (PortField::PhpBase, _) => format!("PHP now uses ports from {v}."),
            (_, Some(_)) => format!("{} is now set to port {v}.", field.label()),
            _ => "The port was changed.".into(),
        };
        sh.toast(format!("{what} Starting {label} again."), false);
    }

    // ----------------------------------------------------------------------------------
    // Service list
    // ----------------------------------------------------------------------------------

    fn table(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        let q = sh.search.trim().to_lowercase();
        let mut list: Vec<&Service> = ctl.services.iter().filter(|s| matches(s, &q)).collect();
        list.sort_by_key(|s| match s.kind {
            Kind::Web { secondary: false, .. } => 0,
            Kind::Web { .. } => 1,
            Kind::Php(_) => 2,
            _ => 3,
        });
        let list: Vec<Service> = list.into_iter().cloned().collect();
        let now = crate::sys::now_unix();
        enum Act {
            Start(String),
            Stop(String),
            Restart(String),
            Log(String),
            Config(String),
        }
        let mut act = None;
        widgets::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                widgets::section(ui, "Services");
                ui.label(RichText::new(format!("{} in all", ctl.services.len())).color(p.faint));
            });
            ui.add_space(6.0);
            if list.is_empty() {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No service matches the search.").color(p.muted));
                });
                ui.add_space(10.0);
                return;
            }
            let hdr = widgets::table_header(ui);
            let cols = columns(hdr);
            for (i, title) in ["Service", "Ports", "Process IDs", "Memory", "CPU", "Running for"].iter().enumerate() {
                widgets::header_cell(ui, cols[i], title, None, false, (3..=4).contains(&i));
            }
            for s in &list {
                let st = ctl.status_of(&s.id);
                let busy = ctl.busy.get(&s.id).cloned();
                let failed = ctl.problems.iter().any(|x| x.service == s.id);
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                widgets::row_background(ui, rect, false, resp.hovered(), widgets::RowTint::None);
                let cols = columns(rect);
                let state = row_state(&st, busy.as_deref(), failed);
                paint_name(ui, cols[0], s, &state, self.edited.contains(&s.id));
                let dash = "—".to_string();
                let on = st.running;
                let ports_text = fmt_ports(&s.ports);
                widgets::text_in(ui, cols[1], if ports_text.is_empty() { "—" } else { &ports_text }, regular(13.5), p.text);
                let pids = if on && !st.pids.is_empty() { fmt_pids(&st.pids) } else { dash.clone() };
                widgets::text_in(ui, cols[2], &pids, regular(13.5), if on { p.text } else { p.faint });
                let mem = if on { fmt_bytes(st.memory) } else { dash.clone() };
                widgets::text_in_right(ui, cols[3], &mem, regular(13.5), if on { p.text } else { p.faint });
                let cpu = if on { format!("{:.1} %", st.cpu) } else { dash.clone() };
                widgets::text_in_right(ui, cols[4], &cpu, regular(13.5), if on { p.text } else { p.faint });
                let up = if on && st.since > 0 { crate::util::fmt_duration(now - st.since) } else { dash };
                widgets::text_in(ui, cols[5], &up, regular(13.5), if on { p.text } else { p.faint });
                if on && st.pids.len() > 2 {
                    ui.interact(cols[2], ui.id().with(("pids", &s.id)), Sense::hover())
                        .on_hover_text(st.pids.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(", "));
                }
                // Actions.
                let actions = Rect::from_min_max(pos2(rect.right() - ACTIONS_W, rect.top()), pos2(rect.right() - 6.0, rect.bottom()));
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(actions)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                );
                child.spacing_mut().item_spacing.x = 2.0;
                let has_conf = !matches!(s.kind, Kind::Mail);
                if has_conf {
                    if widgets::icon_button(&mut child, Icon::EDIT, "Open the configuration file").clicked() {
                        act = Some(Act::Config(s.id.clone()));
                    }
                } else {
                    // Keep the other buttons in line with the rows above.
                    child.scope(|ui| {
                        ui.set_invisible();
                        widgets::icon_button(ui, Icon::EDIT, "");
                    });
                }
                if widgets::icon_button(&mut child, Icon::LOG, "Show the log").clicked() {
                    act = Some(Act::Log(s.id.clone()));
                }
                let idle = busy.is_none();
                let r = child.add_enabled_ui(idle && on, |ui| widgets::icon_button(ui, Icon::RESTART, "Restart")).inner;
                if r.clicked() {
                    act = Some(Act::Restart(s.id.clone()));
                }
                child.add_space(4.0);
                if on {
                    if widgets::small_button_enabled(&mut child, "Stop", idle).clicked() {
                        act = Some(Act::Stop(s.id.clone()));
                    }
                } else if widgets::small_button_enabled(&mut child, "Start", idle).clicked() {
                    act = Some(Act::Start(s.id.clone()));
                }
            }
        });
        match act {
            Some(Act::Start(id)) => {
                ctl.problems.retain(|x| x.service != id);
                ctl.start(&[id]);
            }
            Some(Act::Stop(id)) => ctl.stop(&[id]),
            Some(Act::Restart(id)) => {
                if sh.demo {
                    sh.toast("The demo does not restart anything.", false);
                }
                ctl.restart(&[id]);
            }
            Some(Act::Log(id)) => sh.go(format!("logs:{id}")),
            Some(Act::Config(id)) => {
                if let Some(s) = ctl.services.iter().find(|s| s.id == id) {
                    open_config(sh, ctl, s);
                }
            }
            None => {}
        }
    }

    /// Modal dialogs; called every frame after the page. This page has none.
    pub fn dialogs(&mut self, _ctx: &egui::Context, _sh: &mut Shared, _ctl: &mut Controller) {}
}

// --------------------------------------------------------------------------------------
// Pieces
// --------------------------------------------------------------------------------------

/// The column rectangles of a row: name, ports, PIDs, memory, CPU, uptime.
fn columns(row: Rect) -> [Rect; 6] {
    let left = row.left() + 12.0;
    let room = (row.right() - ACTIONS_W - left).max(200.0);
    let weights = [0.31, 0.17, 0.15, 0.11, 0.09, 0.17];
    let mut x = left;
    let mut out = [Rect::NOTHING; 6];
    for (i, w) in weights.iter().enumerate() {
        let width = room * w;
        // A little air between the right-aligned numbers and the uptime.
        let pad = if i == 5 { 18.0 } else { 0.0 };
        out[i] = widgets::cell(row, x + pad, width - pad);
        x += width;
    }
    out
}

/// What the status dot and the second line say.
struct RowState {
    color: fn(&crate::ui::theme::Palette) -> Color32,
    text: String,
}

fn row_state(st: &Status, busy: Option<&str>, failed: bool) -> RowState {
    if let Some(b) = busy {
        return RowState { color: |p| p.info, text: format!("{b}…") };
    }
    if st.running && st.degraded {
        return RowState { color: |p| p.warn, text: "Running, but part of it stopped".into() };
    }
    if st.running && !st.healthy {
        return RowState { color: |p| p.warn, text: "Running, not answering yet".into() };
    }
    if st.running {
        return RowState { color: |p| p.accent, text: "Running".into() };
    }
    if failed {
        return RowState { color: |p| p.danger, text: "Could not start".into() };
    }
    RowState { color: |p| p.faint, text: "Stopped".into() }
}

fn paint_name(ui: &Ui, rect: Rect, s: &Service, state: &RowState, edited: bool) {
    let p = pal(ui);
    let color = (state.color)(&p);
    let dot = pos2(rect.left() + 6.0, rect.center().y - 8.0);
    if color == p.accent {
        ui.painter().circle_filled(dot, 7.0, color.gamma_multiply(0.22));
    }
    ui.painter().circle_filled(dot, 4.0, color);
    let x = rect.left() + 22.0;
    let top = Rect::from_min_max(pos2(x, rect.top() + 6.0), pos2(rect.right(), rect.center().y + 1.0));
    let bottom = Rect::from_min_max(pos2(x, rect.center().y + 1.0), pos2(rect.right(), rect.bottom() - 6.0));
    let name = widgets::elided(ui, &s.label, semibold(14.5), p.text, top.width());
    let name_w = name.size().x;
    ui.painter().galley(pos2(top.left(), top.center().y - name.size().y / 2.0), name, p.text);
    let mut vx = top.left() + name_w + 8.0;
    if !s.version.is_empty() && vx < top.right() - 20.0 {
        let ver = widgets::elided(ui, &s.version, regular(12.5), p.faint, top.right() - vx);
        let vw = ver.size().x;
        ui.painter().galley(pos2(vx, top.center().y - ver.size().y / 2.0 + 1.0), ver, p.faint);
        vx += vw + 8.0;
    }
    if edited && vx + 90.0 < top.right() {
        let r = Rect::from_min_max(pos2(vx, top.top()), pos2(top.right(), top.bottom()));
        widgets::paint_badge(ui, r, "Config edited", p.warn);
    }
    widgets::text_in(ui, bottom, &state.text, regular(12.0), if color == p.faint { p.muted } else { color });
}

fn fmt_pids(pids: &[u32]) -> String {
    let shown: Vec<String> = pids.iter().take(2).map(|p| p.to_string()).collect();
    if pids.len() > 2 {
        format!("{} +{}", shown.join(", "), pids.len() - 2)
    } else {
        shown.join(", ")
    }
}

fn matches(s: &Service, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let ports = s.ports.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(" ");
    format!("{} {} {} {}", s.label, s.id, s.version, ports).to_lowercase().contains(q)
}

/// "web servers and PHP, MariaDB and mail".
fn group_names(groups: &[String]) -> String {
    let names: Vec<&str> = groups
        .iter()
        .map(|g| match g.as_str() {
            "web" => "web servers and PHP",
            "mariadb" => "MariaDB",
            "mysql" => "MySQL",
            "postgres" => "PostgreSQL",
            "redis" => "Redis",
            "mail" => "the mail catcher",
            other => other,
        })
        .collect();
    match names.len() {
        0 => "nothing (choose services in Settings)".into(),
        1 => names[0].to_string(),
        n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// Looks for a free value for `field` so that every port of the service is free
/// and no other setting overlaps. Runs on a thread.
fn find_fix(ports: &Ports, field: PortField, id: &str, list: &[u16]) -> Option<u16> {
    let start = field.suggest_from(field.get(ports));
    let step = if field == PortField::PhpBase { 8 } else { 1 };
    let mut v = start as u32;
    let mut tries = 0;
    while v <= 65000 && tries < 4000 {
        tries += 1;
        let cand = v as u16;
        v += step;
        let mut new = ports.clone();
        field.set(&mut new, cand);
        let drafts: Vec<(PortField, Option<u16>)> = ports::ALL.iter().map(|f| (*f, Some(f.get(&new)))).collect();
        if ports::validate(&drafts).iter().any(|(_, i)| i.is_error()) {
            continue;
        }
        let mut needed = ports_after(id, list, ports, &new);
        needed.retain(|p| !list.contains(p));
        if field == PortField::Mysql {
            needed.extend([cand, cand.saturating_add(1)]);
        }
        if needed.iter().all(|p| crate::sys::port_free(*p)) {
            return Some(cand);
        }
    }
    None
}

fn problem_frame(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    let resp = egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin { left: 20, right: 16, top: 14, bottom: 14 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            add(ui)
        });
    let r = resp.response.rect;
    let bar = Rect::from_min_max(pos2(r.left() + 1.0, r.top() + 12.0), pos2(r.left() + 4.0, r.bottom() - 12.0));
    ui.painter().rect_filled(bar, CornerRadius::same(2), color);
}

fn heading(ui: &mut Ui, icon: Icon, color: Color32, text: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(icon.glyph()).size(15.0).color(color));
        ui.label(RichText::new(text).font(semibold(15.0)));
    });
}

fn vc_card(ui: &mut Ui, sh: &mut Shared) {
    let p = pal(ui);
    problem_frame(ui, p.warn, |ui| {
        heading(ui, Icon::WARNING, p.warn, "The Microsoft Visual C++ runtime is missing");
        widgets::para(
            ui,
            "Apache, PHP and the databases need it, and will not start without it. \
             Install the \"Visual C++ Redistributable, x64\" from Microsoft, then start the services again.",
        );
        ui.add_space(4.0);
        if widgets::primary_button(ui, &Icon::DOWNLOAD.with("Get it from Microsoft"), true)
            .on_hover_text(VC_URL)
            .clicked()
        {
            open_url(sh, VC_URL);
        }
    });
}

fn empty_card(ui: &mut Ui, sh: &mut Shared) {
    let p = pal(ui);
    widgets::card(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 32.0, p.accent.gamma_multiply(0.14));
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, Icon::PACKAGE.glyph(), regular(26.0), p.accent);
            ui.add_space(8.0);
            ui.label(RichText::new("Nothing installed yet").font(semibold(18.0)));
            ui.scope(|ui| {
                ui.set_max_width(520.0);
                ui.label(
                    RichText::new(
                        "Pick a web server, PHP and a database on the Components page. \
                         Each is a verified download and is ready in a minute. The mail catcher below is built in.",
                    )
                    .color(p.muted),
                );
            });
            ui.add_space(8.0);
            if widgets::primary_button(ui, &Icon::ADD.with("Choose components"), true).clicked() {
                sh.go("components");
            }
            ui.add_space(8.0);
        });
    });
}

fn links_card(ui: &mut Ui, sh: &mut Shared, ctl: &Controller) {
    let p = pal(ui);
    let ports = &sh.settings.ports;
    let web = match ctl.plan.primary {
        crate::settings::WebServer::Apache => ctl.plan.apache.is_some(),
        crate::settings::WebServer::Nginx => ctl.plan.nginx.is_some(),
    };
    let base = crate::sites::port_url("http", "localhost", ports.http, 80);
    let mut links: Vec<(Icon, &str, String)> = Vec::new();
    if web {
        links.push((Icon::GLOBE, "localhost", base.clone()));
        if ctl.plan.phpmyadmin.is_some() {
            links.push((Icon::DATABASE, "phpMyAdmin", format!("{base}phpmyadmin/")));
        }
        if ctl.plan.adminer.is_some() {
            links.push((Icon::DATABASE, "Adminer", format!("{base}adminer/")));
        }
    }
    links.push((Icon::MAIL, "Mail viewer", crate::sites::port_url("http", "127.0.0.1", ports.mail_web, 80)));
    let mut clicked: Option<String> = None;
    let mut www = false;
    widgets::card(ui, |ui| {
        ui.horizontal(|ui| {
            widgets::section(ui, "Open");
            ui.label(RichText::new("Opens in your browser or File Explorer.").color(p.faint));
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for (icon, label, url) in &links {
                if widgets::ghost_button(ui, &icon.with(label)).on_hover_text(url).clicked() {
                    clicked = Some(url.clone());
                }
            }
            www = widgets::ghost_button(ui, &Icon::FOLDER.with("www folder"))
                .on_hover_text(ctl.layout().www.display().to_string())
                .clicked();
        });
    });
    if let Some(url) = clicked {
        open_url(sh, &url);
    }
    if www {
        open_folder(sh, &ctl.layout().www);
    }
}

fn open_url(sh: &mut Shared, url: &str) {
    if sh.demo {
        sh.toast(format!("The demo does not open anything ({url})."), false);
        return;
    }
    if let Err(e) = crate::sys::open_url(url) {
        sh.toast(e, true);
    }
}

fn open_folder(sh: &mut Shared, path: &std::path::Path) {
    if sh.demo {
        sh.toast("The demo does not open folders.", false);
        return;
    }
    if let Err(e) = crate::sys::open_folder(path) {
        sh.toast(e, true);
    }
}

fn open_config(sh: &mut Shared, ctl: &Controller, s: &Service) {
    if sh.demo {
        sh.toast("The demo does not open files.", false);
        return;
    }
    let Some(path) = svc::config_file(ctl.layout(), s) else { return };
    if !path.exists() {
        sh.toast(format!("{} has no configuration file yet. It is written when the service first starts.", s.label), false);
        return;
    }
    if let Err(e) = crate::sys::open_in_editor(&sh.settings.editor, &path) {
        sh.toast(e, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_names_read_well() {
        assert_eq!(group_names(&["web".into(), "mariadb".into(), "mail".into()]), "web servers and PHP, MariaDB and the mail catcher");
        assert_eq!(group_names(&["redis".into()]), "Redis");
        assert!(group_names(&[]).starts_with("nothing"));
    }

    #[test]
    fn pids_are_short() {
        assert_eq!(fmt_pids(&[1, 2]), "1, 2");
        assert_eq!(fmt_pids(&[1, 2, 3, 4, 5]), "1, 2 +3");
    }

    #[test]
    fn states_follow_status() {
        let mut st = Status::default();
        assert_eq!(row_state(&st, None, false).text, "Stopped");
        assert_eq!(row_state(&st, None, true).text, "Could not start");
        assert_eq!(row_state(&st, Some("Starting"), true).text, "Starting…");
        st.running = true;
        assert_eq!(row_state(&st, None, false).text, "Running, not answering yet");
        st.healthy = true;
        assert_eq!(row_state(&st, None, false).text, "Running");
        st.degraded = true;
        assert_eq!(row_state(&st, None, false).text, "Running, but part of it stopped");
    }
}
