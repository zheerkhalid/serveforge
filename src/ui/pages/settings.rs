//! The Settings page: one card per topic, with a list of the topics on the
//! left that scrolls to them.
//!
//! Most settings are saved the moment they change. Ports are the exception:
//! they are edited as a draft, checked, and saved with "Apply", because a
//! half-typed port must never reach the web server configuration.
//!
//! Anything that touches Windows (start at sign-in, the hosts file, the
//! certificate store, Windows services) runs only after the user asked for
//! it, says exactly what it does first, and does nothing real in the demo.

use super::services::ports::{self, Issue, PortField};
use crate::certs;
use crate::settings::{DomainMode, Ports, ThemeChoice, WebServer};
use crate::startup::{self, FakeRunKey, RegistryRunKey, RunKey};
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{self, pal, regular, semibold, Icon, Palette};
use crate::ui::widgets;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin,
    Rect, RichText, Sense, Stroke, Ui,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const NAV_W: f32 = 184.0;
const CONTENT_MAX: f32 = 880.0;

// --------------------------------------------------------------------------------------
// Sections
// --------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    General,
    Web,
    Ports,
    Folders,
    Databases,
    Https,
    Mail,
    Backups,
    Editor,
    Updates,
    WinServices,
    About,
}

const SECTIONS: [Section; 12] = [
    Section::General,
    Section::Web,
    Section::Ports,
    Section::Folders,
    Section::Databases,
    Section::Https,
    Section::Mail,
    Section::Backups,
    Section::Editor,
    Section::Updates,
    Section::WinServices,
    Section::About,
];

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::General => "General",
            Section::Web => "Web",
            Section::Ports => "Ports",
            Section::Folders => "Folders",
            Section::Databases => "Databases",
            Section::Https => "HTTPS certificate",
            Section::Mail => "Mail",
            Section::Backups => "Backups",
            Section::Editor => "Editor",
            Section::Updates => "Updates",
            Section::WinServices => "Windows services",
            Section::About => "About and data",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Section::General => Icon::SETTINGS,
            Section::Web => Icon::GLOBE,
            Section::Ports => Icon::PLUG,
            Section::Folders => Icon::FOLDER,
            Section::Databases => Icon::DATABASE,
            Section::Https => Icon::CERT,
            Section::Mail => Icon::MAIL,
            Section::Backups => Icon::SAVE,
            Section::Editor => Icon::EDIT,
            Section::Updates => Icon::DOWNLOAD,
            Section::WinServices => Icon::SERVICE,
            Section::About => Icon::INFO,
        }
    }

    /// The section for a `go("settings:...")` focus.
    fn from_focus(focus: &str) -> Option<Section> {
        Some(match focus.trim().to_lowercase().as_str() {
            "general" | "startup" | "start" | "tray" | "theme" => Section::General,
            "web" | "domains" | "domain" | "hosts" | "lan" | "php" => Section::Web,
            "ports" | "port" => Section::Ports,
            "folders" | "folder" | "paths" | "root" | "www" => Section::Folders,
            "databases" | "database" | "db" => Section::Databases,
            "https" | "certificate" | "certificates" | "certs" | "ca" | "ssl" => Section::Https,
            "mail" => Section::Mail,
            "backup" | "backups" => Section::Backups,
            "editor" => Section::Editor,
            "updates" | "update" | "catalog" => Section::Updates,
            "services" | "windows-services" | "winsvc" | "service" => Section::WinServices,
            "about" | "data" => Section::About,
            _ => return None,
        })
    }
}

// --------------------------------------------------------------------------------------
// State
// --------------------------------------------------------------------------------------

/// What the page knows about the local certificate authority.
#[derive(Clone, Debug, Default)]
struct CaInfo {
    exists: bool,
    fingerprint: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaJob {
    Create,
    Trust,
    Untrust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    Root,
    Www,
    Editor,
}

/// The Windows-service dialog: install or remove, with the exact commands.
struct WinConfirm {
    install: bool,
    lines: Vec<String>,
}

/// What to say after a web setting changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebNote {
    None,
    /// The web servers were stopped to switch the main one.
    Switched,
    /// Running web servers need a restart (PHP workers changed).
    Restart,
}

pub struct SettingsPage {
    run_key: Box<dyn RunKey>,
    exe: PathBuf,
    login_on: bool,
    portable: Option<PathBuf>,

    // Navigation.
    scroll_to: Option<Section>,
    active: Section,
    /// A section picked in the list, kept as active while the view stays where it scrolled to.
    pinned: Option<(Section, Option<f32>, Instant)>,

    // Ports.
    drafts: Vec<String>,
    drafts_from: Option<Ports>,
    owners: Option<HashMap<u16, (u32, String)>>,
    owners_task: Option<Task<HashMap<u16, (u32, String)>>>,
    owners_at: Option<Instant>,
    /// Running services that should restart for new ports.
    restart_offer: Vec<String>,

    // Web.
    web_note: WebNote,
    hosts_task: Option<Task<Result<bool, String>>>,
    lan: Option<Vec<std::net::Ipv4Addr>>,
    lan_task: Option<Task<Vec<std::net::Ipv4Addr>>>,

    // Folders and text fields.
    pick_task: Option<(Folder, Task<Option<PathBuf>>)>,
    editor_draft: String,
    catalog_draft: String,

    // HTTPS.
    ca: Option<CaInfo>,
    ca_task: Option<Task<CaInfo>>,
    ca_job: Option<(CaJob, Task<Result<(), String>>)>,
    confirm_trust: bool,

    // Windows services.
    win: Option<[Option<bool>; 3]>,
    win_task: Option<Task<[Option<bool>; 3]>>,
    win_job: Option<(bool, Task<Result<(), String>>)>,
    confirm_win: Option<WinConfirm>,
}

impl SettingsPage {
    pub fn new(sh: &Shared) -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ServeForge.exe"));
        // The demo never touches the registry: it gets an in-memory key.
        let run_key: Box<dyn RunKey> = if sh.demo {
            let mut k = FakeRunKey::default();
            if sh.settings.start_on_login {
                let _ = startup::set_enabled(&mut k, &exe, true);
            }
            Box::new(k)
        } else {
            Box::new(RegistryRunKey)
        };
        let login_on = startup::is_enabled(run_key.as_ref(), &exe);
        SettingsPage {
            run_key,
            exe,
            login_on,
            portable: if sh.demo { None } else { crate::settings::portable_dir() },
            scroll_to: None,
            active: Section::General,
            pinned: None,
            drafts: Vec::new(),
            drafts_from: None,
            owners: None,
            owners_task: None,
            owners_at: None,
            restart_offer: Vec::new(),
            web_note: WebNote::None,
            hosts_task: None,
            lan: None,
            lan_task: None,
            pick_task: None,
            editor_draft: sh.settings.editor.clone(),
            catalog_draft: sh.settings.catalog_url.clone(),
            ca: None,
            ca_task: None,
            ca_job: None,
            confirm_trust: false,
            win: None,
            win_task: None,
            win_job: None,
            confirm_win: None,
        }
    }

    // ----------------------------------------------------------------------------------
    // Background work
    // ----------------------------------------------------------------------------------

    fn pump(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        let layout = ctl.layout().clone();
        // Certificate authority.
        if self.ca.is_none() && self.ca_task.is_none() {
            if sh.demo {
                self.ca = Some(CaInfo {
                    exists: true,
                    fingerprint: Some(
                        "3F:A1:7C:0E:92:B4:5D:18:6A:E2:C9:04:7B:D3:11:8F:60:2C:A5:9E:D7:41:B8:0F:33:6C:E9:5A:12:D0:84:7B".into(),
                    ),
                });
            } else {
                let ssl = layout.ssl();
                self.ca_task = Some(Task::spawn(ctx, move || CaInfo {
                    exists: certs::ca_exists(&ssl),
                    fingerprint: certs::ca_fingerprint(&ssl),
                }));
            }
        }
        if let Some(info) = task::poll(&mut self.ca_task) {
            self.ca = Some(info);
        }
        if let Some((job, t)) = &mut self.ca_job {
            let job = *job;
            if let Some(r) = t.take() {
                self.ca_job = None;
                match (job, r) {
                    (CaJob::Create, Ok(())) => sh.toast("The certificate authority was created.", false),
                    (CaJob::Trust, Ok(())) => {
                        sh.settings.ca_trusted = true;
                        sh.touch_settings();
                        ctl.apply_changes(&sh.settings);
                        sh.toast("Windows now trusts your local HTTPS sites. Restart the browser if it was open.", false);
                    }
                    (CaJob::Untrust, Ok(())) => {
                        sh.settings.ca_trusted = false;
                        sh.touch_settings();
                        sh.toast("The certificate authority is no longer trusted on this PC.", false);
                    }
                    (_, Err(e)) => sh.toast(e, true),
                }
                self.ca = None;
            }
        }
        // Windows services.
        if self.win.is_none() && self.win_task.is_none() {
            if sh.demo {
                self.win = Some([None, None, None]);
            } else {
                self.win_task = Some(Task::spawn(ctx, || {
                    [startup::SVC_APACHE, startup::SVC_MARIADB, startup::SVC_POSTGRES].map(startup::service_state)
                }));
            }
        }
        if let Some(w) = task::poll(&mut self.win_task) {
            self.win = Some(w);
        }
        if let Some((install, t)) = &mut self.win_job {
            let install = *install;
            if let Some(r) = t.take() {
                self.win_job = None;
                self.win = None;
                match r {
                    Ok(()) if install => sh.toast("The Windows services were installed.", false),
                    Ok(()) => sh.toast("The Windows services were removed.", false),
                    Err(e) => sh.toast(e, true),
                }
            }
        }
        // Hosts file.
        if let Some(r) = task::poll(&mut self.hosts_task) {
            match r {
                Ok(true) => sh.toast("The hosts file was updated. Your .test sites now open in the browser.", false),
                Ok(false) => sh.toast("The hosts file was already up to date.", false),
                Err(e) => sh.toast(e, true),
            }
        }
        // Network addresses (only needed when LAN access is on).
        if sh.settings.lan_access && self.lan.is_none() && self.lan_task.is_none() {
            if sh.demo {
                self.lan = Some(vec![std::net::Ipv4Addr::new(192, 168, 1, 24)]);
            } else {
                self.lan_task = Some(Task::spawn(ctx, crate::sys::lan_addresses));
            }
        }
        if let Some(v) = task::poll(&mut self.lan_task) {
            self.lan = Some(v);
        }
        // Folder pickers.
        if let Some((which, t)) = &mut self.pick_task {
            let which = *which;
            if let Some(r) = t.take() {
                self.pick_task = None;
                if let Some(path) = r {
                    self.picked(which, path, sh, ctl);
                }
            }
        }
        // Port drafts follow the settings unless the user is editing them.
        let current = sh.settings.ports.clone();
        if self.drafts_from.as_ref() != Some(&current) {
            // Changed on the command line: only the edited fields stay.
            let edited: Vec<Option<String>> = match &self.drafts_from {
                Some(from) => ports::ALL.iter().zip(&self.drafts).map(|(f, d)| (*d != f.get(from).to_string()).then(|| d.clone())).collect(),
                None => Vec::new(),
            };
            self.load_drafts(&current);
            for (draft, e) in self.drafts.iter_mut().zip(edited) {
                if let Some(e) = e {
                    *draft = e;
                }
            }
        }
        // Who holds the ports (every few seconds, on a thread).
        if let Some(m) = task::poll(&mut self.owners_task) {
            self.owners = Some(m);
        }
        if sh.demo {
            if self.owners.is_none() {
                self.owners = Some(HashMap::from([(6379, (5512, "memurai.exe".to_string()))]));
            }
        } else {
            let due = self.owners_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
            if due && self.owners_task.is_none() {
                self.owners_at = Some(Instant::now());
                let wanted = self.ports_to_check(ctl);
                self.owners_task = Some(Task::spawn(ctx, move || owners_of(&wanted)));
            }
            ctx.request_repaint_after(Duration::from_secs(3));
        }
    }

    fn load_drafts(&mut self, p: &Ports) {
        self.drafts = ports::ALL.iter().map(|f| f.get(p).to_string()).collect();
        self.drafts_from = Some(p.clone());
    }

    fn parsed(&self) -> Vec<(PortField, Option<u16>)> {
        ports::ALL.iter().zip(&self.drafts).map(|(f, t)| (*f, ports::parse(t))).collect()
    }

    fn ports_dirty(&self) -> bool {
        let Some(from) = &self.drafts_from else { return false };
        self.parsed().iter().any(|(f, v)| *v != Some(f.get(from)))
    }

    /// Every port the drafts stand for (MySQL's and the PHP workers included).
    fn ports_to_check(&self, ctl: &Controller) -> Vec<u16> {
        let mut out = Vec::new();
        for (f, v) in self.parsed() {
            let Some(v) = v else { continue };
            match f {
                PortField::Mysql => out.extend([v, v.saturating_add(1)]),
                PortField::PhpBase => {
                    for pool in &ctl.plan.pools {
                        for w in 0..pool.ports.len() as u32 {
                            out.push(crate::stack::php_port(v, &pool.version, w));
                        }
                    }
                }
                PortField::ShareBase => {}
                _ => out.push(v),
            }
        }
        out
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared, ctl: &mut Controller) {
        if let Some(f) = sh.take_focus() {
            if let Some(s) = Section::from_focus(&f) {
                self.scroll_to = Some(s);
            }
        }
        self.pump(ui.ctx(), sh, ctl);
        let before = sh.settings.clone();

        widgets::page_header(
            ui,
            "Settings",
            "Changes are saved as you make them. Ports are saved when you apply them.",
            |_| {},
        );
        ui.add_space(4.0);

        let area = ui.available_rect_before_wrap();
        let nav = Rect::from_min_size(area.min, vec2(NAV_W, area.height()));
        let body = Rect::from_min_max(pos2(nav.right() + 20.0, area.top()), area.max);
        ui.scope_builder(egui::UiBuilder::new().max_rect(nav), |ui| self.nav_ui(ui));
        ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
            let target = self.scroll_to.take();
            let mut tops: Vec<(Section, f32)> = Vec::new();
            let out = egui::ScrollArea::vertical()
                .id_salt("settings-body")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let w = ui.available_width().min(CONTENT_MAX);
                    ui.set_max_width(w);
                    ui.spacing_mut().item_spacing.y = 12.0;
                    let clip_top = ui.clip_rect().top();
                    for sec in SECTIONS {
                        let rect = section_card(ui, sec, |ui| match sec {
                            Section::General => self.general(ui, sh, ctl),
                            Section::Web => self.web(ui, sh, ctl),
                            Section::Ports => self.ports(ui, sh, ctl),
                            Section::Folders => self.folders(ui, sh, ctl),
                            Section::Databases => self.databases(ui, sh, ctl),
                            Section::Https => self.https(ui, sh),
                            Section::Mail => mail(ui, sh),
                            Section::Backups => backups(ui, sh, ctl),
                            Section::Editor => self.editor(ui, sh),
                            Section::Updates => self.updates(ui, sh),
                            Section::WinServices => self.win_services(ui, sh, ctl),
                            Section::About => about(ui, sh),
                        });
                        if target == Some(sec) {
                            ui.scroll_to_rect(rect, Some(Align::TOP));
                        }
                        tops.push((sec, rect.top() - clip_top));
                    }
                    ui.add_space(8.0);
                });
            let offset = out.state.offset.y;
            if let Some(t) = target {
                self.pinned = Some((t, None, Instant::now()));
            }
            // A picked section stays highlighted while the view scrolls to it,
            // and until the user scrolls away.
            match self.pinned {
                Some((s, _, at)) if at.elapsed() < Duration::from_millis(700) => {
                    self.active = s;
                    ui.ctx().request_repaint();
                }
                Some((s, None, at)) => {
                    self.pinned = Some((s, Some(offset), at));
                    self.active = s;
                }
                Some((s, Some(o), _)) if (o - offset).abs() < 1.0 => self.active = s,
                _ => {
                    self.pinned = None;
                    self.active = tops
                        .iter()
                        .filter(|(_, top)| *top <= 60.0)
                        .map(|(s, _)| *s)
                        .next_back()
                        .unwrap_or(Section::General);
                }
            }
        });
        ui.allocate_rect(area, Sense::hover());

        // Side effects of what changed.
        let s = &sh.settings;
        if s.theme != before.theme {
            theme::apply_choice(ui.ctx(), s.theme);
        }
        let web_changed = s.domain_mode != before.domain_mode
            || s.lan_access != before.lan_access
            || s.php_workers != before.php_workers
            || s.db_auto_login != before.db_auto_login;
        let needs_restart = s.php_workers != before.php_workers || s.lan_access != before.lan_access;
        if needs_restart && ctl.group_ids(&["web".into()]).iter().any(|id| ctl.is_running(id)) {
            self.web_note = WebNote::Restart;
        }
        if s.lan_access != before.lan_access {
            self.lan = None;
        }
        if *s != before {
            sh.touch_settings();
            if web_changed {
                ctl.apply_changes(&sh.settings);
            }
        }
    }

    fn nav_ui(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        ui.spacing_mut().item_spacing.y = 2.0;
        for sec in SECTIONS {
            let active = self.active == sec;
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
            if active {
                ui.painter().rect_filled(rect, CornerRadius::same(8), p.selected);
                let bar = Rect::from_min_size(rect.left_center() - vec2(0.0, 8.0), vec2(3.0, 16.0));
                ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent);
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(8), p.hover);
            }
            ui.painter().text(
                rect.left_center() + vec2(20.0, 0.0),
                Align2::CENTER_CENTER,
                sec.icon().glyph(),
                regular(14.0),
                if active { p.accent } else { p.muted },
            );
            ui.painter().text(
                rect.left_center() + vec2(38.0, -1.0),
                Align2::LEFT_CENTER,
                sec.title(),
                if active { semibold(13.5) } else { regular(13.5) },
                if active { p.text } else { p.muted },
            );
            if resp.clicked() {
                self.scroll_to = Some(sec);
            }
        }
    }

    // ----------------------------------------------------------------------------------
    // General
    // ----------------------------------------------------------------------------------

    fn general(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        let s = &mut sh.settings;
        widgets::setting_row(ui, "Theme", "Dark, light, or the same as Windows.", |ui| {
            let choices = [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System];
            if let Some(t) = choice(ui, &choices, s.theme, |t| match t {
                ThemeChoice::Dark => "Dark".into(),
                ThemeChoice::Light => "Light".into(),
                ThemeChoice::System => "System".into(),
            }) {
                s.theme = t;
            }
        });
        let mut flip_login = false;
        widgets::setting_row(
            ui,
            "Start ServeForge when I sign in",
            "Adds ServeForge to the startup list of your Windows account. No administrator rights needed.",
            |ui| flip_login = widgets::toggle(ui, self.login_on, true).clicked(),
        );
        if flip_login {
            match set_login(self.run_key.as_mut(), &self.exe, !self.login_on) {
                Ok(on) => {
                    self.login_on = on;
                    s.start_on_login = on;
                }
                Err(e) => sh.toast(e, true),
            }
        }
        let s = &mut sh.settings;
        let can_minimize = self.login_on && s.tray_icon;
        toggle_row(
            ui,
            "Open in the notification area at sign-in",
            if can_minimize {
                "When Windows starts ServeForge, it waits as an icon instead of opening its window."
            } else {
                "Needs \"Start ServeForge when I sign in\" and the notification area icon."
            },
            &mut s.start_minimized,
            can_minimize,
        );
        toggle_row(
            ui,
            "Start services when ServeForge opens",
            "Starts the services chosen below, so your sites are ready right away.",
            &mut s.start_services_on_launch,
            true,
        );
        // Which groups "Start all" and the automatic start use.
        ui.label(RichText::new("Services to start").font(regular(14.5)));
        ui.add_space(-6.0);
        ui.label(RichText::new("Used by \"Start all\" and when ServeForge opens.").size(12.5).color(p.muted));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (group, label) in GROUPS {
                let on = s.autostart.iter().any(|g| g == group);
                let installed = !ctl.group_ids(&[group.to_string()]).is_empty();
                let mut r = widgets::chip(ui, &if on { Icon::CHECK.with(label) } else { label.to_string() }, None, on);
                if !installed {
                    r = r.on_hover_text("Not installed yet.");
                }
                if r.clicked() {
                    if on {
                        s.autostart.retain(|g| g != group);
                    } else {
                        s.autostart.push(group.to_string());
                        s.autostart.sort();
                    }
                }
            }
        });
        ui.add_space(4.0);
        toggle_row(
            ui,
            "Show an icon in the notification area",
            "Start and stop services from the icon next to the clock.",
            &mut s.tray_icon,
            true,
        );
        let tray = s.tray_icon;
        toggle_row(
            ui,
            "Close to the notification area",
            "Closing the window keeps ServeForge and your services running in the background.",
            &mut s.close_to_tray,
            tray,
        );
        toggle_row(
            ui,
            "Stop services when ServeForge exits",
            "Otherwise they keep running, and ServeForge finds them again the next time it opens.",
            &mut s.stop_on_exit,
            true,
        );
        toggle_row(
            ui,
            "Restart services that stop unexpectedly",
            "Up to three times in two minutes. After that the service stays stopped; its log says why.",
            &mut s.restart_crashed,
            true,
        );
    }

    // ----------------------------------------------------------------------------------
    // Web
    // ----------------------------------------------------------------------------------

    fn web(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        let mut switch_to = None;
        let current = sh.settings.web_server;
        widgets::setting_row(
            ui,
            "Main web server",
            "Answers on the web ports. A site can still pick the other one; it then runs behind the main one.",
            |ui| {
                switch_to = choice(ui, &[WebServer::Apache, WebServer::Nginx], current, |w| w.label().to_string());
            },
        );
        if let Some(w) = switch_to {
            let installed = match w {
                WebServer::Apache => ctl.plan.apache.is_some(),
                WebServer::Nginx => ctl.plan.nginx.is_some(),
            };
            if !installed {
                sh.toast(format!("Install {} on the Components page first.", w.label()), true);
            } else {
                let running: Vec<String> =
                    ctl.group_ids(&["web".into()]).into_iter().filter(|id| ctl.is_running(id)).collect();
                if !running.is_empty() {
                    ctl.stop(&running);
                    self.web_note = WebNote::Switched;
                }
                sh.settings.web_server = w;
            }
        }
        let s = &mut sh.settings;
        let mode = s.domain_mode;
        widgets::setting_row(
            ui,
            "Site addresses",
            "name.localhost works at once, with no administrator rights. name.test needs lines in the Windows hosts file.",
            |ui| {
                if let Some(m) = choice(ui, &[DomainMode::Localhost, DomainMode::Test], mode, |m| format!("name.{}", m.tld())) {
                    s.domain_mode = m;
                }
            },
        );
        if s.domain_mode == DomainMode::Test {
            let names = test_names(ctl);
            let shown: Vec<&str> = names.iter().take(4).map(|n| n.as_str()).collect();
            let list = if names.is_empty() {
                "You have no sites yet.".to_string()
            } else if names.len() > 4 {
                format!("Names to add: {} and {} more.", shown.join(", "), names.len() - 4)
            } else {
                format!("Names to add: {}.", shown.join(", "))
            };
            inset(ui, p.info, |ui| {
                ui.label(RichText::new("Keep the hosts file up to date").font(semibold(14.0)));
                widgets::para(
                    ui,
                    "Windows finds .test addresses through its hosts file. ServeForge adds one line per site \
                     between its own markers and leaves your other lines alone. Changing the file needs \
                     administrator rights, so Windows asks you first. Do it again after adding a site.",
                );
                ui.label(RichText::new(list).size(12.5).color(p.faint));
                ui.add_space(2.0);
                let busy = self.hosts_task.is_some();
                if widgets::primary_button(ui, if busy { "Waiting for Windows…" } else { "Update hosts file now" }, !busy && !names.is_empty())
                    .clicked()
                {
                    if sh.demo {
                        sh.toast("The demo does not change the hosts file.", false);
                    } else {
                        let tmp = ctl.layout().tmp();
                        self.hosts_task = Some(Task::spawn(ui.ctx(), move || crate::hosts::sync_system(&tmp, &names)));
                    }
                }
            });
        }
        let s = &mut sh.settings;
        toggle_row(
            ui,
            "HTTPS for new sites",
            "New sites get a certificate from your local certificate authority (see HTTPS certificate below).",
            &mut s.https_default,
            true,
        );
        toggle_row(
            ui,
            "Allow access from other devices",
            "Web servers listen on your network too, so phones and other PCs can open your sites.",
            &mut s.lan_access,
            true,
        );
        if s.lan_access {
            let addr = match &self.lan {
                Some(v) if !v.is_empty() => {
                    let urls: Vec<String> =
                        v.iter().map(|a| crate::sites::port_url("http", &a.to_string(), s.ports.http, 80)).collect();
                    format!("Other devices reach this PC at {}.", urls.join(" or "))
                }
                Some(_) => "This PC has no network address right now.".into(),
                None => String::new(),
            };
            inset(ui, p.warn, |ui| {
                ui.label(RichText::new("Anyone on the same network can reach your sites").font(semibold(14.0)));
                widgets::para(
                    ui,
                    "Use this on networks you trust, such as your home. Windows Firewall may ask whether to \
                     allow the web server the first time. The databases stay on this PC only.",
                );
                if !addr.is_empty() {
                    ui.label(RichText::new(addr).size(12.5).color(p.faint));
                }
            });
        }
        let workers = s.php_workers.clamp(1, 8);
        widgets::setting_row(
            ui,
            "PHP workers per version",
            "How many requests each PHP version handles at the same time. 4 suits most projects.",
            |ui| {
                if let Some(n) = stepper(ui, workers, 1, 8) {
                    s.php_workers = n;
                }
            },
        );
        match self.web_note {
            WebNote::None => {}
            WebNote::Switched => {
                let busy = ctl.group_ids(&["web".into()]).iter().any(|id| ctl.busy.contains_key(id));
                let mut start = false;
                let mut close = false;
                inset(ui, p.info, |ui| {
                    ui.label(RichText::new("The web servers were stopped for the switch").font(semibold(14.0)));
                    widgets::para(ui, "Start them again when you are ready. Your sites use the new main web server from then on.");
                    ui.horizontal(|ui| {
                        start = widgets::primary_button(ui, "Start web servers", !busy).clicked();
                        close = widgets::ghost_button(ui, "Later").clicked();
                    });
                });
                if start {
                    ctl.refresh_plan(&sh.settings);
                    let ids = ctl.group_ids(&["web".into()]);
                    ctl.start(&ids);
                    self.web_note = WebNote::None;
                } else if close {
                    self.web_note = WebNote::None;
                }
            }
            WebNote::Restart => {
                let mut restart = false;
                let mut close = false;
                inset(ui, p.info, |ui| {
                    ui.label(RichText::new("Restart the web servers to finish").font(semibold(14.0)));
                    widgets::para(ui, "Your change is used once the web servers and PHP restart. Until then they keep the old setting.");
                    ui.horizontal(|ui| {
                        restart = widgets::primary_button(ui, &Icon::RESTART.with("Restart web servers"), true).clicked();
                        close = widgets::ghost_button(ui, "Later").clicked();
                    });
                });
                if restart {
                    let ids: Vec<String> =
                        ctl.group_ids(&["web".into()]).into_iter().filter(|id| ctl.is_running(id)).collect();
                    if sh.demo {
                        sh.toast("The demo does not restart anything.", false);
                    }
                    ctl.restart(&ids);
                    self.web_note = WebNote::None;
                } else if close {
                    self.web_note = WebNote::None;
                }
            }
        }
    }

    // ----------------------------------------------------------------------------------
    // Ports
    // ----------------------------------------------------------------------------------

    fn ports(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        widgets::para(
            ui,
            "Pick ports from 1024 to 65535 to stay clear of other programs; 80 and 443 are fine too. \
             A port your own running services hold is expected: it is freed when you stop them.",
        );
        ui.add_space(4.0);
        let parsed = self.parsed();
        let issues = ports::validate(&parsed);
        let from = self.drafts_from.clone().unwrap_or_default();
        let has_mysql = ctl.services.iter().any(|s| s.id == "mysql");
        let width = ui.available_width();
        let label_w = (width * 0.42).max(220.0);
        let input_w = 76.0;
        ui.spacing_mut().item_spacing.y = 4.0;
        for (i, f) in ports::ALL.iter().enumerate() {
            let value = parsed[i].1;
            let issue = issues.iter().find(|(g, _)| g == f).map(|(_, x)| x.clone());
            let (text, color) = self.port_status(&p, *f, value, issue.as_ref(), ctl, has_mysql);
            let changed = value != Some(f.get(&from));
            ui.allocate_ui_with_layout(vec2(width, 44.0), egui::Layout::left_to_right(Align::Center), |ui| {
                ui.allocate_ui_with_layout(vec2(label_w, 44.0), egui::Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.set_width(label_w);
                    ui.add_space(3.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(f.label()).font(regular(14.5)));
                        if changed {
                            ui.label(RichText::new("●").size(9.0).color(p.accent)).on_hover_text("Changed, not applied yet");
                        }
                    });
                    ui.add(egui::Label::new(RichText::new(f.help()).size(12.0).color(p.muted)).truncate());
                });
                ui.add_space(8.0);
                let resp = ui.add_sized(
                    vec2(input_w, 30.0),
                    egui::TextEdit::singleline(&mut self.drafts[i])
                        .font(FontId::new(14.0, FontFamily::Monospace))
                        .margin(vec2(8.0, 6.0))
                        .vertical_align(Align::Center),
                );
                if resp.changed() {
                    self.drafts[i].retain(|c| c.is_ascii_digit());
                    self.drafts[i].truncate(5);
                }
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new(text).size(13.0).color(color)).truncate());
            });
        }
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.add_space(6.0);
        let dirty = self.ports_dirty();
        let errors = issues.iter().any(|(_, x)| x.is_error());
        let mut apply = false;
        let mut undo = false;
        let mut reset = false;
        ui.horizontal(|ui| {
            apply = widgets::primary_button(ui, "Apply", dirty && !errors)
                .on_hover_text(if errors { "Fix the ports marked in red first." } else { "Save the ports." })
                .clicked();
            undo = widgets::ghost_button_enabled(ui, "Undo changes", dirty).clicked();
            let defaults = Ports::default();
            let at_defaults = parsed.iter().all(|(f, v)| *v == Some(f.get(&defaults)));
            reset = widgets::ghost_button_enabled(ui, "Reset to defaults", !at_defaults).clicked();
            if dirty {
                ui.label(RichText::new("Not saved yet").color(p.warn));
            }
        });
        if undo {
            self.load_drafts(&from);
        }
        if reset {
            let d = Ports::default();
            self.drafts = ports::ALL.iter().map(|f| f.get(&d).to_string()).collect();
        }
        if apply {
            let mut new = from.clone();
            for (f, v) in &parsed {
                if let Some(v) = v {
                    f.set(&mut new, *v);
                }
            }
            self.restart_offer = ctl
                .services
                .iter()
                .filter(|s| ctl.is_running(&s.id))
                .filter(|s| ports::ports_after(&s.id, &s.ports, &from, &new) != s.ports)
                .map(|s| s.id.clone())
                .collect();
            sh.settings.ports = new.clone();
            sh.touch_settings();
            ctl.refresh_plan(&sh.settings);
            self.drafts_from = Some(new);
            self.owners_at = None;
            sh.toast("The ports were saved.", false);
        }
        if !self.restart_offer.is_empty() {
            let names: Vec<String> = self.restart_offer.iter().map(|id| ctl.label(id)).collect();
            let mut restart = false;
            let mut later = false;
            inset(ui, p.info, |ui| {
                ui.label(RichText::new("Restart the affected services").font(semibold(14.0)));
                widgets::para(ui, &format!("{} still use the old ports until they restart.", join_and(&names)));
                ui.horizontal(|ui| {
                    restart = widgets::primary_button(ui, &Icon::RESTART.with("Restart affected services"), true).clicked();
                    later = widgets::ghost_button(ui, "Later").clicked();
                });
            });
            if restart {
                if sh.demo {
                    sh.toast("The demo does not restart anything.", false);
                }
                let ids = std::mem::take(&mut self.restart_offer);
                ctl.restart(&ids);
            } else if later {
                self.restart_offer.clear();
            }
        }
    }

    /// The line next to a port: a problem with the value, who holds it, or "Free".
    fn port_status(&self, p: &Palette, f: PortField, value: Option<u16>, issue: Option<&Issue>, ctl: &Controller, has_mysql: bool) -> (String, Color32) {
        if let Some(i) = issue {
            return (i.text(), if i.is_error() { p.danger } else { p.warn });
        }
        let Some(v) = value else { return (String::new(), p.faint) };
        let mut check: Vec<u16> = match f {
            PortField::Mysql if has_mysql => vec![v, v.saturating_add(1)],
            PortField::PhpBase => ctl
                .plan
                .pools
                .iter()
                .flat_map(|pool| (0..pool.ports.len() as u32).map(|w| crate::stack::php_port(v, &pool.version, w)))
                .collect(),
            PortField::ShareBase => return ("Ports are given out from here when you share a site.".into(), p.faint),
            _ => vec![v],
        };
        check.dedup();
        // Our own running services first.
        for port in &check {
            if let Some(s) = ctl.services.iter().find(|s| ctl.is_running(&s.id) && s.ports.contains(port)) {
                return (format!("ServeForge's {} uses it", s.label), p.info);
            }
        }
        let Some(owners) = &self.owners else { return ("Checking…".into(), p.faint) };
        for port in &check {
            if let Some((pid, name)) = owners.get(port) {
                let at = if check.len() > 1 { format!(" on {port}") } else { String::new() };
                return (format!("Used by {name} (PID {pid}){at}"), p.danger);
            }
        }
        if f == PortField::PhpBase && check.is_empty() {
            return ("No PHP installed yet.".into(), p.faint);
        }
        ("Free".into(), p.accent)
    }

    // ----------------------------------------------------------------------------------
    // Folders
    // ----------------------------------------------------------------------------------

    fn folders(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        let layout = ctl.layout().clone();
        let running = ctl.any_running();
        let picking = self.pick_task.is_some();
        let mut act: Option<(Folder, &str)> = None;
        for (which, title, path, custom, help) in [
            (
                Folder::Root,
                "Stack folder",
                layout.root.clone(),
                !sh.settings.root.trim().is_empty(),
                "Components, databases, logs and certificates live here.",
            ),
            (
                Folder::Www,
                "Sites folder",
                layout.www.clone(),
                !sh.settings.www.trim().is_empty(),
                "Each folder inside it is a site.",
            ),
        ] {
            let text = format!("{}\n{}{}", help, path.display(), if custom { "" } else { "  (default)" });
            widgets::setting_row(ui, title, &text, |ui| {
                if custom && widgets::small_button(ui, "Use default").clicked() {
                    act = Some((which, "default"));
                }
                if widgets::small_button(ui, "Open").clicked() {
                    act = Some((which, "open"));
                }
                let can = !running && !picking && !sh.screenshot;
                let r = widgets::small_button_enabled(ui, "Change…", can);
                let r = if running { r.on_disabled_hover_text("Stop all services first.") } else { r };
                if r.clicked() {
                    act = Some((which, "change"));
                }
            });
        }
        if running {
            ui.label(RichText::new("Stop all services before you move the stack or sites folder.").size(12.5).color(p.faint));
        }
        match act {
            Some((w, "open")) => {
                let path = if w == Folder::Root { layout.root.clone() } else { layout.www.clone() };
                open_folder(sh, &path);
            }
            Some((w, "default")) => {
                if w == Folder::Root {
                    sh.settings.root.clear();
                } else {
                    sh.settings.www.clear();
                }
                ctl.refresh_plan(&sh.settings);
                sh.toast("The default folder is used again.", false);
            }
            Some((w, _)) => self.pick(ui.ctx(), w, sh, if w == Folder::Root { layout.root.clone() } else { layout.www.clone() }),
            None => {}
        }
        ui.add_space(4.0);
        let portable = match &self.portable {
            Some(dir) => format!("Portable mode is on: settings are kept in {}, next to the program.", dir.display()),
            None => "Portable mode: put an empty file named \"portable\" next to ServeForge.exe, and ServeForge keeps \
                     its settings in a data folder beside it instead of in your account."
                .into(),
        };
        widgets::para(ui, &portable);
    }

    fn pick(&mut self, ctx: &egui::Context, which: Folder, sh: &mut Shared, start: PathBuf) {
        if sh.demo {
            sh.toast("The demo does not change folders.", false);
            return;
        }
        if sh.screenshot {
            return;
        }
        self.pick_task = Some((
            which,
            Task::spawn(ctx, move || match which {
                Folder::Editor => rfd::FileDialog::new()
                    .set_title("Choose the editor program")
                    .add_filter("Programs", &["exe"])
                    .pick_file(),
                Folder::Root => rfd::FileDialog::new().set_title("Choose the stack folder").set_directory(&start).pick_folder(),
                Folder::Www => rfd::FileDialog::new().set_title("Choose the sites folder").set_directory(&start).pick_folder(),
            }),
        ));
    }

    fn picked(&mut self, which: Folder, path: PathBuf, sh: &mut Shared, ctl: &mut Controller) {
        let text = path.display().to_string();
        match which {
            Folder::Editor => {
                self.editor_draft = text.clone();
                sh.settings.editor = text;
                sh.touch_settings();
            }
            Folder::Root => {
                sh.settings.root = if path == sh.app_dir { String::new() } else { text.clone() };
                sh.touch_settings();
                ctl.refresh_plan(&sh.settings);
                sh.toast(format!("The stack now lives in {text}. Nothing was moved; install components there as needed."), false);
            }
            Folder::Www => {
                sh.settings.www = text.clone();
                sh.touch_settings();
                ctl.refresh_plan(&sh.settings);
                sh.toast(format!("Sites are now read from {text}."), false);
            }
        }
    }

    // ----------------------------------------------------------------------------------
    // Databases
    // ----------------------------------------------------------------------------------

    fn databases(&mut self, ui: &mut Ui, sh: &mut Shared, _ctl: &mut Controller) {
        let p = pal(ui);
        let s = &mut sh.settings;
        toggle_row(
            ui,
            "Sign in to phpMyAdmin and Adminer by themselves",
            "Handy on this PC. Anyone who can open the pages gets into your databases, so turn it off when others can reach them.",
            &mut s.db_auto_login,
            true,
        );
        if s.db_auto_login && s.lan_access {
            inset(ui, p.warn, |ui| {
                widgets::para(
                    ui,
                    "Access from other devices is on, but phpMyAdmin and Adminer only answer on this PC, so your \
                     databases stay private. Turn automatic sign-in off if other people use this PC.",
                );
            });
        }
        let mut go = false;
        widgets::setting_row(
            ui,
            "Database passwords",
            "Set or change the root passwords on the Databases page. They are stored encrypted for your account.",
            |ui| go = widgets::small_button(ui, &Icon::DATABASE.with("Open Databases")).clicked(),
        );
        if go {
            sh.go("databases");
        }
    }

    // ----------------------------------------------------------------------------------
    // HTTPS
    // ----------------------------------------------------------------------------------

    fn https(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        let busy = self.ca_job.as_ref().map(|(j, _)| *j);
        let Some(ca) = self.ca.clone() else {
            ui.label(RichText::new("Checking the certificate authority…").color(p.muted));
            return;
        };
        let mut job = None;
        widgets::setting_row(
            ui,
            "Certificate authority",
            if ca.exists {
                "Made on this PC for ServeForge only. It signs the certificates of your HTTPS sites. Its private key is encrypted for your Windows account."
            } else {
                "Not made yet. It signs the certificates of your HTTPS sites, so browsers can check them."
            },
            |ui| {
                if ca.exists {
                    widgets::badge(ui, &Icon::CHECK.with("Created"), p.accent);
                } else {
                    let text = if busy == Some(CaJob::Create) { "Creating…" } else { "Create certificate authority" };
                    if widgets::small_button_enabled(ui, text, busy.is_none()).clicked() {
                        job = Some(CaJob::Create);
                    }
                }
            },
        );
        let trusted = sh.settings.ca_trusted;
        widgets::setting_row(
            ui,
            "Trusted on this PC",
            if trusted {
                "Browsers open your HTTPS sites without warnings. Firefox may need its own setting for Windows certificates."
            } else {
                "Until Windows trusts the authority, browsers warn about your HTTPS sites."
            },
            |ui| {
                if trusted {
                    if widgets::small_button_enabled(ui, "Remove trust", busy.is_none() && ca.exists).clicked() {
                        job = Some(CaJob::Untrust);
                    }
                    widgets::badge(ui, &Icon::SHIELD.with("Trusted"), p.accent);
                } else {
                    let text = if busy == Some(CaJob::Trust) { "Waiting for Windows…" } else { "Trust it on this PC…" };
                    if widgets::small_button_enabled(ui, text, busy.is_none() && ca.exists).clicked() {
                        job = Some(CaJob::Trust);
                    }
                    widgets::badge(ui, "Not trusted", p.warn);
                }
            },
        );
        if let Some(fp) = &ca.fingerprint {
            ui.label(RichText::new("Fingerprint (SHA-256)").size(12.5).color(p.faint));
            ui.add_space(-6.0);
            ui.add(egui::Label::new(RichText::new(fp).font(FontId::new(12.0, FontFamily::Monospace)).color(p.muted)).wrap().selectable(true));
        }
        match job {
            Some(CaJob::Trust) => self.confirm_trust = true,
            Some(j) if sh.demo => {
                let _ = j;
                sh.toast("The demo does not change certificates.", false);
            }
            Some(j) => {
                let ssl = sh.layout().ssl();
                let t = Task::spawn(ui.ctx(), move || match j {
                    CaJob::Create => certs::ensure_ca(&ssl).map(|_| ()),
                    CaJob::Untrust => certs::untrust(),
                    CaJob::Trust => certs::trust(&ssl),
                });
                self.ca_job = Some((j, t));
            }
            None => {}
        }
    }

    // ----------------------------------------------------------------------------------
    // Editor and updates
    // ----------------------------------------------------------------------------------

    fn editor(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        widgets::para(
            ui,
            "The program that opens configuration files and logs. Leave it empty to use Notepad, or pick the \
             program file of your editor, for example Code.exe.",
        );
        let mut browse = false;
        let mut commit = false;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 120.0).clamp(200.0, 560.0);
            let r = widgets::text_box(ui, &mut self.editor_draft, w, "Notepad");
            commit = r.lost_focus();
            if !r.has_focus() && self.editor_draft != sh.settings.editor && !r.lost_focus() {
                self.editor_draft = sh.settings.editor.clone();
            }
            browse = widgets::small_button_enabled(ui, "Browse…", self.pick_task.is_none() && !sh.screenshot).clicked();
        });
        if commit && self.editor_draft.trim() != sh.settings.editor {
            sh.settings.editor = self.editor_draft.trim().to_string();
        }
        if browse {
            self.pick(ui.ctx(), Folder::Editor, sh, PathBuf::new());
        }
        let _ = p;
    }

    fn updates(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        widgets::para(
            ui,
            "Where ServeForge looks for new versions of components when you check for updates. \
             Change it only if you keep your own list.",
        );
        let mut commit = false;
        let mut reset = false;
        let default = crate::settings::Settings::default().catalog_url;
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 120.0).clamp(200.0, 640.0);
            let r = widgets::text_box(ui, &mut self.catalog_draft, w, &default);
            commit = r.lost_focus();
            if !r.has_focus() && !r.lost_focus() && self.catalog_draft != sh.settings.catalog_url {
                self.catalog_draft = sh.settings.catalog_url.clone();
            }
            reset = widgets::small_button_enabled(ui, "Use default", sh.settings.catalog_url != default).clicked();
        });
        let draft = self.catalog_draft.trim().to_string();
        if !draft.is_empty() && !draft.starts_with("https://") {
            ui.label(RichText::new("Use an https:// address, so that the list cannot be changed on the way.").size(12.5).color(p.warn));
        }
        if commit && draft != sh.settings.catalog_url && (draft.is_empty() || draft.starts_with("https://")) {
            sh.settings.catalog_url = if draft.is_empty() { default.clone() } else { draft };
            self.catalog_draft = sh.settings.catalog_url.clone();
        }
        if reset {
            sh.settings.catalog_url = default.clone();
            self.catalog_draft = default;
        }
    }

    // ----------------------------------------------------------------------------------
    // Windows services
    // ----------------------------------------------------------------------------------

    fn win_services(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let p = pal(ui);
        widgets::para(
            ui,
            "Optional, and never needed for development. Apache, MariaDB and PostgreSQL can be registered as \
             Windows services, so they start with Windows even before anyone signs in. The normal mode is \
             better while you develop: it needs no administrator rights, keeps everything in your account, \
             and ServeForge can start, stop and watch every service.",
        );
        ui.add_space(4.0);
        let names = [("Apache", startup::SVC_APACHE), ("MariaDB", startup::SVC_MARIADB), ("PostgreSQL", startup::SVC_POSTGRES)];
        egui::Grid::new("settings-winsvc").num_columns(3).spacing(vec2(24.0, 8.0)).show(ui, |ui| {
            for (i, (label, name)) in names.iter().enumerate() {
                let state = self.win.map(|w| w[i]);
                ui.label(RichText::new(*label));
                ui.label(RichText::new(*name).font(FontId::new(12.5, FontFamily::Monospace)).color(p.muted));
                match state {
                    None => {
                        ui.label(RichText::new("Checking…").color(p.faint));
                    }
                    Some(None) => {
                        widgets::badge(ui, "Not installed", p.faint);
                    }
                    Some(Some(true)) => {
                        widgets::badge(ui, "Installed, running", p.accent);
                    }
                    Some(Some(false)) => {
                        widgets::badge(ui, "Installed, stopped", p.warn);
                    }
                }
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        let any_installed = self.win.is_some_and(|w| w.iter().any(|s| s.is_some()));
        let script = install_lines(ctl);
        let busy = self.win_job.is_some();
        let mut install = false;
        let mut remove = false;
        ui.horizontal(|ui| {
            install = widgets::ghost_button_enabled(ui, &Icon::ADMIN.with("Install as services…"), !busy && script.is_some())
                .on_disabled_hover_text("Install Apache, MariaDB or PostgreSQL first.")
                .clicked();
            remove = widgets::ghost_button_enabled(ui, "Remove services…", !busy && any_installed).clicked();
            if busy {
                ui.label(RichText::new("Waiting for Windows…").color(p.muted));
            }
        });
        if install {
            if let Some(lines) = script {
                self.confirm_win = Some(WinConfirm { install: true, lines });
            }
        }
        if remove {
            self.confirm_win = Some(WinConfirm { install: false, lines: startup::uninstall_script() });
        }
        let _ = sh;
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        self.trust_dialog(ctx, sh);
        self.win_dialog(ctx, sh, ctl);
    }

    fn trust_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        if !self.confirm_trust {
            return;
        }
        let ssl = sh.layout().ssl();
        let (exe, args) = certs::trust_command(&ssl);
        let command = format!("{exe} {}", args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" "));
        let fp = self.ca.as_ref().and_then(|c| c.fingerprint.clone()).unwrap_or_default();
        let mut ok = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "settings-trust", 520.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, "Trust the ServeForge certificate authority?");
            widgets::para(
                ui,
                "ServeForge adds its root certificate to the Trusted Root Certification Authorities of your \
                 Windows account (not of the whole PC). Windows then shows its own security warning; choose \
                 Yes there to finish.",
            );
            ui.add_space(4.0);
            for line in [
                "The certificate was made on this PC and only signs your local sites.",
                "Its private key never leaves this PC and is encrypted for your account with Windows Data Protection (DPAPI).",
                "You can remove the trust here at any time.",
            ] {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(Icon::CHECK.glyph()).size(12.0).color(p.accent));
                    ui.add(egui::Label::new(RichText::new(line).color(p.muted)).wrap());
                });
            }
            ui.add_space(6.0);
            ui.label(RichText::new("The command that runs").size(12.5).color(p.faint));
            code_block(ui, &command);
            if !fp.is_empty() {
                ui.label(RichText::new("Fingerprint (SHA-256)").size(12.5).color(p.faint));
                code_block(ui, &fp);
            }
            ui.add_space(10.0);
            widgets::button_row(ui, |ui| {
                ok = widgets::primary_button(ui, "Trust it", true).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if ok {
            self.confirm_trust = false;
            if sh.demo {
                sh.toast("The demo does not change certificates.", false);
            } else {
                self.ca_job = Some((CaJob::Trust, Task::spawn(ctx, move || certs::trust(&ssl))));
            }
        } else if cancel || dismissed {
            self.confirm_trust = false;
        }
    }

    fn win_dialog(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        let Some(c) = &self.confirm_win else { return };
        let install = c.install;
        let lines = c.lines.clone();
        let mut ok = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "settings-winsvc", 600.0, |ui| {
            let p = pal(ui);
            if install {
                widgets::modal_title(ui, "Install as Windows services?");
                widgets::para(
                    ui,
                    "These commands run once with administrator rights; Windows asks you first. The services then \
                     start with Windows, also when ServeForge is closed. Stop the same services in ServeForge \
                     first: two copies cannot use the same port.",
                );
            } else {
                widgets::modal_title(ui, "Remove the Windows services?");
                widgets::para(
                    ui,
                    "These commands stop and delete the ServeForge services only; Windows asks you first. Your \
                     files, sites and databases stay as they are.",
                );
            }
            ui.add_space(4.0);
            ui.label(RichText::new("The commands that run").size(12.5).color(p.faint));
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| code_block(ui, &lines.join("\n")));
            ui.add_space(10.0);
            widgets::button_row(ui, |ui| {
                ok = if install {
                    widgets::primary_button(ui, "Run as administrator", true).clicked()
                } else {
                    widgets::danger_button(ui, "Remove services", true).clicked()
                };
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if ok {
            self.confirm_win = None;
            if sh.demo {
                sh.toast("The demo does not change Windows.", false);
            } else {
                let tmp = ctl.layout().tmp();
                self.win_job = Some((install, Task::spawn(ctx, move || startup::run_script_elevated(&tmp, &lines))));
            }
        } else if cancel || dismissed {
            self.confirm_win = None;
        }
    }
}

// --------------------------------------------------------------------------------------
// Sections without state
// --------------------------------------------------------------------------------------

fn mail(ui: &mut Ui, sh: &mut Shared) {
    let s = &mut sh.settings;
    widgets::setting_row(ui, "Mails to keep", "When there are more, the oldest caught mails are deleted.", |ui| {
        if let Some(n) = choice(ui, &[500u32, 1000, 2000, 5000, 20_000], s.mail_keep, |n| thousands(n as usize)) {
            s.mail_keep = n;
        }
    });
}

fn backups(ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
    let b = &mut sh.settings.backups;
    toggle_row(
        ui,
        "Back up databases automatically",
        "Every database of the running database servers is saved to the backups folder.",
        &mut b.enabled,
        true,
    );
    let on = b.enabled;
    widgets::setting_row(ui, "How often", "Counted from the last backup.", |ui| {
        ui.add_enabled_ui(on, |ui| {
            if let Some(h) = choice(ui, &[1u32, 6, 12, 24, 168], b.every_hours, |h| match h {
                24 => "Daily".into(),
                168 => "Weekly".into(),
                h => format!("{h} h"),
            }) {
                b.every_hours = h;
            }
        });
    });
    widgets::setting_row(ui, "Backups to keep", "Per database. Older ones are deleted.", |ui| {
        ui.add_enabled_ui(on, |ui| {
            if let Some(k) = choice(ui, &[3u32, 7, 14, 30], b.keep, |k| k.to_string()) {
                b.keep = k;
            }
        });
    });
    let last = if b.last_run <= 0 {
        "Never".to_string()
    } else {
        format!("{} ago", crate::util::fmt_duration(crate::sys::now_unix() - b.last_run))
    };
    let running = if ctl.backup_running { " A backup is running now." } else { "" };
    let mut open = false;
    widgets::setting_row(ui, "Last backup", &format!("{last}.{running}"), |ui| {
        open = widgets::small_button(ui, &Icon::FOLDER_OPEN.with("Open folder")).clicked();
    });
    if open {
        let dir = ctl.layout().backups();
        open_folder(sh, &dir);
    }
}

fn about(ui: &mut Ui, sh: &mut Shared) {
    let file = sh.app_dir.join("serveforge.json");
    let mut open = false;
    widgets::setting_row(
        ui,
        "Settings file",
        &format!("{}\nPlain JSON. ServeForge reads it when it starts.", file.display()),
        |ui| open = widgets::small_button(ui, "Open folder").clicked(),
    );
    if open {
        let dir = sh.app_dir.clone();
        open_folder(sh, &dir);
    }
    widgets::setting_row(
        ui,
        "Version",
        "ServeForge runs everything from your own account and changes nothing on Windows unless you ask.",
        |ui| {
            ui.label(RichText::new(env!("CARGO_PKG_VERSION")).font(semibold(14.0)));
        },
    );
}

// --------------------------------------------------------------------------------------
// Helpers
// --------------------------------------------------------------------------------------

const GROUPS: [(&str, &str); 6] = [
    ("web", "Web servers and PHP"),
    ("mariadb", "MariaDB"),
    ("mysql", "MySQL"),
    ("postgres", "PostgreSQL"),
    ("redis", "Redis"),
    ("mail", "Mail catcher"),
];

/// Turns start-at-sign-in on or off. Returns the new state.
fn set_login(key: &mut dyn RunKey, exe: &std::path::Path, on: bool) -> Result<bool, String> {
    startup::set_enabled(key, exe, on)?;
    Ok(startup::is_enabled(key, exe))
}

/// `name.test` for every site whose name is valid in the hosts file.
fn test_names(ctl: &Controller) -> Vec<String> {
    let mut v: Vec<String> = ctl
        .plan
        .sites
        .iter()
        .map(|s| format!("{}.test", s.site.name))
        .filter(|n| crate::hosts::valid_name(n))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The script that registers the installed servers as Windows services.
fn install_lines(ctl: &Controller) -> Option<Vec<String>> {
    let layout = ctl.layout();
    let apache_conf = crate::stack::apache_conf_path(layout);
    let apache = ctl.plan.apache.as_ref().map(|(_, dir)| dir.join("bin").join("httpd.exe"));
    let maria = ctl.services.iter().find(|s| s.id == "mariadb").map(|s| (s.exe.clone(), layout.etc().join("mariadb").join("my.ini")));
    let pg = ctl.services.iter().find(|s| s.id == "postgres").map(|s| {
        (
            s.dir.join("bin").join("pg_ctl.exe"),
            crate::services::data_dir(layout, &s.kind, &s.version),
            ctl.plan.settings.ports.postgres,
        )
    });
    if apache.is_none() && maria.is_none() && pg.is_none() {
        return None;
    }
    Some(startup::install_script(
        apache.as_deref().map(|h| (h, apache_conf.as_path())),
        maria.as_ref().map(|(e, i)| (e.as_path(), i.as_path())),
        pg.as_ref().map(|(c, d, p)| (c.as_path(), d.as_path(), *p)),
    ))
}

/// Who listens on each port: (PID, program). Runs on a thread.
fn owners_of(ports: &[u16]) -> HashMap<u16, (u32, String)> {
    let listeners = crate::sys::tcp_listeners();
    let mut out = HashMap::new();
    for port in ports {
        if out.contains_key(port) || !listeners.iter().any(|(p, _, _)| p == port) {
            continue;
        }
        if let Some(o) = crate::sys::port_owner(*port) {
            out.insert(*port, o);
        }
    }
    out
}

/// A card with an icon and a title. Returns its rectangle.
fn section_card(ui: &mut Ui, sec: Section, add: impl FnOnce(&mut Ui)) -> Rect {
    let p = pal(ui);
    let resp = Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new(sec.icon().glyph()).size(15.0).color(p.accent));
                ui.label(RichText::new(sec.title()).font(semibold(16.0)));
            });
            ui.add_space(2.0);
            add(ui)
        });
    resp.response.rect
}

/// A tinted box inside a card for explanations that belong to one setting.
fn inset(ui: &mut Ui, color: Color32, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(color.gamma_multiply(0.08))
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            add(ui)
        });
}

fn toggle_row(ui: &mut Ui, title: &str, text: &str, value: &mut bool, enabled: bool) {
    widgets::setting_row(ui, title, text, |ui| {
        if widgets::toggle(ui, *value, enabled).clicked() && enabled {
            *value = !*value;
        }
    });
}

/// A segmented control over fixed values. Returns the picked value.
fn choice<T: Copy + PartialEq>(ui: &mut Ui, values: &[T], current: T, label: impl Fn(T) -> String) -> Option<T> {
    let labels: Vec<String> = values.iter().map(|v| label(*v)).collect();
    let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
    let index = values.iter().position(|v| *v == current).unwrap_or(usize::MAX);
    widgets::segmented(ui, &refs, index).map(|i| values[i])
}

/// "−  4  +". Returns the new value. (Laid out right to left.)
fn stepper(ui: &mut Ui, value: u32, min: u32, max: u32) -> Option<u32> {
    let mut out = None;
    if widgets::small_button_enabled(ui, "+", value < max).clicked() {
        out = Some(value + 1);
    }
    ui.add_sized(vec2(28.0, 28.0), egui::Label::new(RichText::new(value.to_string()).font(semibold(15.0))));
    if widgets::small_button_enabled(ui, "−", value > min).clicked() {
        out = Some(value - 1);
    }
    out
}

fn code_block(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    Frame::new()
        .fill(if p.dark { p.bg } else { p.hover })
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).font(FontId::new(12.0, FontFamily::Monospace)).color(p.text)).wrap().selectable(true));
        });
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

fn join_and(names: &[String]) -> String {
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

fn thousands(n: usize) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_uses_the_run_key_backend() {
        let exe = PathBuf::from(r"D:\Apps\ServeForge\ServeForge.exe");
        let mut k = FakeRunKey::default();
        assert_eq!(set_login(&mut k, &exe, true), Ok(true));
        assert!(k.0.as_deref().unwrap().contains("--autostart"));
        assert_eq!(set_login(&mut k, &exe, false), Ok(false));
        assert!(k.0.is_none());
    }

    #[test]
    fn focus_finds_sections() {
        assert_eq!(Section::from_focus("ports"), Some(Section::Ports));
        assert_eq!(Section::from_focus("Certificate"), Some(Section::Https));
        assert_eq!(Section::from_focus("windows-services"), Some(Section::WinServices));
        assert_eq!(Section::from_focus("backups"), Some(Section::Backups));
        assert_eq!(Section::from_focus("nonsense"), None);
    }

    #[test]
    fn text_helpers() {
        assert_eq!(join_and(&["Apache".into()]), "Apache");
        assert_eq!(join_and(&["Apache".into(), "PHP 8.4".into(), "MariaDB".into()]), "Apache, PHP 8.4 and MariaDB");
        assert_eq!(thousands(20_000), "20,000");
    }

    #[test]
    fn service_script_from_the_demo_plan_is_a_dry_run() {
        // Built from invented paths; nothing is run.
        let plan = crate::ui::demo::plan();
        let lines = startup::install_script(
            plan.apache.as_ref().map(|(_, d)| d.join("bin").join("httpd.exe")).as_deref().map(|h| (h, std::path::Path::new(r"C:\x\httpd.conf"))),
            None,
            None,
        );
        assert!(lines.iter().any(|l| l.contains("-k install -n ServeForgeApache")));
        assert!(startup::uninstall_script().iter().filter(|l| l.contains("delete")).all(|l| l.contains("ServeForge")));
    }
}
