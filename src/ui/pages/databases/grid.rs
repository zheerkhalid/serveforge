//! The result grid: a header that stays in view, rows painted only where they
//! are visible, horizontal scrolling, NULL drawn faintly and long values cut
//! with the full text in a tooltip.

use crate::db::Table;
use crate::ui::bidi;
use crate::ui::theme::{pal, regular, semibold};
use crate::ui::widgets;
use eframe::egui::{self, pos2, vec2, Rect, Sense, Stroke, Ui};

pub const CELL_H: f32 = 30.0;
const HEAD_H: f32 = 32.0;
const PAD: f32 = 10.0;
const MIN_W: f32 = 64.0;
const MAX_W: f32 = 320.0;
/// Characters shown in a tooltip before it is cut.
const TIP_CHARS: usize = 2000;

/// Column widths from the length of the header and the values.
pub fn column_widths(t: &Table) -> Vec<f32> {
    (0..t.columns.len())
        .map(|c| {
            let head = t.columns[c].chars().count();
            let longest = t
                .rows
                .iter()
                .take(200)
                .map(|r| match r.get(c) {
                    Some(Some(v)) => v.chars().take(80).count(),
                    _ => 4,
                })
                .max()
                .unwrap_or(0);
            let chars = head.max(longest) as f32;
            (chars * 7.4 + 2.0 * PAD).clamp(MIN_W, MAX_W)
        })
        .collect()
}

/// Columns whose values are all numbers (they are right-aligned).
pub fn numeric_columns(t: &Table) -> Vec<bool> {
    (0..t.columns.len())
        .map(|c| {
            let mut any = false;
            for r in &t.rows {
                if let Some(Some(v)) = r.get(c) {
                    if v.is_empty() || v.parse::<f64>().is_err() {
                        return false;
                    }
                    any = true;
                }
            }
            any
        })
        .collect()
}

/// A value as one line: line breaks and tabs become visible marks.
pub fn one_line(v: &str) -> String {
    let cut: String = v.chars().take(400).collect();
    cut.replace("\r\n", " ⏎ ").replace(['\n', '\r'], " ⏎ ").replace('\t', " ")
}

/// Keeps the rows that contain `needle` (case-insensitive) in any cell.
pub fn matching_rows(t: &Table, needle: &str) -> Vec<usize> {
    let n = needle.trim().to_lowercase();
    (0..t.rows.len())
        .filter(|&i| {
            n.is_empty()
                || t.rows[i]
                    .iter()
                    .any(|c| c.as_deref().is_some_and(|v| v.to_lowercase().contains(&n)))
        })
        .collect()
}

/// Paints the grid into the rest of `ui`.
pub fn show(ui: &mut Ui, salt: &str, t: &Table, widths: &[f32], numeric: &[bool], filter: &str) {
    let p = pal(ui);
    let rows = matching_rows(t, filter);
    let total_w: f32 = widths.iter().sum::<f32>() + 2.0 * PAD;
    egui::ScrollArea::both()
        .id_salt(("grid", salt))
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, vp| {
            let origin = ui.max_rect().min;
            let width = total_w.max(ui.available_width());
            let content_h = HEAD_H + rows.len() as f32 * CELL_H + 4.0;
            ui.allocate_rect(
                Rect::from_min_size(origin, vec2(width, content_h)),
                Sense::hover(),
            );
            let first = (((vp.min.y - HEAD_H) / CELL_H).floor().max(0.0)) as usize;
            let last = ((((vp.max.y - HEAD_H) / CELL_H).ceil().max(0.0)) as usize).min(rows.len());
            let head_bottom = origin.y + vp.min.y + HEAD_H;
            let font = regular(13.0);
            for (k, &ri) in rows.iter().enumerate().take(last).skip(first) {
                let top = origin.y + HEAD_H + k as f32 * CELL_H;
                let row = Rect::from_min_size(pos2(origin.x, top), vec2(width, CELL_H));
                if k % 2 == 1 {
                    ui.painter().rect_filled(row, 4.0, p.hover.gamma_multiply(0.55));
                }
                let hovered = row.bottom() > head_bottom
                    && ui.rect_contains_pointer(row.intersect(ui.clip_rect()));
                if hovered {
                    ui.painter().rect_filled(row, 4.0, p.selected.gamma_multiply(0.8));
                }
                let mut x = origin.x + PAD;
                for (c, w) in widths.iter().enumerate() {
                    let cell = Rect::from_min_max(pos2(x, top), pos2(x + w - PAD, top + CELL_H));
                    x += w;
                    if cell.right() < ui.clip_rect().left() || cell.left() > ui.clip_rect().right() {
                        continue;
                    }
                    let value = t.rows[ri].get(c).cloned().flatten();
                    let Some(v) = value else {
                        widgets::text_in(ui, cell, "NULL", regular(12.0), p.faint.gamma_multiply(0.8));
                        continue;
                    };
                    let shown = one_line(&v);
                    let cut = if bidi::needs_native(&shown) {
                        bidi::paint(ui, cell, &shown, 13.0, false, p.text, false).unwrap_or_else(|| {
                            widgets::text_in(ui, cell, &shown, font.clone(), p.text)
                        })
                    } else if numeric.get(c).copied().unwrap_or(false) {
                        widgets::text_in_right(ui, cell, &shown, font.clone(), p.text);
                        false
                    } else {
                        widgets::text_in(ui, cell, &shown, font.clone(), p.text)
                    };
                    let cut = cut || shown != v;
                    if cut && hovered && cell.top() >= head_bottom - CELL_H {
                        let tip: String = v.chars().take(TIP_CHARS).collect();
                        let more = v.chars().count() > TIP_CHARS;
                        ui.interact(cell, ui.id().with(("cell", salt, ri, c)), Sense::hover())
                            .on_hover_ui(|ui| {
                                ui.set_max_width(520.0);
                                ui.label(tip);
                                if more {
                                    ui.label(egui::RichText::new("(cut)").color(p.faint));
                                }
                            });
                    }
                }
            }
            // The header stays at the top of the view.
            let head = Rect::from_min_size(pos2(origin.x, origin.y + vp.min.y), vec2(width, HEAD_H));
            ui.painter().rect_filled(head, 0.0, p.card);
            ui.painter().hline(
                head.x_range(),
                head.bottom() - 0.5,
                Stroke::new(1.0_f32, p.border),
            );
            let mut x = origin.x + PAD;
            for (c, w) in widths.iter().enumerate() {
                let cell = Rect::from_min_max(pos2(x, head.top()), pos2(x + w - PAD, head.bottom()));
                if numeric.get(c).copied().unwrap_or(false) {
                    widgets::text_in_right(ui, cell, &t.columns[c], semibold(12.0), p.muted);
                } else {
                    widgets::text_in(ui, cell, &t.columns[c], semibold(12.0), p.muted);
                }
                x += w;
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Table {
        let s = |v: &str| Some(v.to_string());
        Table {
            columns: vec!["id".into(), "name".into(), "price".into()],
            rows: vec![
                vec![s("1"), s("Tea cup"), s("12.50")],
                vec![s("2"), s("A very long product name that goes on and on and on"), None],
                vec![s("3"), None, s("x")],
            ],
        }
    }

    #[test]
    fn widths_are_bounded() {
        let w = column_widths(&table());
        assert_eq!(w.len(), 3);
        assert!(w.iter().all(|w| (MIN_W..=MAX_W).contains(w)));
        assert!(w[1] > w[0]);
    }

    #[test]
    fn numeric_detection() {
        assert_eq!(numeric_columns(&table()), vec![true, false, false]);
        let empty = Table { columns: vec!["a".into()], rows: vec![vec![None]] };
        assert_eq!(numeric_columns(&empty), vec![false]);
    }

    #[test]
    fn values_on_one_line() {
        assert_eq!(one_line("a\r\nb\nc\td"), "a ⏎ b ⏎ c d");
        assert_eq!(one_line(&"x".repeat(1000)).len(), 400);
    }

    #[test]
    fn row_filter() {
        let t = table();
        assert_eq!(matching_rows(&t, ""), vec![0, 1, 2]);
        assert_eq!(matching_rows(&t, "TEA"), vec![0]);
        assert_eq!(matching_rows(&t, "nothing"), Vec::<usize>::new());
    }
}
