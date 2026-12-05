//! Which setting a port comes from, how ports move when a setting changes,
//! and the checks the Ports settings run before they are saved. Used by the
//! Services page ("Use port N instead") and by the Settings page.

use crate::settings::Ports;

/// One field of [`Ports`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortField {
    Http,
    Https,
    HttpInternal,
    Mysql,
    Postgres,
    Redis,
    Smtp,
    MailWeb,
    PhpBase,
    ShareBase,
    FtpServer,
}

/// Every field, in the order the Settings page shows them.
pub const ALL: [PortField; 11] = [
    PortField::Http,
    PortField::Https,
    PortField::HttpInternal,
    PortField::PhpBase,
    PortField::Mysql,
    PortField::Postgres,
    PortField::Redis,
    PortField::Smtp,
    PortField::MailWeb,
    PortField::FtpServer,
    PortField::ShareBase,
];

/// PHP pools use 41 version slots of 8 workers above the base (see `stack::php_port`).
pub const PHP_SPAN: u16 = 41 * 8;

/// The lowest port we recommend; 80 and 443 are the exceptions.
pub const RECOMMENDED_MIN: u16 = 1024;

impl PortField {
    pub fn get(self, p: &Ports) -> u16 {
        match self {
            PortField::Http => p.http,
            PortField::Https => p.https,
            PortField::HttpInternal => p.http_internal,
            PortField::Mysql => p.mysql,
            PortField::Postgres => p.postgres,
            PortField::Redis => p.redis,
            PortField::Smtp => p.smtp,
            PortField::MailWeb => p.mail_web,
            PortField::PhpBase => p.php_base,
            PortField::ShareBase => p.share_base,
            PortField::FtpServer => p.ftp_server,
        }
    }

    pub fn set(self, p: &mut Ports, v: u16) {
        let slot = match self {
            PortField::Http => &mut p.http,
            PortField::Https => &mut p.https,
            PortField::HttpInternal => &mut p.http_internal,
            PortField::Mysql => &mut p.mysql,
            PortField::Postgres => &mut p.postgres,
            PortField::Redis => &mut p.redis,
            PortField::Smtp => &mut p.smtp,
            PortField::MailWeb => &mut p.mail_web,
            PortField::PhpBase => &mut p.php_base,
            PortField::ShareBase => &mut p.share_base,
            PortField::FtpServer => &mut p.ftp_server,
        };
        *slot = v;
    }

    /// Short name for lists.
    pub fn label(self) -> &'static str {
        match self {
            PortField::Http => "Web (HTTP)",
            PortField::Https => "Web (HTTPS)",
            PortField::HttpInternal => "Second web server",
            PortField::Mysql => "MariaDB",
            PortField::Postgres => "PostgreSQL",
            PortField::Redis => "Redis",
            PortField::Smtp => "Mail (SMTP)",
            PortField::MailWeb => "Mail viewer",
            PortField::PhpBase => "PHP (first port)",
            PortField::ShareBase => "Shared sites (first port)",
            PortField::FtpServer => "FTP server",
        }
    }

    /// One plain sentence about what uses the port.
    pub fn help(self) -> &'static str {
        match self {
            PortField::Http => "Where your sites answer. 80 means no port in the address.",
            PortField::Https => "HTTPS sites. 443 means no port in the address.",
            PortField::HttpInternal => "For sites on the other web server. This PC only.",
            PortField::Mysql => "MySQL, when installed, uses the next port up.",
            PortField::Postgres => "PostgreSQL connections.",
            PortField::Redis => "Redis connections.",
            PortField::Smtp => "Where your sites send mail to be caught.",
            PortField::MailWeb => "The caught mail in a browser.",
            PortField::PhpBase => "Each PHP version takes a few ports from here up.",
            PortField::ShareBase => "Sites shared on the network get ports from here up.",
            PortField::FtpServer => "The built-in FTP server.",
        }
    }

    /// The ports a field stands for: most stand for one port, MariaDB for
    /// two (MySQL uses the next one), PHP for a whole block.
    pub fn span(self) -> u16 {
        match self {
            PortField::Mysql => 2,
            PortField::PhpBase => PHP_SPAN,
            _ => 1,
        }
    }

    /// A good first port to try when this one is busy.
    pub fn suggest_from(self, current: u16) -> u16 {
        match (self, current) {
            (PortField::Http, 80) => 8080,
            (PortField::Https, 443) => 8443,
            (PortField::PhpBase, c) => c.saturating_add(PHP_SPAN),
            (_, c) => c.saturating_add(1),
        }
    }
}

/// The settings field a service's port comes from, and how far above the
/// field's value it lies. `None` when the port is not set in the settings
/// (a site shared on the network has its own port).
pub fn field_for(ports: &Ports, service_id: &str, port: u16) -> Option<(PortField, u16)> {
    let candidates: &[PortField] = match service_id {
        "apache" | "nginx" => &[PortField::Http, PortField::Https, PortField::HttpInternal],
        "mariadb" | "mysql" => &[PortField::Mysql],
        "postgres" => &[PortField::Postgres],
        "redis" => &[PortField::Redis],
        "mail" => &[PortField::Smtp, PortField::MailWeb],
        id if id.starts_with("php-") => &[PortField::PhpBase],
        _ => &[],
    };
    for f in candidates {
        let base = f.get(ports);
        let offset = match f {
            PortField::Mysql if service_id == "mysql" => 1,
            PortField::PhpBase => {
                if port >= base && port - base < PHP_SPAN {
                    return Some((*f, port - base));
                }
                continue;
            }
            _ => 0,
        };
        if base.checked_add(offset) == Some(port) {
            return Some((*f, offset));
        }
    }
    None
}

/// The ports a service would use with `new` instead of `old`.
pub fn ports_after(service_id: &str, current: &[u16], old: &Ports, new: &Ports) -> Vec<u16> {
    current
        .iter()
        .map(|&p| match field_for(old, service_id, p) {
            Some((f, off)) => f.get(new).saturating_add(off),
            None => p,
        })
        .collect()
}

/// What is wrong with a draft value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Issue {
    /// Not a number from 1 to 65535.
    Invalid,
    /// Overlaps another field.
    Clash(PortField),
    /// Works, but below the recommended range.
    Low,
}

impl Issue {
    pub fn is_error(&self) -> bool {
        !matches!(self, Issue::Low)
    }

    pub fn text(&self) -> String {
        match self {
            Issue::Invalid => "Enter a number from 1 to 65535.".into(),
            Issue::Clash(f) => format!("Overlaps {}.", f.label()),
            Issue::Low => format!("Works, but {RECOMMENDED_MIN}–65535 is safer from clashes."),
        }
    }
}

/// Parses a draft port: digits only, 1-65535.
pub fn parse(text: &str) -> Option<u16> {
    let t = text.trim();
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) || t.len() > 5 {
        return None;
    }
    t.parse::<u32>().ok().filter(|v| (1..=65535).contains(v)).map(|v| v as u16)
}

fn overlap(a: (u16, u16), b: (u16, u16)) -> bool {
    let (a0, a1) = (a.0 as u32, a.0 as u32 + a.1 as u32);
    let (b0, b1) = (b.0 as u32, b.0 as u32 + b.1 as u32);
    a0 < b1 && b0 < a1
}

/// Checks every draft (in the order of [`ALL`]) against the others.
pub fn validate(drafts: &[(PortField, Option<u16>)]) -> Vec<(PortField, Issue)> {
    let mut out = Vec::new();
    for (i, (f, v)) in drafts.iter().enumerate() {
        let Some(v) = v else {
            out.push((*f, Issue::Invalid));
            continue;
        };
        let clash = drafts.iter().enumerate().find(|(j, (g, w))| {
            *j != i && w.is_some_and(|w| overlap((*v, f.span()), (w, g.span())))
        });
        if let Some((_, (g, _))) = clash {
            out.push((*f, Issue::Clash(*g)));
        } else if *v < RECOMMENDED_MIN && *v != 80 && *v != 443 {
            out.push((*f, Issue::Low));
        } else if f.span() > 1 && (*v as u32 + f.span() as u32) > 65536 {
            out.push((*f, Issue::Invalid));
        }
    }
    out
}

/// Ports with consecutive runs shortened: `80, 443`, `9180–9183`.
pub fn fmt_ports(ports: &[u16]) -> String {
    let mut v: Vec<u16> = ports.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let mut j = i;
        while j + 1 < v.len() && v[j + 1] == v[j] + 1 {
            j += 1;
        }
        if j - i >= 2 {
            parts.push(format!("{}–{}", v[i], v[j]));
        } else {
            for k in &v[i..=j] {
                parts.push(k.to_string());
            }
        }
        i = j + 1;
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_map_back_to_their_setting() {
        let p = Ports::default();
        assert_eq!(field_for(&p, "apache", 80), Some((PortField::Http, 0)));
        assert_eq!(field_for(&p, "nginx", 443), Some((PortField::Https, 0)));
        assert_eq!(field_for(&p, "nginx", 8089), Some((PortField::HttpInternal, 0)));
        assert_eq!(field_for(&p, "mariadb", 3306), Some((PortField::Mysql, 0)));
        assert_eq!(field_for(&p, "mysql", 3307), Some((PortField::Mysql, 1)));
        assert_eq!(field_for(&p, "mysql", 3306), None);
        assert_eq!(field_for(&p, "postgres", 5432), Some((PortField::Postgres, 0)));
        assert_eq!(field_for(&p, "redis", 6379), Some((PortField::Redis, 0)));
        assert_eq!(field_for(&p, "mail", 1025), Some((PortField::Smtp, 0)));
        assert_eq!(field_for(&p, "mail", 8025), Some((PortField::MailWeb, 0)));
        let php = crate::stack::php_port(p.php_base, "8.4.1", 2);
        assert_eq!(field_for(&p, "php-8.4", php), Some((PortField::PhpBase, php - p.php_base)));
        // A shared site's own port is not a setting.
        assert_eq!(field_for(&p, "apache", 8101), None);
        assert_eq!(field_for(&p, "unknown", 80), None);
    }

    #[test]
    fn set_and_get_round_trip() {
        let mut p = Ports::default();
        for (i, f) in ALL.iter().enumerate() {
            f.set(&mut p, 20000 + i as u16);
        }
        for (i, f) in ALL.iter().enumerate() {
            assert_eq!(f.get(&p), 20000 + i as u16);
        }
    }

    #[test]
    fn moving_a_setting_moves_the_service_ports() {
        let old = Ports::default();
        let mut new = old.clone();
        new.http = 8080;
        assert_eq!(ports_after("apache", &[80, 443, 8101], &old, &new), vec![8080, 443, 8101]);
        new.mysql = 3310;
        assert_eq!(ports_after("mysql", &[3307], &old, &new), vec![3311]);
        new.php_base = 19100;
        let w = crate::stack::php_port(old.php_base, "8.3.2", 1);
        assert_eq!(
            ports_after("php-8.3", &[w], &old, &new),
            vec![crate::stack::php_port(19100, "8.3.2", 1)]
        );
    }

    #[test]
    fn suggestions_start_at_familiar_ports() {
        assert_eq!(PortField::Http.suggest_from(80), 8080);
        assert_eq!(PortField::Https.suggest_from(443), 8443);
        assert_eq!(PortField::Redis.suggest_from(6379), 6380);
        assert_eq!(PortField::Http.suggest_from(8080), 8081);
        assert_eq!(PortField::PhpBase.suggest_from(9100), 9428);
    }

    #[test]
    fn drafts_are_checked() {
        assert_eq!(parse(" 8080 "), Some(8080));
        assert_eq!(parse("0"), None);
        assert_eq!(parse("65536"), None);
        assert_eq!(parse("80a"), None);
        assert_eq!(parse("-1"), None);
        assert_eq!(parse(""), None);

        let defaults: Vec<(PortField, Option<u16>)> =
            ALL.iter().map(|f| (*f, Some(f.get(&Ports::default())))).collect();
        assert!(validate(&defaults).is_empty(), "{:?}", validate(&defaults));

        let mut d = defaults.clone();
        d[0].1 = Some(3307); // HTTP on MySQL's port
        let issues = validate(&d);
        assert!(issues.contains(&(PortField::Http, Issue::Clash(PortField::Mysql))));
        assert!(issues.contains(&(PortField::Mysql, Issue::Clash(PortField::Http))));

        let mut d = defaults.clone();
        d[2].1 = Some(9150); // inside the PHP block
        assert!(validate(&d).contains(&(PortField::HttpInternal, Issue::Clash(PortField::PhpBase))));

        let mut d = defaults.clone();
        d[7].1 = Some(25);
        assert_eq!(validate(&d), vec![(PortField::Smtp, Issue::Low)]);
        assert!(!Issue::Low.is_error());

        let mut d = defaults;
        d[5].1 = None;
        assert_eq!(validate(&d), vec![(PortField::Postgres, Issue::Invalid)]);
    }

    #[test]
    fn port_lists_are_short() {
        assert_eq!(fmt_ports(&[443, 80]), "80, 443");
        assert_eq!(fmt_ports(&[9180, 9181, 9182, 9183]), "9180–9183");
        assert_eq!(fmt_ports(&[1, 2, 5]), "1, 2, 5");
        assert_eq!(fmt_ports(&[]), "");
    }
}
