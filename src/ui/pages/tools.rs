//! The Tools page: terminals with the stack's programs on PATH, information
//! for bug reports, backup and restore of ServeForge's settings, and the
//! stack's folders.

mod backup;

use crate::env::{self, PathEntry, Terminal};
use crate::paths::Layout;
use crate::settings::Settings;
use crate::ui::control::{Controller, Event};
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{self, vec2, RichText, Ui};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const VC_REDIST_URL: &str = "https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist";

/// The environment report: groups of (name, value).
#[derive(Clone, Debug, Default)]
struct Info {
    groups: Vec<(&'static str, Vec<(String, String)>)>,
}

impl Info {
    fn text(&self) -> String {
        let mut s = format!("ServeForge {}\n", env!("CARGO_PKG_VERSION"));
        for (title, rows) in &self.groups {
            s += &format!("\n[{title}]\n");
            let w = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
            for (k, v) in rows {
                s += &format!("{k:<w$}  {v}\n");
            }
        }
        s
    }
}

pub struct ToolsPage {
    entries: Vec<PathEntry>,
    entries_task: Option<Task<Vec<PathEntry>>>,
    entries_at: Option<Instant>,
    wt: Option<bool>,
    wt_task: Option<Task<bool>>,
    info: Option<Info>,
    info_task: Option<Task<Info>>,
    backup_task: Option<Task<Result<Option<(PathBuf, usize)>, String>>>,
    pick_task: Option<Task<Result<Option<backup::Preview>, String>>>,
    preview: Option<backup::Preview>,
    restore_task: Option<Task<Result<usize, String>>>,
}

impl ToolsPage {
    pub fn new(_sh: &Shared) -> Self {
        ToolsPage {
            entries: Vec::new(),
            entries_task: None,
            entries_at: None,
            wt: None,
            wt_task: None,
            info: None,
            info_task: None,
            backup_task: None,
            pick_task: None,
            preview: None,
            restore_task: None,
        }
    }

    fn poll(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        if sh.demo {
            if self.info.is_none() {
                self.entries = demo_entries(ctl);
                self.wt = Some(true);
                self.info = Some(demo_info(sh, ctl));
            }
            return;
        }
        if let Some(v) = task::poll(&mut self.entries_task) {
            self.entries = v;
        }
        let due = self.entries_at.map(|t| t.elapsed() > Duration::from_secs(5)).unwrap_or(true);
        if due && self.entries_task.is_none() {
            self.entries_at = Some(Instant::now());
            let (layout, settings) = (ctl.layout().clone(), sh.settings.clone());
            self.entries_task = Some(Task::spawn(ctx, move || env::path_entries(&layout, &settings)));
        }
        if let Some(v) = task::poll(&mut self.wt_task) {
            self.wt = Some(v);
        }
        if self.wt.is_none() && self.wt_task.is_none() {
            self.wt_task = Some(Task::spawn(ctx, || env::find_windows_terminal().is_some()));
        }
        if let Some(v) = task::poll(&mut self.info_task) {
            self.info = Some(v);
        }
        if self.info.is_none() && self.info_task.is_none() {
            self.refresh_info(ctx, sh, ctl);
        }
        if let Some(r) = task::poll(&mut self.backup_task) {
            match r {
                Ok(Some((path, n))) => sh.toast(format!("Saved {n} files to {}", path.display()), false),
                Ok(None) => {}
                Err(e) => sh.toast(e, true),
            }
        }
        if let Some(r) = task::poll(&mut self.pick_task) {
            match r {
                Ok(p) => self.preview = p,
                Err(e) => sh.toast(e, true),
            }
        }
        if let Some(r) = task::poll(&mut self.restore_task) {
            self.preview = None;
            match r {
                Ok(n) => {
                    sh.settings = Settings::load(&sh.app_dir);
                    ctl.apply_changes(&sh.settings);
                    self.info = None;
                    sh.toast(format!("Restored {n} files. The configuration was written again."), false);
                }
                Err(e) => sh.toast(e, true),
            }
        }
    }

    fn refresh_info(&mut self, ctx: &egui::Context, sh: &Shared, ctl: &Controller) {
        if sh.demo {
            return;
        }
        let layout = ctl.layout().clone();
        let settings = sh.settings.clone();
        let app_dir = sh.app_dir.clone();
        let catalog = ctl.catalog.clone();
        let elevated = sh.elevated;
        self.info_task = Some(Task::spawn(ctx, move || gather(&app_dir, &layout, &settings, &catalog, elevated)));
    }

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        self.poll(ui.ctx(), sh, ctl);
        let _ = sh.take_focus();
        widgets::page_header(
            ui,
            "Tools",
            "Terminals with the stack's programs, details for bug reports, and backups of your ServeForge settings.",
            |_| {},
        );
        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let gap = 16.0;
            let width = ui.available_width();
            if width >= 940.0 {
                let left_w = ((width - gap) * 0.56).floor();
                let right_w = width - gap - left_w;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    ui.allocate_ui_with_layout(vec2(left_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(left_w);
                        self.terminal_card(ui, sh, ctl);
                        ui.add_space(gap);
                        self.backup_card(ui, sh);
                        ui.add_space(gap);
                        self.folders_card(ui, sh, ctl);
                    });
                    ui.allocate_ui_with_layout(vec2(right_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(right_w);
                        self.info_card(ui, sh, ctl);
                    });
                });
            } else {
                self.terminal_card(ui, sh, ctl);
                ui.add_space(gap);
                self.info_card(ui, sh, ctl);
                ui.add_space(gap);
                self.backup_card(ui, sh);
                ui.add_space(gap);
                self.folders_card(ui, sh, ctl);
            }
            ui.add_space(8.0);
        });
    }

    fn terminal_card(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &Controller) {
        let p = pal(ui);
        widgets::card(ui, |ui| {
            title(ui, Icon::TERMINAL, "Terminal with the stack's programs");
            widgets::para(
                ui,
                "Opens in the projects folder with the stack first on PATH, so php, composer, node, npm, mysql, psql, wp and redis-cli just work. Composer's and npm's caches stay in the stack folder.",
            );
            ui.add_space(10.0);
            let mut open = None;
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, &Icon::TERMINAL.with("Command Prompt"), true).clicked() {
                    open = Some(Terminal::Cmd);
                }
                if widgets::ghost_button(ui, "PowerShell").clicked() {
                    open = Some(Terminal::PowerShell);
                }
                if self.wt == Some(true) && widgets::ghost_button(ui, "Windows Terminal").clicked() {
                    open = Some(Terminal::WindowsTerminal);
                }
            });
            if let Some(term) = open {
                if sh.demo {
                    sh.toast("The demo does not open terminals.", false);
                } else {
                    let layout = ctl.layout().clone();
                    let settings = sh.settings.clone();
                    let tx = ctl.sender();
                    let wake = ui.ctx().clone();
                    std::thread::spawn(move || {
                        let _ = std::fs::create_dir_all(&layout.www);
                        if let Err(e) = env::open_terminal(&layout, &settings, term, &layout.www.clone(), None, None) {
                            let _ = tx.send(Event::Note(e, true));
                            wake.request_repaint();
                        }
                    });
                }
            }
            ui.add_space(12.0);
            ui.label(RichText::new("On PATH in these terminals").font(semibold(13.0)).color(p.muted));
            ui.add_space(2.0);
            if self.entries.is_empty() {
                ui.label(RichText::new("Nothing is installed yet. Add PHP, Node.js or a database on the Components page.").color(p.faint));
            }
            ui.spacing_mut().interact_size.y = 18.0;
            egui::Grid::new("tools-path").num_columns(3).spacing(vec2(16.0, 5.0)).show(ui, |ui| {
                for e in &self.entries {
                    ui.label(RichText::new(e.label).color(p.text));
                    ui.label(RichText::new(&e.version).monospace().color(p.accent));
                    ui.label(RichText::new(e.commands).monospace().size(12.5).color(p.muted));
                    ui.end_row();
                }
            });
        });
    }

    fn backup_card(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        let busy = self.backup_task.is_some() || self.pick_task.is_some() || self.restore_task.is_some();
        widgets::card(ui, |ui| {
            title(ui, Icon::SAVE, "Back up and restore settings");
            widgets::para(
                ui,
                "A zip of your ServeForge settings, the site list, the PHP choices and the configuration files you edited. Site files and databases are not in it (back up databases on the Databases page).",
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(RichText::new(Icon::KEY.glyph()).color(p.info));
                ui.add(
                    egui::Label::new(
                        RichText::new(
                            "Passwords never leave this PC in clear text: they stay sealed by Windows (DPAPI) and open only for this Windows user here. After restoring on another PC, set the database passwords again.",
                        )
                        .size(12.5)
                        .color(p.muted),
                    )
                    .wrap(),
                );
            });
            ui.add_space(10.0);
            let mut back_up = false;
            let mut restore = false;
            ui.horizontal(|ui| {
                back_up = widgets::primary_button(ui, &Icon::EXPORT.with("Back up…"), !busy).clicked();
                restore = widgets::ghost_button_enabled(ui, &Icon::IMPORT.with("Restore…"), !busy).clicked();
                if busy {
                    ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                }
            });
            if back_up || restore {
                if sh.demo || sh.screenshot {
                    sh.toast("The demo does not read or write backups.", false);
                } else if back_up {
                    let app_dir = sh.app_dir.clone();
                    let layout = sh.layout();
                    self.backup_task = Some(Task::spawn(ui.ctx(), move || {
                        let Some(dest) = rfd::FileDialog::new()
                            .set_title("Save the ServeForge settings backup")
                            .set_file_name(backup::default_name())
                            .add_filter("Zip archive", &["zip"])
                            .save_file()
                        else {
                            return Ok(None);
                        };
                        backup::write_backup(&app_dir, &layout, &dest).map(|n| Some((dest, n)))
                    }));
                } else {
                    self.pick_task = Some(Task::spawn(ui.ctx(), || {
                        let Some(path) = rfd::FileDialog::new()
                            .set_title("Choose a ServeForge settings backup")
                            .add_filter("Zip archive", &["zip"])
                            .pick_file()
                        else {
                            return Ok(None);
                        };
                        backup::read_preview(&path).map(Some)
                    }));
                }
            }
        });
    }

    fn folders_card(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &Controller) {
        let p = pal(ui);
        let l: Layout = ctl.layout().clone();
        widgets::card(ui, |ui| {
            title(ui, Icon::FOLDER, "Folders");
            ui.add_space(4.0);
            let folders = [
                ("Stack", l.root.clone()),
                ("Projects (www)", l.www.clone()),
                ("Logs", l.logs()),
                ("Backups", l.backups()),
                ("Data", l.data()),
                ("Configuration", l.etc()),
            ];
            let mut open = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for (label, dir) in &folders {
                    if widgets::small_button(ui, &Icon::FOLDER_OPEN.with(label)).on_hover_text(dir.to_string_lossy()).clicked() {
                        open = Some(dir.clone());
                    }
                }
            });
            if let Some(dir) = open {
                if sh.demo {
                    sh.toast("The demo does not open folders.", false);
                } else {
                    let _ = std::fs::create_dir_all(&dir);
                    if let Err(e) = crate::sys::open_folder(&dir) {
                        sh.toast(e, true);
                    }
                }
            }
            ui.add_space(12.0);
            title(ui, Icon::LINK, "Links");
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Apache, PHP and the databases need the Microsoft Visual C++ runtime:").color(p.muted));
                ui.hyperlink_to(RichText::new("Visual C++ Redistributable downloads").color(p.accent), VC_REDIST_URL);
            });
        });
    }

    fn info_card(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &Controller) {
        let p = pal(ui);
        widgets::card(ui, |ui| {
            ui.horizontal(|ui| {
                title(ui, Icon::INFO, "Environment");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = self.info.is_some();
                    if widgets::small_button_enabled(ui, &Icon::COPY.with("Copy as text"), ready)
                        .on_hover_text("For bug reports: versions, ports, folders and Windows details. No passwords.")
                        .clicked()
                    {
                        if let Some(info) = &self.info {
                            ui.ctx().copy_text(info.text());
                            sh.toast("Copied the environment details.", false);
                        }
                    }
                    if !sh.demo && widgets::icon_button(ui, Icon::REFRESH, "Check again").clicked() {
                        self.refresh_info(ui.ctx(), sh, ctl);
                    }
                });
            });
            let Some(info) = &self.info else {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    ui.label(RichText::new("Collecting…").color(p.muted));
                });
                return;
            };
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.spacing_mut().interact_size.y = 18.0;
            for (group, rows) in &info.groups {
                ui.add_space(8.0);
                ui.label(RichText::new(*group).font(semibold(12.5)).color(p.faint));
                ui.add_space(2.0);
                let key_w = 132.0;
                for (k, v) in rows {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(key_w, 20.0), egui::Sense::hover());
                        widgets::text_in(ui, rect, k, crate::ui::theme::regular(13.0), p.muted);
                        let color = if v.starts_with("Not ") || v.starts_with("No ") { p.warn } else { p.text };
                        ui.add(egui::Label::new(RichText::new(v).size(13.0).color(color)).truncate()).on_hover_text(v);
                    });
                }
            }
        });
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, _ctl: &mut Controller) {
        let Some(preview) = &self.preview else { return };
        let busy = self.restore_task.is_some();
        let mut confirm = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "tools-restore", 520.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, "Restore these settings?");
            let from = preview.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let made = match (preview.created.is_empty(), preview.version.is_empty()) {
                (false, false) => format!("{from}, made {} by ServeForge {}.", preview.created, preview.version),
                _ => format!("{from}."),
            };
            widgets::para(ui, &made);
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(if p.dark { p.bg } else { p.hover })
                .stroke(egui::Stroke::new(1.0_f32, p.border))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical().max_height(200.0).auto_shrink([false, true]).show(ui, |ui| {
                        for e in &preview.entries {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(describe(&e.name)).size(13.0));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(crate::paths::fmt_bytes(e.size)).size(12.0).color(p.faint));
                                });
                            });
                        }
                    });
                });
            ui.add_space(8.0);
            widgets::para(
                ui,
                "These files replace the current ones. Running services keep running and the web servers reload with the restored configuration.",
            );
            ui.add_space(16.0);
            widgets::button_row(ui, |ui| {
                confirm = widgets::danger_button(ui, if busy { "Restoring…" } else { "Restore" }, !busy).clicked();
                cancel = widgets::ghost_button_enabled(ui, "Cancel", !busy).clicked();
            });
        });
        if confirm && !sh.demo {
            let app_dir = sh.app_dir.clone();
            let path = preview.path.clone();
            self.restore_task = Some(Task::spawn(ctx, move || backup::restore(&app_dir, &path)));
        } else if (cancel || dismissed) && !busy {
            self.preview = None;
        }
    }
}

fn title(ui: &mut Ui, icon: Icon, text: &str) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(RichText::new(icon.glyph()).size(15.0).color(p.accent));
        ui.label(RichText::new(text).font(semibold(15.5)));
    });
}

/// A friendly name for a file in a backup.
fn describe(name: &str) -> String {
    match name {
        "serveforge.json" => "ServeForge settings (serveforge.json)".into(),
        "stack/sites.json" => "Site choices (sites.json)".into(),
        "stack/etc/php/php.json" => "PHP extensions and settings (php.json)".into(),
        n => match n.strip_prefix("stack/etc/") {
            Some(rest) => format!("Edited configuration: {rest}"),
            None => n.to_string(),
        },
    }
}

/// Collects the environment report. Blocking (registry, folders); run it on a thread.
fn gather(app_dir: &std::path::Path, layout: &Layout, s: &Settings, catalog: &crate::catalog::Catalog, elevated: bool) -> Info {
    let yes_no = |b: bool| if b { "Yes".to_string() } else { "No".to_string() };
    let system = vec![
        ("Windows".to_string(), windows_version()),
        ("Administrator".to_string(), yes_no(elevated)),
        ("Visual C++ runtime".to_string(), if crate::sys::vc_runtime_installed() { "Installed".into() } else { "Not installed".into() }),
        ("Local HTTPS".to_string(), ca_state(layout, s)),
    ];
    let mut components = Vec::new();
    for c in &catalog.components {
        if let Some((v, _)) = crate::stack::active(layout, s, &c.id) {
            components.push((c.name.clone(), v));
        }
    }
    if components.is_empty() {
        components.push(("Components".into(), "None installed yet".into()));
    }
    Info {
        groups: vec![("System", system), ("Active versions", components), ("Ports", ports(s)), ("Stack", stack_rows(app_dir, layout, s))],
    }
}

fn ports(s: &Settings) -> Vec<(String, String)> {
    let p = &s.ports;
    vec![
        ("Web".into(), format!("HTTP {}, HTTPS {}, internal {}", p.http, p.https, p.http_internal)),
        ("Databases".into(), format!("MariaDB {}, MySQL {}, PostgreSQL {}", p.mysql, crate::services::mysql_port(s), p.postgres)),
        ("Redis".into(), p.redis.to_string()),
        ("Mail".into(), format!("SMTP {}, web {}", p.smtp, p.mail_web)),
        ("PHP pools".into(), format!("from {}", p.php_base)),
        ("Sharing".into(), format!("from {}", p.share_base)),
    ]
}

fn stack_rows(app_dir: &std::path::Path, layout: &Layout, s: &Settings) -> Vec<(String, String)> {
    vec![
        ("Web server".into(), s.web_server.label().to_string()),
        ("Addresses".into(), format!("name.{}", s.domain_mode.tld())),
        ("ServeForge folder".into(), app_dir.to_string_lossy().to_string()),
        ("Stack folder".into(), layout.root.to_string_lossy().to_string()),
        ("Projects".into(), layout.www.to_string_lossy().to_string()),
        ("Data".into(), layout.data().to_string_lossy().to_string()),
    ]
}

fn ca_state(layout: &Layout, s: &Settings) -> String {
    if !crate::certs::ca_exists(&layout.ssl()) {
        "No local authority yet (made with the first HTTPS site)".into()
    } else if s.ca_trusted {
        "Local authority made and trusted".into()
    } else {
        "Not trusted yet (browsers warn)".into()
    }
}

/// "Windows 11 Pro 24H2 (build 26100.2605)" from the registry.
fn windows_version() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;
    let Ok(k) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion") else {
        return "Unknown".into();
    };
    let product: String = k.get_value("ProductName").unwrap_or_else(|_| "Windows".into());
    let display: String = k.get_value("DisplayVersion").unwrap_or_default();
    let build: String = k.get_value("CurrentBuildNumber").unwrap_or_default();
    let ubr: u32 = k.get_value("UBR").unwrap_or(0);
    // Windows 11 still calls itself "Windows 10" here; the build number tells.
    let product = if build.parse::<u32>().unwrap_or(0) >= 22000 { product.replace("Windows 10", "Windows 11") } else { product };
    let mut s = product;
    if !display.is_empty() {
        s += &format!(" {display}");
    }
    if !build.is_empty() {
        s += &format!(" (build {build}.{ubr})");
    }
    s
}

fn demo_entries(ctl: &Controller) -> Vec<PathEntry> {
    let layout = ctl.layout().clone();
    env::ON_PATH
        .iter()
        .filter_map(|(id, label, sub)| {
            let v = ctl.installed(id).into_iter().next()?;
            let dir = layout.component_version(id, &v);
            Some(PathEntry { id, label, dir: if sub.is_empty() { dir } else { dir.join(sub) }, version: v, commands: env::commands_of(id) })
        })
        .collect()
}

fn demo_info(sh: &Shared, ctl: &Controller) -> Info {
    let layout = ctl.layout().clone();
    let s = &sh.settings;
    let components =
        ctl.catalog.components.iter().filter_map(|c| ctl.installed(&c.id).into_iter().next().map(|v| (c.name.clone(), v))).collect();
    Info {
        groups: vec![
            (
                "System",
                vec![
                    ("Windows".into(), "Windows 11 Pro 24H2 (build 26100.2605)".into()),
                    ("Administrator".into(), "No".into()),
                    ("Visual C++ runtime".into(), "Installed".into()),
                    ("Local HTTPS".into(), "Local authority made and trusted".into()),
                ],
            ),
            ("Active versions", components),
            ("Ports", ports(s)),
            ("Stack", stack_rows(&sh.app_dir, &layout, s)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_text_is_aligned() {
        let info = Info { groups: vec![("Ports", vec![("Web".into(), "HTTP 80".into()), ("Databases".into(), "MariaDB 3306".into())])] };
        let t = info.text();
        assert!(t.contains("[Ports]\nWeb        HTTP 80\nDatabases  MariaDB 3306\n"));
        assert_eq!(describe("stack/etc/nginx/nginx.conf"), "Edited configuration: nginx/nginx.conf");
        assert!(windows_version().starts_with("Windows"));
    }
}
