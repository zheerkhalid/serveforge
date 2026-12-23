//! Application state and the window frame (header, navigation rail, dialogs,
//! toasts, screenshots).

use super::control::Controller;
use super::ftp_view::FtpView;
use super::mail_view::MailView;
use super::pages::{
    components::ComponentsPage, databases::DatabasesPage, logs::LogsPage, php::PhpPage,
    services::ServicesPage, settings::SettingsPage, sites::SitesPage, tools::ToolsPage,
};
use crate::tray::{self, Tray, TrayEvent};
use std::sync::mpsc::{channel, Receiver, Sender};
use super::shared::Shared;
use super::theme::{self, pal_ctx, regular, semibold, Icon};
use super::widgets;
use crate::settings::{self, Settings};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Rect, RichText,
    Sense, Stroke, TextureHandle,
};
use std::path::PathBuf;

/// How the app was started.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Show invented data and never touch the system.
    pub demo: bool,
    /// Render one frame of the chosen view to this PNG, then exit.
    pub screenshot: Option<PathBuf>,
    /// Which page to open first.
    pub view: Option<String>,
    /// Force the light theme (for screenshots).
    pub light: bool,
    /// Started at Windows sign-in.
    pub autostart: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Dashboard,
    Sites,
    Databases,
    Mail,
    Ftp,
    Php,
    Components,
    Logs,
    Tools,
    Settings,
}

impl Tab {
    pub fn from_name(view: &str) -> Option<Tab> {
        let head = view.split('-').next().unwrap_or(view);
        Some(match head {
            "dashboard" | "services" => Tab::Dashboard,
            "sites" => Tab::Sites,
            "databases" | "db" => Tab::Databases,
            "mail" => Tab::Mail,
            "ftp" => Tab::Ftp,
            "php" => Tab::Php,
            "components" => Tab::Components,
            "logs" => Tab::Logs,
            "tools" => Tab::Tools,
            "settings" => Tab::Settings,
            _ => return None,
        })
    }
}

struct Shot {
    path: PathBuf,
    frames: u32,
    requested: bool,
}

pub struct App {
    pub(super) sh: Shared,
    pub(super) tab: Tab,
    pub(super) about_open: bool,
    pub(super) focus_search: bool,
    logo: Option<TextureHandle>,
    shot: Option<Shot>,
    pub(super) mail: MailView,
    pub(super) ftp: FtpView,
    pub(super) ctl: Controller,
    services: ServicesPage,
    sites: SitesPage,
    databases: DatabasesPage,
    php: PhpPage,
    components: ComponentsPage,
    logs: LogsPage,
    tools: ToolsPage,
    settings_page: SettingsPage,
    tray: Option<Tray>,
    tray_tx: Sender<TrayEvent>,
    tray_rx: Receiver<TrayEvent>,
    hwnd: isize,
    exiting: bool,
    welcome_open: bool,
    autostart: bool,
    started_once: bool,
    settings_checked: std::time::Instant,
    minimize_pending: bool,
    exit_dialog: bool,
    exit_confirmed: bool,
    /// The welcome dialog's recommended set is installing: when it is done,
    /// start the web server, PHP and MariaDB and show the Sites page.
    first_run_start: bool,
}

/// Starts the window.
pub fn run(options: Options, icon: egui::IconData) -> eframe::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title(if options.demo {
            "ServeForge (demo)"
        } else {
            "ServeForge"
        })
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([1000.0, 640.0])
        .with_icon(icon.clone());
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "ServeForge",
        native,
        Box::new(move |cc| Ok(Box::new(App::new(cc, options, icon)))),
    )
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, options: Options, icon: egui::IconData) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        let app_dir = if options.demo {
            PathBuf::from("C:\\Users\\Alex\\AppData\\Local\\ServeForge")
        } else {
            settings::app_dir()
        };
        let mut settings = if options.demo {
            super::demo::settings()
        } else {
            Settings::load(&app_dir)
        };
        let settings_base = settings.clone();
        if options.light {
            settings.theme = crate::settings::ThemeChoice::Light;
        }
        theme::apply_choice(ctx, settings.theme);
        let logo = (icon.width > 0).then(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            ctx.load_texture("logo", image, egui::TextureOptions::LINEAR)
        });
        let sh = Shared {
            settings_base,
            settings_stamp: None,
            demo: options.demo,
            screenshot: options.screenshot.is_some(),
            elevated: !options.demo && crate::sys::is_elevated(),
            settings,
            settings_dirty: false,
            app_dir,
            search: String::new(),
            toasts: Vec::new(),
            goto: None,
            unread_mail: 0,
            focus: None,
        };
        let mail = MailView::new(&sh);
        let ftp = FtpView::new(&sh);
        let ctl = Controller::new(sh.app_dir.clone(), &sh.settings, sh.demo, ctx);
        let (tray_tx, tray_rx) = channel();
        let services = ServicesPage::new(&sh);
        let sites = SitesPage::new(&sh);
        let databases = DatabasesPage::new(&sh);
        let php = PhpPage::new(&sh);
        let components = ComponentsPage::new(&sh);
        let logs = LogsPage::new(&sh);
        let tools = ToolsPage::new(&sh);
        let settings_page = SettingsPage::new(&sh);
        let welcome_open = !sh.demo && !sh.settings.welcomed && options.screenshot.is_none();
        let mut app = App {
            sh,
            tab: Tab::Dashboard,
            about_open: false,
            focus_search: false,
            logo,
            shot: options.screenshot.clone().map(|path| Shot {
                path,
                frames: 0,
                requested: false,
            }),
            services,
            sites,
            databases,
            php,
            components,
            logs,
            tools,
            settings_page,
            mail,
            ftp,
            ctl,
            tray: None,
            tray_tx,
            tray_rx,
            hwnd: 0,
            exiting: false,
            welcome_open,
            autostart: options.autostart,
            started_once: false,
            settings_checked: std::time::Instant::now(),
            minimize_pending: options.autostart,
            exit_dialog: false,
            exit_confirmed: false,
            first_run_start: false,
        };
        if view_is_welcome(options.view.as_deref()) {
            app.welcome_open = true;
        }
        if let Some(view) = options.view.as_deref() {
            if view == "about" {
                app.about_open = true;
            } else if view == "welcome" {
                // The welcome dialog alone (opened above), not the About box over it.
            } else if let Some(tab) = Tab::from_name(view) {
                app.tab = tab;
                // "sites-new", "db-users"...: a dialog, only in the demo.
                if let (true, Some((_, sub))) = (app.sh.demo, view.split_once('-')) {
                    match tab {
                        Tab::Sites => app.sites.open_view(&app.sh, sub),
                        Tab::Databases => app.databases.open_view(sub),
                        _ => {}
                    }
                }
            }
        }
        app
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let (find, escape) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(Key::F),
                i.key_pressed(Key::Escape),
            )
        });
        if find {
            self.focus_search = true;
        }
        if escape && !self.about_open && !self.sh.search.is_empty() {
            self.sh.search.clear();
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        shot.frames += 1;
        if shot.frames == 1 {
            ctx.set_pixels_per_point(1.0);
        }
        if shot.frames == 3 {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(1280.0, 800.0)));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let [w, h] = image.size;
            if let Some(parent) = shot.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = image::save_buffer(
                &shot.path,
                image.as_raw(),
                w as u32,
                h as u32,
                image::ColorType::Rgba8,
            ) {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            self.shot = None;
            return;
        }
        if !shot.requested && shot.frames > 40 {
            shot.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
    }

    fn header(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::TopBottomPanel::top("header")
            .exact_height(64.0)
            .frame(Frame::new().fill(p.rail).inner_margin(Margin::symmetric(18, 0)))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().hline(
                    full.x_range().expand(18.0),
                    full.bottom(),
                    Stroke::new(1.0_f32, p.border),
                );
                ui.horizontal_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    if let Some(logo) = &self.logo {
                        ui.painter().image(
                            logo.id(),
                            rect,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("ServeForge").font(semibold(19.0)));
                    if self.sh.demo {
                        widgets::badge(ui, "DEMO", p.info)
                            .on_hover_text("Invented data. Nothing on this PC is read or changed.");
                    }
                    ui.add_space(214.0 - ui.min_rect().width().min(214.0));
                    let search_width = (ui.available_width() - 380.0).clamp(220.0, 460.0);
                    Frame::new()
                        .fill(if p.dark { p.card } else { p.bg })
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width(search_width);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(Icon::SEARCH.glyph()).size(14.0).color(p.faint));
                                let edit = egui::TextEdit::singleline(&mut self.sh.search)
                                    .hint_text(RichText::new("Search this page").color(p.faint))
                                    .frame(false)
                                    .desired_width(ui.available_width() - 30.0)
                                    .font(regular(15.0));
                                let resp = ui.add(edit);
                                if self.focus_search {
                                    resp.request_focus();
                                    self.focus_search = false;
                                }
                            });
                        });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::INFO, "About ServeForge").clicked() {
                            self.about_open = true;
                        }
                    });
                });
            });
    }

    fn rail(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::SidePanel::left("rail")
            .exact_width(208.0)
            .resizable(false)
            .frame(Frame::new().fill(p.rail).inner_margin(Margin::symmetric(10, 14)))
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().vline(
                    full.right() + 10.0,
                    full.y_range().expand(14.0),
                    Stroke::new(1.0_f32, p.border),
                );
                ui.spacing_mut().item_spacing.y = 4.0;
                let items: [(Tab, Icon, &str, Option<usize>); 10] = [
                    (Tab::Dashboard, Icon::DASHBOARD, "Services", None),
                    (Tab::Sites, Icon::GLOBE, "Sites", None),
                    (Tab::Databases, Icon::DATABASE, "Databases", None),
                    (Tab::Mail, Icon::MAIL, "Mail", self.mail.badge()),
                    (Tab::Ftp, Icon::UPLOAD, "FTP", self.ftp.badge()),
                    (Tab::Php, Icon::CODE, "PHP", None),
                    (Tab::Components, Icon::PACKAGE, "Components", None),
                    (Tab::Logs, Icon::LOG, "Logs", None),
                    (Tab::Tools, Icon::TOOLS, "Tools", None),
                    (Tab::Settings, Icon::SETTINGS, "Settings", None),
                ];
                for (tab, icon, label, count) in items {
                    if tab == Tab::Settings {
                        ui.add_space(8.0);
                        widgets::divider(ui);
                        ui.add_space(8.0);
                    }
                    if rail_item(ui, self.tab == tab, icon, label, count).clicked() && self.tab != tab {
                        self.tab = tab;
                        self.sh.search.clear();
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                                .size(12.0)
                                .color(p.faint),
                        );
                    });
                });
            });
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let p = pal_ctx(ctx);
        let mut close = false;
        let dismissed = widgets::modal(ctx, "about", 400.0, |ui| {
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
                if let Some(logo) = &self.logo {
                    ui.painter().image(
                        logo.id(),
                        rect,
                        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                ui.add_space(6.0);
                ui.label(RichText::new("ServeForge").font(semibold(26.0)));
                ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(p.muted));
                ui.add_space(10.0);
                ui.label("A local web development stack for Windows.");
                ui.add_space(10.0);
                ui.label(RichText::new("Developed by Zheer Khalid").font(semibold(15.0)));
                ui.hyperlink_to(RichText::new("zheer.dev").color(p.accent), "https://zheer.dev");
                ui.hyperlink_to(
                    RichText::new("github.com/zheerkhalid/serveforge").color(p.accent),
                    "https://github.com/zheerkhalid/serveforge",
                );
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "Free and open source under the MIT License. Components you install \
                         keep their own licences (Components page).",
                    )
                    .size(12.0)
                    .color(p.faint),
                );
                ui.add_space(14.0);
                if widgets::primary_button(ui, "Close", true).clicked() {
                    close = true;
                }
            });
        });
        if close || dismissed {
            self.about_open = false;
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        self.sh
            .toasts
            .retain(|t| t.born.elapsed().as_secs_f32() < if t.error { 8.0 } else { 3.5 });
        if self.sh.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let p = pal_ctx(ctx);
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -18.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
                    for t in self.sh.toasts.iter().rev().take(4) {
                        let color = if t.error { p.danger } else { p.accent };
                        Frame::new()
                            .fill(p.card)
                            .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.7)))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_max_width(440.0);
                                ui.horizontal(|ui| {
                                    let icon = if t.error { Icon::ERROR } else { Icon::DONE };
                                    ui.label(RichText::new(icon.glyph()).color(color));
                                    ui.add(egui::Label::new(t.text.as_str()).wrap());
                                });
                            });
                    }
                });
            });
    }

    /// Controller messages, service autostart, settings that changed elsewhere.
    fn pump(&mut self, ctx: &egui::Context) {
        self.sh.unread_mail = self.mail.badge().unwrap_or(0);
        if self.settings_checked.elapsed() > std::time::Duration::from_secs(1) {
            self.settings_checked = std::time::Instant::now();
            if self.sh.reload_settings() {
                self.ctl.refresh_plan(&self.sh.settings);
            }
        }
        if self.ctl.pump(&mut self.sh.settings, ctx) {
            self.sh.touch_settings();
        }
        self.first_run_followup();
        self.ctl.notes.extend(crate::util::take_damaged().into_iter().map(|t| (t, true)));
        for (text, error) in std::mem::take(&mut self.ctl.notes) {
            if error {
                if let Some(tray) = &self.tray {
                    if !self.window_visible() {
                        tray.notify("ServeForge", &text, true);
                    }
                }
            }
            self.sh.toast(text, error);
        }
        if !self.started_once && !self.sh.demo && self.shot.is_none() {
            self.started_once = true;
            if (self.autostart || self.sh.settings.start_services_on_launch) && self.sh.settings.welcomed {
                self.ctl.start_all(&self.sh.settings);
            }
        }
        if self.sh.settings_dirty {
            // Settings that change the stack (ports, server, domains) rebuild the plan.
            self.ctl.refresh_plan(&self.sh.settings);
        }
    }

    fn window_visible(&self) -> bool {
        self.hwnd == 0 || unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(windows::Win32::Foundation::HWND(self.hwnd as *mut _)).as_bool() }
    }

    fn handle_tray(&mut self, ctx: &egui::Context) {
        if self.sh.demo || self.sh.screenshot {
            return;
        }
        if self.tray.is_none() {
            if self.hwnd == 0 {
                self.hwnd = tray::find_thread_window();
            }
            if self.hwnd != 0 {
                let wake = ctx.clone();
                self.tray = Tray::start(self.hwnd, self.tray_tx.clone(), Box::new(move || tray::wake_ui(&wake)));
                if let Some(f) = self.ctl.session_end_handler() {
                    tray::on_end_session(f);
                }
                if let Some(t) = &self.tray {
                    t.set_enabled(self.sh.settings.tray_icon);
                }
            }
        }
        if self.minimize_pending && self.hwnd != 0 {
            self.minimize_pending = false;
            if self.sh.settings.start_minimized || self.autostart {
                if self.sh.settings.tray_icon && self.tray.is_some() {
                    tray::hide_window(self.hwnd);
                } else {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            }
        }
        while let Ok(event) = self.tray_rx.try_recv() {
            match event {
                TrayEvent::Show => {
                    tray::show_window(self.hwnd);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayEvent::Exit => {
                    self.exiting = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    tray::wake_ui(ctx);
                }
                TrayEvent::StartAll => self.ctl.start_all(&self.sh.settings),
                TrayEvent::StopAll => self.ctl.stop_all(),
                TrayEvent::OpenLocalhost => {
                    let p = self.sh.settings.ports.http;
                    let _ = crate::sys::open_url(&crate::sites::port_url("http", "localhost", p, 80));
                }
                TrayEvent::OpenMail => {
                    let _ = crate::sys::open_url(&format!("http://127.0.0.1:{}/", self.sh.settings.ports.mail_web));
                }
                TrayEvent::OpenFolder => {
                    let _ = crate::sys::open_folder(&self.ctl.plan.layout.www);
                }
            }
        }
        if let Some(t) = &self.tray {
            let running = self.ctl.status.values().filter(|s| s.running).count();
            t.set_tooltip(&format!("ServeForge: {running} of {} services running", self.ctl.services.len()));
        }
    }

    /// Closing the window: to the notification area when asked; otherwise
    /// ask once whether to stop the running services (unless a setting decides).
    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.sh.demo || self.sh.screenshot {
            return;
        }
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if !self.exiting && self.sh.settings.close_to_tray && self.sh.settings.tray_icon && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            tray::hide_window(self.hwnd);
            return;
        }
        if self.exit_confirmed {
            return;
        }
        let jobs = !self.ctl.busy.is_empty() || !self.ctl.installs.is_empty() || self.databases.is_moving() || self.ftp.is_transferring();
        if jobs {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.exiting = false;
            tray::show_window(self.hwnd);
            self.exit_dialog = true;
        }
    }

    fn exit_dialog_ui(&mut self, ctx: &egui::Context) {
        if !self.exit_dialog {
            return;
        }
        let mut close = false;
        let mut quit = false;
        let dismissed = widgets::modal(ctx, "exit", 440.0, |ui| {
            widgets::modal_title(ui, "Work is still in progress");
            widgets::para(ui, "A download, a transfer, an import or export, or a service start is still running. If you exit now it is cancelled; you can do it again later.");
            ui.add_space(10.0);
            widgets::button_row(ui, |ui| {
                if widgets::danger_button(ui, "Exit anyway", true).clicked() {
                    quit = true;
                }
                if widgets::ghost_button(ui, "Keep working").clicked() {
                    close = true;
                }
            });
        });
        if quit {
            self.exit_dialog = false;
            self.exit_confirmed = true;
            // Really exit, also when closing means "to the notification area".
            self.exiting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if close || dismissed {
            self.exit_dialog = false;
        }
    }

    /// First run: explain what ServeForge does and offer the recommended set.
    fn welcome_dialog(&mut self, ctx: &egui::Context) {
        if !self.welcome_open {
            return;
        }
        let p = pal_ctx(ctx);
        let mut done = false;
        let mut install = false;
        let set = [
            ("apache", "Apache web server"),
            ("php", "PHP"),
            ("mariadb", "MariaDB database"),
            ("phpmyadmin", "phpMyAdmin"),
            ("adminer", "Adminer"),
            ("cacert", "Root certificates for PHP (HTTPS requests)"),
            ("composer", "Composer"),
        ];
        let dismissed = widgets::modal(ctx, "welcome", 560.0, |ui| {
            widgets::modal_title(ui, "Welcome to ServeForge");
            widgets::para(
                ui,
                "ServeForge runs web servers, PHP and databases for local development. Nothing is bundled: \
                 each component is downloaded from its official source when you ask for it, checked with \
                 SHA-256 and kept in one folder.",
            );
            ui.add_space(8.0);
            ui.label(RichText::new("The recommended set").font(semibold(15.0)));
            let mut total = 0u64;
            for (id, label) in set {
                if let Some(v) = self.ctl.catalog.recommended(id) {
                    total += v.size;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(Icon::DONE.glyph()).color(p.accent));
                        ui.label(format!("{label} {}", v.version));
                        ui.label(RichText::new(crate::paths::fmt_bytes(v.size)).color(p.faint));
                    });
                }
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!(
                    "About {} to download. Stack folder: {}",
                    crate::paths::fmt_bytes(total),
                    self.ctl.plan.layout.root.display()
                ))
                .color(p.muted)
                .size(13.0),
            );
            ui.label(
                RichText::new("Each component keeps its own licence; see the Components page. You can add nginx, PostgreSQL, MySQL, Redis, Node.js and more there.")
                    .color(p.muted)
                    .size(13.0),
            );
            if !crate::sys::vc_runtime_installed() {
                ui.add_space(6.0);
                widgets::note_card(
                    ui,
                    Icon::WARNING,
                    p.warn,
                    "Microsoft Visual C++ runtime missing",
                    "Apache, PHP and the databases need the Visual C++ 2015-2022 runtime (x64). Get it from Microsoft (Tools page has the link).",
                );
            }
            ui.add_space(10.0);
            widgets::button_row(ui, |ui| {
                if widgets::primary_button(ui, "Install the recommended set", true).clicked() {
                    install = true;
                }
                if widgets::ghost_button(ui, "I will choose myself").clicked() {
                    done = true;
                }
            });
        });
        if install {
            for (id, _) in set {
                if let Some(v) = self.ctl.catalog.recommended(id).map(|v| v.version.clone()) {
                    if !crate::packages::is_installed(&self.ctl.plan.layout, id, &v) {
                        self.ctl.install(id, &v);
                    }
                }
            }
            self.tab = Tab::Components;
            self.first_run_start = true;
            done = true;
        }
        if done || dismissed {
            self.welcome_open = false;
            if !self.sh.demo {
                self.sh.settings.welcomed = true;
                self.sh.touch_settings();
            }
        }
    }

    /// After the first install: everything a beginner needs is started and
    /// the next step (New site, which also makes a database) is named.
    fn first_run_followup(&mut self) {
        if !self.first_run_start || !self.ctl.installs.is_empty() {
            return;
        }
        self.first_run_start = false;
        let ids = self.ctl.group_ids(&["web".into(), "mariadb".into()]);
        if ids.is_empty() {
            return;
        }
        self.ctl.start(&ids);
        self.tab = Tab::Sites;
        self.sh.toast(
            "Everything is installed. The web server, PHP and MariaDB are starting. Next: click \"New site\" for your first site; it gets its own database too.",
            false,
        );
    }

    fn save_settings_if_dirty(&mut self) {
        if !self.sh.settings_dirty {
            return;
        }
        if self.sh.demo {
            self.sh.settings_dirty = false;
            return;
        }
        if let Err(e) = self.sh.save_settings() {
            self.sh.toast(e, true);
        }
        if let Some(t) = &self.tray {
            t.set_enabled(self.sh.settings.tray_icon);
        }
    }
}

/// One entry of the navigation rail.
fn rail_item(ui: &mut egui::Ui, active: bool, icon: Icon, label: &str, count: Option<usize>) -> egui::Response {
    let p = theme::pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    if active {
        ui.painter().rect_filled(rect, CornerRadius::same(9), p.selected);
        let bar = Rect::from_min_size(rect.left_center() - vec2(0.0, 9.0), vec2(3.0, 18.0));
        ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(9), p.hover);
    }
    let fg = if active { p.text } else { p.muted };
    ui.painter().text(
        rect.left_center() + vec2(24.0, 0.0),
        Align2::CENTER_CENTER,
        icon.glyph(),
        regular(16.0),
        if active { p.accent } else { fg },
    );
    ui.painter().text(
        rect.left_center() + vec2(46.0, -1.0),
        Align2::LEFT_CENTER,
        label,
        if active { semibold(14.5) } else { regular(14.5) },
        fg,
    );
    if let Some(n) = count {
        ui.painter().text(
            egui::pos2(rect.right() - 12.0, rect.center().y - 1.0),
            Align2::RIGHT_CENTER,
            n.to_string(),
            regular(12.5),
            p.accent,
        );
    }
    resp
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        tray::frame_started();
        self.pump(ctx);
        self.handle_tray(ctx);
        self.handle_close(ctx);
        self.handle_keys(ctx);
        self.handle_screenshot(ctx);
        self.header(ctx);
        self.rail(ctx);
        let p = pal_ctx(ctx);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::symmetric(24, 18)))
            .show(ctx, |ui| {
                let (sh, ctl) = (&mut self.sh, &mut self.ctl);
                match self.tab {
                    Tab::Dashboard => self.services.ui(ui, sh, ctl),
                    Tab::Sites => self.sites.ui(ui, sh, ctl),
                    Tab::Databases => self.databases.ui(ui, sh, ctl),
                    Tab::Mail => self.mail.ui(ui, sh),
                    Tab::Ftp => self.ftp.ui(ui, sh),
                    Tab::Php => self.php.ui(ui, sh, ctl),
                    Tab::Components => self.components.ui(ui, sh, ctl),
                    Tab::Logs => self.logs.ui(ui, sh, ctl),
                    Tab::Tools => self.tools.ui(ui, sh, ctl),
                    Tab::Settings => self.settings_page.ui(ui, sh, ctl),
                }
            });
        {
            let (sh, ctl) = (&mut self.sh, &mut self.ctl);
            self.services.dialogs(ctx, sh, ctl);
            self.sites.dialogs(ctx, sh, ctl);
            self.databases.dialogs(ctx, sh, ctl);
            self.php.dialogs(ctx, sh, ctl);
            self.components.dialogs(ctx, sh, ctl);
            self.logs.dialogs(ctx, sh, ctl);
            self.tools.dialogs(ctx, sh, ctl);
            self.settings_page.dialogs(ctx, sh, ctl);
        }
        self.mail.dialogs(ctx, &mut self.sh);
        self.ftp.dialogs(ctx, &mut self.sh);
        if let Some(target) = self.sh.goto.take() {
            let (head, rest) = target.split_once(':').unwrap_or((target.as_str(), ""));
            if let Some(tab) = Tab::from_name(head) {
                self.tab = tab;
                self.sh.search.clear();
                self.sh.focus = (!rest.is_empty()).then(|| rest.to_string());
            }
            ctx.request_repaint();
        }
        self.welcome_dialog(ctx);
        self.exit_dialog_ui(ctx);
        self.about_dialog(ctx);
        self.toasts_ui(ctx);
        self.save_settings_if_dirty();
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ftp.shutdown();
        if !self.sh.demo && self.sh.settings.stop_on_exit && self.ctl.any_running() {
            // Stop in the foreground: the process is about to end.
            let plan = self.ctl.plan.clone();
            let secrets = crate::stack::Secrets::load(&plan.layout, &plan.settings);
            let ctx = crate::services::Ctx { plan: &plan, secrets: &secrets, own_exe: self.ctl.own_exe.clone() };
            let running: Vec<&crate::services::Service> =
                self.ctl.services.iter().filter(|s| self.ctl.is_running(&s.id)).collect();
            let _ = crate::services::stop_many(&ctx, &running);
        }
        if let Some(tray) = &self.tray {
            tray.stop();
        }
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if self.shot.is_some() {
            raw_input.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::PointerMoved(_)
                        | egui::Event::MouseMoved(_)
                        | egui::Event::PointerButton { .. }
                        | egui::Event::MouseWheel { .. }
                )
            });
            raw_input.events.push(egui::Event::PointerGone);
        }
    }
}

fn view_is_welcome(view: Option<&str>) -> bool {
    view == Some("welcome")
}
