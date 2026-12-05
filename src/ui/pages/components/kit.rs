//! Small pieces shared by the Databases, PHP and Components pages: panes that
//! fill a rectangle, tool bars, text boxes, install progress and links.

use crate::installer::{Job, Progress, Stage};
use crate::paths::fmt_bytes;
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::theme::{pal, regular, semibold, Icon};
use crate::ui::widgets;
use eframe::egui::{
    self, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, Response, RichText,
    Stroke, Ui, UiBuilder,
};

/// A card that exactly fills `rect`.
pub fn pane(ui: &mut Ui, rect: Rect, margin: i8, add: impl FnOnce(&mut Ui)) {
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        let p = pal(ui);
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(margin))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height((rect.height() - 2.0 * margin as f32 - 2.0).max(40.0));
                add(ui)
            });
    });
}

/// A row of fixed height: `left` from the left edge, `right` from the right edge.
pub fn bar(ui: &mut Ui, height: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), height),
        Layout::left_to_right(Align::Center),
        |ui| {
            left(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), right);
        },
    );
}

/// A single-line text box in the family style, optionally hiding the text.
pub fn input(ui: &mut Ui, text: &mut String, width: f32, hint: &str, password: bool) -> Response {
    let p = pal(ui);
    Frame::new()
        .fill(if p.dark { p.bg } else { p.card })
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 5))
        .show(ui, |ui| {
            let edit = egui::TextEdit::singleline(text)
                .hint_text(RichText::new(hint).color(p.faint))
                .frame(false)
                .password(password)
                .desired_width(width)
                .font(regular(14.5));
            ui.add(edit)
        })
        .inner
}

/// A compact filled button for the main action of a row.
pub fn primary_small(ui: &mut Ui, text: &str) -> Response {
    let p = pal(ui);
    let button = egui::Button::new(RichText::new(text).font(semibold(13.0)).color(p.on_accent))
        .fill(p.accent)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(7))
        .min_size(vec2(0.0, 28.0));
    let prev = ui.spacing().button_padding;
    ui.spacing_mut().button_padding = vec2(14.0, 4.0);
    let r = ui.add(button);
    ui.spacing_mut().button_padding = prev;
    r
}

/// A label above a control, as used in dialogs.
pub fn label(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.label(RichText::new(text).size(12.5).color(p.muted));
    ui.add_space(-4.0);
}

/// A small line of text in the error colour.
pub fn error_line(ui: &mut Ui, text: &str) {
    let p = pal(ui);
    ui.add(egui::Label::new(RichText::new(text).size(12.5).color(p.danger)).wrap());
}

/// A button-like link that opens a web address.
pub fn link(ui: &mut Ui, sh: &mut Shared, text: &str, url: &str) -> Response {
    let p = pal(ui);
    let r = ui
        .add(
            egui::Label::new(RichText::new(text).color(p.accent).size(13.0))
                .sense(egui::Sense::click()),
        )
        .on_hover_text(url)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        open_url(sh, url);
    }
    r
}

/// Opens a web address; a toast in the demo and in screenshots.
pub fn open_url(sh: &mut Shared, url: &str) {
    if sh.screenshot {
        return;
    }
    if let Err(e) = crate::sys::open_url(url) {
        sh.toast(e, true);
    }
}

/// What an install is doing, in words.
pub fn stage_text(p: &Progress) -> String {
    let bytes = |p: &Progress| {
        if p.total > 0 {
            format!("{} of {}", fmt_bytes(p.done), fmt_bytes(p.total))
        } else {
            fmt_bytes(p.done)
        }
    };
    match &p.stage {
        Stage::Waiting => "Waiting to start…".into(),
        Stage::Downloading => format!("Downloading · {}", bytes(p)),
        Stage::Verifying => "Checking the SHA-256 hash…".into(),
        Stage::Unpacking => {
            if p.total > 0 {
                format!("Unpacking · {} of {} files", p.done, p.total)
            } else {
                "Unpacking…".into()
            }
        }
        Stage::Done => "Installed".into(),
        Stage::Failed(e) => format!("Failed: {e}"),
        Stage::Cancelled => "Cancelled".into(),
    }
}

/// 0..1 for the progress bar, `None` while unknown.
pub fn stage_fraction(p: &Progress) -> Option<f32> {
    match p.stage {
        Stage::Downloading | Stage::Unpacking if p.total > 0 => {
            Some((p.done as f64 / p.total as f64).clamp(0.0, 1.0) as f32)
        }
        Stage::Done => Some(1.0),
        _ => None,
    }
}

/// One line of install progress with a Cancel button. Returns true on Cancel.
pub fn progress_line(ui: &mut Ui, progress: &Progress, animate: bool) -> bool {
    let p = pal(ui);
    let mut cancel = false;
    bar(
        ui,
        30.0,
        |ui| {
            let w = (ui.available_width() - 330.0).clamp(120.0, 360.0);
            let frac = stage_fraction(progress);
            let pb = egui::ProgressBar::new(frac.unwrap_or(0.0))
                .desired_width(w)
                .desired_height(8.0)
                .fill(p.accent)
                .corner_radius(CornerRadius::same(4))
                .animate(animate && frac.is_none());
            ui.add(pb);
            ui.add_space(6.0);
            ui.label(RichText::new(stage_text(progress)).size(12.5).color(p.muted));
        },
        |ui| {
            cancel = widgets::small_button(ui, "Cancel").clicked();
        },
    );
    cancel
}

/// Remembers the install jobs the controller runs, so that the page still
/// sees how each one ended after the controller forgot it.
#[derive(Default)]
pub struct InstallWatch {
    jobs: Vec<(String, String, Job)>,
}

impl InstallWatch {
    /// Returns the jobs that ended since the last call: (id, version, final stage).
    pub fn update(&mut self, ctl: &Controller) -> Vec<(String, String, Stage)> {
        for (id, v, j) in &ctl.installs {
            if !self.jobs.iter().any(|(i, vv, _)| i == id && vv == v) {
                self.jobs.push((id.clone(), v.clone(), j.clone()));
            }
        }
        let mut ended = Vec::new();
        self.jobs.retain(|(i, v, j)| {
            if j.is_finished() {
                ended.push((i.clone(), v.clone(), j.get().stage));
                false
            } else {
                true
            }
        });
        ended
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

/// A pill showing whether a service runs.
pub fn state_badge(ui: &mut Ui, running: bool, busy: Option<&str>, running_text: &str) {
    let p = pal(ui);
    match busy {
        Some(b) => widgets::badge(ui, &format!("●  {b}…"), p.warn),
        None if running => widgets::badge(ui, &format!("●  {running_text}"), p.accent),
        None => widgets::badge(ui, "●  Stopped", p.faint),
    };
}

/// A section heading with a muted count after it.
pub fn heading(ui: &mut Ui, title: &str, count: Option<usize>) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).font(semibold(15.0)));
        if let Some(n) = count {
            ui.label(RichText::new(n.to_string()).color(p.faint));
        }
    });
}

/// A card with a title row: title on the left, `actions` on the right.
pub fn titled_card(
    ui: &mut Ui,
    icon: Icon,
    color: Color32,
    title: &str,
    actions: impl FnOnce(&mut Ui),
    body: impl FnOnce(&mut Ui),
) {
    widgets::card(ui, |ui| {
        bar(
            ui,
            30.0,
            |ui| {
                if !icon.glyph().is_empty() {
                    ui.label(RichText::new(icon.glyph()).size(15.0).color(color));
                }
                ui.label(RichText::new(title).font(semibold(15.5)));
            },
            actions,
        );
        ui.add_space(4.0);
        body(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_words() {
        let p = Progress { stage: Stage::Downloading, done: 1024 * 1024, total: 4 * 1024 * 1024 };
        assert_eq!(stage_text(&p), "Downloading · 1.0 MB of 4.0 MB");
        assert_eq!(stage_fraction(&p), Some(0.25));
        let p = Progress { stage: Stage::Downloading, done: 10, total: 0 };
        assert_eq!(stage_fraction(&p), None);
        let p = Progress { stage: Stage::Failed("No network.".into()), done: 0, total: 0 };
        assert_eq!(stage_text(&p), "Failed: No network.");
        let p = Progress { stage: Stage::Unpacking, done: 5, total: 10 };
        assert_eq!(stage_text(&p), "Unpacking · 5 of 10 files");
    }
}
