# Changelog

All notable changes to ServeForge are listed here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the versions follow [Semantic Versioning](https://semver.org/).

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
