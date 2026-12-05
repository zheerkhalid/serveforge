//! One module per page of the window. Each page has `new(&Shared)`,
//! `ui(ui, sh, ctl)` and `dialogs(ctx, sh, ctl)`.

pub mod components;
pub mod databases;
pub mod logs;
pub mod php;
pub mod services;
pub mod settings;
pub mod sites;
pub mod tools;
