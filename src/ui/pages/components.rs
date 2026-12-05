//! The components page: everything ServeForge can install, grouped by kind,
//! with licences, versions, installs with progress, version switching,
//! removal, disk usage and catalog updates.

pub mod kit;

use crate::catalog::{Catalog, Component, Kind, Version};
use crate::installer::{self, Progress, Stage};
use crate::paths::{dir_size, fmt_bytes};
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{poll, Task};
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{self, vec2, Align, CornerRadius, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::collections::HashMap;
use std::time::{Duration, Instant};

type Key = (String, String);

const VC_URL: &str = "https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Installed,
}

pub struct ComponentsPage {
    installed: HashMap<String, Vec<String>>,
    installed_task: Option<Task<HashMap<String, Vec<String>>>>,
    installed_at: Option<Instant>,
    sizes: HashMap<Key, u64>,
    sizes_task: Option<Task<Vec<(Key, u64)>>>,
    vc: Option<bool>,
    vc_task: Option<Task<bool>>,
    update_task: Option<Task<Result<Option<Catalog>, String>>>,
    update_note: Option<(String, bool)>,
    watch: kit::InstallWatch,
    errors: HashMap<Key, String>,
    removing: Option<(Key, Task<Result<(), String>>)>,
    confirm_remove: Option<Key>,
    focus: Option<(String, Instant, bool)>,
    filter: Filter,
}

/// Why a version cannot be removed now, if it cannot.
pub fn remove_blocked(name: &str, version: &str, active: bool, running: bool, only_one: bool) -> Option<String> {
    if running {
        return Some(format!("{name} {version} is running. Stop it on the Services page first."));
    }
    if active && !only_one {
        return Some(format!(
            "{name} {version} is the active version. Switch to another version with “Use this version” first."
        ));
    }
    None
}

/// The version in use: the chosen one when installed, otherwise the newest.
pub fn active_version(chosen: Option<&str>, installed: &[String]) -> Option<String> {
    chosen
        .filter(|v| installed.iter().any(|i| i == v))
        .map(|v| v.to_string())
        .or_else(|| installed.first().cloned())
}

/// Components in display order: by kind, then as listed in the catalog.
pub fn grouped(catalog: &Catalog) -> Vec<(Kind, Vec<&Component>)> {
    let mut kinds: Vec<Kind> = catalog.components.iter().map(|c| c.kind).collect();
    kinds.sort();
    kinds.dedup();
    kinds
        .into_iter()
        .map(|k| (k, catalog.components.iter().filter(|c| c.kind == k).collect()))
        .collect()
}

fn matches(c: &Component, q: &str) -> bool {
    let q = q.trim().to_lowercase();
    q.is_empty()
        || c.name.to_lowercase().contains(&q)
        || c.id.contains(&q)
        || c.description.to_lowercase().contains(&q)
        || c.license.to_lowercase().contains(&q)
        || c.kind.label().to_lowercase().contains(&q)
}

/// Components where "Use this version" makes no sense (several run side by side,
/// or they are picked by another component).
fn has_active(id: &str) -> bool {
    id != "xdebug"
}

impl ComponentsPage {
    pub fn new(_sh: &Shared) -> Self {
        ComponentsPage {
            installed: HashMap::new(),
            installed_task: None,
            installed_at: None,
            sizes: HashMap::new(),
            sizes_task: None,
            vc: None,
            vc_task: None,
            update_task: None,
            update_note: None,
            watch: kit::InstallWatch::default(),
            errors: HashMap::new(),
            removing: None,
            confirm_remove: None,
            focus: None,
            filter: Filter::All,
        }
    }

    fn refresh(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        // Installs that ended: remember failures, read the disk again.
        let mut changed = false;
        for (id, v, stage) in self.watch.update(ctl) {
            changed = true;
            let name = ctl.catalog.get(&id).map(|c| c.name.clone()).unwrap_or_else(|| id.clone());
            match stage {
                Stage::Failed(e) => {
                    sh.toast(format!("{name} {v} could not be installed."), true);
                    self.errors.insert((id, v), e);
                }
                Stage::Done => sh.toast(format!("{name} {v} is installed."), false),
                _ => {}
            }
        }
        if changed {
            self.installed_at = None;
        }
        let due = self.installed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(5));
        if due && self.installed_task.is_none() {
            self.installed_at = Some(Instant::now());
            let ids: Vec<String> = ctl.catalog.components.iter().map(|c| c.id.clone()).collect();
            self.installed_task = Some(if ctl.demo {
                Task::ready(ids.iter().map(|id| (id.clone(), ctl.installed(id))).collect())
            } else {
                let layout = sh.layout();
                Task::spawn(ctx, move || {
                    ids.into_iter()
                        .map(|id| {
                            let v = installer::installed_versions(&layout, &id);
                            (id, v)
                        })
                        .collect()
                })
            });
        }
        if let Some(map) = poll(&mut self.installed_task) {
            self.installed = map;
        }
        // Disk usage of new installs.
        if self.sizes_task.is_none() {
            let missing: Vec<Key> = self
                .installed
                .iter()
                .flat_map(|(id, vs)| vs.iter().map(move |v| (id.clone(), v.clone())))
                .filter(|k| !self.sizes.contains_key(k))
                .collect();
            if !missing.is_empty() {
                self.sizes_task = Some(if ctl.demo {
                    let cat = ctl.catalog.clone();
                    Task::ready(
                        missing
                            .into_iter()
                            .map(|k| {
                                let s = cat.version(&k.0, &k.1).map(|v| v.size).unwrap_or(40 << 20);
                                (k, s * 27 / 10)
                            })
                            .collect(),
                    )
                } else {
                    let layout = sh.layout();
                    Task::spawn(ctx, move || {
                        missing
                            .into_iter()
                            .map(|k| {
                                let s = dir_size(&layout.component_version(&k.0, &k.1));
                                (k, s)
                            })
                            .collect()
                    })
                });
            }
        }
        if let Some(list) = poll(&mut self.sizes_task) {
            self.sizes.extend(list);
        }
        if self.vc.is_none() && self.vc_task.is_none() {
            self.vc_task = Some(if ctl.demo { Task::ready(true) } else { Task::spawn(ctx, crate::sys::vc_runtime_installed) });
        }
        if let Some(v) = poll(&mut self.vc_task) {
            self.vc = Some(v);
        }
        if let Some(r) = poll(&mut self.update_task) {
            self.update_note = Some(match r {
                Ok(Some(c)) => {
                    let text = format!(
                        "A newer catalog (revision {}) was downloaded and is used from now on, and at every start.",
                        c.revision
                    );
                    ctl.catalog = c;
                    self.installed_at = None;
                    (text, false)
                }
                Ok(None) => ("You have the newest catalog.".into(), false),
                Err(e) => (e, true),
            });
        }
        if let Some(r) = self.removing.as_mut().and_then(|(_, t)| t.take()) {
            let ((id, v), _) = self.removing.take().expect("removing");
            let name = ctl.catalog.get(&id).map(|c| c.name.clone()).unwrap_or_else(|| id.clone());
            match r {
                Ok(()) => {
                    sh.toast(format!("Removed {name} {v}."), false);
                    self.sizes.remove(&(id, v));
                    ctl.refresh_plan(&sh.settings);
                }
                Err(e) => sh.toast(e, true),
            }
            self.installed_at = None;
        }
    }

    fn installed_of(&self, id: &str) -> &[String] {
        self.installed.get(id).map(|v| v.as_slice()).unwrap_or(&[])
    }

    fn running(ctl: &Controller, id: &str, version: &str) -> bool {
        let dir = ctl.layout().component_version(id, version);
        ctl.services.iter().any(|s| s.dir == dir && ctl.is_running(&s.id))
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller) {
        let ctx = ui.ctx().clone();
        self.refresh(&ctx, sh, ctl);
        if let Some(f) = sh.take_focus() {
            let id = if f == "postgres" { "postgresql".to_string() } else { f };
            self.filter = Filter::All;
            self.focus = Some((id, Instant::now(), false));
        }
        let p = pal(ui);
        let checking = self.update_task.is_some();
        let mut check = false;
        widgets::page_header(
            ui,
            "Components",
            "Install, switch and remove the programs ServeForge runs. Each comes from its official source.",
            |ui| {
                check = widgets::ghost_button_enabled(
                    ui,
                    &Icon::SYNC.with(if checking { "Checking…" } else { "Check for updates" }),
                    !checking,
                )
                .on_hover_text("Download the newest component list from the ServeForge repository")
                .clicked();
                ui.label(RichText::new(format!("Catalog {}", ctl.catalog.revision)).color(p.faint));
            },
        );
        if check {
            if sh.demo {
                self.update_note = Some(("The demo does not go online. You have the newest catalog.".into(), false));
            } else {
                let (dir, url, cat) = (sh.app_dir.clone(), sh.settings.catalog_url.clone(), ctl.catalog.clone());
                self.update_task = Some(Task::spawn(&ctx, move || installer::update_catalog(&dir, &url, &cat)));
            }
        }

        // Filters, totals and the integrity promise.
        let installed_count = self.installed.values().filter(|v| !v.is_empty()).count();
        let on_disk: u64 = self.sizes.iter().filter(|(k, _)| self.installed_of(&k.0).contains(&k.1)).map(|(_, s)| *s).sum();
        kit::bar(
            ui,
            34.0,
            |ui| {
                if widgets::chip(ui, "All", Some(ctl.catalog.components.len()), self.filter == Filter::All).clicked() {
                    self.filter = Filter::All;
                }
                if widgets::chip(ui, "Installed", Some(installed_count), self.filter == Filter::Installed).clicked() {
                    self.filter = Filter::Installed;
                }
                ui.add_space(6.0);
                if on_disk > 0 {
                    ui.label(RichText::new(format!("{} on disk", fmt_bytes(on_disk))).color(p.muted));
                }
            },
            |ui| {
                ui.label(
                    RichText::new("Every download is checked against its SHA-256 hash from the catalog before anything is unpacked.")
                        .size(12.5)
                        .color(p.faint),
                );
                ui.label(RichText::new(Icon::SHIELD.glyph()).color(p.accent));
            },
        );
        if let Some((text, err)) = self.update_note.clone() {
            ui.add_space(4.0);
            let mut close = false;
            widgets::card(ui, |ui| {
                kit::bar(
                    ui,
                    26.0,
                    |ui| {
                        let (icon, color) = if err { (Icon::ERROR, p.danger) } else { (Icon::DONE, p.accent) };
                        ui.label(RichText::new(icon.glyph()).color(color));
                        ui.label(RichText::new(&text).color(if err { p.danger } else { p.text }));
                    },
                    |ui| {
                        close = widgets::icon_button(ui, Icon::CLOSE, "Dismiss").clicked();
                    },
                );
            });
            if close {
                self.update_note = None;
            }
        }
        if self.vc == Some(false) {
            ui.add_space(4.0);
            widgets::card(ui, |ui| {
                kit::bar(
                    ui,
                    44.0,
                    |ui| {
                        ui.label(RichText::new(Icon::WARNING.glyph()).size(16.0).color(p.warn));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(RichText::new("The Microsoft Visual C++ runtime is missing").font(semibold(14.0)));
                            ui.label(
                                RichText::new("Apache, PHP and MySQL need the Visual C++ 2015-2022 Redistributable (x64). Install it once from Microsoft.")
                                    .size(12.5)
                                    .color(p.muted),
                            );
                        });
                    },
                    |ui| {
                        if widgets::small_button(ui, &Icon::GLOBE.with("Get it from Microsoft")).clicked() {
                            kit::open_url(sh, VC_URL);
                        }
                    },
                );
            });
        }
        ui.add_space(8.0);

        let catalog = ctl.catalog.clone();
        let groups = grouped(&catalog);
        let focus_id = self.focus.as_ref().map(|f| f.0.clone());
        let mut any = false;
        egui::ScrollArea::vertical().id_salt("components").auto_shrink([false, false]).show(ui, |ui| {
            for (kind, comps) in &groups {
                let shown: Vec<&&Component> = comps
                    .iter()
                    .filter(|c| matches(c, &sh.search))
                    .filter(|c| self.filter == Filter::All || !self.installed_of(&c.id).is_empty())
                    .collect();
                if shown.is_empty() {
                    continue;
                }
                any = true;
                ui.add_space(4.0);
                kit::heading(ui, kind.label(), Some(shown.len()));
                ui.add_space(2.0);
                for c in shown {
                    let r = ui.scope(|ui| self.component_card(ui, sh, ctl, c)).response;
                    if focus_id.as_deref() == Some(c.id.as_str()) {
                        self.paint_focus(ui, r.rect);
                    }
                    ui.add_space(10.0);
                }
            }
            if !any {
                widgets::empty_state(
                    ui,
                    Icon::SEARCH,
                    p.muted,
                    "Nothing to show",
                    if self.filter == Filter::Installed && sh.search.trim().is_empty() {
                        "Nothing is installed yet. Pick “All” to see what you can install."
                    } else {
                        "No component matches the search."
                    },
                );
            }
        });
    }

    /// Scrolls to the focused card once and outlines it for a moment.
    fn paint_focus(&mut self, ui: &mut Ui, rect: Rect) {
        let p = pal(ui);
        let Some((_, at, scrolled)) = &mut self.focus else { return };
        if !*scrolled {
            ui.scroll_to_rect(rect, Some(Align::TOP));
            *scrolled = true;
        }
        let t = at.elapsed().as_secs_f32() / 2.5;
        if t >= 1.0 {
            self.focus = None;
            return;
        }
        let k = widgets::tint_strength(t);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(2.0_f32, p.accent.gamma_multiply(k)),
            StrokeKind::Inside,
        );
        ui.ctx().request_repaint_after(Duration::from_millis(30));
    }

    fn component_card(&mut self, ui: &mut Ui, sh: &mut Shared, ctl: &mut Controller, c: &Component) {
        let p = pal(ui);
        let installed: Vec<String> = self.installed_of(&c.id).to_vec();
        let active = if has_active(&c.id) { active_version(sh.settings.active_version(&c.id), &installed) } else { None };
        widgets::card(ui, |ui| {
            kit::bar(
                ui,
                38.0,
                |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    widgets::program_icon(ui, r, &c.name, None);
                    ui.add_space(4.0);
                    ui.label(RichText::new(&c.name).font(semibold(16.5)));
                    if !installed.is_empty() {
                        widgets::badge(ui, "Installed", p.accent);
                    }
                },
                |ui| {
                    if !c.homepage.is_empty() {
                        kit::link(ui, sh, &format!("{} Homepage", Icon::LINK.glyph()).trim().to_string(), &c.homepage);
                    }
                },
            );
            if !c.description.is_empty() {
                widgets::para(ui, &c.description);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(RichText::new("Licence").size(13.0).color(p.faint));
                kit::link(ui, sh, &c.license, &c.license_url);
                if !c.license_note.is_empty() {
                    ui.label(RichText::new("·").color(p.faint));
                    ui.label(RichText::new(&c.license_note).size(12.5).color(p.muted));
                }
            });
            ui.add_space(6.0);
            widgets::divider(ui);
            for v in &c.versions {
                self.version_row(ui, sh, ctl, c, v, &installed, active.as_deref());
            }
            // Installed versions the catalog no longer lists.
            for iv in installed.iter().filter(|iv| !c.versions.iter().any(|v| &v.version == *iv)) {
                let ghost = Version {
                    version: iv.clone(),
                    url: String::new(),
                    sha256: String::new(),
                    size: 0,
                    format: Default::default(),
                    strip: None,
                    file_name: None,
                    hash_source: String::new(),
                    notes: "No longer in the catalog.".into(),
                    recommended: false,
                };
                self.version_row(ui, sh, ctl, c, &ghost, &installed, active.as_deref());
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn version_row(
        &mut self,
        ui: &mut Ui,
        sh: &mut Shared,
        ctl: &mut Controller,
        c: &Component,
        v: &Version,
        installed: &[String],
        active: Option<&str>,
    ) {
        let p = pal(ui);
        let key: Key = (c.id.clone(), v.version.clone());
        let is_installed = installed.contains(&v.version);
        let is_active = active == Some(v.version.as_str());
        let progress = if ctl.demo { demo_progress(c, v, is_installed) } else { ctl.install_progress(&c.id, &v.version) };
        let removing = self.removing.as_ref().is_some_and(|(k, _)| *k == key);
        let in_catalog = !v.url.is_empty();
        let mut install = false;
        let mut use_it = false;
        let mut remove = false;
        kit::bar(
            ui,
            42.0,
            |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(118.0, 24.0), Sense::hover());
                widgets::text_in(ui, r, &v.version, semibold(13.5), p.text);
                let (r, resp) = ui.allocate_exact_size(vec2(78.0, 24.0), Sense::hover());
                if is_installed {
                    let text = self.sizes.get(&key).map(|s| fmt_bytes(*s)).unwrap_or_else(|| "…".into());
                    widgets::text_in(ui, r, &text, regular(12.5), p.muted);
                    resp.on_hover_text("Size on disk");
                } else if v.size > 0 {
                    widgets::text_in(ui, r, &fmt_bytes(v.size), regular(12.5), p.faint);
                    resp.on_hover_text("Download size");
                }
                let notes_w = (ui.available_width() - 236.0).max(40.0);
                let start = ui.cursor().min.x;
                if is_active {
                    widgets::badge(ui, if c.id == "php" { "Default" } else { "Active" }, p.accent);
                } else if is_installed {
                    widgets::badge(ui, "Installed", p.info);
                }
                if v.recommended {
                    widgets::badge(ui, "Recommended", p.udp);
                }
                let used = ui.cursor().min.x - start;
                if !v.notes.is_empty() {
                    let (r, resp) = ui.allocate_exact_size(vec2((notes_w - used).max(40.0), 24.0), Sense::hover());
                    if widgets::text_in(ui, r, &v.notes, regular(12.5), p.muted) {
                        resp.on_hover_text(&v.notes);
                    }
                }
            },
            |ui| {
                if removing {
                    ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    ui.label(RichText::new("Removing…").color(p.muted));
                    return;
                }
                if progress.is_some() {
                    return;
                }
                if is_installed {
                    remove = widgets::small_button(ui, "Remove…").clicked();
                    if has_active(&c.id) && !is_active {
                        let label = if c.id == "php" { "Make default" } else { "Use this version" };
                        use_it = widgets::small_button(ui, label).clicked();
                    }
                } else if in_catalog {
                    install = kit::primary_small(ui, "Install").clicked();
                }
            },
        );
        if let Some(pr) = &progress {
            if kit::progress_line(ui, pr, !sh.screenshot) {
                if ctl.demo {
                    sh.toast("The demo does not download anything.", false);
                } else {
                    ctl.cancel_install(&c.id, &v.version);
                }
            }
        }
        if let Some(e) = self.errors.get(&key).cloned() {
            let mut dismiss = false;
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 90.0).max(100.0));
                    kit::error_line(ui, &e);
                });
                dismiss = widgets::small_button(ui, "Dismiss").clicked();
            });
            if dismiss {
                self.errors.remove(&key);
            }
        }
        if install {
            self.errors.remove(&key);
            ctl.install(&c.id, &v.version);
        }
        if use_it {
            sh.settings.active.insert(c.id.clone(), v.version.clone());
            sh.touch_settings();
            ctl.apply_changes(&sh.settings);
            let running = ctl.services.iter().any(|s| s.dir.starts_with(ctl.layout().component(&c.id)) && ctl.is_running(&s.id));
            sh.toast(
                if c.id == "php" {
                    format!("PHP {} is now the default version.", v.version)
                } else if running {
                    format!("{} {} is now active. Restart {} to switch to it.", c.name, v.version, c.name)
                } else {
                    format!("{} {} is now active.", c.name, v.version)
                },
                false,
            );
        }
        if remove {
            self.confirm_remove = Some(key);
        }
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) {
        let Some((id, version)) = self.confirm_remove.clone() else { return };
        let name = ctl.catalog.get(&id).map(|c| c.name.clone()).unwrap_or_else(|| id.clone());
        let installed = self.installed_of(&id).to_vec();
        let active = has_active(&id) && active_version(sh.settings.active_version(&id), &installed).as_deref() == Some(version.as_str());
        let running = Self::running(ctl, &id, &version);
        let blocked = remove_blocked(&name, &version, active, running, installed.len() == 1);
        let size = self.sizes.get(&(id.clone(), version.clone())).copied();
        let mut go = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "component-remove", 460.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, &format!("Remove {name} {version}?"));
            match &blocked {
                Some(why) => {
                    ui.add(egui::Label::new(RichText::new(why).color(p.warn)).wrap());
                }
                None => {
                    let freed = size.map(|s| format!(" This frees {}.", fmt_bytes(s))).unwrap_or_default();
                    let data = match id.as_str() {
                        "mariadb" | "mysql" | "postgresql" => " Your databases are kept: they live in the data folder, not with the program.",
                        "php" => " Sites that ask for this version use another installed one.",
                        _ => "",
                    };
                    let last = if installed.len() == 1 {
                        format!(" It is the only version: there is no {name} until you install one again.")
                    } else {
                        String::new()
                    };
                    widgets::para(ui, &format!("The program folder is deleted. You can install it again at any time.{data}{last}{freed}"));
                }
            }
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                if blocked.is_none() {
                    go = widgets::danger_button(ui, "Remove", true).clicked();
                    cancel = widgets::ghost_button(ui, "Cancel").clicked();
                } else {
                    cancel = widgets::ghost_button(ui, "Close").clicked();
                }
            });
        });
        if cancel || dismissed {
            self.confirm_remove = None;
        }
        if go && blocked.is_none() {
            self.confirm_remove = None;
            if sh.demo {
                sh.toast("The demo does not remove anything.", false);
                return;
            }
            if self.removing.is_some() {
                sh.toast("Another component is being removed.", true);
                return;
            }
            let layout = sh.layout();
            let (i, v) = (id.clone(), version.clone());
            self.removing = Some(((id, version), Task::spawn(ctx, move || installer::uninstall(&layout, &i, &v))));
        }
    }
}

/// The demo shows one download in progress (nothing is downloaded).
fn demo_progress(c: &Component, v: &Version, installed: bool) -> Option<Progress> {
    (!installed && c.id == "mysql" && v.recommended).then(|| Progress {
        stage: Stage::Downloading,
        done: v.size * 42 / 100,
        total: v.size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_falls_back_to_newest() {
        let inst = vec!["8.4.28".to_string(), "7.4.33".to_string()];
        assert_eq!(active_version(Some("7.4.33"), &inst).as_deref(), Some("7.4.33"));
        assert_eq!(active_version(Some("8.3.0"), &inst).as_deref(), Some("8.4.28"));
        assert_eq!(active_version(None, &inst).as_deref(), Some("8.4.28"));
        assert_eq!(active_version(Some("1"), &[]), None);
    }

    #[test]
    fn removal_rules() {
        assert!(remove_blocked("PHP", "8.4", false, true, false).is_some());
        assert!(remove_blocked("PHP", "8.4", true, false, false).is_some());
        assert!(remove_blocked("PHP", "8.4", true, false, true).is_none(), "the only version may go");
        assert!(remove_blocked("PHP", "8.4", false, false, false).is_none());
    }

    #[test]
    fn groups_follow_kind_order() {
        let c = Catalog::builtin();
        let g = grouped(&c);
        assert_eq!(g.first().map(|x| x.0), Some(Kind::Web));
        let total: usize = g.iter().map(|x| x.1.len()).sum();
        assert_eq!(total, c.components.len());
        assert!(g.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn every_licence_is_shown() {
        for comp in &Catalog::builtin().components {
            assert!(!comp.license.is_empty() && comp.license_url.starts_with("https://"), "{}", comp.id);
        }
    }
}
