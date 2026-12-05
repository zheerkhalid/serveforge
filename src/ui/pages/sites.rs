//! The sites page.

use crate::ui::control::Controller;
use crate::ui::shared::Shared;
use crate::ui::widgets;
use eframe::egui;

pub struct SitesPage {}

impl SitesPage {
    pub fn new(_sh: &Shared) -> Self {
        SitesPage {}
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, _sh: &mut Shared, _ctl: &mut Controller) {
        widgets::page_header(ui, "sites", "This page is being built.", |_| {});
    }

    /// Modal dialogs; called every frame after the page.
    pub fn dialogs(&mut self, _ctx: &egui::Context, _sh: &mut Shared, _ctl: &mut Controller) {}
}
