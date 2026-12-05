<div align="center">

<img src="docs/assets/serveforge-icon.png" alt="ServeForge logo" width="128" height="128" />

# ServeForge

### Your local web stack, one window away.

A local web development stack for Windows, written in **Rust**.
Run Apache or nginx, several PHP versions side by side, MariaDB, MySQL, PostgreSQL and Redis, give every project its own `name.localhost` address with HTTPS, catch the mail your apps send, and move files with a tabbed FTP and SFTP client. Each component is downloaded from its official source when you ask for it and checked with SHA-256.

<p>
  <img alt="Platform" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D6?style=for-the-badge&logo=windows11&logoColor=white" />
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-B7410E?style=for-the-badge&logo=rust&logoColor=white" />
  <img alt="License" src="https://img.shields.io/badge/License-MIT-2DD4BF?style=for-the-badge" />
  <img alt="EXE size" src="https://img.shields.io/badge/EXE-8.2%20MB-0F766E?style=for-the-badge" />
</p>

<p>
  <img alt="Web servers" src="https://img.shields.io/badge/Apache%20%2B%20nginx-per--site%20choice-2DD4BF?style=flat-square" />
  <img alt="PHP" src="https://img.shields.io/badge/PHP-7.4%20to%208.6%20side%20by%20side-0F766E?style=flat-square" />
  <img alt="Databases" src="https://img.shields.io/badge/MariaDB%20%C2%B7%20MySQL%20%C2%B7%20PostgreSQL%20%C2%B7%20Redis-1F7FC4?style=flat-square" />
  <img alt="Downloads verified" src="https://img.shields.io/badge/downloads-SHA--256%20verified-10C98F?style=flat-square" />
  <img alt="No telemetry" src="https://img.shields.io/badge/telemetry-none-10C98F?style=flat-square" />
  <img alt="Tests" src="https://img.shields.io/badge/tests-167%20passing-10C98F?style=flat-square" />
  <img alt="Made by Zheer Khalid" src="https://img.shields.io/badge/made%20by-Zheer%20Khalid-FF5A4E?style=flat-square" />
</p>

[**Features**](#-features) ·
[**Screenshots**](#%EF%B8%8F-screenshots) ·
[**Download**](#-download) ·
[**Command line**](#%EF%B8%8F-command-line) ·
[**Limits**](#-good-to-know) ·
[**Changelog**](CHANGELOG.md) ·
[**Developer**](#-developer)

<img src="docs/screenshots/services.png" alt="ServeForge services" width="900" />

</div>

---

## ✨ Features

<table>
<tr>
<td width="50%" valign="top">

### 🖥️ Services
- Start, stop and restart Apache, nginx, PHP, MariaDB, MySQL, PostgreSQL, Redis and the mail catcher, one by one or all at once
- Status, PIDs, ports, memory, CPU and uptime for each service, plus a health check on every port
- **Port conflicts explained:** shows which program holds the port and offers "Use port N instead" in one click. Other programs are never stopped
- Services that stop by themselves are started again (at most three times in two minutes)
- Start with Windows (per user), start services when ServeForge opens, close to the notification area
- Optional Windows-service mode for Apache, MariaDB and PostgreSQL. It is offered, never required

</td>
<td width="50%" valign="top">

### 🌐 Sites
- Every folder in `www` is a site: `shop` becomes `http://shop.localhost`. No administrator rights needed
- Optional `name.test` addresses through a small elevated helper that only touches its own block of the hosts file
- **Local HTTPS** from a ServeForge certificate authority, trusted only after you confirm
- PHP version, web server (Apache or nginx), document root and aliases per site
- **Quick create:** blank PHP, static, Laravel, WordPress, Symfony, CodeIgniter and Node.js apps, with a database and mail settings filled in
- Share a site on your local network with one switch

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 🐘 PHP
- Several PHP versions side by side, each with its own FastCGI pool
- Extensions as checkboxes with plain explanations; common `php.ini` settings explained in plain words
- Xdebug on or off per version
- Generated `php.ini` that you can still edit; "Reset to default" brings it back
- PHP's `mail()` goes to the mail catcher automatically

</td>
<td width="50%" valign="top">

### 🗄️ Databases
- MariaDB, MySQL and PostgreSQL with one-click start; data kept per major version
- Create and delete databases and users, change the admin password (stored encrypted for your Windows user)
- Import and export `.sql` and `.sql.gz` with progress
- Scheduled backups with a number of copies to keep
- A built-in browser for databases, tables and rows
- phpMyAdmin and Adminer with automatic sign-in (local only)

</td>
</tr>
<tr>
<td width="50%" valign="top">

### ✉️ Mail catcher
- Built in, written in Rust: SMTP on `127.0.0.1:1025`, nothing ever leaves the PC
- Read mails in the app or in the browser: HTML (remote pictures blocked), text, headers, source and attachments
- Search, unread counts, keep the last N mails

</td>
<td width="50%" valign="top">

### 📡 FTP and SFTP client
- Tabs, two panes, drag and drop between them
- FTP, FTPS (explicit and implicit) and SFTP with host-key verification
- Transfer queue with resume and retry
- Site manager with passwords encrypted by Windows (DPAPI)
- Edit a remote file in your editor and upload it again on save

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 📦 Components
- Downloaded on demand from official sources, checked against a SHA-256 hash before anything is unpacked
- Several versions side by side; switch with one click
- Every component's licence is shown in the app
- The list of components is a JSON catalog that ServeForge can update

</td>
<td width="50%" valign="top">

### 🧰 Tools
- A terminal with the stack on `PATH`: `php`, `composer`, `node`, `npm`, `mysql`, `psql`, `wp`
- Log viewer with follow and search
- Environment info to copy into a bug report
- Back up and restore ServeForge's settings
- Command line: `ServeForge.exe start all`
- Dark and light theme

</td>
</tr>
</table>

## 🖼️ Screenshots

<table>
<tr>
<td><img src="docs/screenshots/sites.png" alt="Sites" /></td>
<td><img src="docs/screenshots/databases.png" alt="Databases" /></td>
</tr>
<tr>
<td align="center"><b>Sites</b> with per-site PHP and HTTPS</td>
<td align="center"><b>Databases</b> with the built-in browser</td>
</tr>
<tr>
<td><img src="docs/screenshots/mail.png" alt="Mail catcher" /></td>
<td><img src="docs/screenshots/ftp.png" alt="FTP" /></td>
</tr>
<tr>
<td align="center"><b>Mail catcher</b></td>
<td align="center"><b>FTP and SFTP</b> in tabs</td>
</tr>
<tr>
<td><img src="docs/screenshots/php.png" alt="PHP" /></td>
<td><img src="docs/screenshots/components-light.png" alt="Components, light theme" /></td>
</tr>
<tr>
<td align="center"><b>PHP</b> extensions and settings</td>
<td align="center"><b>Components</b> with licences (light theme)</td>
</tr>
</table>

## 📥 Download

| File | What it is |
|---|---|
| [`ServeForge-Setup.exe`](https://github.com/zheerkhalid/serveforge/releases/latest/download/ServeForge-Setup.exe) | Installer for the current user. No administrator rights needed |
| [`ServeForge-1.1.0-portable-x64.zip`](https://github.com/zheerkhalid/serveforge/releases/latest) | Portable: unzip anywhere. Components, sites and databases stay in the `data` folder next to the EXE |
| [`ServeForge.exe`](https://github.com/zheerkhalid/serveforge/releases/latest/download/ServeForge.exe) | The program on its own; data goes to `%LOCALAPPDATA%\ServeForge` |

Windows 10 or 11, 64-bit. The installer is small because nothing is bundled: on first start ServeForge offers a recommended set (Apache, PHP, MariaDB, phpMyAdmin, Adminer, Composer) and downloads it from the official sources.

Apache, PHP and the databases need the **Microsoft Visual C++ 2015–2022 runtime (x64)**. Most PCs already have it; ServeForge tells you if it is missing.

## ⌨️ Command line

```text
ServeForge.exe start [all|web|mariadb|postgres|...]   start services
ServeForge.exe stop all                               stop everything ServeForge started
ServeForge.exe restart web | reload | status [--json]
ServeForge.exe sites | components | paths | config
ServeForge.exe install php 8.4.28 | use php 8.3.37 | uninstall php 7.4.33
ServeForge.exe set-port http 8080
ServeForge.exe db mariadb list | create shop | export shop shop.sql.gz | import shop shop.sql.gz | backup
ServeForge.exe --selftest
ServeForge.exe --demo                                  invented data, changes nothing
```

`--home <folder>` (or the `SERVEFORGE_HOME` variable) runs the whole stack from another folder.

## 📌 Good to know

- **`*.localhost` works in browsers.** Browsers send every `*.localhost` name to this PC by themselves. Command-line tools such as `curl` may not; use `localhost` with a `Host` header there, or switch to `.test` addresses, which go through the hosts file.
- **Port 80 and 443.** If another program already uses them, ServeForge shows which one and offers a free port. It never stops other programs.
- **HTTPS trust is your choice.** The certificate authority is made on your PC, and its private key is encrypted for your Windows user. It is added to your user's trusted roots only after you confirm, and removing trust is one click. Since 1.1.0 it can only sign local names (`localhost`, `*.localhost`, `*.test`, 127.0.0.1, ::1). A CA made by 1.0.0 has no such limit: remove trust, delete the `ssl` folder and trust again to replace it.
- **`curl` and local HTTPS.** `curl` on Windows asks Windows to check certificate revocation, which a local CA cannot answer. Add `--ssl-no-revoke` (or `--ssl-revoke-best-effort`) for local sites; browsers are not affected.
- **Redis** for Windows is the 5.0 port, the last Windows build under the BSD licence. Newer Redis versions have a different licence and no official Windows build.
- **phpMyAdmin and Adminer** only answer requests from this PC, addressed to `localhost`, `127.0.0.1` or `[::1]`, even when LAN sharing is on. Web pages that point their own name at 127.0.0.1 (DNS rebinding) cannot reach them.
- **Databases stop cleanly when Windows signs out or shuts down**, as long as ServeForge is open (in the window or the notification area). If you close ServeForge and leave the databases running, stop them before signing out, or use the Windows-service mode.
- **Upgrading MariaDB or MySQL** keeps your databases: the newer version starts from a copy of the older version's data. PostgreSQL major versions keep separate data; move databases with export and import.
- **Folders with Kurdish, Arabic or other non-ASCII names** work for the stack folder and for sites. Sites get `xn--...localhost` addresses, which browsers show in the original letters. PHP gets ASCII paths through 8.3 names or junctions in `%LOCALAPPDATA%\ServeForge\ascii`.
- **SFTP keys:** Ed25519 keys work as `ssh-keygen` makes them, with or without a passphrase, and keys held by a running SSH agent (Windows OpenSSH agent or Pageant) are used too. RSA keys must be in PEM format; convert a copy with `ssh-keygen -p -m PEM -f <key>`. ECDSA keys and PuTTY `.ppk` files are not supported.
- **FTPS** uses TLS 1.2 or 1.3 and reuses the TLS session on data connections, as vsftpd (`require_ssl_reuse`) and FileZilla Server require. If a server's data connections fail under TLS 1.3, ServeForge uses TLS 1.2 for that server until it restarts.
- **Folder sync** (Upload / Download newer) compares subfolders too, up to 16 levels and 50,000 entries; linked folders are not followed.
- **Nothing is sent anywhere.** No telemetry. The only network requests are the downloads you start and the catalog update check.
- Generated configuration files can be edited. ServeForge notices the edit and keeps your version until you choose "Reset to default".

## 🏗️ Build from source

```powershell
git clone https://github.com/zheerkhalid/serveforge
cd serveforge
cargo build --release
# -> target\release\ServeForge.exe
cargo test
```

`scripts\package.ps1` builds the EXE, the portable ZIP and the installer (with Inno Setup 6). `ServeForge.exe --selftest` checks the catalog, config generation, certificates, the hosts block, the start-on-login logic (with a fake registry) and DPAPI.

The icon is drawn in code at build time. The C runtime is linked statically. Component versions, download URLs, SHA-256 hashes and licences live in [`res/catalog.json`](res/catalog.json).

## 👨‍💻 Developer

<table>
<tr>
<td align="center" width="140">
  <a href="https://zheer.dev">
    <img src="docs/assets/zheer-logo.png" alt="Zheer Khalid logo" width="110" />
  </a>
</td>
<td>

**Designed and developed by [Zheer Khalid](https://zheer.dev)**

🌐 Website: **[zheer.dev](https://zheer.dev)**  
🐙 GitHub: **[@zheerkhalid](https://github.com/zheerkhalid)**  
🧩 Also by Zheer: **[SnapForge](https://github.com/zheerkhalid/snapforge)**, **[ReelForge](https://github.com/zheerkhalid/reelforge)**, **[UnForge](https://github.com/zheerkhalid/unforge)**, **[KeepForge](https://github.com/zheerkhalid/keepforge)**, **[ShredForge](https://github.com/zheerkhalid/shredforge)**, **[BootForge](https://github.com/zheerkhalid/bootforge)**, **[WireForge](https://github.com/zheerkhalid/wireforge)**, **[TwinForge](https://github.com/zheerkhalid/twinforge)**, **[SpaceForge](https://github.com/zheerkhalid/spaceforge)**, **[RescueForge](https://github.com/zheerkhalid/rescueforge)**, **[FindForge](https://github.com/zheerkhalid/findforge)**, **[HourForge](https://github.com/zheerkhalid/hourforge)**, **[PulseForge](https://github.com/zheerkhalid/pulseforge)** and **[SocketForge](https://github.com/zheerkhalid/socketforge)**

If ServeForge is useful to you, a ⭐ on the repo is appreciated.

</td>
</tr>
</table>

## 📄 License

MIT © 2026 [Zheer Khalid](https://zheer.dev). See [`LICENSE`](LICENSE).
Components you install with ServeForge keep their own licences; the Components page shows each one.

<div align="center">
<sub>Built with 🦀 Rust and ❤️ by <a href="https://zheer.dev">zheer.dev</a></sub>
</div>
