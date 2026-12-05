//! The mail catcher page. Placeholder.

use super::shared::Shared;
use super::widgets;
use eframe::egui;

pub struct MailView {}

impl MailView {
    pub fn new(_sh: &Shared) -> MailView {
        MailView {}
    }

    /// Number shown next to "Mail" in the side bar (unread mails).
    pub fn badge(&self) -> Option<usize> {
        None
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, _sh: &mut Shared) {
        widgets::page_header(ui, "Mail", "Mails your sites send are caught here.", |_| {});
    }

    /// Modal dialogs; called once per frame after the page.
    pub fn dialogs(&mut self, _ctx: &egui::Context, _sh: &mut Shared) {}
}
