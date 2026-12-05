//! Removing a site. Every folder in the projects folder is a site, so a site
//! only leaves the list when its folder leaves; the folder goes to the Recycle
//! Bin (never deleted for good). Without that, only its settings are reset.

use crate::sites::Site;
use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::task::{self, Task};
use crate::ui::theme::{pal, Icon};
use crate::ui::widgets;
use eframe::egui::{self, RichText};

pub(super) struct RemoveSite {
    site: Site,
    recycle: bool,
    task: Option<Task<Result<bool, String>>>,
    error: Option<String>,
}

impl RemoveSite {
    pub(super) fn new(site: Site) -> RemoveSite {
        RemoveSite { site, recycle: false, task: None, error: None }
    }

    /// Returns false when the dialog should close.
    pub(super) fn show(&mut self, ctx: &egui::Context, sh: &mut Shared, ctl: &mut Controller) -> bool {
        if let Some(r) = task::poll(&mut self.task) {
            match r {
                Ok(recycled) => {
                    ctl.apply_changes(&sh.settings);
                    let name = &self.site.name;
                    sh.toast(
                        if recycled {
                            format!("{name} was moved to the Recycle Bin.")
                        } else {
                            format!("The settings of {name} were reset.")
                        },
                        false,
                    );
                    return false;
                }
                Err(e) => self.error = Some(e),
            }
        }
        let busy = self.task.is_some();
        let mut keep = true;
        let dismissed = widgets::modal(ctx, "sites-remove", 500.0, |ui| {
            let p = pal(ui);
            widgets::modal_title(ui, &format!("Remove {}?", self.site.name));
            widgets::para(
                ui,
                "Every folder in the projects folder is a site, so a site leaves this list only when its folder leaves the projects folder.",
            );
            ui.add_space(12.0);
            widgets::checkbox_enabled(ui, &mut self.recycle, "Move the folder to the Recycle Bin", !busy);
            ui.horizontal(|ui| {
                ui.add_space(26.0);
                ui.add(
                    egui::Label::new(RichText::new(self.site.folder.to_string_lossy()).monospace().size(12.0).color(p.muted)).truncate(),
                );
            });
            ui.add_space(8.0);
            if self.recycle {
                widgets::note_card(
                    ui,
                    Icon::UNDO,
                    p.info,
                    "Nothing is deleted for good",
                    "You can put the folder back from the Recycle Bin. The site's databases are kept; remove them on the Databases page if you no longer need them.",
                );
            } else {
                widgets::para(
                    ui,
                    "Without moving the folder, ServeForge only forgets this site's choices (PHP version, HTTPS, sharing, other names) and writes its web server configuration fresh. The site stays in the list with the defaults.",
                );
            }
            if let Some(e) = &self.error {
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new(Icon::ERROR.with(e)).size(13.0).color(p.danger)).wrap());
            }
            ui.add_space(16.0);
            let mut go = false;
            widgets::button_row(ui, |ui| {
                go = if self.recycle {
                    widgets::danger_button(ui, if busy { "Moving…" } else { "Move to Recycle Bin" }, !busy).clicked()
                } else {
                    widgets::primary_button(ui, if busy { "Resetting…" } else { "Reset settings" }, !busy).clicked()
                };
                if widgets::ghost_button_enabled(ui, "Cancel", !busy).clicked() {
                    keep = false;
                }
                if busy {
                    ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                }
            });
            if go {
                if sh.demo {
                    sh.toast("The demo does not remove sites.", false);
                    keep = false;
                    return;
                }
                self.error = None;
                let layout = ctl.layout().clone();
                let site = self.site.clone();
                let recycle = self.recycle;
                self.task = Some(Task::spawn(ui.ctx(), move || crate::scaffold::remove_site(&layout, &site, recycle).map(|_| recycle)));
            }
        });
        if dismissed && !busy {
            keep = false;
        }
        keep
    }
}
