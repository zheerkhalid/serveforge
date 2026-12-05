//! The FTP / FTPS / SFTP client page. Placeholder.

use super::shared::Shared;
use super::widgets;
use eframe::egui;

pub struct FtpView {}

impl FtpView {
    pub fn new(_sh: &Shared) -> FtpView {
        FtpView {}
    }

    /// Number shown next to "FTP" in the side bar (running transfers).
    pub fn badge(&self) -> Option<usize> {
        None
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, _sh: &mut Shared) {
        widgets::page_header(ui, "FTP", "Upload and download files.", |_| {});
    }

    /// Modal dialogs; called once per frame after the page.
    pub fn dialogs(&mut self, _ctx: &egui::Context, _sh: &mut Shared) {}

    /// Called when ServeForge exits: close connections, stop transfers.
    pub fn shutdown(&mut self) {}
}
