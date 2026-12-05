//! The egui user interface.
mod app;
pub mod bidi;
mod ftp_view;
mod mail_view;
pub mod shared;
pub mod theme;
pub mod widgets;

pub use app::{run, Options};
