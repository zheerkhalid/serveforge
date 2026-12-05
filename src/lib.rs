//! ServeForge: a local web development stack for Windows.
//!
//! Web servers (Apache, nginx), PHP versions side by side, MariaDB / MySQL,
//! PostgreSQL, Redis, phpMyAdmin and Adminer, downloaded on demand from their
//! official sources and checked with SHA-256; sites with automatic local
//! domains and HTTPS; a mail catcher; and an FTP / FTPS / SFTP client.
//!
//! The logic lives in this library so that it can be unit-tested; `main.rs`
//! only parses the command line and opens the window.
#![allow(clippy::type_complexity, clippy::too_many_arguments)]

pub mod catalog;
pub mod cli;
pub mod ftp;
pub mod mail;
pub mod paths;
pub mod settings;
pub mod sys;
pub mod tray;
pub mod ui;
