# Changelog

All notable changes to ServeForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the versions follow [Semantic Versioning](https://semver.org/).

## [1.2.1] - 2026-12-23

Three problems that could cost you a file, a setting or a database login, and MySQL works now.

### Fixed

- **MySQL could not be used at all:** the server ran, but ServeForge could not sign in ("Host '127.0.0.1' is not allowed to connect"), and it was ended by force instead of being shut down. Existing MySQL data folders work after the next start. If you edited MySQL's `my.ini` yourself, replace `skip-name-resolve` by `loose-mysqlx=OFF` or reset the file to its default.
- MySQL's second protocol (port 33060) listened on every network address. It is off now; MySQL answers on this PC only.
- **MariaDB and MySQL have their own passwords.** They shared one stored password, so changing it for one locked ServeForge out of the other. The password you have now is kept for both until you change one of them.
- **Downloads over FTP and SFTP that replace a file** go to a partial file first (`.name.xxxxxx.part`). The old file is replaced only when the new one is complete; when the connection breaks or you cancel, it stays as it was. Before, it was cut off as soon as the download started. *Retry* continues where the download stopped.
- **The command line and the open window no longer undo each other's changes.** Ports, versions, passwords and site choices set with `ServeForge.exe` while the window is open show up in the window within a few seconds and stay, and the command line keeps what you change in the window. If both change the same setting, the later one counts.
- A transfer that you paused or cancelled at the moment the connection broke started again by itself.
- After `ServeForge.exe db ... password`, phpMyAdmin and Adminer sign in with the new password at once.

## [1.2.0] - 2026-12-23

A full review of the program: running unattended in the notification area, backups you can trust, and files that could be lost.

### Added

- **Linked projects are sites.** A folder link or junction in `www` (for a project that lives elsewhere) gets its own address like any other folder.
- **Sharing in the local network works with either web server**, also when Apache runs next to nginx as the second one.

### Fixed: installing

- **Apache and PHP could not be installed any more.** Their publishers replaced the versions ServeForge knew, and the old downloads were gone. The catalog now has Apache 2.4.72 and PHP 8.6.1, 8.5.14, 8.4.29, 8.3.38 and 8.2.37. PHP versions are also found after php.net moves them to its archive, so this does not happen again with the next PHP release.
- When a publisher takes a version away, ServeForge says so and points to *Check for updates* on the Components page instead of reporting a wrong SHA-256.

### Fixed: while the window is hidden

- **Hidden in the notification area, ServeForge did nothing:** crashed services were not restarted, scheduled backups did not run, and *Start all*, *Stop all* and *Exit* in the tray menu waited until the window was shown.
- A service that had just been started could be taken for crashed and was started again.
- *Exit anyway* only hid the window when closing means "to the notification area". Running transfers, imports and exports are asked about too.
- Files opened from a server for editing are uploaded when you save them, also while another page is open. Changes that did not reach the server are no longer deleted with the connection: the file is kept and you are told where.

### Fixed: data that could be lost

- **Database exports and backups:** a full disk while writing the end of the file was not noticed, and an incomplete file counted as a backup. One database that failed stopped the backup of all others, and a scheduled backup that failed was reported as done; it is tried again after an hour now.
- Removing old backups of `shop` could also remove those of a database called `shop-2`.
- Damaged settings, site lists, PHP choices, FTP connections and server fingerprints were silently replaced by empty ones. The damaged file is kept with `.damaged` in its name, and ServeForge says so. All these files are written completely before they replace the old ones.
- Deleting a site whose folder is a link removes only the link, not the project it points to.
- An interrupted first start of a newer MariaDB, MySQL or PostgreSQL could leave a half-copied data folder that was used from then on. It is set aside, and the copy is made again.
- Stopping Redis saves its data first, also when Windows shuts down.
- A hosts file with letters in an older encoding keeps them, and one that cannot be read is never written.
- FTP: a download the server ended early counted as complete. Renaming a local file onto an existing one replaced it without asking.

### Fixed: other programs

- Ending a service could also end unrelated programs that Windows had given the number of a finished process. Programs left over from an earlier run are only ended when they belong to the same component.

### Security

- Passwords and SQL statements are no longer passed on the command line of the database tools, where other programs can read them.
- File names sent by an FTP server can no longer lead outside the folder you download to; names Windows does not allow are adjusted.

### Fixed: other

- Mail in Kurdish or Arabic without an HTML header could end the mail catcher when it was opened; a damaged size from a mail client could do the same. A file with such a name in the backup folder closed ServeForge.
- MariaDB and MySQL: Kurdish and Arabic text in the SQL page arrives intact. Rows that begin with "Warning" are shown. PostgreSQL tables with a dot in their name open.
- Local HTTPS certificates are renewed before they expire. nginx passes the port on to PHP, so redirects stay on the right address.
- A changed database password is stored even if you go to another page meanwhile. The PHP page shows the restored choices after *Restore*.
- Two PHP versions of the same series (8.4.1 and 8.4.3) no longer fight over one port.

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
