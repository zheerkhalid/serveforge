# Changelog

All notable changes to ServeForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the versions follow [Semantic Versioning](https://semver.org/).

## [1.1.2] - 2026-12-19

### Changed

- Internal rename only (no behaviour change): the module that downloads and unpacks components is now `src/packages.rs` (was `src/installer.rs`).

## [1.1.1] - 2026-12-19

### Security

- Updated dependencies: security fixes. `zip` 2 → 9 (six advisories about extracting archives), `ed25519-dalek` 2 → 3 with `curve25519-dalek` 5.1 (RUSTSEC-2026-0620), and `serde_json` (three advisories). Yanked versions of `serde`, `serde_derive`, `serde_core` and `owned_ttf_parser` are replaced.

### Changed

- Needs Rust 1.89 or newer to build (for `zip` 9).
- The release build uses `--locked`, so the published files always match `Cargo.lock`.

## [1.1.0] - 2026-12-06

A review release: security hardening, safer shutdowns, non-ASCII folders, and fixes for several known limits.

### Security

- **phpMyAdmin and Adminer refuse DNS rebinding.** Both tools sign you in by themselves. Before, a web page whose own name was made to point at 127.0.0.1 could reach them through your browser, because the request came from this PC. Now they also require the address `localhost`, `127.0.0.1` or `[::1]`, with Apache and with nginx. `.htaccess` files can no longer loosen this.
- **Catalog updates are pinned.** A downloaded catalog may add versions, but only from the official sources the built-in catalog already uses (for GitHub, the same repository). It can never change the address or the SHA-256 of a version the program ships with. A catalog file that breaks these rules is ignored. Component downloads only follow redirects to other HTTPS addresses.
- **Name-constrained local CA.** A new ServeForge certificate authority can only sign for `localhost`, `*.localhost`, `*.test`, 127.0.0.0/8 and ::1, so even a stolen CA key cannot impersonate a real web site. A CA made by 1.0.0 keeps working: remove trust, delete the `ssl` folder, and trust again to get the constrained one.
- **Hosts file:** if the end marker of ServeForge's block was deleted by hand, the elevated helper used to drop every line after the block. Now it removes only the lines ServeForge itself writes.
- **Elevated service scripts** quote `%` and switch cmd to UTF-8, so paths with `%`, spaces or Kurdish and Arabic letters reach Apache, MariaDB and PostgreSQL intact.

### Fixed

- **PHP in folders with Kurdish, Arabic or other non-ASCII names.** PHP opens `php.ini` and its extensions through the ANSI code page, so under such a folder it ran without its `php.ini` and without any extension: no `mysqli`, and Adminer reported "No extension". ServeForge now hands PHP an ASCII path, using the 8.3 short name or a folder junction under `%LOCALAPPDATA%\ServeForge\ascii`.
- **The terminal under a non-ASCII stack folder.** The terminal's start script is UTF-8, but cmd read it in the console's code page. `PATH` then pointed nowhere, and another PHP on the PC could answer instead of ServeForge's. The script now reads as UTF-8 and gives the console its own code page back.
- **Sites in folders named in Kurdish or Arabic** were skipped. They now get an internationalised address (`xn--….localhost`), which browsers show in the folder's own letters.
- **Clean database shutdown when Windows signs out, restarts or shuts down.** Services keep running after the window closes. Before, Windows would end MariaDB, MySQL and PostgreSQL abruptly with the session. While ServeForge is open, it now holds the sign-out and stops them cleanly first. Crash restarts are paused while this happens.
- Databases get up to two minutes to stop cleanly before ServeForge ends them (was 20 seconds), and `pg_ctl stop` gets 90 seconds.
- **A newer MariaDB or MySQL keeps your databases.** Switching to a newer version used to start with an empty data folder. Now the newest older version's data folder is copied and then upgraded with `mariadb-upgrade`. The original stays untouched, so switching back still works.
- **Mail viewer:** error answers (for example a request whose headers are too large) were sometimes lost to a connection reset. The viewer now closes connections gracefully.
- Resuming a component download whose partial file was already complete (HTTP 416) no longer fails every time.
- `--view welcome` showed the About box on top of the welcome dialog.

### Added

- **Cancel during quick create.** Composer, WP-CLI and the WordPress download can be cancelled from the New site dialog. The whole process tree ServeForge started is ended and the half-made folder is removed.
- **Adminer opens the selected database**, PostgreSQL included, instead of the server page.
- **A blank PHP site gets its own database** when MariaDB or MySQL is running. It comes with a `db.php` holding the settings, and the start page shows whether the database connects.
- **First run:** after "Install the recommended set" finishes, ServeForge starts the web server, PHP and MariaDB itself, then opens Sites and names the next step.
- **FTPS with TLS 1.3.** Uploads used to stall under TLS 1.3, so 1.0.0 stopped at TLS 1.2. The cause: unread session tickets made Windows reset the data connection. The client now closes data connections cleanly, and a server whose data connections still fail under TLS 1.3 is switched to TLS 1.2 for the rest of the run.
- **TLS session reuse on FTPS data connections**, which vsftpd (`require_ssl_reuse`), FileZilla Server and others demand. One SChannel credential is shared per session.
- **SFTP with Ed25519 keys in OpenSSH format**, plain or passphrase-protected, and an SSH agent fallback (Windows OpenSSH agent or Pageant). Unsupported key types (new-format RSA, ECDSA, `.ppk`) get a message that says what to do.
- **Recursive Upload / Download newer** in the FTP client, with a Subfolders switch, a Stop button, and limits of 16 levels and 50,000 entries.
- `--demo --view sites-new`, `db-new`, `db-users`, `db-password`, `db-import` and `db-delete` open those dialogs, for review and screenshots.

## [1.0.0] - 2026-12-05

First release.

### Added

- **Services:** Apache 2.4, nginx, PHP (FastCGI pools, several versions at once), MariaDB, MySQL, PostgreSQL, Redis and a built-in mail catcher. Start, stop, restart and reload them. ServeForge shows status, PIDs, ports, memory and CPU, checks every port, and starts again any service that stops by itself.
- **Port conflicts:** ServeForge names the program that holds a port and moves the service to a free port in one click.
- **Sites:** every folder in `www` becomes `name.localhost`, with no administrator rights. Optional `name.test` addresses go through an elevated helper that edits only its own block of the hosts file. Each site has its own PHP version, web server, document root, aliases and local HTTPS.
- **Local HTTPS:** a ServeForge certificate authority whose key is encrypted with DPAPI. Your user account trusts it only after you confirm.
- **Quick create:** blank PHP, static, Laravel, WordPress, Symfony, CodeIgniter and Node.js sites.
- **Databases:**
  - create and delete databases and users, and change the admin password;
  - import and export `.sql` and `.sql.gz` files, with progress;
  - scheduled backups and a built-in browser;
  - phpMyAdmin and Adminer that sign you in automatically and answer only this PC.
- **Mail catcher:** SMTP on `127.0.0.1:1025`, a viewer in the app and in the browser, and PHP's `mail()` connected automatically.
- **FTP and SFTP client:**
  - tabs and two panes;
  - FTP, FTPS and SFTP, with host-key checks for SFTP;
  - a transfer queue with resume and retry;
  - a site manager with encrypted passwords;
  - edit a remote file and upload it again.
- **PHP:** extensions, `php.ini` settings with plain explanations, and Xdebug.
- **Components:** downloaded on demand from official sources and checked with SHA-256. Several versions can sit side by side, licences are shown in the app, and the catalog can be updated.
- **Generated configuration:** you can edit any generated file, and your version is kept until you choose "Reset to default".
- **Tools:**
  - a terminal with the stack on `PATH`, environment info, and backup and restore of settings;
  - a log viewer with follow and search.
- **Start with Windows:** ServeForge can start with Windows for the current user. It also has a notification-area menu, an optional Windows-service mode, dark and light themes, a command line (`ServeForge.exe start all`), `--demo` and `--selftest`.
