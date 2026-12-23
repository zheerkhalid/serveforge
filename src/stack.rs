//! The stack plan: which components, versions, ports and sites are in use,
//! and the configuration files generated from that plan.
//!
//! Everything here is a pure function of the settings, the installed
//! components and the site list, so it is unit-tested without starting
//! anything. [`write_configs`] writes the files (keeping user edits).

use crate::catalog::{cmp_versions, major_minor};
use crate::db::Engine;
use crate::generated::{Outcome, Registry};
use crate::packages;
use crate::paths::{fwd, Layout};
use crate::settings::{Settings, WebServer};
use crate::sites::{Site, SiteStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Replaces `@KEY@` placeholders.
pub fn fill(template: &str, vars: &[(&str, String)]) -> String {
    let mut s = template.to_string();
    for (k, v) in vars {
        s = s.replace(&format!("@{k}@"), v);
    }
    s
}

/// One PHP version served by a pool of php-cgi processes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhpPool {
    pub version: String,
    pub dir: PathBuf,
    pub ports: Vec<u16>,
}

impl PhpPool {
    /// The upstream / balancer name, e.g. `php84`.
    pub fn name(&self) -> String {
        format!("php{}", major_minor(&self.version).replace('.', ""))
    }
    pub fn service_id(&self) -> String {
        format!("php-{}", major_minor(&self.version))
    }
    pub fn ini(&self, layout: &Layout) -> PathBuf {
        layout.etc().join("php").join(&self.version).join("php.ini")
    }
    pub fn cgi(&self) -> PathBuf {
        self.dir.join("php-cgi.exe")
    }
}

/// The FastCGI port of a PHP version's worker: a fixed block per major.minor,
/// so that ports do not move when versions are added.
pub fn php_port(base: u16, version: &str, worker: u32) -> u16 {
    let mut it = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (it.next().unwrap_or(8), it.next().unwrap_or(0));
    let slot = (major * 10 + minor).saturating_sub(70).min(40);
    base.saturating_add((slot * 8 + worker.min(7)) as u16)
}

#[derive(Clone, Debug)]
pub struct PlannedSite {
    pub site: Site,
    pub domain: String,
    pub docroot: PathBuf,
    pub server: WebServer,
    /// The pool name (`php84`) that runs its PHP, if PHP is available.
    pub php: Option<String>,
    pub https: bool,
    pub cert: Option<(PathBuf, PathBuf)>,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub layout: Layout,
    pub settings: Settings,
    pub primary: WebServer,
    pub apache: Option<(String, PathBuf)>,
    pub nginx: Option<(String, PathBuf)>,
    pub pools: Vec<PhpPool>,
    pub default_php: Option<String>,
    pub sites: Vec<PlannedSite>,
    pub phpmyadmin: Option<PathBuf>,
    pub adminer: Option<PathBuf>,
    pub cacert: Option<PathBuf>,
    /// The certificate for `localhost` (when HTTPS is set up).
    pub localhost_cert: Option<(PathBuf, PathBuf)>,
}

/// The active (or newest installed) version of a component and its folder.
pub fn active(layout: &Layout, settings: &Settings, id: &str) -> Option<(String, PathBuf)> {
    let installed = packages::installed_versions(layout, id);
    let pick = settings
        .active_version(id)
        .filter(|v| installed.iter().any(|i| i == v))
        .map(|v| v.to_string())
        .or_else(|| installed.first().cloned())?;
    let dir = layout.component_version(id, &pick);
    Some((pick, dir))
}

/// Picks an installed PHP version for a spec ("" = default, "8.3", "8.3.14").
pub fn resolve_php(installed: &[String], default: Option<&str>, spec: &str) -> Option<String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return default
            .filter(|d| installed.iter().any(|i| i == d))
            .map(|d| d.to_string())
            .or_else(|| installed.first().cloned());
    }
    if installed.iter().any(|i| i == spec) {
        return Some(spec.to_string());
    }
    let prefix = format!("{spec}.");
    let mut matching: Vec<&String> = installed.iter().filter(|i| i.starts_with(&prefix)).collect();
    matching.sort_by(|a, b| cmp_versions(b, a));
    matching.first().map(|s| s.to_string())
}

impl Plan {
    pub fn build(layout: &Layout, settings: &Settings) -> Plan {
        let store = SiteStore::load(&layout.sites_file());
        let sites = store.discover(&layout.www);
        Plan::with_sites(layout, settings, sites)
    }

    pub fn with_sites(layout: &Layout, settings: &Settings, sites: Vec<Site>) -> Plan {
        let installed_php = packages::installed_versions(layout, "php");
        let default_php = resolve_php(&installed_php, settings.active_version("php"), "");
        let mut pools: BTreeMap<String, PhpPool> = BTreeMap::new();
        // One pool per major.minor: 8.4.1 and 8.4.2 would share a name and
        // ports. The first one asked for (the default PHP) serves both.
        let mut add_pool = |version: &str| -> String {
            let pool = pools.entry(major_minor(version)).or_insert_with(|| PhpPool {
                version: version.to_string(),
                dir: layout.component_version("php", version),
                ports: (0..settings.php_workers.clamp(1, 8))
                    .map(|w| php_port(settings.ports.php_base, version, w))
                    .collect(),
            });
            pool.name()
        };
        if let Some(d) = &default_php {
            add_pool(d);
        }
        let ssl = layout.ssl();
        let has_ca = ssl.join("ca.crt").exists();
        let mut planned = Vec::new();
        for site in sites {
            let php = if site.options.proxy_port.is_some() {
                None
            } else {
                resolve_php(&installed_php, default_php.as_deref(), &site.options.php)
                    .map(|v| add_pool(&v))
            };
            let cert = {
                let crt = ssl.join("sites").join(format!("{}.crt", site.name));
                let key = ssl.join("sites").join(format!("{}.key", site.name));
                (crt.exists() && key.exists()).then_some((crt, key))
            };
            planned.push(PlannedSite {
                domain: site.domain(settings.domain_mode),
                docroot: site.document_root(),
                server: site.server(settings.web_server),
                https: site.options.https && cert.is_some() && has_ca,
                cert,
                php,
                site,
            });
        }
        let lc = (
            ssl.join("sites").join("localhost.crt"),
            ssl.join("sites").join("localhost.key"),
        );
        Plan {
            layout: layout.clone(),
            settings: settings.clone(),
            primary: settings.web_server,
            apache: active(layout, settings, "apache"),
            nginx: active(layout, settings, "nginx"),
            pools: pools.into_values().collect(),
            default_php: default_php.as_ref().map(|v| format!("php{}", major_minor(v).replace('.', ""))),
            sites: planned,
            phpmyadmin: active(layout, settings, "phpmyadmin").map(|a| a.1),
            adminer: active(layout, settings, "adminer").map(|a| a.1),
            cacert: active(layout, settings, "cacert").map(|a| a.1.join("cacert.pem")),
            localhost_cert: (lc.0.exists() && lc.1.exists() && has_ca).then_some(lc),
        }
    }

    pub fn bind(&self) -> &'static str {
        if self.settings.lan_access {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        }
    }

    /// Does any site use the web server that does not own the main ports?
    pub fn needs_secondary(&self) -> bool {
        self.sites.iter().any(|s| s.server != self.primary)
    }

    pub fn any_https(&self) -> bool {
        self.localhost_cert.is_some() || self.sites.iter().any(|s| s.https)
    }

    pub fn pool(&self, name: &str) -> Option<&PhpPool> {
        self.pools.iter().find(|p| p.name() == name)
    }

    /// The folder generated as the `localhost` start page.
    pub fn default_root(&self) -> PathBuf {
        self.layout.etc().join("www-default")
    }
}

// --------------------------------------------------------------------------------------
// Apache
// --------------------------------------------------------------------------------------

const APACHE_MODULES: &[&str] = &[
    "access_compat", "actions", "alias", "allowmethods", "auth_basic", "authn_core", "authn_file",
    "authz_core", "authz_host", "authz_user", "autoindex", "deflate", "dir", "env", "expires",
    "filter", "headers", "include", "lbmethod_byrequests", "log_config", "mime", "negotiation",
    "proxy", "proxy_balancer", "proxy_fcgi", "proxy_http", "proxy_wstunnel", "rewrite",
    "setenvif", "slotmem_shm", "socache_shmcb", "ssl", "status", "version",
];

const APACHE_MAIN: &str = r#"# Generated by ServeForge. You can edit this file; ServeForge then stops
# updating it until you choose "Reset to default" on the Services page.
Define SRVROOT "@SRVROOT@"
ServerRoot "@SRVROOT@"
@LISTEN@
@MODULES@
ServerName localhost:@HTTP@
ServerAdmin admin@localhost
ServerTokens Prod
ServerSignature Off
DocumentRoot "@DEFAULT_ROOT@"
<Directory />
    AllowOverride none
    Require all denied
</Directory>
DirectoryIndex index.php index.html index.htm
<Files ".ht*">
    Require all denied
</Files>
ErrorLog "@LOGS@/apache-error.log"
LogLevel warn
LogFormat "%h %l %u %t \"%r\" %>s %b \"%{Referer}i\" \"%{User-Agent}i\"" combined
LogFormat "%v %h %t \"%r\" %>s %b %D" vhost
CustomLog "@LOGS@/apache-access.log" vhost
TypesConfig conf/mime.types
AddType application/x-compressed .tgz
AddType application/x-gzip .gz .tgz
AddType application/wasm .wasm
AcceptFilter http none
AcceptFilter https none
EnableSendfile off
EnableMMAP off
PidFile "@RUN@/httpd.pid"
ThreadsPerChild 64
MaxConnectionsPerChild 0
Timeout 300
LimitRequestBody 0
ProxyFCGIBackendType GENERIC
ProxyTimeout 300
<IfModule ssl_module>
    SSLRandomSeed startup builtin
    SSLRandomSeed connect builtin
    SSLSessionCache "shmcb:@RUN@/apache_ssl_scache(512000)"
    SSLProtocol all -SSLv3 -TLSv1 -TLSv1.1
</IfModule>

# PHP: pools of php-cgi FastCGI processes, one pool per PHP version.
@POOLS@
# The start page, phpMyAdmin and Adminer on http://localhost/
<VirtualHost @VHOST_ADDRS@>
    ServerName localhost
    ServerAlias 127.0.0.1 [::1]
    DocumentRoot "@DEFAULT_ROOT@"
    <Directory "@DEFAULT_ROOT@">
        Options Indexes FollowSymLinks
        AllowOverride All
        Require all granted
    </Directory>
@DEFAULT_PHP@
@TOOLS@
</VirtualHost>
@LOCALHOST_SSL@
IncludeOptional "@ETC@/apache/sites/*.conf"
IncludeOptional "@ETC@/apache/custom/*.conf"
"#;

fn apache_php_handler(pool: Option<&str>, indent: &str) -> String {
    match pool {
        // mod_proxy_fcgi passes "/D:/..." as SCRIPT_FILENAME on Windows; the
        // documented ProxyFCGISetEnvIf back-reference removes the leading slash.
        Some(p) => format!(
            "{indent}<FilesMatch \"\\.php$\">\n{indent}    <If \"-f %{{REQUEST_FILENAME}}\">\n{indent}        SetHandler \"proxy:balancer://{p}/\"\n{indent}        ProxyFCGISetEnvIf \"reqenv('SCRIPT_FILENAME') =~ m#^/([A-Za-z]:/.*)$#\" SCRIPT_FILENAME \"$1\"\n{indent}    </If>\n{indent}</FilesMatch>\n"
        ),
        None => String::new(),
    }
}

/// Who may use phpMyAdmin and Adminer (they sign in by themselves): requests
/// from this PC only, and only with a `Host` of localhost, 127.0.0.1 or [::1].
/// The host check stops DNS rebinding: a web page whose own name is made to
/// point at 127.0.0.1 would otherwise reach the default site from the user's
/// browser, which Apache counts as "local". `.htaccess` files cannot change it.
const APACHE_TOOLS_ACCESS: &str = "        AllowOverride None\n        <RequireAll>\n            Require local\n            Require expr \"%{HTTP_HOST} =~ m#^(localhost|127\\.0\\.0\\.1|\\[::1\\])(:[0-9]+)?$#i\"\n        </RequireAll>\n";

/// The same host check for nginx (`$host` is lower-case and has no port).
const NGINX_TOOLS_HOST_CHECK: &str = "if ($host !~ \"^(localhost|127\\.0\\.0\\.1|\\[::1\\])$\") { return 403; }";

fn apache_tools(plan: &Plan) -> String {
    let mut s = String::new();
    if let Some(pma) = &plan.phpmyadmin {
        s += &format!(
            "    Alias /phpmyadmin \"{0}\"\n    <Directory \"{0}\">\n        Options FollowSymLinks\n{2}{1}    </Directory>\n",
            fwd(pma),
            apache_php_handler(plan.default_php.as_deref(), "        "),
            APACHE_TOOLS_ACCESS
        );
    }
    if plan.adminer.is_some() {
        let dir = plan.layout.etc().join("adminer");
        s += &format!(
            "    Alias /adminer \"{0}\"\n    <Directory \"{0}\">\n        DirectoryIndex index.php\n{2}{1}    </Directory>\n",
            fwd(&dir),
            apache_php_handler(plan.default_php.as_deref(), "        "),
            APACHE_TOOLS_ACCESS
        );
    }
    s
}

pub fn apache_main(plan: &Plan, as_secondary: bool) -> Option<String> {
    let (_, dir) = plan.apache.as_ref()?;
    let bind = plan.bind();
    let ports = &plan.settings.ports;
    let mut listen = String::new();
    let shared: String = plan
        .sites
        .iter()
        .filter(|s| s.server == WebServer::Apache)
        .filter_map(|s| s.site.options.share_port)
        .map(|p| format!("Listen 0.0.0.0:{p}\n"))
        .collect();
    let vhost_addrs = if as_secondary {
        listen += &format!("Listen 127.0.0.1:{}\n{shared}", ports.http_internal);
        format!("127.0.0.1:{}", ports.http_internal)
    } else {
        listen += &format!("Listen {bind}:{}\n", ports.http);
        if bind == "127.0.0.1" {
            listen += &format!("Listen [::1]:{}\n", ports.http);
        }
        if plan.any_https() {
            listen += &format!("Listen {bind}:{}\n", ports.https);
            if bind == "127.0.0.1" {
                listen += &format!("Listen [::1]:{}\n", ports.https);
            }
        }
        listen += &shared;
        format!("*:{}", ports.http)
    };
    let modules: String = APACHE_MODULES
        .iter()
        .filter(|m| dir.join("modules").join(format!("mod_{m}.so")).exists() || !dir.join("modules").exists())
        .map(|m| format!("LoadModule {m}_module modules/mod_{m}.so\n"))
        .collect();
    let mut pools = String::new();
    for p in &plan.pools {
        pools += &format!("<Proxy \"balancer://{}/\">\n", p.name());
        for port in &p.ports {
            pools += &format!("    BalancerMember \"fcgi://127.0.0.1:{port}\" timeout=300 retry=2\n");
        }
        pools += "</Proxy>\n";
    }
    let localhost_ssl = match (&plan.localhost_cert, as_secondary) {
        (Some((crt, key)), false) => format!(
            "<VirtualHost *:{https}>\n    ServerName localhost\n    DocumentRoot \"{root}\"\n    SSLEngine on\n    SSLCertificateFile \"{crt}\"\n    SSLCertificateKeyFile \"{key}\"\n    <Directory \"{root}\">\n        Options Indexes FollowSymLinks\n        AllowOverride All\n        Require all granted\n    </Directory>\n{php}{tools}</VirtualHost>\n",
            https = ports.https,
            root = fwd(&plan.default_root()),
            crt = fwd(crt),
            key = fwd(key),
            php = apache_php_handler(plan.default_php.as_deref(), "    "),
            tools = apache_tools(plan),
        ),
        _ => String::new(),
    };
    Some(fill(
        APACHE_MAIN,
        &[
            ("SRVROOT", fwd(dir)),
            ("LISTEN", listen.trim_end().to_string()),
            ("MODULES", modules.trim_end().to_string()),
            ("HTTP", ports.http.to_string()),
            ("DEFAULT_ROOT", fwd(&plan.default_root())),
            ("LOGS", fwd(&plan.layout.logs())),
            ("RUN", fwd(&plan.layout.run())),
            ("ETC", fwd(&plan.layout.etc())),
            ("POOLS", pools),
            ("VHOST_ADDRS", vhost_addrs),
            ("DEFAULT_PHP", apache_php_handler(plan.default_php.as_deref(), "    ")),
            ("TOOLS", if as_secondary { String::new() } else { apache_tools(plan) }),
            ("LOCALHOST_SSL", localhost_ssl),
        ],
    ))
}

/// The virtual hosts of one site for Apache.
pub fn apache_site(plan: &Plan, s: &PlannedSite, as_secondary: bool) -> String {
    let ports = &plan.settings.ports;
    let names = site_names(s);
    let body = if s.server != WebServer::Apache {
        // The other server runs this site; pass requests through.
        format!(
            "    ProxyPreserveHost On\n    ProxyPass / http://127.0.0.1:{0}/\n    ProxyPassReverse / http://127.0.0.1:{0}/\n    RequestHeader set X-Forwarded-Proto expr=%{{REQUEST_SCHEME}}\n",
            ports.http_internal
        )
    } else if let Some(port) = s.site.options.proxy_port {
        format!(
            "    ProxyPreserveHost On\n    ProxyPass / http://127.0.0.1:{port}/ upgrade=websocket\n    ProxyPassReverse / http://127.0.0.1:{port}/\n"
        )
    } else {
        let root = fwd(&s.docroot);
        format!(
            "    DocumentRoot \"{root}\"\n    <Directory \"{root}\">\n        Options Indexes FollowSymLinks\n        AllowOverride All\n        Require all granted\n    </Directory>\n{}",
            apache_php_handler(s.php.as_deref(), "    ")
        )
    };
    let logs = format!(
        "    ErrorLog \"{0}/sites/{1}-error.log\"\n    CustomLog \"{0}/sites/{1}-access.log\" combined\n",
        fwd(&plan.layout.logs()),
        s.site.name
    );
    let mut out = format!(
        "# Generated by ServeForge for {domain}. Edit freely; \"Reset to default\" brings it back.\n",
        domain = s.domain
    );
    let share = match (s.site.options.share_port, s.server) {
        (Some(p), WebServer::Apache) => format!("<VirtualHost *:{p}>\n    ServerName {}\n{body}{logs}</VirtualHost>\n", s.domain),
        _ => String::new(),
    };
    if as_secondary {
        out += &format!(
            "<VirtualHost 127.0.0.1:{}>\n    ServerName {}\n    ServerAlias {}\n{body}{logs}</VirtualHost>\n{share}",
            ports.http_internal, s.domain, names
        );
        return out;
    }
    out += &format!(
        "<VirtualHost *:{}>\n    ServerName {}\n    ServerAlias {}\n{body}{logs}</VirtualHost>\n",
        ports.http, s.domain, names
    );
    if s.https {
        if let Some((crt, key)) = &s.cert {
            out += &format!(
                "<VirtualHost *:{}>\n    ServerName {}\n    ServerAlias {}\n    SSLEngine on\n    SSLCertificateFile \"{}\"\n    SSLCertificateKeyFile \"{}\"\n{body}{logs}</VirtualHost>\n",
                ports.https,
                s.domain,
                names,
                fwd(crt),
                fwd(key)
            );
        }
    }
    out + &share
}

fn site_names(s: &PlannedSite) -> String {
    let mut v = vec![format!("*.{}", s.domain)];
    for a in &s.site.options.aliases {
        let a = a.trim();
        if crate::sites::valid_alias(a) {
            v.push(a.to_string());
        }
    }
    v.join(" ")
}

// --------------------------------------------------------------------------------------
// nginx
// --------------------------------------------------------------------------------------

const NGINX_MAIN: &str = r#"# Generated by ServeForge. You can edit this file; ServeForge then stops
# updating it until you choose "Reset to default" on the Services page.
worker_processes  1;
error_log  "@LOGS@/nginx-error.log" warn;
pid        "@RUN@/nginx.pid";
events {
    worker_connections  1024;
}
http {
    include       "@NGINX@/conf/mime.types";
    default_type  application/octet-stream;
    log_format    vhost '$host $remote_addr [$time_local] "$request" $status $body_bytes_sent $request_time';
    access_log    "@LOGS@/nginx-access.log" vhost;
    sendfile      off;
    keepalive_timeout  65;
    client_max_body_size 0;
    server_names_hash_bucket_size 128;
    client_body_temp_path "@TMP@/nginx/client_body";
    proxy_temp_path       "@TMP@/nginx/proxy";
    fastcgi_temp_path     "@TMP@/nginx/fastcgi";
    uwsgi_temp_path       "@TMP@/nginx/uwsgi";
    scgi_temp_path        "@TMP@/nginx/scgi";
    fastcgi_read_timeout 300;
    proxy_read_timeout 300;
    map $http_upgrade $connection_upgrade {
        default upgrade;
        ''      close;
    }

    # PHP: pools of php-cgi FastCGI processes, one pool per PHP version.
@POOLS@
    # The start page, phpMyAdmin and Adminer on http://localhost/
    server {
@DEFAULT_LISTEN@
        server_name  localhost 127.0.0.1;
        root   "@DEFAULT_ROOT@";
        index  index.php index.html index.htm;
@DEFAULT_PHP@
@TOOLS@
    }
    include "@ETC@/nginx/sites/*.conf";
    include "@ETC@/nginx/custom/*.conf";
}
"#;

fn nginx_php_block(pool: Option<&str>, indent: &str, params: &str) -> String {
    match pool {
        Some(p) => format!(
            "{i}location ~ \\.php$ {{\n{i}    try_files $fastcgi_script_name =404;\n{i}    fastcgi_split_path_info ^(.+\\.php)(/.+)$;\n{i}    fastcgi_pass {p};\n{i}    fastcgi_index index.php;\n{i}    include \"{params}\";\n{i}    fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;\n{i}    fastcgi_param PATH_INFO $fastcgi_path_info;\n{i}}}\n",
            i = indent
        ),
        None => String::new(),
    }
}

pub fn nginx_main(plan: &Plan, as_secondary: bool) -> Option<String> {
    let (_, dir) = plan.nginx.as_ref()?;
    let ports = &plan.settings.ports;
    let bind = plan.bind();
    let params = format!("{}/conf/fastcgi_params", fwd(dir));
    let mut pools = String::new();
    for p in &plan.pools {
        pools += &format!("    upstream {} {{\n", p.name());
        for port in &p.ports {
            pools += &format!("        server 127.0.0.1:{port};\n");
        }
        pools += "    }\n";
    }
    let mut listen = String::new();
    if as_secondary {
        listen += &format!("        listen 127.0.0.1:{} default_server;\n", ports.http_internal);
    } else {
        listen += &format!("        listen {bind}:{} default_server;\n", ports.http);
        if let Some((crt, key)) = &plan.localhost_cert {
            listen += &format!(
                "        listen {bind}:{} ssl default_server;\n        ssl_certificate \"{}\";\n        ssl_certificate_key \"{}\";\n",
                ports.https,
                fwd(crt),
                fwd(key)
            );
        }
    }
    let mut tools = String::new();
    if !as_secondary {
        let pool = plan.default_php.clone().unwrap_or_else(|| "php".into());
        // The host check sits in the PHP location too: nginx does not run the
        // outer location's `if` for requests a nested location handles.
        let tool = |name: &str, dir: &Path| {
            format!(
                "        location ^~ /{name}/ {{\n            alias \"{dir}/\";\n            index index.php;\n            allow 127.0.0.1; allow ::1; deny all;\n            {host}\n            location ~ \\.php$ {{\n                {host}\n                if (!-f $request_filename) {{ return 404; }}\n                fastcgi_pass {pool};\n                include \"{params}\";\n                fastcgi_param SCRIPT_FILENAME $request_filename;\n            }}\n        }}\n        location = /{name} {{ return 301 /{name}/; }}\n",
                dir = fwd(dir),
                host = NGINX_TOOLS_HOST_CHECK,
            )
        };
        if let Some(pma) = &plan.phpmyadmin {
            tools += &tool("phpmyadmin", pma);
        }
        if plan.adminer.is_some() {
            tools += &tool("adminer", &plan.layout.etc().join("adminer"));
        }
        if plan.default_php.is_none() {
            tools.clear();
        }
    }
    Some(fill(
        NGINX_MAIN,
        &[
            ("LOGS", fwd(&plan.layout.logs())),
            ("RUN", fwd(&plan.layout.run())),
            ("NGINX", fwd(dir)),
            ("TMP", fwd(&plan.layout.tmp())),
            ("ETC", fwd(&plan.layout.etc())),
            ("POOLS", pools),
            ("DEFAULT_LISTEN", listen.trim_end().to_string()),
            ("DEFAULT_ROOT", fwd(&plan.default_root())),
            ("DEFAULT_PHP", nginx_php_block(plan.default_php.as_deref(), "        ", &params)),
            ("TOOLS", tools),
        ],
    ))
}

pub fn nginx_site(plan: &Plan, s: &PlannedSite, as_secondary: bool) -> String {
    let ports = &plan.settings.ports;
    let bind = plan.bind();
    let params = plan
        .nginx
        .as_ref()
        .map(|(_, d)| format!("{}/conf/fastcgi_params", fwd(d)))
        .unwrap_or_default();
    let body = if s.server != WebServer::Nginx {
        format!(
            "        location / {{\n            proxy_pass http://127.0.0.1:{};\n            proxy_set_header Host $http_host;\n            proxy_set_header X-Forwarded-For $remote_addr;\n            proxy_set_header X-Forwarded-Proto $scheme;\n        }}\n",
            ports.http_internal
        )
    } else if let Some(port) = s.site.options.proxy_port {
        format!(
            "        location / {{\n            proxy_pass http://127.0.0.1:{port};\n            proxy_http_version 1.1;\n            proxy_set_header Upgrade $http_upgrade;\n            proxy_set_header Connection $connection_upgrade;\n            proxy_set_header Host $http_host;\n            proxy_set_header X-Forwarded-Proto $scheme;\n        }}\n"
        )
    } else {
        format!(
            "        root \"{}\";\n        index index.php index.html index.htm;\n        location / {{\n            try_files $uri $uri/ {};\n        }}\n{}",
            fwd(&s.docroot),
            if s.php.is_some() { "/index.php?$query_string" } else { "=404" },
            nginx_php_block(s.php.as_deref(), "        ", &params)
        )
    };
    let mut listen = String::new();
    if as_secondary {
        listen += &format!("        listen 127.0.0.1:{};\n", ports.http_internal);
    } else {
        listen += &format!("        listen {bind}:{};\n", ports.http);
        if s.https {
            if let Some((crt, key)) = &s.cert {
                listen += &format!(
                    "        listen {bind}:{} ssl;\n        ssl_certificate \"{}\";\n        ssl_certificate_key \"{}\";\n",
                    ports.https,
                    fwd(crt),
                    fwd(key)
                );
            }
        }
        if let (Some(p), true) = (s.site.options.share_port, s.server == WebServer::Nginx) {
            listen += &format!("        listen 0.0.0.0:{p};\n");
        }
    }
    let mut names = format!("{} *.{}", s.domain, s.domain);
    for a in &s.site.options.aliases {
        let a = a.trim();
        if crate::sites::valid_alias(a) {
            names.push(' ');
            names.push_str(a);
        }
    }
    format!(
        "# Generated by ServeForge for {domain}. Edit freely; \"Reset to default\" brings it back.\n    server {{\n{listen}        server_name {names};\n        access_log \"{logs}/sites/{name}-access.log\";\n        error_log \"{logs}/sites/{name}-error.log\";\n{body}    }}\n",
        domain = s.domain,
        logs = fwd(&plan.layout.logs()),
        name = s.site.name,
    )
}

// --------------------------------------------------------------------------------------
// PHP
// --------------------------------------------------------------------------------------

/// Per-version PHP choices (extensions, settings, Xdebug), kept in `etc\php\php.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PhpOptions {
    /// Extension name -> on/off. Missing = the default list.
    pub extensions: BTreeMap<String, bool>,
    /// ini key -> value, written after everything else.
    pub ini: BTreeMap<String, String>,
    pub xdebug: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct PhpConfig {
    /// By full version ("8.4.1"); "*" applies to every version.
    pub versions: BTreeMap<String, PhpOptions>,
}

impl PhpConfig {
    pub fn path(layout: &Layout) -> PathBuf {
        layout.etc().join("php").join("php.json")
    }
    pub fn load(layout: &Layout) -> PhpConfig {
        crate::util::load_json(&Self::path(layout))
    }
    pub fn save(&self, layout: &Layout) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::util::write_atomic(&Self::path(layout), json.as_bytes()).map_err(|e| e.to_string())
    }
    pub fn options(&self, version: &str) -> PhpOptions {
        self.versions.get(version).cloned().unwrap_or_default()
    }
}

/// Extensions switched on unless the user switches them off.
pub const DEFAULT_EXTENSIONS: &[&str] = &[
    "bz2", "curl", "exif", "fileinfo", "gd", "gettext", "intl", "mbstring", "mysqli", "openssl",
    "pdo_mysql", "pdo_pgsql", "pdo_sqlite", "pgsql", "soap", "sockets", "sodium", "sqlite3", "xsl",
    "zip", "ftp",
];

/// Extensions available in a PHP folder (`ext\php_*.dll`), by name.
pub fn available_extensions(php_dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(php_dir.join("ext"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.strip_prefix("php_")
                .and_then(|r| r.strip_suffix(".dll"))
                .map(|s| s.to_string())
        })
        .filter(|n| n != "opcache" && n != "xdebug")
        .collect();
    v.sort();
    v
}

/// Settings everyone tunes, with a plain explanation and the ServeForge default.
pub const COMMON_INI: &[(&str, &str, &str)] = &[
    ("memory_limit", "512M", "How much memory one request may use."),
    ("upload_max_filesize", "256M", "The largest file a form may upload."),
    ("post_max_size", "256M", "The largest form submission (must be at least the upload size)."),
    ("max_execution_time", "120", "Seconds a script may run before PHP stops it."),
    ("max_input_vars", "5000", "How many form fields PHP accepts (large admin forms need more)."),
    ("display_errors", "On", "Show errors in the page. Handy while developing; never in production."),
    ("error_reporting", "E_ALL", "Which problems PHP reports."),
    ("date.timezone", "UTC", "The time zone date() uses, e.g. Asia/Baghdad or Europe/London."),
    ("opcache.enable", "1", "Keep compiled scripts in memory (faster pages)."),
    ("opcache.validate_timestamps", "1", "Notice edited files at once (keep on while developing)."),
    ("short_open_tag", "Off", "Allow <? as well as <?php."),
];

/// `extension_dir` for php.ini. PHP on Windows loads extensions through the
/// ANSI code page, so a stack folder with Kurdish, Arabic or other non-ASCII
/// letters makes every extension fail to load. Then an ASCII form is used
/// (8.3 name, or a junction under %LOCALAPPDATA%\ServeForge\ascii), and as a
/// last resort `ext` relative to the PHP folder, where the pools run.
pub fn php_extension_dir(ext_dir: &Path, version: &str) -> String {
    match php_ascii_dir(ext_dir, &format!("php-{version}-ext")) {
        Some(p) => fwd(&p),
        None => "ext".into(),
    }
}

/// An ASCII form of a folder PHP must open (its extensions, the folder of
/// its php.ini): PHP on Windows opens both through the ANSI code page. See
/// [`crate::sys::ascii_dir`]; junctions go to %LOCALAPPDATA%\ServeForge\ascii.
pub fn php_ascii_dir(dir: &Path, tag: &str) -> Option<PathBuf> {
    use sha2::Digest;
    let links = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("ServeForge")
        .join("ascii");
    let hash = sha2::Sha256::digest(dir.to_string_lossy().to_lowercase().as_bytes());
    let tag: String = tag.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    crate::sys::ascii_dir(dir, &links, &format!("{tag}-{}", packages::hex(&hash[..4])))
}

/// The php.ini path to hand to PHP (`-c` / PHPRC), in ASCII when needed.
pub fn php_ini_for_php(ini: &Path, version: &str) -> PathBuf {
    match ini.parent().and_then(|d| php_ascii_dir(d, &format!("php-{version}-ini"))) {
        Some(d) => d.join(ini.file_name().unwrap_or_default()),
        None => ini.to_path_buf(),
    }
}

pub fn php_ini(plan: &Plan, pool: &PhpPool, opts: &PhpOptions, base: &str) -> String {
    let layout = &plan.layout;
    let ext_dir = pool.dir.join("ext");
    let available = available_extensions(&pool.dir);
    let mut ini = String::new();
    ini += base;
    ini += "\n\n; ---------------------------------------------------------------------------\n";
    ini += "; ServeForge settings (generated; the PHP page changes them). The text above is\n";
    ini += "; php.ini-development from this PHP version. Later lines win.\n";
    ini += "; ---------------------------------------------------------------------------\n[PHP]\n";
    let mut set = |k: &str, v: String| {
        ini.push_str(&format!("{k} = {v}\n"));
    };
    set("extension_dir", format!("\"{}\"", php_extension_dir(&ext_dir, &pool.version)));
    set("error_log", format!("\"{}/php-{}-error.log\"", fwd(&layout.logs()), pool.version));
    set("log_errors", "On".into());
    set("session.save_path", format!("\"{}\"", fwd(&layout.tmp().join("sessions"))));
    set("upload_tmp_dir", format!("\"{}\"", fwd(&layout.tmp().join("uploads"))));
    set("sys_temp_dir", format!("\"{}\"", fwd(&layout.tmp())));
    set("cgi.fix_pathinfo", "1".into());
    set("SMTP", "127.0.0.1".into());
    set("smtp_port", plan.settings.ports.smtp.to_string());
    set("sendmail_from", "\"serveforge@localhost\"".into());
    set("mail.add_x_header", "Off".into());
    if let Some(ca) = &plan.cacert {
        if ca.exists() {
            set("curl.cainfo", format!("\"{}\"", fwd(ca)));
            set("openssl.cafile", format!("\"{}\"", fwd(ca)));
        }
    }
    for (k, v, _) in COMMON_INI {
        if !opts.ini.contains_key(*k) {
            set(k, v.to_string());
        }
    }
    // OPcache is a Zend extension before PHP 8.5 and built in from 8.5.
    if pool.dir.join("ext").join("php_opcache.dll").exists() {
        set("zend_extension", "opcache".into());
    }
    // On Windows a php-cgi worker may fail to map OPcache's shared memory at the
    // same address ("Opcode handlers are unusable due to ASLR"); the file cache
    // with fallback lets it start anyway.
    let cache = layout.tmp().join("opcache").join(&pool.version);
    let _ = std::fs::create_dir_all(&cache);
    if !opts.ini.contains_key("opcache.file_cache") {
        set("opcache.file_cache", format!("\"{}\"", fwd(&cache)));
    }
    if !opts.ini.contains_key("opcache.file_cache_fallback") {
        set("opcache.file_cache_fallback", "1".into());
    }
    for name in &available {
        let on = opts
            .extensions
            .get(name)
            .copied()
            .unwrap_or_else(|| DEFAULT_EXTENSIONS.contains(&name.as_str()));
        if on {
            ini.push_str(&format!("extension={name}\n"));
        }
    }
    if opts.xdebug {
        let dll = xdebug_dll(layout, &pool.version);
        if let Some(dll) = dll {
            ini.push_str(&format!(
                "\n[xdebug]\nzend_extension = \"{}\"\nxdebug.mode = debug,develop\nxdebug.start_with_request = trigger\nxdebug.client_host = 127.0.0.1\nxdebug.client_port = 9003\nxdebug.log = \"{}/xdebug.log\"\n",
                fwd(&dll),
                fwd(&layout.logs())
            ));
        }
    }
    if !opts.ini.is_empty() {
        ini += "\n; Your settings\n[PHP]\n";
        for (k, v) in &opts.ini {
            if !k.trim().is_empty() && !k.contains(['\n', '=']) && !v.contains('\n') {
                ini.push_str(&format!("{} = {}\n", k.trim(), v.trim()));
            }
        }
    }
    ini
}

/// The installed Xdebug DLL matching a PHP version, if any.
pub fn xdebug_dll(layout: &Layout, php_version: &str) -> Option<PathBuf> {
    let want = format!("-php{}", major_minor(php_version));
    packages::installed_versions(layout, "xdebug")
        .into_iter()
        .find(|v| v.ends_with(&want))
        .map(|v| layout.component_version("xdebug", &v).join("php_xdebug.dll"))
        .filter(|p| p.exists())
}

// --------------------------------------------------------------------------------------
// Databases and Redis
// --------------------------------------------------------------------------------------

pub fn mysql_ini(plan: &Plan, engine: &str, dir: &Path, data: &Path) -> String {
    let port = plan.settings.ports.mysql;
    // MySQL's only root account is root@localhost, which 127.0.0.1 reaches
    // only with name resolution (this PC needs no DNS for that). Its second
    // protocol would listen on every network address.
    let local = if engine == "mysql" { "loose-mysqlx=OFF" } else { "skip-name-resolve" };
    format!(
        "# Generated by ServeForge for {engine}. Edit freely; \"Reset to default\" brings it back.\n[mysqld]\nbasedir=\"{base}\"\ndatadir=\"{data}\"\nport={port}\nbind-address=127.0.0.1\ncharacter-set-server=utf8mb4\ncollation-server=utf8mb4_unicode_ci\nmax_allowed_packet=256M\ninnodb_buffer_pool_size=256M\nlog-error=\"{logs}/{engine}-error.log\"\n{local}\nlower_case_table_names=1\n\n[client]\nport={port}\nhost=127.0.0.1\ndefault-character-set=utf8mb4\n",
        base = fwd(dir),
        data = fwd(data),
        logs = fwd(&plan.layout.logs()),
    )
}

pub fn redis_conf(plan: &Plan) -> String {
    format!(
        "# Generated by ServeForge. Edit freely; \"Reset to default\" brings it back.\nport {}\nbind 127.0.0.1\nprotected-mode yes\ndir \"{}\"\ndbfilename dump.rdb\nsave 900 1\nsave 300 10\nappendonly no\nmaxmemory 256mb\nlogfile \"\"\n",
        plan.settings.ports.redis,
        fwd(&plan.layout.data().join("redis"))
    )
}

/// phpMyAdmin's configuration (auto-login with "config" authentication, or a login form).
pub fn phpmyadmin_config(plan: &Plan, secret: &str, password: &str) -> String {
    let auto = plan.settings.db_auto_login;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
    format!(
        "<?php\n// Generated by ServeForge. \"Reset to default\" on the Databases page brings it back.\n$cfg['blowfish_secret'] = '{secret}';\n$i = 1;\n$cfg['Servers'][$i]['host'] = '127.0.0.1';\n$cfg['Servers'][$i]['port'] = '{port}';\n$cfg['Servers'][$i]['compress'] = false;\n$cfg['Servers'][$i]['AllowNoPassword'] = true;\n$cfg['Servers'][$i]['auth_type'] = '{auth}';\n{creds}$cfg['TempDir'] = '{tmp}';\n$cfg['UploadDir'] = '';\n$cfg['SaveDir'] = '';\n$cfg['VersionCheck'] = false;\n$cfg['SendErrorReports'] = 'never';\n$cfg['ExecTimeLimit'] = 0;\n",
        secret = esc(secret),
        port = plan.settings.ports.mysql,
        auth = if auto { "config" } else { "cookie" },
        creds = if auto {
            format!(
                "$cfg['Servers'][$i]['user'] = 'root';\n$cfg['Servers'][$i]['password'] = '{}';\n",
                esc(password)
            )
        } else {
            String::new()
        },
        tmp = fwd(&plan.layout.tmp().join("phpmyadmin")),
    )
}

/// Adminer wrapper: optional auto-login, then the real adminer.php.
///
/// Auto-login fills Adminer's own login form on the first visit (`?pg` picks
/// PostgreSQL) and lets an empty password through, which Adminer refuses by
/// default. It works with Adminer 4 (global class) and 5 (namespaced class).
pub fn adminer_index(plan: &Plan, adminer_php: &Path, password: &str, pg_password: &str) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('\'', "\\'");
    let auto = plan.settings.db_auto_login;
    let mut php = String::from("<?php
// Generated by ServeForge: Adminer for the local databases.
");
    php += "function adminer_object() {
";
    php += "    $base = class_exists('Adminer\\Adminer') ? '\\Adminer\\Adminer' : '\\Adminer';
";
    php += "    eval('class ServeForgeAdminer extends ' . $base . ' { function login($l, $p) { return true; } function verifyLoginToken() { return false; } }');
";
    php += "    return new ServeForgeAdminer;
}
";
    if auto {
        php += &format!(
            "if (!isset($_GET['username']) && !isset($_POST['auth']) && !isset($_GET['file']) && !isset($_GET['script'])) {{
    $pg = isset($_GET['pg']);
    // `?db=name` opens that database right after signing in (Adminer goes to
    // the login's `db`); anything but a plain name is ignored.
    $db = (isset($_GET['db']) && is_string($_GET['db']) && preg_match('~^[A-Za-z0-9_$-]{{1,63}}$~', $_GET['db'])) ? $_GET['db'] : '';
    $_POST['auth'] = array(
        'driver' => $pg ? 'pgsql' : 'server',
        'server' => $pg ? '127.0.0.1:{pg_port}' : '127.0.0.1:{port}',
        'username' => $pg ? 'postgres' : 'root',
        'password' => $pg ? '{pg_pass}' : '{pass}',
        'db' => $db,
    );
}}
",
            port = plan.settings.ports.mysql,
            pg_port = plan.settings.ports.postgres,
            pass = esc(password),
            pg_pass = esc(pg_password),
        );
    }
    php += &format!("include '{}';
", esc(&fwd(adminer_php)));
    php
}

/// What the start page lists (sites and tools), as JSON next to it.
pub fn start_page_data(plan: &Plan) -> String {
    let ports = &plan.settings.ports;
    let sites: Vec<serde_json::Value> = plan
        .sites
        .iter()
        .map(|s| {
            let php = s
                .php
                .as_ref()
                .and_then(|n| plan.pool(n))
                .map(|p| p.version.clone())
                .unwrap_or_default();
            serde_json::json!({
                "domain": s.domain,
                "url": s.site.url(plan.settings.domain_mode, ports.http, ports.https),
                "server": s.server.label(),
                "php": php,
                "https": s.https,
            })
        })
        .collect();
    let mut tools = Vec::new();
    if plan.phpmyadmin.is_some() {
        tools.push(serde_json::json!({"name": "phpMyAdmin", "url": "/phpmyadmin/", "text": "MariaDB and MySQL in the browser"}));
    }
    if plan.adminer.is_some() {
        tools.push(serde_json::json!({"name": "Adminer", "url": "/adminer/", "text": "MariaDB / MySQL"}));
        tools.push(serde_json::json!({"name": "Adminer for PostgreSQL", "url": "/adminer/?pg", "text": "PostgreSQL"}));
    }
    tools.push(serde_json::json!({
        "name": "Mail inbox",
        "url": format!("http://127.0.0.1:{}/", ports.mail_web),
        "text": format!("Mails sent to 127.0.0.1:{} are caught here", ports.smtp),
    }));
    serde_json::json!({ "www": plan.layout.www.to_string_lossy(), "sites": sites, "tools": tools }).to_string()
}

/// The localhost start page.
pub fn default_index() -> &'static str {
    include_str!("../res/start-page.php")
}

// --------------------------------------------------------------------------------------
// Writing everything
// --------------------------------------------------------------------------------------

/// What happened to each generated file.
#[derive(Clone, Debug, Default)]
pub struct WriteReport {
    pub written: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl WriteReport {
    fn note(&mut self, path: &Path, r: std::io::Result<Outcome>) {
        match r {
            Ok(Outcome::Written) => self.written.push(path.to_path_buf()),
            Ok(Outcome::KeptUserEdit) => self.kept.push(path.to_path_buf()),
            Ok(Outcome::Unchanged) => {}
            Err(e) => self.errors.push(format!("{}: {e}", path.display())),
        }
    }
}

pub fn apache_conf_path(layout: &Layout) -> PathBuf {
    layout.etc().join("apache").join("httpd.conf")
}
pub fn nginx_conf_path(layout: &Layout) -> PathBuf {
    layout.etc().join("nginx").join("nginx.conf")
}

/// Site certificates are good for one to two years. One that is older than
/// about eleven months is made again, or browsers would refuse the site on
/// the first day of some year.
fn renew_certificates(plan: &Plan, rep: &mut WriteReport) {
    let ssl = plan.layout.ssl();
    let mut names: Vec<&str> = plan.sites.iter().filter(|s| s.https).map(|s| s.site.name.as_str()).collect();
    if plan.localhost_cert.is_some() {
        names.push("localhost");
    }
    for name in names {
        if crate::certs::is_old(&ssl, name) {
            if let Err(e) = crate::certs::issue_site(&ssl, name) {
                rep.errors.push(format!("The certificate of {name} could not be renewed: {e}"));
            }
        }
    }
}

/// Writes every configuration file the plan needs. Files the user edited are kept.
pub fn write_configs(plan: &Plan, secrets: &Secrets) -> WriteReport {
    let layout = &plan.layout;
    let mut rep = WriteReport::default();
    if let Err(e) = layout.ensure() {
        rep.errors.push(format!("Could not create the stack folders: {e}"));
        return rep;
    }
    for d in [
        layout.logs().join("sites"),
        layout.tmp().join("nginx"),
        layout.tmp().join("phpmyadmin"),
        layout.etc().join("apache").join("sites"),
        layout.etc().join("apache").join("custom"),
        layout.etc().join("nginx").join("sites"),
        layout.etc().join("nginx").join("custom"),
        layout.data().join("redis"),
    ] {
        let _ = std::fs::create_dir_all(d);
    }
    for sub in ["client_body", "proxy", "fastcgi", "uwsgi", "scgi"] {
        let _ = std::fs::create_dir_all(layout.tmp().join("nginx").join(sub));
    }
    // nginx writes its startup log here before it reads the configuration.
    let _ = std::fs::create_dir_all(layout.tmp().join("nginx").join("logs"));
    let mut reg = Registry::edit(&layout.etc());
    let root = plan.default_root();
    let _ = std::fs::create_dir_all(&root);
    let p = root.join("index.php");
    rep.note(&p, reg.write(&p, default_index()));
    let _ = std::fs::write(root.join("stack.json"), start_page_data(plan));

    renew_certificates(plan, &mut rep);

    let secondary = plan.needs_secondary();
    // Apache: main ports when primary; internal port when nginx is primary and a site wants Apache.
    let apache_role = match plan.primary {
        WebServer::Apache => Some(false),
        WebServer::Nginx if secondary => Some(true),
        _ => None,
    };
    if let Some(as_secondary) = apache_role {
        if let Some(conf) = apache_main(plan, as_secondary) {
            let p = apache_conf_path(layout);
            rep.note(&p, reg.write(&p, &conf));
            let dir = layout.etc().join("apache").join("sites");
            let mut keep = Vec::new();
            for s in &plan.sites {
                if as_secondary && s.server != WebServer::Apache {
                    continue;
                }
                let p = dir.join(format!("{}.conf", s.site.name));
                rep.note(&p, reg.write(&p, &apache_site(plan, s, as_secondary)));
                keep.push(p);
            }
            remove_stale(&dir, &keep, &mut reg);
        }
    }
    let nginx_role = match plan.primary {
        WebServer::Nginx => Some(false),
        WebServer::Apache if secondary => Some(true),
        _ => None,
    };
    if let Some(as_secondary) = nginx_role {
        if let Some(conf) = nginx_main(plan, as_secondary) {
            let p = nginx_conf_path(layout);
            rep.note(&p, reg.write(&p, &conf));
            let dir = layout.etc().join("nginx").join("sites");
            let mut keep = Vec::new();
            for s in &plan.sites {
                if as_secondary && s.server != WebServer::Nginx {
                    continue;
                }
                let p = dir.join(format!("{}.conf", s.site.name));
                rep.note(&p, reg.write(&p, &nginx_site(plan, s, as_secondary)));
                keep.push(p);
            }
            remove_stale(&dir, &keep, &mut reg);
        }
    }
    let php = PhpConfig::load(layout);
    for pool in &plan.pools {
        let base = std::fs::read_to_string(pool.dir.join("php.ini-development")).unwrap_or_default();
        let ini = php_ini(plan, pool, &php.options(&pool.version), &base);
        let p = pool.ini(layout);
        rep.note(&p, reg.write(&p, &ini));
    }
    {
        let p = layout.etc().join("redis").join("redis.conf");
        rep.note(&p, reg.write(&p, &redis_conf(plan)));
    }
    if let Some(pma) = &plan.phpmyadmin {
        let p = layout.etc().join("phpmyadmin").join("config.inc.php");
        rep.note(&p, reg.write(&p, &phpmyadmin_config(plan, &secrets.blowfish, &secrets.mariadb_password)));
        // phpMyAdmin only looks next to itself: a one-line pointer to our file.
        let stub = format!("<?php require '{}';\n", fwd(&p).replace('\'', "\\'"));
        let _ = std::fs::write(pma.join("config.inc.php"), stub);
    }
    if let Some(adm) = &plan.adminer {
        let p = layout.etc().join("adminer").join("index.php");
        let index = adminer_index(plan, &adm.join("adminer.php"), &secrets.mariadb_password, &secrets.pg_password);
        rep.note(&p, reg.write(&p, &index));
    }
    if let Err(e) = reg.save() {
        rep.errors.push(format!("Could not save the list of generated files: {e}"));
    }
    rep
}

/// Removes generated site files of sites that no longer exist (never user-edited ones).
fn remove_stale(dir: &Path, keep: &[PathBuf], reg: &mut Registry) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().map(|x| x == "conf").unwrap_or(false) && !keep.contains(&p) && !reg.is_user_edited(&p) {
            let _ = reg.reset(&p);
        }
    }
}

/// Secrets that go into generated files (decrypted only while writing them).
#[derive(Clone, Debug, Default)]
pub struct Secrets {
    pub mariadb_password: String,
    pub mysql_password: String,
    pub pg_password: String,
    pub blowfish: String,
}

impl Secrets {
    /// The root password of MariaDB or MySQL.
    pub fn root_password(&self, kind: &crate::services::Kind) -> &str {
        match kind {
            crate::services::Kind::MySql => &self.mysql_password,
            _ => &self.mariadb_password,
        }
    }

    /// Reads them from the settings; makes the phpMyAdmin cookie secret once.
    pub fn load(layout: &Layout, settings: &Settings) -> Secrets {
        let f = layout.etc().join("phpmyadmin").join("secret.bin");
        let blowfish = std::fs::read(&f)
            .ok()
            .and_then(|b| crate::sys::unprotect(&b).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .filter(|s| s.len() == 32)
            .unwrap_or_else(|| {
                let s = crate::sys::random_token(32);
                if let Ok(sealed) = crate::sys::protect(s.as_bytes()) {
                    let _ = std::fs::create_dir_all(f.parent().unwrap_or(Path::new(".")));
                    let _ = std::fs::write(&f, sealed);
                }
                s
            });
        Secrets {
            mariadb_password: settings.password(Engine::MariaDb),
            mysql_password: settings.password(Engine::MySql),
            pg_password: settings.password(Engine::Postgres),
            blowfish,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::SiteOptions;

    fn fake_install(layout: &Layout, id: &str, ver: &str, files: &[&str]) {
        let d = layout.component_version(id, ver);
        std::fs::create_dir_all(&d).unwrap();
        for f in files {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        std::fs::write(d.join(packages::MARKER), "{}").unwrap();
    }

    fn setup(name: &str) -> (PathBuf, Layout, Settings) {
        let d = std::env::temp_dir().join(format!("sf-stack-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let layout = Layout::new(d.join("root"), d.join("root").join("www"));
        layout.ensure().unwrap();
        let mut s = Settings::default();
        s.ports.http = 18080;
        s.ports.https = 18443;
        s.ports.php_base = 19100;
        s.php_workers = 2;
        fake_install(&layout, "apache", "2.4.62", &["bin/httpd.exe", "modules/mod_rewrite.so", "modules/mod_proxy_fcgi.so"]);
        fake_install(&layout, "nginx", "1.26.2", &["nginx.exe", "conf/mime.types", "conf/fastcgi_params"]);
        fake_install(&layout, "php", "8.4.1", &["php-cgi.exe", "ext/php_mbstring.dll", "ext/php_curl.dll", "ext/php_tidy.dll", "ext/php_opcache.dll"]);
        fake_install(&layout, "php", "7.4.33", &["php-cgi.exe", "ext/php_mbstring.dll"]);
        (d, layout, s)
    }

    #[test]
    fn php_resolution_and_ports() {
        let inst = vec!["8.4.1".to_string(), "8.3.14".into(), "8.3.9".into(), "7.4.33".into()];
        assert_eq!(resolve_php(&inst, None, ""), Some("8.4.1".into()));
        assert_eq!(resolve_php(&inst, Some("8.3.9"), ""), Some("8.3.9".into()));
        assert_eq!(resolve_php(&inst, Some("8.2.0"), ""), Some("8.4.1".into()));
        assert_eq!(resolve_php(&inst, None, "8.3"), Some("8.3.14".into()));
        assert_eq!(resolve_php(&inst, None, "7.4.33"), Some("7.4.33".into()));
        assert_eq!(resolve_php(&inst, None, "5.6"), None);
        assert_eq!(php_port(9100, "7.4.33", 0), 9132);
        assert_eq!(php_port(9100, "8.4.1", 1), 9100 + 14 * 8 + 1);
        assert_ne!(php_port(9100, "8.3.0", 0), php_port(9100, "8.4.0", 0));
    }

    #[test]
    fn apache_plan_with_per_site_php_and_nginx_site() {
        let (d, layout, s) = setup("apache");
        std::fs::create_dir_all(layout.www.join("shop/public")).unwrap();
        std::fs::write(layout.www.join("shop/public/index.php"), "<?php").unwrap();
        std::fs::create_dir_all(layout.www.join("legacy")).unwrap();
        std::fs::create_dir_all(layout.www.join("fast")).unwrap();
        let mut store = SiteStore::default();
        store.sites.insert("legacy".into(), SiteOptions { php: "7.4".into(), ..Default::default() });
        store.sites.insert("fast".into(), SiteOptions { server: Some(WebServer::Nginx), ..Default::default() });
        store.save(&layout.sites_file()).unwrap();
        let plan = Plan::build(&layout, &s);
        assert_eq!(plan.pools.len(), 2);
        assert!(plan.needs_secondary());
        let conf = apache_main(&plan, false).unwrap();
        assert!(conf.contains("Listen 127.0.0.1:18080"));
        assert!(conf.contains("Listen [::1]:18080"));
        assert!(conf.contains("balancer://php84"));
        assert!(conf.contains("balancer://php74"));
        assert!(conf.contains(&format!("fcgi://127.0.0.1:{}", php_port(19100, "7.4.33", 1))));
        for line in conf.lines() {
            let parts: Vec<&str> = line.split('@').collect();
            for w in parts.windows(2) {
                assert!(!(w[1].len() > 1 && w[1].chars().all(|c| c.is_ascii_uppercase() || c == '_')), "placeholder left in: {line}");
            }
        }
        let legacy = plan.sites.iter().find(|x| x.site.name == "legacy").unwrap();
        assert!(apache_site(&plan, legacy, false).contains("proxy:balancer://php74"));
        let fast = plan.sites.iter().find(|x| x.site.name == "fast").unwrap();
        assert!(apache_site(&plan, fast, false).contains("ProxyPass / http://127.0.0.1:8089/"));
        let shop = plan.sites.iter().find(|x| x.site.name == "shop").unwrap();
        assert!(apache_site(&plan, shop, false).contains("/shop/public\""));
        let ng = nginx_site(&plan, fast, true);
        assert!(ng.contains("listen 127.0.0.1:8089;"));
        assert!(ng.contains("fastcgi_pass php84;"));

        let rep = write_configs(&plan, &Secrets::default());
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert!(apache_conf_path(&layout).exists());
        assert!(nginx_conf_path(&layout).exists());
        assert!(layout.etc().join("apache/sites/legacy.conf").exists());
        assert!(layout.etc().join("nginx/sites/fast.conf").exists());
        assert!(!layout.etc().join("nginx/sites/shop.conf").exists());
        let ini = std::fs::read_to_string(layout.etc().join("php/8.4.1/php.ini")).unwrap();
        assert!(ini.contains("extension=mbstring"));
        assert!(ini.contains("extension=curl"));
        assert!(!ini.contains("extension=tidy"));
        assert!(ini.contains("zend_extension = opcache"));
        assert!(ini.contains("smtp_port = 1025"));
        // A removed site loses its generated file.
        std::fs::remove_dir_all(layout.www.join("legacy")).unwrap();
        let plan = Plan::build(&layout, &s);
        write_configs(&plan, &Secrets::default());
        assert!(!layout.etc().join("apache/sites/legacy.conf").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nginx_primary_and_lan() {
        let (d, layout, mut s) = setup("nginx");
        s.web_server = WebServer::Nginx;
        s.lan_access = true;
        std::fs::create_dir_all(layout.www.join("blog")).unwrap();
        let plan = Plan::build(&layout, &s);
        assert!(!plan.needs_secondary());
        let conf = nginx_main(&plan, false).unwrap();
        assert!(conf.contains("listen 0.0.0.0:18080 default_server;"));
        assert!(conf.contains("upstream php84"));
        assert!(!conf.contains('@') || conf.contains("@localhost") || !conf.contains("@LOGS@"));
        let blog = &plan.sites[0];
        let site = nginx_site(&plan, blog, false);
        assert!(site.contains("server_name blog.localhost *.blog.localhost;"));
        let rep = write_configs(&plan, &Secrets::default());
        assert!(rep.errors.is_empty());
        assert!(!apache_conf_path(&layout).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn user_ini_values_and_xdebug_missing() {
        let (d, layout, s) = setup("ini");
        let plan = Plan::build(&layout, &s);
        let pool = &plan.pools[0];
        let mut o = PhpOptions::default();
        o.ini.insert("memory_limit".into(), "1G".into());
        o.ini.insert("bad\nkey".into(), "x".into());
        o.extensions.insert("mbstring".into(), false);
        o.xdebug = true;
        let ini = php_ini(&plan, pool, &o, "; base");
        assert!(ini.contains("memory_limit = 1G"));
        assert!(!ini.contains("memory_limit = 512M"));
        assert!(!ini.contains("bad"));
        assert!(!ini.contains("extension=mbstring"));
        assert!(!ini.contains("[xdebug]"), "no xdebug dll installed");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tool_configs() {
        let (d, layout, mut s) = setup("tools");
        let plan = Plan::build(&layout, &s);
        let c = phpmyadmin_config(&plan, "abc", "pa'ss");
        assert!(c.contains("'config'"));
        assert!(c.contains("pa\\'ss"));
        s.db_auto_login = false;
        let plan = Plan::build(&layout, &s);
        let c = phpmyadmin_config(&plan, "abc", "secret");
        assert!(c.contains("'cookie'"));
        assert!(!c.contains("['password']"));
        s.db_auto_login = true;
        let plan_auto = Plan::build(&layout, &s);
        let a = adminer_index(&plan_auto, Path::new("D:\\a\\adminer.php"), "pw", "pg'pw");
        assert!(a.contains("'db' => $db,"), "{a}");
        assert!(a.contains("preg_match('~^[A-Za-z0-9_$-]{1,63}$~', $_GET['db'])"), "{a}");
        assert!(a.contains("'password' => $pg ? 'pg\\'pw' : 'pw'"), "{a}");
        let m = mysql_ini(&plan, "mariadb", Path::new("D:\\x"), Path::new("D:\\data"));
        assert!(m.contains("port=3306") && m.contains("bind-address=127.0.0.1") && m.contains("skip-name-resolve"));
        let m = mysql_ini(&plan, "mysql", Path::new("D:\\x"), Path::new("D:\\data"));
        assert!(m.contains("mysqlx=OFF") && !m.contains("skip-name-resolve"));
        assert!(redis_conf(&plan).contains("bind 127.0.0.1"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn db_tools_answer_only_local_requests_for_local_host_names() {
        // DNS rebinding: a page on evil.example resolving to 127.0.0.1 is a
        // "local" client; the Host check keeps it away from the auto-login tools.
        let (d, layout, mut s) = setup("rebind");
        fake_install(&layout, "phpmyadmin", "5.2.2", &["index.php"]);
        fake_install(&layout, "adminer", "5.0.0", &["adminer.php"]);
        s.active.insert("phpmyadmin".into(), "5.2.2".into());
        s.active.insert("adminer".into(), "5.0.0".into());
        for lan in [false, true] {
            s.lan_access = lan;
            s.web_server = WebServer::Apache;
            let plan = Plan::build(&layout, &s);
            assert!(plan.phpmyadmin.is_some() && plan.adminer.is_some());
            let a = apache_main(&plan, false).unwrap();
            for tool in ["Alias /phpmyadmin", "Alias /adminer"] {
                let block = &a[a.find(tool).unwrap()..];
                let block = &block[..block.find("</Directory>").unwrap()];
                assert!(block.contains("Require local"), "{block}");
                assert!(block.contains("Require expr \"%{HTTP_HOST} =~ m#^(localhost|127\\.0\\.0\\.1|\\[::1\\])(:[0-9]+)?$#i\""), "{block}");
                assert!(block.contains("AllowOverride None"));
                assert!(!block.contains("Require all granted"));
            }
            // The secondary Apache (behind nginx) has no tools at all.
            let sec = apache_main(&plan, true).unwrap();
            assert!(!sec.contains("/phpmyadmin") && !sec.contains("/adminer"));

            s.web_server = WebServer::Nginx;
            let plan = Plan::build(&layout, &s);
            let n = nginx_main(&plan, false).unwrap();
            for tool in ["location ^~ /phpmyadmin/", "location ^~ /adminer/"] {
                let block = &n[n.find(tool).unwrap()..];
                let block = &block[..block.find("location = /").unwrap()];
                assert!(block.contains("allow 127.0.0.1; allow ::1; deny all;"));
                // Once for the folder, once inside the nested PHP location.
                assert_eq!(block.matches(NGINX_TOOLS_HOST_CHECK).count(), 2, "{block}");
            }
            let sec = nginx_main(&plan, true).unwrap();
            assert!(!sec.contains("/phpmyadmin") && !sec.contains("/adminer"));
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
