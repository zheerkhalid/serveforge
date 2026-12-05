//! The "New site" dialog: name, type, PHP version, web server, HTTPS; then
//! the quick-create runs on a thread and shows its progress.

use crate::catalog::major_minor;
use crate::scaffold::{self, Kind};
use crate::settings::WebServer;
use crate::sites::{port_url, Site};
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{self, pos2, vec2, Align2, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::sync::{Arc, Mutex};

pub(super) struct NewSite {
    name: String,
    kind: Kind,
    /// "" = the default PHP, otherwise "8.3".
    php: String,
    server: Option<WebServer>,
    https: bool,
    task: Option<Task<Result<Site, String>>>,
    lines: Arc<Mutex<Vec<String>>>,
    outcome: Option<Result<Site, String>>,
    focus_name: bool,
    /// Stops the running quick-create (Composer, WP-CLI, downloads).
    cancel: scaffold::Cancel,
}

impl NewSite {
    pub(super) fn new(sh: &Shared) -> NewSite {
        NewSite {
            name: String::new(),
            kind: Kind::Php,
            php: String::new(),
            server: None,
            https: sh.settings.https_default,
            task: None,
            lines: Arc::new(Mutex::new(Vec::new())),
            outcome: None,
            focus_name: true,
            cancel: scaffold::Cancel::default(),
        }
    }

    /// The problem with the name, if any.
    fn name_error(&self, ctl: &Controller) -> Option<String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Some(String::new());
        }
        if let Err(e) = crate::sites::valid_new_name(name) {
            return Some(e);
        }
        if ctl.plan.sites.iter().any(|s| s.site.name == name) {
            return Some(format!("A site named \"{name}\" already exists."));
        }
        None
    }

    /// Shows the dialog. Returns false when it should close.
    pub(super) fn show(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) -> bool {
        if let Some(r) = task::poll(&mut self.task) {
            if let Ok(site) = &r {
                ctl.apply_changes(&sh.settings);
                sh.toast(format!("{} is ready.", site.name), false);
            }
            self.outcome = Some(r);
        }
        let running = self.task.is_some();
        let mut keep = true;
        let dismissed = widgets::modal(ctx, "sites-new", 640.0, |ui| {
            if running {
                self.running_ui(ui);
            } else if self.outcome.is_some() {
                keep = self.outcome_ui(ui, sh, ctl);
            } else {
                keep = self.form_ui(ui, sh, ctl);
            }
        });
        if dismissed && !running {
            keep = false;
        }
        keep
    }

    fn form_ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) -> bool {
        let p = pal(ui);
        let mut keep = true;
        widgets::modal_title(ui, "New site");
        widgets::para(ui, &format!("A folder is made in {} and the site gets its own address.", ctl.layout().www.display()));
        ui.add_space(12.0);

        let error = self.name_error(ctl);
        let missing: Vec<&str> = self.kind.needs().iter().copied().filter(|id| ctl.installed(id).is_empty()).collect();
        let max_h = (ui.ctx().screen_rect().height() - 250.0).max(200.0);
        egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            // Name and the resulting address.
            ui.label(RichText::new("Name").font(semibold(13.5)));
            let r = widgets::text_box(ui, &mut self.name, 300.0, "my-site");
            if self.focus_name {
                r.request_focus();
                self.focus_name = false;
            }
            let ports = &sh.settings.ports;
            let domain =
                format!("{}.{}", if self.name.trim().is_empty() { "name" } else { self.name.trim() }, sh.settings.domain_mode.tld());
            let url = if self.https { port_url("https", &domain, ports.https, 443) } else { port_url("http", &domain, ports.http, 80) };
            match &error {
                Some(e) if !e.is_empty() => {
                    ui.label(RichText::new(Icon::ERROR.with(e)).size(13.0).color(p.danger));
                }
                _ => {
                    ui.label(RichText::new(Icon::GLOBE.with(&url)).size(13.0).color(if error.is_none() { p.accent } else { p.faint }));
                }
            }
            ui.add_space(10.0);

            // Type.
            ui.label(RichText::new("Type").font(semibold(13.5)));
            ui.add_space(2.0);
            let gap = 10.0;
            let tile_w = ((ui.available_width() - gap) / 2.0).floor();
            for pair in Kind::ALL.chunks(2) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for k in pair {
                        if kind_tile(ui, *k, *k == self.kind, tile_w).clicked() {
                            self.kind = *k;
                        }
                    }
                });
                ui.add_space(6.0);
            }
            ui.add_space(4.0);

            // Options.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                if self.kind.uses_php() {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("PHP version").font(semibold(13.5)));
                        php_combo(ui, "sites-new-php", &mut self.php, sh, ctl);
                    });
                }
                ui.vertical(|ui| {
                    ui.label(RichText::new("Web server").font(semibold(13.5)));
                    server_choice(ui, &mut self.server, sh.settings.web_server);
                });
                ui.vertical(|ui| {
                    ui.label(RichText::new("Security").font(semibold(13.5)));
                    ui.add_space(3.0);
                    widgets::checkbox(ui, &mut self.https, "HTTPS");
                });
            });
            if self.https && !sh.settings.ca_trusted {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Browsers warn about HTTPS until you trust ServeForge's local certificate authority.")
                            .size(12.5)
                            .color(p.muted),
                    );
                    if ui.link(RichText::new("HTTPS settings").size(12.5)).clicked() {
                        sh.go("settings:https");
                        keep = false;
                    }
                });
            }

            // Missing components, with one-click installs.
            if !missing.is_empty() {
                ui.add_space(10.0);
                missing_ui(ui, sh, ctl, self.kind, &missing);
            }
        });

        ui.add_space(16.0);
        let can = error.is_none() && missing.is_empty();
        let mut create = false;
        widgets::button_row(ui, |ui| {
            create = widgets::primary_button(ui, "Create site", can).clicked();
            if widgets::ghost_button(ui, "Cancel").clicked() {
                keep = false;
            }
        });
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (create || (enter && can)) && can {
            self.start(ui.ctx(), sh, ctl);
        }
        keep
    }

    fn start(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &Controller) {
        if sh.demo {
            sh.toast("The demo does not create sites.", false);
            return;
        }
        let layout = ctl.layout().clone();
        let settings = sh.settings.clone();
        let name = self.name.trim().to_string();
        let kind = self.kind;
        self.cancel = scaffold::Cancel::default();
        let opts = scaffold::Options { php: self.php.clone(), server: self.server, https: self.https, cancel: self.cancel.clone() };
        if let Ok(mut l) = self.lines.lock() {
            l.clear();
        }
        let lines = self.lines.clone();
        let wake = ctx.clone();
        self.task = Some(Task::spawn(ctx, move || {
            scaffold::create(&layout, &settings, &name, kind, &opts, |line| {
                if let Ok(mut l) = lines.lock() {
                    l.push(line);
                    let n = l.len();
                    if n > 400 {
                        l.drain(..n - 400);
                    }
                }
                wake.request_repaint();
            })
        }));
    }

    fn running_ui(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(20.0).color(p.accent));
            ui.add_space(4.0);
            widgets::modal_title(ui, &format!("Creating {}", self.name.trim()));
        });
        widgets::para(
            ui,
            match self.kind {
                Kind::Laravel | Kind::Symfony | Kind::CodeIgniter => {
                    "Composer downloads the project and its packages. The first time can take a few minutes."
                }
                Kind::WordPress => "WordPress is downloaded and checked, then set up.",
                _ => "Writing the files.",
            },
        );
        ui.add_space(10.0);
        log_box(ui, &self.lines);
        ui.add_space(14.0);
        widgets::button_row(ui, |ui| {
            if self.cancel.is_cancelled() {
                ui.label(RichText::new("Stopping and removing what was made...").color(pal(ui).muted));
            } else if widgets::ghost_button(ui, "Cancel").clicked() {
                self.cancel.cancel();
            }
        });
    }

    fn outcome_ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) -> bool {
        let p = pal(ui);
        let mut keep = true;
        let outcome = self.outcome.clone();
        match outcome {
            Some(Ok(site)) => {
                let url = site.url(sh.settings.domain_mode, sh.settings.ports.http, sh.settings.ports.https);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(Icon::DONE.glyph()).font(regular(22.0)).color(p.accent));
                    widgets::modal_title(ui, &format!("{} is ready", site.name));
                });
                widgets::para(ui, &format!("The site answers at {url} and its files are in {}.", site.folder.display()));
                if let Some(port) = site.options.proxy_port {
                    ui.add_space(6.0);
                    widgets::para(
                        ui,
                        &format!(
                            "Start the app with \"{}\" (Start app on its card); the web server passes the address to port {port}.",
                            site.options.app_command
                        ),
                    );
                }
                ui.add_space(10.0);
                log_box(ui, &self.lines);
                ui.add_space(14.0);
                widgets::button_row(ui, |ui| {
                    if widgets::primary_button(ui, &Icon::GLOBE.with("Open site"), true).clicked() {
                        if let Err(e) = crate::sys::open_url(&url) {
                            sh.toast(e, true);
                        }
                        keep = false;
                    }
                    if widgets::ghost_button(ui, &Icon::FOLDER_OPEN.with("Open folder")).clicked() {
                        if let Err(e) = crate::sys::open_folder(&site.folder) {
                            sh.toast(e, true);
                        }
                    }
                    if widgets::ghost_button(ui, "Close").clicked() {
                        keep = false;
                    }
                });
            }
            Some(Err(e)) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(Icon::ERROR.glyph()).font(regular(22.0)).color(p.danger));
                    widgets::modal_title(ui, "The site was not created");
                });
                ui.add(egui::Label::new(RichText::new(&e).color(p.text)).wrap());
                ui.add_space(4.0);
                widgets::para(ui, "Nothing was left behind in the projects folder.");
                ui.add_space(10.0);
                log_box(ui, &self.lines);
                ui.add_space(14.0);
                widgets::button_row(ui, |ui| {
                    if widgets::primary_button(ui, "Back", true).clicked() {
                        self.outcome = None;
                    }
                    if widgets::ghost_button(ui, "Close").clicked() {
                        keep = false;
                    }
                });
                let _ = ctl;
            }
            None => {}
        }
        keep
    }
}

/// One selectable type: name and a one-line description.
fn kind_tile(ui: &mut Ui, kind: Kind, selected: bool, width: f32) -> egui::Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 64.0), Sense::click());
    let fill = if selected {
        p.selected
    } else if resp.hovered() {
        p.hover
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(10),
        fill,
        Stroke::new(1.0_f32, if selected { p.accent } else { p.border }),
        StrokeKind::Inside,
    );
    ui.painter().text(pos2(rect.left() + 12.0, rect.top() + 10.0), Align2::LEFT_TOP, kind.label(), semibold(14.0), p.text);
    let desc = ui.painter().layout(kind.description().to_string(), regular(12.0), p.muted, rect.width() - 24.0);
    let desc_rect = Rect::from_min_size(pos2(rect.left() + 12.0, rect.top() + 30.0), desc.size());
    ui.painter().with_clip_rect(rect.shrink(2.0)).galley(desc_rect.min, desc, p.muted);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// PHP versions: "Default" plus every installed major.minor.
pub(super) fn php_combo(ui: &mut Ui, id: &str, value: &mut String, sh: &Shared, ctl: &Controller) {
    let installed = ctl.installed("php");
    let default = crate::stack::resolve_php(&installed, sh.settings.active_version("php"), "");
    let mut choices: Vec<(String, String)> = vec![(
        String::new(),
        match &default {
            Some(v) => format!("Default (PHP {v})"),
            None => "Default".into(),
        },
    )];
    for v in &installed {
        let mm = major_minor(v);
        if !choices.iter().any(|(c, _)| *c == mm) {
            choices.push((mm.clone(), format!("PHP {mm} ({v})")));
        }
    }
    // A value that is no longer installed stays visible so that it is not lost silently.
    if !value.is_empty() && !choices.iter().any(|(c, _)| c == value) {
        choices.push((value.clone(), format!("PHP {value} (not installed)")));
    }
    let shown = choices.iter().find(|(c, _)| c == value).map(|(_, l)| l.clone()).unwrap_or_default();
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(190.0).show_ui(ui, |ui| {
        for (c, l) in &choices {
            ui.selectable_value(value, c.clone(), l);
        }
    });
}

/// "Default (Apache)" or the other web server.
pub(super) fn server_choice(ui: &mut Ui, value: &mut Option<WebServer>, default: WebServer) {
    let other = match default {
        WebServer::Apache => WebServer::Nginx,
        WebServer::Nginx => WebServer::Apache,
    };
    let current = if *value == Some(other) { 1 } else { 0 };
    let first = format!("Default ({})", default.label());
    if let Some(i) = widgets::segmented(ui, &[first.as_str(), other.label()], current) {
        *value = if i == 1 { Some(other) } else { None };
    }
}

/// Components the type needs, each with an Install button (or its progress).
fn missing_ui(ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller, kind: Kind, missing: &[&str]) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.warn.gamma_multiply(if p.dark { 0.10 } else { 0.07 }))
        .stroke(Stroke::new(1.0_f32, p.warn.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(scaffold::missing_message(kind, missing)).color(p.text));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                for id in missing {
                    let Some(ver) = ctl.catalog.recommended(id).map(|v| v.version.clone()) else { continue };
                    let label = scaffold::component_label(id);
                    match ctl.install_progress(id, &ver) {
                        Some(pr) => {
                            let pct = (pr.done * 100).checked_div(pr.total).map(|v| format!(" {v}%")).unwrap_or_default();
                            ui.add(egui::Spinner::new().size(14.0).color(p.accent));
                            ui.label(RichText::new(format!("Installing {label} {ver}…{pct}")).size(13.0).color(p.muted));
                        }
                        None => {
                            if widgets::small_button(ui, &Icon::DOWNLOAD.with(&format!("Install {label} {ver}"))).clicked() {
                                if sh.demo {
                                    sh.toast("The demo does not download anything.", false);
                                } else {
                                    ctl.install(id, &ver);
                                }
                            }
                        }
                    }
                }
            });
        });
}

/// The progress lines in a small monospace box that follows the end.
pub(super) fn log_box(ui: &mut Ui, lines: &Arc<Mutex<Vec<String>>>) {
    let p = pal(ui);
    let text: Vec<String> = lines.lock().map(|l| l.clone()).unwrap_or_default();
    egui::Frame::new()
        .fill(if p.dark { p.bg } else { p.hover })
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .min_scrolled_height(180.0)
                .auto_shrink([false, true])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    if text.is_empty() {
                        ui.label(RichText::new("Starting…").monospace().size(12.0).color(p.faint));
                    }
                    for l in &text {
                        ui.add(egui::Label::new(RichText::new(l).monospace().size(12.0).color(p.muted)).wrap());
                    }
                });
        });
}
