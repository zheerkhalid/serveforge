//! The Sites page: every folder in the projects folder is a site with its own
//! address. Cards show how each site is served; dialogs create, edit and
//! remove sites.

mod edit;
mod new_site;
mod remove;

use crate::settings::DomainMode;
use crate::sites::port_url;
use crate::stack::PlannedSite;
use crate::ui::control::{Controller, Event};
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, regular, semibold, Icon, Palette};
use crate::ui::widgets;
use eframe::egui::{self, vec2, Color32, CornerRadius, Frame, Margin, RichText, Sense, Stroke, Ui};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct SitesPage {
    new: Option<new_site::NewSite>,
    edit: Option<edit::EditSite>,
    remove: Option<remove::RemoveSite>,
    /// `.test` names found in the Windows hosts file (read on a thread).
    hosts_task: Option<Task<Option<Vec<String>>>>,
    hosts_names: Option<Vec<String>>,
    hosts_checked: Option<Instant>,
    lan_task: Option<Task<Vec<Ipv4Addr>>>,
    lan: Vec<Ipv4Addr>,
}

/// What a click on a card asks for; handled after the cards are drawn.
enum Action {
    Open(String),
    Folder(PathBuf),
    Editor(PathBuf),
    Terminal(usize),
    StartApp(usize),
    Edit(usize),
    Remove(usize),
}

impl SitesPage {
    pub fn new(sh: &Shared) -> Self {
        SitesPage {
            new: None,
            edit: None,
            remove: None,
            hosts_task: None,
            hosts_names: None,
            hosts_checked: None,
            lan_task: None,
            lan: if sh.demo { vec![Ipv4Addr::new(192, 168, 1, 24)] } else { Vec::new() },
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        self.poll(ui.ctx(), sh, ctl);
        if let Some(focus) = sh.take_focus() {
            if focus == "new" {
                self.open_new(sh, ctl);
            } else if let Some(i) = ctl.plan.sites.iter().position(|s| s.site.name == focus) {
                self.open_edit(sh, ctl, i);
            }
        }
        let p = pal(ui);
        let www = ctl.layout().www.clone();
        let mut new = false;
        let mut open_www = false;
        widgets::page_header(ui, "Sites", "Every folder in your projects folder is a site with its own address.", |ui| {
            new = widgets::primary_button(ui, &Icon::ADD.with("New site"), true).clicked();
            open_www = widgets::ghost_button(ui, &Icon::FOLDER_OPEN.with("Projects folder")).clicked();
        });
        if new {
            self.open_new(sh, ctl);
        }
        if open_www {
            if sh.demo {
                sh.toast("The demo does not open folders.", false);
            } else {
                let _ = std::fs::create_dir_all(&www);
                if let Err(e) = crate::sys::open_folder(&www) {
                    sh.toast(e, true);
                }
            }
        }

        // One line about where the sites live and how names work.
        let tld = sh.settings.domain_mode.tld();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(Icon::FOLDER.glyph()).color(p.faint));
            ui.label(RichText::new(www.to_string_lossy()).color(p.muted));
            ui.label(RichText::new("·").color(p.faint));
            let names = match sh.settings.domain_mode {
                DomainMode::Localhost => format!("Addresses end in .{tld} and work in every browser without setup."),
                DomainMode::Test => format!("Addresses end in .{tld} and need entries in the Windows hosts file."),
            };
            ui.label(RichText::new(names).color(p.muted));
        });
        ui.add_space(10.0);
        self.banners(ui, sh, ctl);

        let q = sh.search.trim().to_lowercase();
        let shown: Vec<usize> =
            ctl.plan.sites.iter().enumerate().filter(|(_, s)| q.is_empty() || matches(ctl, s, &q)).map(|(i, _)| i).collect();

        if ctl.plan.sites.is_empty() {
            widgets::empty_state(
                ui,
                Icon::GLOBE,
                p.accent,
                "No sites yet",
                &format!(
                    "Create one with New site, or make a folder in {} and it appears here with the address name.{tld}.",
                    www.display()
                ),
            );
            ui.vertical_centered(|ui| {
                if widgets::primary_button(ui, &Icon::ADD.with("New site"), true).clicked() {
                    self.open_new(sh, ctl);
                }
            });
            return;
        }
        if shown.is_empty() {
            widgets::empty_state(
                ui,
                Icon::SEARCH,
                p.muted,
                "No site matches the search",
                &format!("Nothing matches \"{}\". Press Esc to clear the search.", sh.search.trim()),
            );
            return;
        }

        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let gap = 14.0;
            let width = ui.available_width();
            let cols = if width >= 860.0 { 2 } else { 1 };
            let card_w = ((width - gap * (cols as f32 - 1.0)) / cols as f32).floor();
            for row in shown.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &i in row {
                        if let Some(a) = self.card(ui, sh, ctl, i, card_w) {
                            action = Some(a);
                        }
                    }
                });
                ui.add_space(gap);
            }
        });
        if let Some(a) = action {
            self.act(ui.ctx(), sh, ctl, a);
        }
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        if let Some(d) = &mut self.new {
            if !d.show(ctx, sh, ctl) {
                self.new = None;
            }
        }
        if let Some(d) = &mut self.edit {
            if !d.show(ctx, sh, ctl, &self.lan) {
                self.edit = None;
            }
        }
        if let Some(d) = &mut self.remove {
            if !d.show(ctx, sh, ctl) {
                self.remove = None;
            }
        }
    }

    fn poll(&mut self, ctx: &egui::Context, sh: &Shared, ctl: &Controller) {
        if sh.demo {
            return;
        }
        if let Some(addrs) = task::poll(&mut self.lan_task) {
            self.lan = addrs;
        }
        if self.lan.is_empty() && self.lan_task.is_none() && ctl.plan.sites.iter().any(|s| s.site.options.share_port.is_some()) {
            self.lan_task = Some(Task::spawn(ctx, crate::sys::lan_addresses));
        }
        if let Some(names) = task::poll(&mut self.hosts_task) {
            self.hosts_names = names;
        }
        if sh.settings.domain_mode == DomainMode::Test {
            let due = self.hosts_checked.map(|t| t.elapsed() > Duration::from_secs(15)).unwrap_or(true);
            if due && self.hosts_task.is_none() {
                self.hosts_checked = Some(Instant::now());
                self.hosts_task = Some(Task::spawn(ctx, || {
                    crate::hosts::read_text(&crate::hosts::system_hosts_path()).ok().map(|t| crate::hosts::managed_names(&t))
                }));
            }
        }
    }

    /// Notes above the cards: missing hosts entries, an untrusted local CA.
    fn banners(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &Controller) {
        let p = pal(ui);
        if sh.settings.domain_mode == DomainMode::Test && !sh.demo {
            if let Some(names) = &self.hosts_names {
                let missing: Vec<String> =
                    ctl.plan.sites.iter().map(|s| s.domain.clone()).filter(|d| !names.iter().any(|n| n.eq_ignore_ascii_case(d))).collect();
                if !missing.is_empty() {
                    let list = if missing.len() > 4 {
                        format!("{} and {} more", missing[..4].join(", "), missing.len() - 4)
                    } else {
                        missing.join(", ")
                    };
                    if banner(
                        ui,
                        Icon::WARNING,
                        p.warn,
                        "Some .test names are not in the hosts file yet",
                        &format!("Browsers cannot find {list} until they are added. ServeForge adds them from Settings (Windows asks for permission once)."),
                        "Open Settings",
                    ) {
                        sh.go("settings:domains");
                    }
                    ui.add_space(10.0);
                }
            }
        }
        if !sh.settings.ca_trusted && ctl.plan.sites.iter().any(|s| s.site.options.https) {
            if banner(
                ui,
                Icon::LOCK,
                p.info,
                "Browsers warn about the HTTPS sites for now",
                "Their certificates come from ServeForge's local certificate authority, which Windows does not trust yet. Trust it once in Settings and the warnings go away.",
                "HTTPS settings",
            ) {
                sh.go("settings:https");
            }
            ui.add_space(10.0);
        }
    }

    fn card(&self, ui: &mut Ui, sh: &Shared, ctl: &Controller, i: usize, width: f32) -> Option<Action> {
        let p = pal(ui);
        let s = &ctl.plan.sites[i];
        let url = site_url(sh, s);
        let mut action = None;
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(width - 34.0);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    // Name, address and kind.
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                        widgets::program_icon(ui, rect, &s.site.name, None);
                        ui.add_space(4.0);
                        let right_w = 120.0;
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.set_width((ui.available_width() - right_w).max(80.0));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.add(egui::Label::new(RichText::new(&s.domain).font(semibold(16.0))).truncate());
                                if s.https {
                                    ui.label(RichText::new(Icon::LOCK.glyph()).size(13.0).color(p.accent))
                                        .on_hover_text("HTTPS with a certificate from ServeForge's local authority");
                                }
                            });
                            let link = ui
                                .add(egui::Label::new(RichText::new(&url).color(p.accent).size(13.5)).truncate().sense(Sense::click()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Open in the browser");
                            if link.clicked() {
                                action = Some(Action::Open(url.clone()));
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                            let (label, color) = kind_badge(&p, &s.site.options.kind, s.site.options.proxy_port.is_some());
                            widgets::badge(ui, label, color);
                        });
                    });
                    ui.add_space(2.0);
                    // How it is served.
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        fact(ui, &p, Icon::CODE, &runtime_text(ctl, s), p.text);
                        fact(ui, &p, Icon::SERVER, s.server.label(), p.text);
                        if s.https {
                            fact(ui, &p, Icon::LOCK, "HTTPS", p.accent);
                        } else if s.site.options.https {
                            fact(ui, &p, Icon::WARNING, "HTTPS needs a certificate", p.warn)
                                .on_hover_text("Open Edit and save to make the certificate.");
                        } else {
                            fact(ui, &p, Icon::GLOBE, "HTTP", p.muted);
                        }
                        if let Some(port) = s.site.options.share_port {
                            let text = match self.lan.first() {
                                Some(ip) => format!("On the network: {ip}:{port}"),
                                None => format!("On the network: port {port}"),
                            };
                            fact(ui, &p, Icon::NETWORK, &text, p.info);
                        }
                        if !s.site.options.aliases.is_empty() {
                            fact(ui, &p, Icon::LINK, &format!("+{} alias", s.site.options.aliases.len()), p.muted)
                                .on_hover_text(s.site.options.aliases.join("\n"));
                        }
                    });
                    let root = if s.site.options.proxy_port.is_some() { s.site.folder.clone() } else { s.docroot.clone() };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new(Icon::FOLDER.glyph()).size(12.0).color(p.faint));
                        ui.add(egui::Label::new(RichText::new(root.to_string_lossy()).size(12.5).color(p.muted)).truncate()).on_hover_text(
                            if s.site.options.proxy_port.is_some() {
                                "The app's folder"
                            } else {
                                "The document root (the folder the web server serves)"
                            },
                        );
                    });
                    ui.add_space(4.0);
                    widgets::divider(ui);
                    ui.add_space(4.0);
                    // Actions.
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if widgets::small_button(ui, &Icon::GLOBE.with("Open")).clicked() {
                            action = Some(Action::Open(url.clone()));
                        }
                        if s.site.options.proxy_port.is_some()
                            && widgets::small_button(ui, &Icon::PLAY.with("Start app"))
                                .on_hover_text(format!("Opens a terminal in the folder that runs \"{}\"", app_command(&s.site.options)))
                                .clicked()
                        {
                            action = Some(Action::StartApp(i));
                        }
                        if widgets::icon_button(ui, Icon::FOLDER_OPEN, "Open the folder").clicked() {
                            action = Some(Action::Folder(s.site.folder.clone()));
                        }
                        if widgets::icon_button(ui, Icon::CODE, "Open the folder in your code editor").clicked() {
                            action = Some(Action::Editor(s.site.folder.clone()));
                        }
                        if widgets::icon_button(ui, Icon::TERMINAL, "Terminal here, with the stack's PHP, Composer and Node on PATH")
                            .clicked()
                        {
                            action = Some(Action::Terminal(i));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if widgets::icon_button(ui, Icon::DELETE, "Remove…").clicked() {
                                action = Some(Action::Remove(i));
                            }
                            if widgets::small_button(ui, &Icon::EDIT.with("Edit")).clicked() {
                                action = Some(Action::Edit(i));
                            }
                        });
                    });
                })
            });
        action
    }

    fn act(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller, a: Action) {
        let demo_note = |sh: &mut Shared, what: &str| sh.toast(format!("The demo does not {what}."), false);
        match a {
            Action::Edit(i) => self.open_edit(sh, ctl, i),
            Action::Remove(i) => {
                let site = ctl.plan.sites[i].site.clone();
                self.remove = Some(remove::RemoveSite::new(site));
            }
            Action::Open(url) => {
                if sh.demo {
                    demo_note(sh, "open sites");
                } else if let Err(e) = crate::sys::open_url(&url) {
                    sh.toast(e, true);
                }
            }
            Action::Folder(dir) => {
                if sh.demo {
                    demo_note(sh, "open folders");
                } else if let Err(e) = crate::sys::open_folder(&dir) {
                    sh.toast(e, true);
                }
            }
            Action::Editor(dir) => {
                if sh.demo {
                    demo_note(sh, "start programs");
                } else {
                    let editor = sh.settings.editor.clone();
                    let tx = ctl.sender();
                    let wake = ctx.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = open_editor(&editor, &dir) {
                            let _ = tx.send(Event::Note(e, true));
                            wake.request_repaint();
                        }
                    });
                }
            }
            Action::Terminal(i) | Action::StartApp(i) => {
                if sh.demo {
                    demo_note(sh, "open terminals");
                    return;
                }
                let s = &ctl.plan.sites[i];
                let run = matches!(a, Action::StartApp(_)).then(|| app_command(&s.site.options));
                let php = s.php.as_ref().and_then(|n| ctl.plan.pool(n)).map(|p| (p.version.clone(), p.dir.clone()));
                let dir = s.site.folder.clone();
                let layout = ctl.layout().clone();
                let settings = sh.settings.clone();
                let tx = ctl.sender();
                let wake = ctx.clone();
                std::thread::spawn(move || {
                    let php_ref = php.as_ref().map(|(v, d)| (v.as_str(), d.as_path()));
                    if let Err(e) = crate::env::open_terminal(&layout, &settings, crate::env::Terminal::Cmd, &dir, php_ref, run.as_deref())
                    {
                        let _ = tx.send(Event::Note(e, true));
                        wake.request_repaint();
                    }
                });
            }
        }
    }

    /// Opens a dialog by name, for `--demo --view sites-new` (screenshots and review).
    pub fn open_view(&mut self, sh: &Shared, sub: &str) {
        if sub == "new" {
            self.new = Some(new_site::NewSite::new(sh));
        }
    }

    fn open_new(&mut self, sh: &Shared, _ctl: &Controller) {
        if self.new.is_none() {
            self.new = Some(new_site::NewSite::new(sh));
        }
    }

    fn open_edit(&mut self, sh: &Shared, ctl: &Controller, i: usize) {
        let s = &ctl.plan.sites[i];
        self.edit = Some(edit::EditSite::new(sh, &s.site));
    }
}

/// The search: name, address, kind, PHP version, folder.
fn matches(ctl: &Controller, s: &PlannedSite, q: &str) -> bool {
    let kind = crate::scaffold::kind_label(&s.site.options.kind).to_lowercase();
    s.domain.to_lowercase().contains(q)
        || kind.contains(q)
        || runtime_text(ctl, s).to_lowercase().contains(q)
        || s.server.label().to_lowercase().contains(q)
        || s.site.folder.to_string_lossy().to_lowercase().contains(q)
}

/// The address a site answers on (HTTPS only when its certificate exists).
pub(crate) fn site_url(sh: &Shared, s: &PlannedSite) -> String {
    let ports = &sh.settings.ports;
    if s.https {
        port_url("https", &s.domain, ports.https, 443)
    } else {
        port_url("http", &s.domain, ports.http, 80)
    }
}

/// "PHP 8.4.28", "Node app on port 5173", "Static" ...
fn runtime_text(ctl: &Controller, s: &PlannedSite) -> String {
    let o = &s.site.options;
    if let Some(port) = o.proxy_port {
        return if o.kind == "node" || o.kind.is_empty() { format!("Node app on port {port}") } else { format!("App on port {port}") };
    }
    if o.kind == "static" {
        return "Static".into();
    }
    match s.php.as_ref().and_then(|n| ctl.plan.pool(n)) {
        Some(pool) => format!("PHP {}", pool.version),
        None => "No PHP installed".into(),
    }
}

fn app_command(o: &crate::sites::SiteOptions) -> String {
    if o.app_command.trim().is_empty() {
        "npm start".into()
    } else {
        o.app_command.trim().to_string()
    }
}

fn kind_badge(p: &Palette, kind: &str, proxy: bool) -> (&'static str, Color32) {
    let label = if kind.is_empty() && proxy { "App" } else { crate::scaffold::kind_label(kind) };
    let color = match kind {
        "laravel" => p.danger,
        "wordpress" => p.info,
        "symfony" | "codeigniter" => p.warn,
        "node" => p.accent,
        "static" => p.udp,
        _ => p.muted,
    };
    (label, color)
}

/// A small icon + text pill on a card.
fn fact(ui: &mut Ui, p: &Palette, icon: Icon, text: &str, color: Color32) -> egui::Response {
    Frame::new()
        .fill(p.hover)
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon.glyph()).font(regular(11.5)).color(if color == p.text { p.muted } else { color }));
                ui.label(RichText::new(text).size(12.5).color(color));
            });
        })
        .response
}

/// A note with one button on the right. Returns true when the button was clicked.
fn banner(ui: &mut Ui, icon: Icon, color: Color32, title: &str, text: &str, button: &str) -> bool {
    let p = pal(ui);
    let mut clicked = false;
    Frame::new()
        .fill(color.gamma_multiply(if p.dark { 0.10 } else { 0.07 }))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(RichText::new(icon.glyph()).font(regular(18.0)).color(color));
                let text_w = (ui.available_width() - 170.0).max(200.0);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(title).font(semibold(14.0)));
                    ui.add(egui::Label::new(RichText::new(text).size(13.0).color(p.muted)).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    clicked = widgets::ghost_button(ui, button).clicked();
                });
            });
        });
    clicked
}

/// Opens a folder in the code editor from the settings, or VS Code when none
/// is chosen. Runs on a helper thread.
fn open_editor(editor: &str, dir: &Path) -> Result<(), String> {
    let editor = editor.trim();
    if !editor.is_empty() {
        return crate::sys::open_in_editor(editor, dir);
    }
    if let Some(code) = crate::env::find_on_path(&["code.cmd", "code.exe", "cursor.cmd", "codium.cmd"]) {
        return crate::sys::hidden_command(&code)
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Could not start {}: {e}", code.display()));
    }
    Err("No code editor was found. Choose yours in Settings, under Editor.".into())
}
