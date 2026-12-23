//! The PHP page: installed versions and the default one, extensions, Xdebug
//! and php.ini settings per version. "Apply" saves `etc\php\php.json`, writes
//! php.ini again and restarts that version's PHP processes.

mod info;

use super::components::kit;
use crate::generated::Registry;
use crate::paths::{fmt_bytes, Layout};
use crate::stack::{self, PhpConfig, PhpOptions, COMMON_INI, DEFAULT_EXTENSIONS};
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{poll, Task};
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{self, pos2, vec2, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What the disk says about one PHP version.
#[derive(Clone, Debug, Default)]
struct VersionInfo {
    extensions: Vec<String>,
    xdebug: Option<PathBuf>,
    ini: PathBuf,
    ini_exists: bool,
    ini_edited: bool,
}

fn ini_path(layout: &Layout, version: &str) -> PathBuf {
    layout.etc().join("php").join(version).join("php.ini")
}

fn read_info(layout: &Layout, version: &str) -> VersionInfo {
    let ini = ini_path(layout, version);
    let reg = Registry::open(&layout.etc());
    VersionInfo {
        extensions: stack::available_extensions(&layout.component_version("php", version)),
        xdebug: stack::xdebug_dll(layout, version),
        ini_exists: ini.exists(),
        ini_edited: reg.is_user_edited(&ini),
        ini,
    }
}

/// Extensions of a typical PHP 8 build, for the demo.
const DEMO_EXTENSIONS: &[&str] = &[
    "bz2", "com_dotnet", "curl", "dba", "enchant", "exif", "ffi", "fileinfo", "ftp", "gd", "gettext", "gmp",
    "intl", "ldap", "mbstring", "mysqli", "odbc", "openssl", "pdo_firebird", "pdo_mysql", "pdo_odbc",
    "pdo_pgsql", "pdo_sqlite", "pgsql", "shmop", "snmp", "soap", "sockets", "sodium", "sqlite3", "sysvshm",
    "tidy", "xsl", "zip",
];

fn demo_info(layout: &Layout, version: &str) -> VersionInfo {
    VersionInfo {
        extensions: DEMO_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
        xdebug: version.starts_with("8.4").then(|| layout.component_version("xdebug", "3.5.3-php8.4").join("php_xdebug.dll")),
        ini: ini_path(layout, version),
        ini_exists: true,
        ini_edited: version.starts_with("7.4"),
    }
}

fn demo_config() -> PhpConfig {
    let mut c = PhpConfig::default();
    let mut o = PhpOptions { xdebug: true, ..Default::default() };
    o.extensions.insert("xsl".into(), false);
    o.extensions.insert("gmp".into(), true);
    o.ini.insert("memory_limit".into(), "1G".into());
    o.ini.insert("date.timezone".into(), "Asia/Baghdad".into());
    o.ini.insert("realpath_cache_size".into(), "4096K".into());
    c.versions.insert("8.4.29".into(), o);
    c
}

pub struct PhpPage {
    versions: Vec<String>,
    versions_task: Option<Task<Vec<String>>>,
    versions_at: Option<Instant>,
    selected: Option<String>,
    /// The choices being edited (all versions) and the ones on disk.
    config: Option<PhpConfig>,
    saved: PhpConfig,
    config_task: Option<Task<PhpConfig>>,
    /// The file `config` came from, and its time when it was read.
    config_file: (std::path::PathBuf, Option<std::time::SystemTime>),
    info: Option<(String, VersionInfo)>,
    info_task: Option<(String, Task<VersionInfo>)>,
    /// Text boxes of the selected version: one per common setting, and the others.
    common: Vec<String>,
    extra: Vec<(String, String)>,
    buffers_for: Option<String>,
    saving: Option<Task<Result<(), String>>>,
    resetting: Option<Task<Result<(), String>>>,
    watch: kit::InstallWatch,
    confirm_reset: bool,
}

impl PhpPage {
    pub fn new(_sh: &Shared) -> Self {
        PhpPage {
            versions: Vec::new(),
            versions_task: None,
            versions_at: None,
            selected: None,
            config: None,
            saved: PhpConfig::default(),
            config_task: None,
            config_file: Default::default(),
            info: None,
            info_task: None,
            common: Vec::new(),
            extra: Vec::new(),
            buffers_for: None,
            saving: None,
            resetting: None,
            watch: kit::InstallWatch::default(),
            confirm_reset: false,
        }
    }

    fn refresh(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &Controller) {
        let due = self.versions_at.is_none_or(|t| t.elapsed() > Duration::from_secs(4));
        if due && self.versions_task.is_none() {
            self.versions_at = Some(Instant::now());
            self.versions_task = Some(if ctl.demo {
                Task::ready(ctl.installed("php"))
            } else {
                let layout = sh.layout();
                Task::spawn(ctx, move || crate::packages::installed_versions(&layout, "php"))
            });
        }
        if let Some(v) = poll(&mut self.versions_task) {
            self.versions = v;
        }
        // Restored settings or another stack folder: read the choices again,
        // unless there are changes here that are not saved yet.
        if !ctl.demo && self.saving.is_none() {
            let path = PhpConfig::path(&sh.layout());
            let time = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            let now = (path, time);
            if self.config_file != now {
                let moved = self.config_file.0 != now.0;
                self.config_file = now;
                if self.config.is_some() && (moved || !self.dirty()) {
                    self.config = None;
                }
            }
        }
        if self.config.is_none() && self.config_task.is_none() {
            self.config_task = Some(if ctl.demo {
                Task::ready(demo_config())
            } else {
                let layout = sh.layout();
                Task::spawn(ctx, move || PhpConfig::load(&layout))
            });
        }
        if let Some(c) = poll(&mut self.config_task) {
            self.saved = c.clone();
            self.config = Some(c);
            self.buffers_for = None;
        }
        let pending = self.info_task.as_mut().and_then(|(v, t)| t.take().map(|i| (v.clone(), i)));
        if let Some((v, i)) = pending {
            self.info_task = None;
            self.info = Some((v, i));
        }
        // Xdebug installs started here (or elsewhere) that ended.
        for (id, _, stage) in self.watch.update(ctl) {
            if id == "xdebug" {
                self.reload_info();
                // The controller drops failed jobs silently: say why it failed.
                if let crate::packages::Stage::Failed(e) = stage {
                    sh.toast(format!("Xdebug could not be installed: {e}"), true);
                }
            }
        }
    }

    fn reload_info(&mut self) {
        self.info = None;
        self.info_task = None;
    }

    fn ensure_info(&mut self, ctx: &egui::Context, sh: &Shared, version: &str) {
        let have = self.info.as_ref().is_some_and(|(v, _)| v == version);
        let loading = self.info_task.as_ref().is_some_and(|(v, _)| v == version);
        if have || loading {
            return;
        }
        let layout = sh.layout();
        let v = version.to_string();
        let task = if sh.demo {
            Task::ready(demo_info(&layout, version))
        } else {
            Task::spawn(ctx, move || read_info(&layout, &v))
        };
        self.info_task = Some((version.to_string(), task));
    }

    /// Fills the text boxes from the options of `version`.
    fn load_buffers(&mut self, version: &str) {
        let opts = self.config.as_ref().map(|c| c.options(version)).unwrap_or_default();
        self.common = COMMON_INI.iter().map(|(k, _, _)| opts.ini.get(*k).cloned().unwrap_or_default()).collect();
        self.extra = opts
            .ini
            .iter()
            .filter(|(k, _)| !COMMON_INI.iter().any(|(c, _, _)| c == k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.buffers_for = Some(version.to_string());
    }

    /// Writes the text boxes back into the options of `version`.
    fn commit_buffers(&mut self, version: &str) {
        let Some(config) = &mut self.config else { return };
        let mut opts = config.options(version);
        opts.ini.clear();
        for (i, (k, _, _)) in COMMON_INI.iter().enumerate() {
            if let Some(v) = self.common.get(i).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                opts.ini.insert(k.to_string(), v.to_string());
            }
        }
        for (k, v) in &self.extra {
            if !k.trim().is_empty() && !v.trim().is_empty() && info::ini_problem(k, v).is_none() {
                opts.ini.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        set_options(config, version, opts);
    }

    fn dirty(&self) -> bool {
        self.config.as_ref().is_some_and(|c| *c != self.saved)
    }

    fn default_version(&self, sh: &Shared) -> Option<String> {
        stack::resolve_php(&self.versions, sh.settings.active_version("php"), "")
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let ctx = ui.ctx().clone();
        self.refresh(&ctx, sh, ctl);
        self.finish_jobs(sh, ctl);
        let p = pal(ui);
        if let Some(f) = sh.take_focus() {
            if let Some(v) = self.versions.iter().find(|v| **v == f || crate::catalog::major_minor(v) == f) {
                self.selected = Some(v.clone());
            }
        }
        let default = self.default_version(sh);
        if self.selected.as_ref().is_none_or(|s| !self.versions.contains(s)) {
            self.selected = default.clone().or_else(|| self.versions.first().cloned());
        }
        let dirty = self.dirty();
        let saving = self.saving.is_some();
        let web_running = ctl.demo || ctl.is_running(sh.settings.web_server.id());
        let mut apply = false;
        let mut open_ini = false;
        let mut phpinfo = false;
        let has_version = self.selected.is_some();
        widgets::page_header(
            ui,
            "PHP",
            "Versions, extensions, Xdebug and php.ini settings. Each version has its own.",
            |ui| {
                apply = widgets::primary_button(ui, if saving { "Applying…" } else { "Apply changes" }, dirty && !saving)
                    .on_hover_text("Save, write php.ini again and restart this PHP version")
                    .clicked();
                open_ini = widgets::ghost_button_enabled(ui, &Icon::EDIT.with("Open php.ini"), has_version).clicked();
                phpinfo = widgets::ghost_button_enabled(ui, &Icon::INFO.with("phpinfo()"), web_running && default.is_some())
                    .on_hover_text("Shows phpinfo() of the default PHP version in the browser")
                    .on_disabled_hover_text(format!("Start {} to see phpinfo().", sh.settings.web_server.label()))
                    .clicked();
            },
        );

        if self.versions.is_empty() {
            if self.versions_task.is_some() && self.versions_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
                widgets::busy_state(ui, "Looking for PHP…", "");
                return;
            }
            ui.add_space(20.0);
            widgets::empty_state(
                ui,
                Icon::CODE,
                p.udp,
                "PHP is not installed",
                "Install one or more PHP versions on the Components page. Every site can use its own version.",
            );
            ui.vertical_centered(|ui| {
                if widgets::primary_button(ui, &Icon::PACKAGE.with("Open Components"), true).clicked() {
                    sh.go("components:php");
                }
            });
            return;
        }
        let Some(version) = self.selected.clone() else { return };
        if self.config.is_some() && self.buffers_for.as_deref() != Some(version.as_str()) {
            self.load_buffers(&version);
        }
        self.ensure_info(&ctx, sh, &version);

        // Versions.
        let mut picked = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
            for v in &self.versions {
                let pool = ctl.plan.pools.iter().find(|p| p.version == *v);
                let running = ctl.demo && pool.is_some() || pool.is_some_and(|p| ctl.is_running(&p.service_id()));
                let sites = ctl
                    .plan
                    .sites
                    .iter()
                    .filter(|s| pool.is_some_and(|p| s.php.as_deref() == Some(p.name().as_str())))
                    .count();
                if version_tile(ui, v, self.selected.as_deref() == Some(v.as_str()), default.as_deref() == Some(v.as_str()), running, sites)
                    .clicked()
                {
                    picked = Some(v.clone());
                }
            }
        });
        if let Some(v) = picked {
            if self.selected.as_deref() != Some(v.as_str()) {
                self.commit_buffers(&version);
                self.selected = Some(v);
                return;
            }
        }
        ui.add_space(6.0);
        let is_default = default.as_deref() == Some(version.as_str());
        let mut make_default = false;
        let pool = ctl.plan.pools.iter().find(|p| p.version == version).cloned();
        kit::bar(
            ui,
            30.0,
            |ui| {
                let text = match (&pool, is_default) {
                    (_, true) => "The default version: sites that do not pick a version use it, and so does phpinfo().".to_string(),
                    (Some(_), false) => "Used by sites that ask for this version.".to_string(),
                    (None, false) => "Not used by any site yet. Its php.ini is written when a site picks it.".to_string(),
                };
                ui.label(RichText::new(text).color(p.muted));
            },
            |ui| {
                if !is_default {
                    make_default = widgets::small_button(ui, "Make default").clicked();
                }
            },
        );
        if make_default {
            sh.settings.active.insert("php".into(), version.clone());
            sh.touch_settings();
            ctl.apply_changes(&sh.settings);
            sh.toast(format!("PHP {version} is now the default version."), false);
        }

        let info = self.info.as_ref().filter(|(v, _)| *v == version).map(|(_, i)| i.clone());
        if let Some(i) = &info {
            if i.ini_edited {
                ui.add_space(6.0);
                self.edited_card(ui, &version);
            }
        }
        ui.add_space(8.0);
        let Some(info) = info else {
            widgets::busy_state(ui, "Reading this PHP version…", "");
            return;
        };
        if self.config.is_none() {
            widgets::busy_state(ui, "Loading…", "");
            return;
        }

        egui::ScrollArea::vertical().id_salt("php-body").auto_shrink([false, false]).show(ui, |ui| {
            let total = ui.available_width();
            let gap = 14.0;
            let left_w = ((total - gap) * 0.5).max(320.0);
            let right_w = (total - gap - left_w).max(300.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    self.extensions_card(ui, sh, &version, &info);
                });
                ui.vertical(|ui| {
                    ui.set_width(right_w);
                    self.xdebug_card(ui, sh, ctl, &version, &info);
                    ui.add_space(12.0);
                    self.settings_card(ui);
                });
            });
            ui.add_space(12.0);
        });
        self.commit_buffers(&version);

        if apply {
            self.apply(&ctx, sh, &version, &info);
        }
        if open_ini {
            if sh.demo {
                sh.toast("The demo does not open files.", false);
            } else if !info.ini_exists {
                sh.toast(
                    format!("php.ini of PHP {version} does not exist yet: it is written when this version runs for a site."),
                    true,
                );
            } else if let Err(e) = crate::sys::open_in_editor(&sh.settings.editor, &info.ini) {
                sh.toast(e, true);
            }
        }
        if phpinfo {
            let http = sh.settings.ports.http;
            let url = if http == 80 { "http://localhost/?phpinfo=1".to_string() } else { format!("http://localhost:{http}/?phpinfo=1") };
            if sh.demo {
                sh.toast(format!("The demo would open {url}"), false);
            } else {
                kit::open_url(sh, &url);
            }
        }
    }

    /// The warning shown when php.ini was changed by hand.
    fn edited_card(&mut self, ui: &mut Ui, version: &str) {
        let p = pal(ui);
        let resetting = self.resetting.is_some();
        widgets::card(ui, |ui| {
            kit::bar(
                ui,
                40.0,
                |ui| {
                    ui.label(RichText::new(Icon::WARNING.glyph()).size(16.0).color(p.warn));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(RichText::new(format!("php.ini of PHP {version} was edited by hand")).font(semibold(14.0)));
                        ui.label(
                            RichText::new("ServeForge keeps your file as it is, so the choices on this page do not reach it.")
                                .size(12.5)
                                .color(p.muted),
                        );
                    });
                },
                |ui| {
                    if widgets::small_button_enabled(ui, "Reset php.ini to default…", !resetting).clicked() {
                        self.confirm_reset = true;
                    }
                },
            );
        });
    }

    fn extensions_card(&mut self, ui: &mut Ui, sh: &Shared, version: &str, info: &VersionInfo) {
        let p = pal(ui);
        let Some(config) = &mut self.config else { return };
        let mut opts = config.options(version);
        let on_count = info
            .extensions
            .iter()
            .filter(|e| ext_enabled(&opts, e))
            .count();
        let mut reset = false;
        let customised = !opts.extensions.is_empty();
        kit::titled_card(
            ui,
            Icon::PLUG,
            p.accent,
            "Extensions",
            |ui| {
                reset = widgets::small_button_enabled(ui, "Use the defaults", customised).clicked();
                ui.label(RichText::new(format!("{on_count} of {} on", info.extensions.len())).color(p.faint));
            },
            |ui| {
                if info.extensions.is_empty() {
                    widgets::para(ui, "This PHP folder has no ext folder with extensions.");
                    return;
                }
                let q = sh.search.trim().to_lowercase();
                let mut shown = 0;
                for name in &info.extensions {
                    let desc = info::extension_description(name).unwrap_or("");
                    if !q.is_empty() && !name.contains(&q) && !desc.to_lowercase().contains(&q) {
                        continue;
                    }
                    shown += 1;
                    let on = ext_enabled(&opts, name);
                    let default_on = DEFAULT_EXTENSIONS.contains(&name.as_str());
                    if extension_row(ui, name, desc, on, on != default_on) {
                        if !on == default_on {
                            opts.extensions.remove(name);
                        } else {
                            opts.extensions.insert(name.clone(), !on);
                        }
                    }
                }
                if shown == 0 {
                    widgets::para(ui, "No extension matches the search.");
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("OPcache is always on. Changes take effect when you apply them.")
                        .size(12.0)
                        .color(p.faint),
                );
            },
        );
        if reset {
            opts.extensions.clear();
        }
        set_options(config, version, opts);
    }

    fn xdebug_card(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller, version: &str, info: &VersionInfo) {
        let p = pal(ui);
        let Some(config) = &mut self.config else { return };
        let mut opts = config.options(version);
        let available = info.xdebug.is_some();
        let mut flip = false;
        let mut install = None;
        let mut cancel = None;
        kit::titled_card(
            ui,
            Icon::CODE,
            p.udp,
            "Xdebug",
            |ui| {
                flip = widgets::toggle(ui, opts.xdebug && available, available).clicked();
                if opts.xdebug && available {
                    widgets::badge(ui, "On", p.accent);
                }
            },
            |ui| {
                if !available {
                    match info::xdebug_for(&ctl.catalog, version) {
                        Some(xv) => {
                            let prog = ctl.install_progress("xdebug", &xv);
                            match prog {
                                Some(pr) => {
                                    ui.label(RichText::new(format!("Installing Xdebug {xv}…")).color(p.muted));
                                    if kit::progress_line(ui, &pr, !sh.screenshot) {
                                        cancel = Some(xv.clone());
                                    }
                                }
                                None => {
                                    let size = ctl.catalog.version("xdebug", &xv).map(|v| v.size).unwrap_or(0);
                                    widgets::para(ui, &format!("Xdebug is not installed for PHP {}.", crate::catalog::major_minor(version)));
                                    ui.add_space(2.0);
                                    let label = if size > 0 {
                                        format!("Install Xdebug {xv} ({})", fmt_bytes(size))
                                    } else {
                                        format!("Install Xdebug {xv}")
                                    };
                                    if widgets::small_button(ui, &label).clicked() {
                                        install = Some(xv.clone());
                                    }
                                }
                            }
                        }
                        None => widgets::para(
                            ui,
                            &format!(
                                "No Xdebug build for PHP {} is in the catalog yet. Check for catalog updates on the Components page.",
                                crate::catalog::major_minor(version)
                            ),
                        ),
                    }
                    ui.add_space(6.0);
                }
                widgets::para(
                    ui,
                    "Step through your code line by line. Your editor listens on port 9003: in VS Code install “PHP Debug” and start “Listen for Xdebug”; in PhpStorm click “Start Listening for PHP Debug Connections”.",
                );
                ui.add_space(2.0);
                widgets::para(
                    ui,
                    "Debugging starts for requests that carry the XDEBUG_TRIGGER cookie or parameter (for example ?XDEBUG_TRIGGER=1, or the “Xdebug helper” browser extension), so other pages stay fast.",
                );
            },
        );
        if flip && available {
            opts.xdebug = !opts.xdebug;
        }
        set_options(config, version, opts);
        if let Some(xv) = install {
            ctl.install("xdebug", &xv);
        }
        if let Some(xv) = cancel {
            if sh.demo {
                sh.toast("The demo does not download anything.", false);
            }
            ctl.cancel_install("xdebug", &xv);
        }
    }

    fn settings_card(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let mut add = false;
        kit::titled_card(
            ui,
            Icon::SETTINGS,
            p.info,
            "php.ini settings",
            |ui| {
                add = widgets::small_button(ui, &Icon::ADD.with("Add another setting")).clicked();
            },
            |ui| {
                ui.label(RichText::new("Leave a box empty to keep the ServeForge default shown in it.").size(12.5).color(p.faint));
                ui.add_space(4.0);
                for (i, (key, default, help)) in COMMON_INI.iter().enumerate() {
                    if let Some(buf) = self.common.get_mut(i) {
                        widgets::setting_row(ui, key, help, |ui| {
                            // A fixed box: the row's layout would stretch the text box to its height.
                            ui.allocate_ui_with_layout(
                                vec2(184.0, 34.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| kit::input(ui, buf, 150.0, default, false),
                            );
                        });
                    }
                }
                if !self.extra.is_empty() {
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(6.0);
                    ui.label(RichText::new("Your other settings").font(semibold(14.0)));
                }
                let mut remove = None;
                // Text boxes add about 32 px of frame and margin to their text width.
                let w = ((ui.available_width() - 110.0) / 2.0 - 32.0).max(60.0);
                for (i, (k, v)) in self.extra.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        kit::input(ui, k, w, "setting.name", false);
                        ui.label(RichText::new("=").color(p.faint));
                        kit::input(ui, v, w, "value", false);
                        if widgets::icon_button(ui, Icon::DELETE, "Remove this setting").clicked() {
                            remove = Some(i);
                        }
                    });
                    if let Some(problem) = info::ini_problem(k, v) {
                        kit::error_line(ui, problem);
                    }
                }
                if let Some(i) = remove {
                    self.extra.remove(i);
                }
            },
        );
        if add {
            self.extra.push((String::new(), String::new()));
        }
    }

    // ----------------------------------------------------------------------------------
    // Saving
    // ----------------------------------------------------------------------------------

    fn apply(&mut self, ctx: &egui::Context, sh: &mut Shared, version: &str, info: &VersionInfo) {
        if self.extra.iter().any(|(k, v)| info::ini_problem(k, v).is_some()) {
            sh.toast("Fix the settings marked in red first.", true);
            return;
        }
        self.commit_buffers(version);
        let Some(config) = self.config.clone() else { return };
        if sh.demo {
            self.saved = config;
            sh.toast("The demo does not change PHP; your choices are kept until it closes.", false);
            return;
        }
        if info.ini_edited {
            sh.toast(
                format!("Saved, but php.ini of PHP {version} was edited by hand and is kept as it is. Reset it to use these choices."),
                true,
            );
        }
        let layout = sh.layout();
        self.saving = Some(Task::spawn(ctx, move || config.save(&layout)));
    }

    /// Picks up a finished save or reset.
    fn finish_jobs(&mut self, sh: &mut Shared, ctl: &mut Controller) {
        if let Some(r) = poll(&mut self.saving) {
            match r {
                Err(e) => sh.toast(format!("Could not save the PHP settings: {e}"), true),
                Ok(()) => {
                    let before = std::mem::take(&mut self.saved);
                    let now = self.config.clone().unwrap_or_default();
                    ctl.apply_changes(&sh.settings);
                    // Restart the running versions whose choices changed.
                    let mut restarted = Vec::new();
                    for pool in ctl.plan.pools.clone() {
                        if before.options(&pool.version) != now.options(&pool.version) && ctl.is_running(&pool.service_id()) {
                            ctl.restart(&[pool.service_id()]);
                            restarted.push(crate::catalog::major_minor(&pool.version));
                        }
                    }
                    self.saved = now;
                    self.reload_info();
                    sh.toast(
                        if restarted.is_empty() {
                            "PHP settings saved. php.ini is written again; they apply the next time PHP starts.".to_string()
                        } else {
                            format!("PHP settings saved. Restarted PHP {}.", restarted.join(", "))
                        },
                        false,
                    );
                }
            }
        }
        if let Some(r) = poll(&mut self.resetting) {
            match r {
                Err(e) => sh.toast(format!("Could not reset php.ini: {e}"), true),
                Ok(()) => {
                    ctl.apply_changes(&sh.settings);
                    if let Some(v) = &self.selected {
                        if let Some(pool) = ctl.plan.pools.iter().find(|p| p.version == *v).cloned() {
                            if ctl.is_running(&pool.service_id()) {
                                ctl.restart(&[pool.service_id()]);
                            }
                        }
                    }
                    self.reload_info();
                    sh.toast("php.ini was reset. It is written again from your choices on this page.", false);
                }
            }
        }
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, _ctl: &mut Controller) {
        if !self.confirm_reset {
            return;
        }
        let Some(version) = self.selected.clone() else {
            self.confirm_reset = false;
            return;
        };
        let mut go = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "php-reset-ini", 460.0, |ui| {
            widgets::modal_title(ui, "Reset php.ini?");
            widgets::para(
                ui,
                &format!(
                    "Your hand edits to php.ini of PHP {version} are deleted, and the file is written again from the choices on this page. Copy anything you want to keep first."
                ),
            );
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                go = widgets::danger_button(ui, "Reset php.ini", true).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if cancel || dismissed {
            self.confirm_reset = false;
        }
        if go {
            self.confirm_reset = false;
            if sh.demo {
                sh.toast("The demo does not change any file.", false);
                return;
            }
            let layout = sh.layout();
            self.resetting = Some(Task::spawn(ctx, move || {
                let mut reg = Registry::edit(&layout.etc());
                reg.reset(&ini_path(&layout, &version)).map_err(|e| e.to_string())?;
                reg.save().map_err(|e| e.to_string())
            }));
        }
    }
}

/// Stores options for a version, dropping entries that only repeat the defaults.
fn set_options(config: &mut PhpConfig, version: &str, opts: PhpOptions) {
    if opts == PhpOptions::default() {
        config.versions.remove(version);
    } else {
        config.versions.insert(version.to_string(), opts);
    }
}

fn ext_enabled(opts: &PhpOptions, name: &str) -> bool {
    opts.extensions.get(name).copied().unwrap_or_else(|| DEFAULT_EXTENSIONS.contains(&name))
}

/// One extension: checkbox, name and what it does. Returns true when clicked.
fn extension_row(ui: &mut Ui, name: &str, desc: &str, on: bool, changed: bool) -> bool {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(6), p.hover);
    }
    let box_rect = Rect::from_min_size(rect.min + vec2(4.0, 0.0), vec2(20.0, rect.height()));
    widgets::paint_checkbox(ui, box_rect, Some(on), resp.hovered());
    let name_rect = Rect::from_min_max(pos2(rect.left() + 34.0, rect.top()), pos2(rect.left() + 150.0, rect.bottom()));
    widgets::text_in(ui, name_rect, name, semibold(13.5), if on { p.text } else { p.muted });
    let mut right = rect.right() - 6.0;
    if changed {
        let w = 64.0;
        right -= w;
        widgets::paint_badge(ui, Rect::from_min_size(pos2(right, rect.top()), vec2(w, rect.height())), "changed", p.info);
        right -= 6.0;
    }
    let desc_rect = Rect::from_min_max(pos2(rect.left() + 156.0, rect.top()), pos2(right, rect.bottom()));
    let cut = widgets::text_in(ui, desc_rect, desc, regular(12.5), p.faint);
    let resp = if cut { resp.on_hover_text(desc) } else { resp };
    resp.clicked()
}

/// A selectable tile for one installed PHP version.
fn version_tile(ui: &mut Ui, version: &str, selected: bool, default: bool, running: bool, sites: usize) -> egui::Response {
    let p = pal(ui);
    let (rect, resp) = ui.allocate_exact_size(vec2(190.0, 62.0), Sense::click());
    let fill = if selected { p.selected } else if resp.hovered() { p.hover } else { p.card };
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0_f32, if selected { p.accent } else { p.border }),
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(14.0, 10.0));
    ui.painter().text(
        inner.left_top(),
        egui::Align2::LEFT_TOP,
        format!("PHP {}", crate::catalog::major_minor(version)),
        semibold(16.0),
        p.text,
    );
    let detail = match sites {
        0 => version.to_string(),
        1 => format!("{version} · 1 site"),
        n => format!("{version} · {n} sites"),
    };
    ui.painter().text(inner.left_bottom(), egui::Align2::LEFT_BOTTOM, detail, regular(12.0), p.muted);
    if default {
        let at = Rect::from_min_size(pos2(inner.right() - 60.0, inner.top() - 1.0), vec2(60.0, 20.0));
        widgets::paint_badge(ui, at, "Default", p.accent);
    }
    let dot = pos2(inner.right() - 4.0, inner.bottom() - 7.0);
    ui.painter().circle_filled(dot, 4.0, if running { p.accent } else { p.faint.gamma_multiply(0.6) });
    resp.on_hover_text(if running { "Running" } else { "Not running" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_not_stored() {
        let mut c = PhpConfig::default();
        set_options(&mut c, "8.4.1", PhpOptions::default());
        assert!(c.versions.is_empty());
        let o = PhpOptions { xdebug: true, ..Default::default() };
        set_options(&mut c, "8.4.1", o.clone());
        assert_eq!(c.options("8.4.1"), o);
        set_options(&mut c, "8.4.1", PhpOptions::default());
        assert!(c.versions.is_empty());
    }

    #[test]
    fn extension_state() {
        let mut o = PhpOptions::default();
        assert!(ext_enabled(&o, "curl"));
        assert!(!ext_enabled(&o, "ldap"));
        o.extensions.insert("curl".into(), false);
        assert!(!ext_enabled(&o, "curl"));
    }
}
