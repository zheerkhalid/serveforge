//! The Logs page: every log of the stack on the left, the end of the chosen
//! one on the right.
//!
//! The folder is listed and the file is read on background threads; with
//! "Follow" on, the file is checked again every second and the view stays at
//! the bottom. Only the last 256 KB are read, so huge logs cost nothing.

use crate::paths::fmt_bytes;
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, regular, semibold, Icon, Palette};
use crate::ui::widgets;
use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Color32, CornerRadius, FontFamily, FontId, Frame, Margin,
    Rect, RichText, Sense, Stroke, TextFormat, Ui,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How much of the end of a file is read.
const TAIL_BYTES: u64 = 256 * 1024;
const LIST_ROW_H: f32 = 50.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Services,
    Sites,
}

#[derive(Clone, Debug)]
struct LogFile {
    path: PathBuf,
    name: String,
    group: Group,
    size: u64,
    /// Unix time of the last change.
    modified: i64,
    /// Plain-English name, filled in on the UI thread.
    title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Normal,
    Warn,
    Error,
}

/// The end of one file, ready to show.
struct Loaded {
    path: PathBuf,
    lines: Vec<String>,
    lower: Vec<String>,
    levels: Vec<Level>,
    /// Longest line in characters (for the horizontal scroll).
    widest: usize,
    size: u64,
    stamp: Option<SystemTime>,
    /// Only the end of the file was read.
    cut: bool,
}

enum ReadResult {
    Same,
    New(Box<Loaded>),
    Failed(String),
}

pub struct LogsPage {
    demo: bool,
    files: Vec<LogFile>,
    list_task: Option<Task<Vec<LogFile>>>,
    listed_at: Option<Instant>,
    listed_once: bool,
    selected: Option<PathBuf>,
    /// A service id or file name from `go("logs:...")`, picked once the list is there.
    want: Option<String>,
    loaded: Option<Loaded>,
    read_error: Option<String>,
    read_task: Option<(PathBuf, Task<ReadResult>)>,
    read_at: Option<Instant>,
    follow: bool,
    /// Lines that match the search: (query, generation) -> indices.
    filter: Option<(String, u64, Vec<usize>)>,
    generation: u64,
    confirm_clear: Option<PathBuf>,
    clear_task: Option<Task<Result<(), String>>>,
}

impl LogsPage {
    pub fn new(sh: &Shared) -> Self {
        let mut page = LogsPage {
            demo: sh.demo,
            files: Vec::new(),
            list_task: None,
            listed_at: None,
            listed_once: false,
            selected: None,
            want: None,
            loaded: None,
            read_error: None,
            read_task: None,
            read_at: None,
            follow: true,
            filter: None,
            generation: 0,
            confirm_clear: None,
            clear_task: None,
        };
        if sh.demo {
            page.files = demo_files();
            page.listed_once = true;
        }
        page
    }

    // ----------------------------------------------------------------------------------
    // Background work
    // ----------------------------------------------------------------------------------

    fn pump(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &Controller) {
        if let Some(mut files) = task::poll(&mut self.list_task) {
            for f in &mut files {
                f.title = describe(&f.name, f.group, |id| {
                    ctl.services.iter().find(|s| s.id == id).map(|s| s.label.clone())
                });
            }
            self.files = files;
            self.listed_once = true;
            if let Some(sel) = &self.selected {
                if !self.files.iter().any(|f| &f.path == sel) {
                    self.selected = None;
                    self.loaded = None;
                }
            }
        }
        if !self.demo {
            let due = self.listed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
            if due && self.list_task.is_none() {
                self.listed_at = Some(Instant::now());
                let logs = ctl.layout().logs();
                self.list_task = Some(Task::spawn(ctx, move || list_logs(&logs)));
            }
        }
        if self.listed_once {
            if let Some(want) = self.want.take() {
                self.pick_for(&want, sh, ctl);
            }
            if self.selected.is_none() {
                // Start with the first error log: that is what people come here for.
                let first = self
                    .files
                    .iter()
                    .find(|f| f.group == Group::Services && f.name.contains("error") && f.size > 0)
                    .or_else(|| self.files.first());
                if let Some(path) = first.map(|f| f.path.clone()) {
                    self.select(path);
                }
            }
        }
        // Reading.
        if let Some((path, t)) = &mut self.read_task {
            if let Some(r) = t.take() {
                let same_file = self.selected.as_ref() == Some(path);
                self.read_task = None;
                if same_file {
                    match r {
                        ReadResult::Same => {}
                        ReadResult::New(l) => {
                            self.loaded = Some(*l);
                            self.read_error = None;
                            self.generation += 1;
                        }
                        ReadResult::Failed(e) => {
                            self.read_error = Some(e);
                            self.loaded = None;
                        }
                    }
                }
            }
        }
        if let Some(sel) = self.selected.clone() {
            let loaded_this = self.loaded.as_ref().is_some_and(|l| l.path == sel);
            let due = !loaded_this && self.read_error.is_none()
                || (self.follow && self.read_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)));
            if due && self.read_task.is_none() {
                self.read_at = Some(Instant::now());
                if self.demo {
                    if !loaded_this {
                        let name = sel.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let text = demo_text(&name);
                        let size = self.files.iter().find(|f| f.path == sel).map(|f| f.size).unwrap_or(0);
                        let mut l = make_loaded(sel.clone(), &text, size, None, false);
                        l.cut = size > text.len() as u64;
                        self.loaded = Some(l);
                        self.generation += 1;
                    }
                } else {
                    let prev = self.loaded.as_ref().filter(|l| l.path == sel).map(|l| (l.size, l.stamp));
                    let p2 = sel.clone();
                    self.read_task = Some((sel, Task::spawn(ctx, move || read_tail(&p2, prev))));
                }
            }
            if self.follow && !self.demo && !sh.screenshot {
                ctx.request_repaint_after(Duration::from_millis(1000));
            }
        }
        if let Some(r) = task::poll(&mut self.clear_task) {
            match r {
                Ok(()) => {
                    sh.toast("The log was cleared.", false);
                    self.loaded = None;
                    self.listed_at = None;
                }
                Err(e) => sh.toast(e, true),
            }
        }
    }

    fn select(&mut self, path: PathBuf) {
        if self.selected.as_ref() != Some(&path) {
            self.selected = Some(path);
            self.loaded = None;
            self.read_error = None;
            self.read_at = None;
            self.filter = None;
        }
    }

    /// Picks the file for a service id ("apache") or a file name.
    fn pick_for(&mut self, want: &str, sh: &mut Shared, ctl: &Controller) {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(s) = ctl.services.iter().find(|s| s.id == want) {
            candidates = crate::services::log_files(ctl.layout(), s);
        }
        let in_list = |p: &Path| self.files.iter().find(|f| names_match(&f.path, p)).cloned();
        let found = candidates
            .iter()
            .filter_map(|c| in_list(c))
            .find(|f| f.size > 0)
            .or_else(|| candidates.iter().find_map(|c| in_list(c)))
            .or_else(|| {
                let w = want.to_lowercase();
                self.files.iter().find(|f| f.name.to_lowercase().starts_with(&w)).cloned()
            });
        match found {
            Some(f) => self.select(f.path),
            None => sh.toast(format!("{} has not written a log yet.", ctl.label(want)), false),
        }
    }

    // ----------------------------------------------------------------------------------
    // Page
    // ----------------------------------------------------------------------------------

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared, ctl: &mut Controller) {
        if let Some(f) = sh.take_focus() {
            self.want = Some(f);
        }
        self.pump(ui.ctx(), sh, ctl);
        let mut refresh = false;
        widgets::page_header(
            ui,
            "Logs",
            "What your services and sites write down. The newest lines are at the bottom.",
            |ui| {
                refresh = widgets::ghost_button(ui, &Icon::REFRESH.with("Refresh")).clicked();
            },
        );
        if refresh {
            self.listed_at = None;
            self.read_at = None;
            if let Some(l) = &mut self.loaded {
                l.stamp = None;
                l.size = u64::MAX;
            }
        }
        ui.add_space(4.0);
        let area = ui.available_rect_before_wrap();
        let list_w = (area.width() * 0.28).clamp(250.0, 330.0);
        let gap = 14.0;
        let left = Rect::from_min_size(area.min, vec2(list_w, area.height() - 4.0));
        let right = Rect::from_min_max(pos2(left.right() + gap, area.top()), pos2(area.right(), area.bottom() - 4.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
            pane(ui, Margin::same(6), |ui| self.list_ui(ui, sh, ctl));
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            pane(ui, Margin::same(14), |ui| self.viewer_ui(ui, sh));
        });
        ui.allocate_rect(area, Sense::hover());
    }

    fn list_ui(&mut self, ui: &mut Ui, _sh: &mut Shared, _ctl: &Controller) {
        let p = pal(ui);
        if !self.listed_once {
            ui.add_space(12.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("Looking for logs…").color(p.muted)));
            return;
        }
        if self.files.is_empty() {
            widgets::empty_state(ui, Icon::LOG, p.info, "No logs yet", "Services write their logs here once they run.");
            return;
        }
        let now = crate::sys::now_unix();
        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt("logs-files")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for group in [Group::Services, Group::Sites] {
                    let items: Vec<&LogFile> = self.files.iter().filter(|f| f.group == group).collect();
                    if items.is_empty() {
                        continue;
                    }
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                    let title = match group {
                        Group::Services => "SERVICES",
                        Group::Sites => "SITES",
                    };
                    widgets::text_in(ui, r.shrink2(vec2(10.0, 0.0)), title, semibold(11.5), p.faint);
                    for f in items {
                        let sel = self.selected.as_ref() == Some(&f.path);
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LIST_ROW_H), Sense::click());
                        widgets::row_background(ui, rect, sel, resp.hovered(), widgets::RowTint::None);
                        let inner = rect.shrink2(vec2(10.0, 0.0));
                        let sub = format!("{}  ·  {}  ·  {}", f.name, fmt_bytes(f.size), ago(now, f.modified));
                        widgets::two_lines(
                            ui,
                            inner,
                            (&f.title, if sel { semibold(14.0) } else { regular(14.0) }, p.text),
                            (&sub, p.faint),
                        );
                        if resp.on_hover_text(f.path.display().to_string()).clicked() {
                            clicked = Some(f.path.clone());
                        }
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(path) = clicked {
            self.select(path);
        }
    }

    fn viewer_ui(&mut self, ui: &mut Ui, sh: &mut Shared) {
        let p = pal(ui);
        let Some(sel) = self.selected.clone() else {
            if self.listed_once && !self.files.is_empty() {
                widgets::empty_state(ui, Icon::LOG, p.muted, "No log selected", "Pick a log on the left.");
            }
            return;
        };
        let file = self.files.iter().find(|f| f.path == sel).cloned();
        let title = file.as_ref().map(|f| f.title.clone()).unwrap_or_default();

        // Toolbar.
        enum Act {
            Copy,
            Editor,
            Folder,
            Clear,
        }
        let mut act = None;
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.set_max_width((ui.available_width() - 290.0).max(120.0));
                ui.add(egui::Label::new(RichText::new(&title).font(semibold(16.0))).truncate());
                ui.add(egui::Label::new(RichText::new(sel.display().to_string()).size(12.0).color(p.faint)).truncate());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if widgets::icon_button(ui, Icon::BROOM, "Clear the log…").clicked() {
                    act = Some(Act::Clear);
                }
                if widgets::icon_button(ui, Icon::FOLDER_OPEN, "Open the logs folder").clicked() {
                    act = Some(Act::Folder);
                }
                if widgets::icon_button(ui, Icon::EDIT, "Open in the editor").clicked() {
                    act = Some(Act::Editor);
                }
                if widgets::icon_button(ui, Icon::COPY, "Copy all lines").clicked() {
                    act = Some(Act::Copy);
                }
                ui.add_space(10.0);
                ui.label(RichText::new("Follow").color(p.muted));
                if widgets::toggle(ui, self.follow, true)
                    .on_hover_text("Read the file again every second and stay at the newest line.")
                    .clicked()
                {
                    self.follow = !self.follow;
                    self.read_at = None;
                }
            });
        });
        ui.add_space(6.0);

        // Status line.
        let q = sh.search.trim().to_string();
        let shown: Option<Vec<usize>> = self.loaded.as_ref().map(|l| {
            if q.is_empty() {
                return (0..l.lines.len()).collect();
            }
            if let Some((fq, g, v)) = &self.filter {
                if *fq == q && *g == self.generation {
                    return v.clone();
                }
            }
            let ql = q.to_lowercase();
            let v: Vec<usize> = (0..l.lines.len()).filter(|i| l.lower[*i].contains(&ql)).collect();
            v
        });
        if let (Some(v), false) = (&shown, q.is_empty()) {
            self.filter = Some((q.clone(), self.generation, v.clone()));
        }
        if let Some(l) = &self.loaded {
            let errors = l.levels.iter().filter(|x| **x == Level::Error).count();
            let warns = l.levels.iter().filter(|x| **x == Level::Warn).count();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let size = file.as_ref().map(|f| f.size).unwrap_or(l.size);
                let n = l.lines.len();
                let text = if l.cut {
                    format!("The last {} {} of {}", thousands(n), plural(n, "line", "lines"), fmt_bytes(size))
                } else {
                    format!("{} {} · {}", thousands(n), plural(n, "line", "lines"), fmt_bytes(size))
                };
                ui.label(RichText::new(text).size(12.5).color(p.muted));
                if errors > 0 {
                    widgets::badge(ui, &format!("{errors} {}", plural(errors, "error", "errors")), p.danger);
                }
                if warns > 0 {
                    widgets::badge(ui, &format!("{warns} {}", plural(warns, "warning", "warnings")), p.warn);
                }
                if let (Some(v), false) = (&shown, q.is_empty()) {
                    widgets::badge(ui, &format!("{} {} match \"{}\"", thousands(v.len()), plural(v.len(), "line", "lines"), q), p.info);
                }
            });
            ui.add_space(6.0);
        }

        // The text.
        let p2 = p;
        Frame::new()
            .fill(if p.dark { p.bg } else { Color32::from_rgb(0xf7, 0xf9, 0xfb) })
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(ui.available_height() - 2.0);
                if let Some(e) = &self.read_error {
                    widgets::empty_state(ui, Icon::ERROR, p.danger, "This log could not be read", e);
                    return;
                }
                let (Some(l), Some(shown)) = (&self.loaded, &shown) else {
                    ui.label(RichText::new("Reading…").color(p.muted));
                    return;
                };
                if l.lines.is_empty() {
                    widgets::empty_state(ui, Icon::LOG, p.muted, "This log is empty", "New lines appear here as they are written.");
                    return;
                }
                if shown.is_empty() {
                    widgets::empty_state(ui, Icon::SEARCH, p.muted, "No line matches", "Clear the search box to see every line.");
                    return;
                }
                let font = FontId::new(12.5, FontFamily::Monospace);
                let row_h = ui.fonts(|f| f.row_height(&font)) + 3.0;
                let char_w = ui.fonts(|f| f.glyph_width(&font, 'M'));
                let content_w = (l.widest as f32 * char_w + 24.0).max(ui.available_width());
                let ql = q.to_lowercase();
                egui::ScrollArea::both()
                    .id_salt(("log-view", sel.display().to_string()))
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.follow)
                    .show_rows(ui, row_h, shown.len(), |ui, range| {
                        ui.set_min_width(content_w);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for &i in &shown[range] {
                            let (rect, _) = ui.allocate_exact_size(vec2(content_w, row_h), Sense::hover());
                            let level = l.levels[i];
                            if level != Level::Normal {
                                let c = if level == Level::Error { p2.danger } else { p2.warn };
                                ui.painter().rect_filled(rect, CornerRadius::same(3), c.gamma_multiply(0.07));
                                ui.painter().rect_filled(
                                    Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
                                    CornerRadius::ZERO,
                                    c,
                                );
                            }
                            let job = line_job(&l.lines[i], &ql, level, &font, &p2);
                            let galley = ui.fonts(|f| f.layout_job(job));
                            ui.painter().galley(pos2(rect.left() + 8.0, rect.top() + 1.5), galley, p2.text);
                        }
                    });
            });

        match act {
            Some(Act::Copy) => {
                if let Some(l) = &self.loaded {
                    let text = match (&shown, q.is_empty()) {
                        (Some(v), false) => v.iter().map(|i| l.lines[*i].as_str()).collect::<Vec<_>>().join("\r\n"),
                        _ => l.lines.join("\r\n"),
                    };
                    let n = text.lines().count();
                    ui.ctx().copy_text(text);
                    sh.toast(format!("Copied {} {}.", thousands(n), plural(n, "line", "lines")), false);
                }
            }
            Some(Act::Editor) => {
                if sh.demo {
                    sh.toast("The demo does not open files.", false);
                } else if let Err(e) = crate::sys::open_in_editor(&sh.settings.editor, &sel) {
                    sh.toast(e, true);
                }
            }
            Some(Act::Folder) => {
                if sh.demo {
                    sh.toast("The demo does not open folders.", false);
                } else if let Some(dir) = sel.parent() {
                    if let Err(e) = crate::sys::open_folder(dir) {
                        sh.toast(e, true);
                    }
                }
            }
            Some(Act::Clear) => self.confirm_clear = Some(sel.clone()),
            None => {}
        }
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, ctx: &egui::Context, sh: &mut Shared, _ctl: &mut Controller) {
        let Some(path) = self.confirm_clear.clone() else { return };
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let mut confirm = false;
        let mut cancel = false;
        let dismissed = widgets::modal(ctx, "logs-clear", 440.0, |ui| {
            widgets::modal_title(ui, &format!("Clear {name}?"));
            widgets::para(
                ui,
                "Every line in this log is deleted and the file is left empty. This cannot be undone. \
                 If a running service holds the file, Windows may refuse; stop that service first.",
            );
            ui.add_space(14.0);
            widgets::button_row(ui, |ui| {
                confirm = widgets::danger_button(ui, "Clear the log", true).clicked();
                cancel = widgets::ghost_button(ui, "Cancel").clicked();
            });
        });
        if confirm {
            self.confirm_clear = None;
            if sh.demo {
                sh.toast("The demo does not change files.", false);
            } else {
                self.clear_task = Some(Task::spawn(ctx, move || truncate(&path)));
            }
        } else if cancel || dismissed {
            self.confirm_clear = None;
        }
    }
}

// --------------------------------------------------------------------------------------
// Files
// --------------------------------------------------------------------------------------

fn list_logs(logs: &Path) -> Vec<LogFile> {
    let mut out = Vec::new();
    for (dir, group) in [(logs.to_path_buf(), Group::Services), (logs.join("sites"), Group::Sites)] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let path = e.path();
            let is_log = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("log"));
            let Ok(meta) = e.metadata() else { continue };
            if !is_log || !meta.is_file() {
                continue;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            out.push(LogFile {
                name: e.file_name().to_string_lossy().to_string(),
                path,
                group,
                size: meta.len(),
                modified,
                title: String::new(),
            });
        }
    }
    out.sort_by(|a, b| (a.group == Group::Sites, a.name.to_lowercase()).cmp(&(b.group == Group::Sites, b.name.to_lowercase())));
    out
}

fn names_match(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Reads the end of a file, unless it did not change since `prev` (size, time).
fn read_tail(path: &Path, prev: Option<(u64, Option<SystemTime>)>) -> ReadResult {
    use std::io::{Read, Seek, SeekFrom};
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return ReadResult::Failed(format!("{e}")),
    };
    let size = meta.len();
    let stamp = meta.modified().ok();
    if let Some((s, t)) = prev {
        if s == size && t.is_some() && t == stamp {
            return ReadResult::Same;
        }
    }
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return ReadResult::Failed(format!("{e}")),
    };
    let start = size.saturating_sub(TAIL_BYTES);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return ReadResult::Failed("The file could not be read.".into());
    }
    let mut buf = Vec::with_capacity((size - start) as usize);
    if let Err(e) = f.take(TAIL_BYTES).read_to_end(&mut buf) {
        return ReadResult::Failed(format!("{e}"));
    }
    let text = String::from_utf8_lossy(&buf);
    ReadResult::New(Box::new(make_loaded(path.to_path_buf(), &text, size, stamp, start > 0)))
}

fn make_loaded(path: PathBuf, text: &str, size: u64, stamp: Option<SystemTime>, cut: bool) -> Loaded {
    let lines = split_lines(text, cut);
    let lower: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let levels = lines.iter().map(|l| level(l)).collect();
    let widest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    Loaded { path, lines, lower, levels, widest, size, stamp, cut }
}

/// Lines of a tail: the first one is dropped when the read began mid-line;
/// tabs become spaces; the empty line after the last newline is left out.
fn split_lines(text: &str, cut: bool) -> Vec<String> {
    let mut it = text.split('\n');
    if cut {
        it.next();
    }
    let mut v: Vec<String> = it.map(|l| l.trim_end_matches('\r').replace('\t', "    ")).collect();
    if v.last().is_some_and(|l| l.is_empty()) {
        v.pop();
    }
    v
}

/// Empties a log. Windows refuses when a program holds it without sharing.
fn truncate(path: &Path) -> Result<(), String> {
    let f = std::fs::OpenOptions::new().write(true).open(path).map_err(|e| clear_error(&e))?;
    f.set_len(0).map_err(|e| clear_error(&e))
}

fn clear_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32) | Some(33) => "The log is in use, so Windows refused to clear it. Stop the service that writes it, then try again.".into(),
        Some(5) => "Windows refused access to the log file.".into(),
        _ => format!("The log could not be cleared: {e}"),
    }
}

// --------------------------------------------------------------------------------------
// Text
// --------------------------------------------------------------------------------------

/// How serious a line looks. Access-log lines are judged by their status code.
fn level(line: &str) -> Level {
    if let Some(code) = http_status(line) {
        return match code {
            500..=599 => Level::Error,
            400..=499 => Level::Warn,
            _ => Level::Normal,
        };
    }
    let l = line.to_ascii_lowercase();
    const ERR: [&str; 8] = ["error", "fatal", "critical", "crit]", "emerg", "alert]", "panic", "exception"];
    const WARN: [&str; 2] = ["warn", "deprecated"];
    if ERR.iter().any(|w| l.contains(w)) {
        Level::Error
    } else if WARN.iter().any(|w| l.contains(w)) {
        Level::Warn
    } else {
        Level::Normal
    }
}

/// The status of a combined-format access log line: `"GET / HTTP/1.1" 404 512`.
fn http_status(line: &str) -> Option<u16> {
    let i = line.find(" HTTP/")?;
    let rest = &line[i..];
    let q = rest.find("\" ")?;
    let code = rest.get(q + 2..q + 5)?;
    if code.bytes().all(|b| b.is_ascii_digit()) {
        code.parse().ok()
    } else {
        None
    }
}

/// Byte ranges where `needle` (already lower-case) occurs, ignoring ASCII case.
fn find_all(hay: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() || !needle.is_ascii() {
        return out;
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    let mut i = 0;
    while i + n.len() <= h.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) && hay.is_char_boundary(i) && hay.is_char_boundary(i + n.len()) {
            out.push((i, i + n.len()));
            i += n.len();
        } else {
            i += 1;
        }
    }
    out
}

fn line_job(line: &str, query: &str, level: Level, font: &FontId, p: &Palette) -> LayoutJob {
    let color = match level {
        Level::Error => p.danger,
        Level::Warn => p.warn,
        Level::Normal => p.text,
    };
    let plain = TextFormat { font_id: font.clone(), color, ..Default::default() };
    let hit = TextFormat {
        font_id: font.clone(),
        color: p.text,
        background: p.warn.gamma_multiply(0.38),
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    let mut at = 0;
    for (s, e) in find_all(line, query) {
        if s > at {
            job.append(&line[at..s], 0.0, plain.clone());
        }
        job.append(&line[s..e], 0.0, hit.clone());
        at = e;
    }
    if at < line.len() || line.is_empty() {
        job.append(&line[at..], 0.0, plain);
    }
    job
}

/// Plain-English name of a log file: "Apache errors", "PHP 8.4.28 errors", "shop requests".
fn describe(file: &str, group: Group, label_of: impl Fn(&str) -> Option<String>) -> String {
    let stem = file.strip_suffix(".log").or_else(|| file.strip_suffix(".LOG")).unwrap_or(file);
    let (base, kind) = if let Some(b) = stem.strip_suffix("-error") {
        (b, "errors")
    } else if let Some(b) = stem.strip_suffix("-access") {
        (b, "requests")
    } else if group == Group::Sites {
        (stem, "log")
    } else {
        (stem, "output")
    };
    if group == Group::Sites {
        return format!("{base} {kind}");
    }
    let name = match base {
        "apache" => "Apache".to_string(),
        "nginx" => "nginx".into(),
        "mariadb" => "MariaDB".into(),
        "mysql" => "MySQL".into(),
        "postgres" => "PostgreSQL".into(),
        "redis" => "Redis".into(),
        "mail" => "Mail catcher".into(),
        "xdebug" => "Xdebug".into(),
        b if b.starts_with("php-") => format!("PHP {}", &b[4..]),
        b => label_of(b).unwrap_or_else(|| b.to_string()),
    };
    format!("{name} {kind}")
}

fn ago(now: i64, t: i64) -> String {
    if t <= 0 {
        return "unknown".into();
    }
    let d = now - t;
    if d < 60 {
        "just now".into()
    } else {
        format!("{} ago", crate::util::fmt_duration(d))
    }
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 {
        one
    } else {
        many
    }
}

fn thousands(n: usize) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn pane(ui: &mut Ui, margin: Margin, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    let height = ui.available_height();
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height((height - 2.0 * margin.top as f32 - 2.0).max(60.0));
            add(ui)
        });
}

// --------------------------------------------------------------------------------------
// Demo
// --------------------------------------------------------------------------------------

fn demo_files() -> Vec<LogFile> {
    let now = crate::sys::now_unix();
    let logs = PathBuf::from(crate::ui::demo::ROOT).join("logs");
    let f = |name: &str, group: Group, size: u64, ago: i64| {
        let path = match group {
            Group::Services => logs.join(name),
            Group::Sites => logs.join("sites").join(name),
        };
        LogFile {
            path,
            name: name.into(),
            group,
            size,
            modified: now - ago,
            title: describe(name, group, |_| None),
        }
    };
    vec![
        f("apache-access.log", Group::Services, 1_840_211, 4),
        f("apache-error.log", Group::Services, 24_380, 40),
        f("mail.log", Group::Services, 3_120, 3_600),
        f("mariadb-error.log", Group::Services, 9_870, 2 * 3600),
        f("php-7.4.33-error.log", Group::Services, 1_210, 2 * 86_400),
        f("php-8.3.37-error.log", Group::Services, 6_402, 5 * 3600),
        f("php-8.4.28-error.log", Group::Services, 18_944, 90),
        f("postgres.log", Group::Services, 4_410, 3 * 3600),
        f("blog-error.log", Group::Sites, 2_806, 26 * 60),
        f("shop-access.log", Group::Sites, 712_004, 4),
        f("shop-error.log", Group::Sites, 8_377, 90),
    ]
}

fn demo_text(name: &str) -> String {
    let lines: &[&str] = match name {
        "apache-error.log" => &[
            "[Sat Dec 05 09:02:10.118204 2026] [mpm_winnt:notice] [pid 4120:tid 388] AH00455: Apache/2.4.71 (Win64) OpenSSL/3.5.4 configured -- resuming normal operations",
            "[Sat Dec 05 09:02:10.118204 2026] [mpm_winnt:notice] [pid 4120:tid 388] AH00456: Apache Lounge VS18 Server built: Nov 12 2026 10:41:07",
            r#"[Sat Dec 05 09:02:10.118204 2026] [core:notice] [pid 4120:tid 388] AH00094: Command line: 'C:\Users\Alex\ServeForge\bin\apache\2.4.71\bin\httpd.exe -d C:/Users/Alex/ServeForge/bin/apache/2.4.71 -f C:\Users\Alex\ServeForge\etc\apache\httpd.conf'"#,
            "[Sat Dec 05 09:02:10.134511 2026] [mpm_winnt:notice] [pid 4120:tid 388] AH00418: Parent: Created child process 4217",
            "[Sat Dec 05 09:02:10.402176 2026] [mpm_winnt:notice] [pid 4217:tid 412] AH00354: Child: Starting 150 worker threads.",
            "[Sat Dec 05 09:14:31.770012 2026] [ssl:warn] [pid 4217:tid 412] AH01909: crm-legacy.localhost:443:0 server certificate does NOT include an ID which matches the server name",
            "[Sat Dec 05 10:22:48.305917 2026] [proxy_fcgi:error] [pid 4217:tid 1544] [client 127.0.0.1:52214] AH01071: Got error 'PHP message: PHP Fatal error:  Uncaught Error: Call to undefined method App\\Models\\Order::totals() in C:\\Users\\Alex\\ServeForge\\www\\shop\\app\\Http\\Controllers\\OrderController.php:57', referer: http://shop.localhost/orders",
            "[Sat Dec 05 10:31:02.009114 2026] [core:info] [pid 4217:tid 1544] [client 127.0.0.1:52388] AH00128: File does not exist: C:/Users/Alex/ServeForge/www/blog/favicon.ico",
            "[Sat Dec 05 11:05:44.640281 2026] [mpm_winnt:notice] [pid 4120:tid 388] AH00424: Parent: Received restart signal -- Restarting the server.",
            "[Sat Dec 05 11:05:45.112930 2026] [mpm_winnt:notice] [pid 4120:tid 388] AH00455: Apache/2.4.71 (Win64) OpenSSL/3.5.4 configured -- resuming normal operations",
            "[Sat Dec 05 11:05:45.401553 2026] [mpm_winnt:notice] [pid 4890:tid 420] AH00354: Child: Starting 150 worker threads.",
            "[Sat Dec 05 11:48:19.227045 2026] [php:warn] [pid 4890:tid 1608] [client 127.0.0.1:53017] PHP Deprecated:  Creation of dynamic property Legacy_Report::$total is deprecated in C:/Users/Alex/ServeForge/www/crm-legacy/lib/report.php on line 212",
        ],
        "php-8.4.28-error.log" | "shop-error.log" => &[
            r#"[05-Dec-2026 09:41:17 UTC] PHP Warning:  Undefined array key "variant" in C:\Users\Alex\ServeForge\www\shop\app\Http\Controllers\CartController.php on line 88"#,
            r#"[05-Dec-2026 09:41:17 UTC] PHP Stack trace:"#,
            r#"[05-Dec-2026 09:41:17 UTC] PHP   1. {main}() C:\Users\Alex\ServeForge\www\shop\public\index.php:0"#,
            r#"[05-Dec-2026 09:41:17 UTC] PHP   2. Illuminate\Foundation\Application->handleRequest() C:\Users\Alex\ServeForge\www\shop\public\index.php:20"#,
            r#"[05-Dec-2026 10:22:48 UTC] PHP Fatal error:  Uncaught Error: Call to undefined method App\Models\Order::totals() in C:\Users\Alex\ServeForge\www\shop\app\Http\Controllers\OrderController.php:57"#,
            r#"[05-Dec-2026 10:22:48 UTC] PHP Stack trace:"#,
            r#"[05-Dec-2026 10:22:48 UTC] PHP #0 C:\Users\Alex\ServeForge\www\shop\vendor\laravel\framework\src\Illuminate\Routing\Controller.php(54): App\Http\Controllers\OrderController->show()"#,
            r#"[05-Dec-2026 10:22:48 UTC] PHP #1 {main}"#,
            r#"[05-Dec-2026 10:22:48 UTC] PHP   thrown in C:\Users\Alex\ServeForge\www\shop\app\Http\Controllers\OrderController.php on line 57"#,
            r#"[05-Dec-2026 11:02:05 UTC] PHP Notice:  Only variables should be passed by reference in C:\Users\Alex\ServeForge\www\shop\app\Support\Money.php on line 31"#,
            r#"[05-Dec-2026 11:36:52 UTC] PHP Deprecated:  strftime() is deprecated in C:\Users\Alex\ServeForge\www\shop\resources\views\emails\receipt.blade.php on line 12"#,
        ],
        "mariadb-error.log" => &[
            "2026-12-05  9:02:11 0 [Note] Starting MariaDB 11.8.10-MariaDB source revision 3f8a0c2 server_uid Yt7r5mQx0bWlqz4n as process 4508",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Compressed tables use zlib 1.3.1",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Number of transaction pools: 1",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Using crc32 + pclmulqdq instructions",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Initializing buffer pool, total size = 256.000MiB, chunk size = 4.000MiB",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Completed initialization of buffer pool",
            "2026-12-05  9:02:11 0 [Note] InnoDB: End of log at LSN=48211907",
            "2026-12-05  9:02:11 0 [Note] InnoDB: Buffer pool(s) load completed at 261205  9:02:11",
            "2026-12-05  9:02:11 0 [Note] Server socket created on IP: '127.0.0.1'.",
            "2026-12-05  9:02:11 0 [Note] mariadbd.exe: ready for connections.",
            "Version: '11.8.10-MariaDB'  socket: ''  port: 3306  mariadb.org binary distribution",
            "2026-12-05 10:47:30 14 [Warning] Aborted connection 14 to db: 'shop' user: 'root' host: 'localhost' (Got an error reading communication packets)",
            "2026-12-05 11:12:09 22 [Warning] Access denied for user 'blog'@'localhost' (using password: YES)",
        ],
        "apache-access.log" | "shop-access.log" => &[
            r#"127.0.0.1 - - [05/Dec/2026:11:58:02 +0100] "GET / HTTP/1.1" 200 18422 "-" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:02 +0100] "GET /build/assets/app-4f1c2a.css HTTP/1.1" 200 51210 "http://shop.localhost/" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:02 +0100] "GET /build/assets/app-9be310.js HTTP/1.1" 200 148302 "http://shop.localhost/" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:05 +0100] "GET /products?page=2 HTTP/1.1" 200 22931 "http://shop.localhost/" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:09 +0100] "POST /cart HTTP/1.1" 302 410 "http://shop.localhost/products?page=2" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:09 +0100] "GET /cart HTTP/1.1" 200 15520 "http://shop.localhost/products?page=2" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:12 +0100] "GET /favicon.ico HTTP/1.1" 404 196 "http://shop.localhost/cart" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:20 +0100] "GET /orders/1042 HTTP/1.1" 500 6120 "http://shop.localhost/cart" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:58:31 +0100] "GET /api/products/486 HTTP/1.1" 200 902 "-" "curl/8.17.0""#,
            r#"127.0.0.1 - - [05/Dec/2026:11:59:02 +0100] "GET /phpmyadmin/ HTTP/1.1" 200 14211 "-" "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Firefox/146.0""#,
        ],
        "postgres.log" => &[
            "2026-12-05 09:02:12.004 CET [4630] LOG:  starting PostgreSQL 18.7, compiled by Visual C++ build 1944, 64-bit",
            "2026-12-05 09:02:12.006 CET [4630] LOG:  listening on IPv4 address \"127.0.0.1\", port 5432",
            "2026-12-05 09:02:12.031 CET [4644] LOG:  database system was shut down at 2026-12-04 18:20:41 CET",
            "2026-12-05 09:02:12.048 CET [4630] LOG:  database system is ready to accept connections",
            "2026-12-05 10:15:33.912 CET [5112] ERROR:  relation \"events\" does not exist at character 15",
            "2026-12-05 10:15:33.912 CET [5112] STATEMENT:  SELECT * FROM events ORDER BY created_at DESC LIMIT 50",
        ],
        _ => &[
            "ServeForge mail catcher 1.0.0",
            "SMTP listening on 127.0.0.1:1025",
            "Web viewer on http://127.0.0.1:8025/",
            "Caught mail from shop@shop.localhost to alex@example.com (Your order #1042), 18 KB",
            "Caught mail from wordpress@blog.localhost to admin@blog.localhost (New comment on \"Hello world\"), 4 KB",
        ],
    };
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_recognised() {
        assert_eq!(level("[Sat Dec 05] [proxy_fcgi:error] [pid 1] boom"), Level::Error);
        assert_eq!(level("PHP Fatal error:  Uncaught Error"), Level::Error);
        assert_eq!(level("2026-12-05 0 [ERROR] InnoDB"), Level::Error);
        assert_eq!(level("[ssl:warn] AH01909"), Level::Warn);
        assert_eq!(level("PHP Deprecated:  strftime()"), Level::Warn);
        assert_eq!(level("2026-12-05 0 [Note] ready for connections."), Level::Normal);
        // Access logs go by status code, not by words in the address.
        assert_eq!(level(r#"1.2.3.4 - - [x] "GET /error-page HTTP/1.1" 200 12 "-" "ua""#), Level::Normal);
        assert_eq!(level(r#"1.2.3.4 - - [x] "GET /x HTTP/1.1" 404 12 "-" "ua""#), Level::Warn);
        assert_eq!(level(r#"1.2.3.4 - - [x] "GET /x HTTP/1.1" 502 12 "-" "ua""#), Level::Error);
    }

    #[test]
    fn tails_drop_the_partial_first_line() {
        assert_eq!(split_lines("ab\ncd\r\nef\n", false), vec!["ab", "cd", "ef"]);
        assert_eq!(split_lines("tial\ncd\nef", true), vec!["cd", "ef"]);
        assert_eq!(split_lines("a\tb", false), vec!["a    b"]);
        assert!(split_lines("", false).is_empty());
    }

    #[test]
    fn matches_ignore_case() {
        assert_eq!(find_all("Error and error", "error"), vec![(0, 5), (10, 15)]);
        assert_eq!(find_all("aaa", "aa"), vec![(0, 2)]);
        assert!(find_all("abc", "").is_empty());
        assert!(find_all("Ärger", "ä").is_empty());
        let job = line_job("x ERROR y", "error", Level::Error, &FontId::monospace(12.0), &crate::ui::theme::palette(true));
        assert_eq!(job.sections.len(), 3);
        assert_eq!(job.text, "x ERROR y");
    }

    #[test]
    fn files_get_plain_names() {
        let none = |_: &str| None;
        assert_eq!(describe("apache-error.log", Group::Services, none), "Apache errors");
        assert_eq!(describe("apache-access.log", Group::Services, none), "Apache requests");
        assert_eq!(describe("php-8.4.28-error.log", Group::Services, none), "PHP 8.4.28 errors");
        assert_eq!(describe("mariadb.log", Group::Services, none), "MariaDB output");
        assert_eq!(describe("shop-access.log", Group::Sites, none), "shop requests");
        assert_eq!(describe("thing.log", Group::Services, |_| Some("Thing".into())), "Thing output");
    }

    #[test]
    fn listing_and_reading_a_folder() {
        let d = std::env::temp_dir().join(format!("sf-logs-page-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sites")).unwrap();
        std::fs::write(d.join("apache-error.log"), "one\n[error] two\n").unwrap();
        std::fs::write(d.join("notes.txt"), "x").unwrap();
        std::fs::write(d.join("sites").join("shop-error.log"), "").unwrap();
        let files = list_logs(&d);
        assert_eq!(files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec!["apache-error.log", "shop-error.log"]);
        assert_eq!(files[1].group, Group::Sites);
        let ReadResult::New(l) = read_tail(&files[0].path, None) else { panic!("not read") };
        assert_eq!(l.lines, vec!["one", "[error] two"]);
        assert_eq!(l.levels, vec![Level::Normal, Level::Error]);
        assert!(matches!(read_tail(&files[0].path, Some((l.size, l.stamp))), ReadResult::Same));
        // A big file is read from its end only.
        let big: String = (0..40_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(d.join("big.log"), &big).unwrap();
        let ReadResult::New(b) = read_tail(&d.join("big.log"), None) else { panic!("not read") };
        assert!(b.cut);
        assert_eq!(b.lines.last().map(|s| s.as_str()), Some("line 39999"));
        assert!(b.lines[0].starts_with("line "));
        truncate(&d.join("big.log")).unwrap();
        assert_eq!(std::fs::metadata(d.join("big.log")).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(ago(100, 90), "just now");
        assert_eq!(ago(1000, 700), "5 min ago");
    }
}
