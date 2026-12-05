//! Application state and the window frame (header, navigation rail, dialogs,
//! toasts, screenshots).

use super::ftp_view::FtpView;
use super::mail_view::MailView;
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
            Settings::default()
        } else {
            Settings::load(&app_dir)
        };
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
            demo: options.demo,
            screenshot: options.screenshot.is_some(),
            elevated: !options.demo && crate::sys::is_elevated(),
            settings,
            settings_dirty: false,
            app_dir,
            search: String::new(),
            toasts: Vec::new(),
        };
        let mail = MailView::new(&sh);
        let ftp = FtpView::new(&sh);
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
            mail,
            ftp,
        };
        if let Some(view) = options.view.as_deref() {
            if view == "about" {
                app.about_open = true;
            } else if let Some(tab) = Tab::from_name(view) {
                app.tab = tab;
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

    fn save_settings_if_dirty(&mut self) {
        if !self.sh.settings_dirty {
            return;
        }
        self.sh.settings_dirty = false;
        if self.sh.demo {
            return;
        }
        self.sh.settings.sanitize();
        if let Err(e) = self.sh.settings.save(&self.sh.app_dir) {
            self.sh.toast(e, true);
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
        self.handle_keys(ctx);
        self.handle_screenshot(ctx);
        self.header(ctx);
        self.rail(ctx);
        let p = pal_ctx(ctx);
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin::symmetric(24, 18)))
            .show(ctx, |ui| match self.tab {
                Tab::Mail => self.mail.ui(ui, &mut self.sh),
                Tab::Ftp => self.ftp.ui(ui, &mut self.sh),
                _ => widgets::page_header(ui, "ServeForge", "This page is being built.", |_| {}),
            });
        self.mail.dialogs(ctx, &mut self.sh);
        self.ftp.dialogs(ctx, &mut self.sh);
        self.about_dialog(ctx);
        self.toasts_ui(ctx);
        self.save_settings_if_dirty();
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.ftp.shutdown();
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
