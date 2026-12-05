//! Plain facts for the PHP page: what each common extension does, which
//! catalog Xdebug build fits a PHP version, and checks on php.ini entries.

use crate::catalog::{major_minor, Catalog};

/// A one-line plain description of a PHP extension, when it is a common one.
pub fn extension_description(name: &str) -> Option<&'static str> {
    Some(match name {
        "bz2" => "Read and write .bz2 compressed files.",
        "com_dotnet" => "Talk to Windows COM objects and .NET.",
        "curl" => "Make HTTP requests to APIs and other sites.",
        "dba" => "Simple key-value database files.",
        "dl_test" => "A test extension for PHP's own developers.",
        "enchant" => "Spell checking.",
        "exif" => "Read photo metadata (camera, date, orientation).",
        "ffi" => "Call functions in native DLLs from PHP.",
        "fileinfo" => "Detect a file's real type from its content.",
        "ftp" => "Connect to FTP servers.",
        "gd" => "Create and resize images (thumbnails, captchas).",
        "gettext" => "Translations with .po / .mo files.",
        "gmp" => "Arithmetic on very large numbers.",
        "imap" => "Read mail boxes over IMAP and POP3.",
        "intl" => "Languages, dates, numbers and sorting for every locale.",
        "ldap" => "Sign in against LDAP and Active Directory.",
        "mbstring" => "Handle UTF-8 and other multi-byte text correctly.",
        "mysqli" => "Connect to MariaDB and MySQL (mysqli API).",
        "oci8_12c" | "oci8_19" | "oci8_21" | "oci8_23" => "Connect to Oracle databases (needs Oracle's client).",
        "odbc" => "Connect to databases through ODBC drivers.",
        "openssl" => "Encryption, certificates and HTTPS connections.",
        "pdo_firebird" => "Connect to Firebird databases with PDO.",
        "pdo_mysql" => "Connect to MariaDB and MySQL with PDO (Laravel, Symfony…).",
        "pdo_oci" => "Connect to Oracle databases with PDO.",
        "pdo_odbc" => "Connect to ODBC data sources with PDO.",
        "pdo_pgsql" => "Connect to PostgreSQL with PDO.",
        "pdo_sqlite" => "Use SQLite database files with PDO.",
        "pgsql" => "Connect to PostgreSQL (pg_* functions).",
        "shmop" => "Shared memory between processes.",
        "snmp" => "Query network devices over SNMP.",
        "soap" => "Call and offer SOAP web services.",
        "sockets" => "Low-level network sockets.",
        "sodium" => "Modern, safe encryption (libsodium).",
        "sqlite3" => "Use SQLite database files.",
        "sysvshm" => "System V shared memory.",
        "tidy" => "Clean up and repair HTML.",
        "xsl" => "Transform XML with XSLT style sheets.",
        "zend_test" => "A test extension for PHP's own developers.",
        "zip" => "Read and write .zip archives.",
        _ => return None,
    })
}

/// The catalog's Xdebug version made for a PHP version ("8.4.28" -> "3.5.3-php8.4").
///
/// Versions are named `<xdebug>-php<major.minor>`; the notes ("For PHP 8.4 …")
/// are read as well, for catalogs that name them differently.
pub fn xdebug_for(catalog: &Catalog, php_version: &str) -> Option<String> {
    let mm = major_minor(php_version);
    let comp = catalog.get("xdebug")?;
    let suffix = format!("-php{mm}");
    let note = format!("PHP {mm} ");
    let mut fits: Vec<&crate::catalog::Version> = comp
        .versions
        .iter()
        .filter(|v| v.version.ends_with(&suffix) || format!("{} ", v.notes).contains(&note))
        .collect();
    fits.sort_by(|a, b| crate::catalog::cmp_versions(&b.version, &a.version));
    fits.first().map(|v| v.version.clone())
}

/// What is wrong with a php.ini line the user added, if anything.
pub fn ini_problem(key: &str, value: &str) -> Option<&'static str> {
    let k = key.trim();
    if k.is_empty() {
        return if value.trim().is_empty() { None } else { Some("Give the setting a name.") };
    }
    if k.contains(['=', '\n', '\r', ';', '[', ']']) || k.contains(char::is_whitespace) {
        return Some("Names have no spaces, =, ; or brackets.");
    }
    if value.contains(['\n', '\r']) {
        return Some("Values fit on one line.");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_cover_the_defaults() {
        for e in crate::stack::DEFAULT_EXTENSIONS {
            assert!(extension_description(e).is_some(), "{e} has a description");
        }
        assert_eq!(extension_description("nothing-like-this"), None);
    }

    #[test]
    fn xdebug_matches_php() {
        let c = Catalog::builtin();
        assert_eq!(xdebug_for(&c, "8.4.28").as_deref(), Some("3.5.3-php8.4"));
        assert_eq!(xdebug_for(&c, "7.4.33").as_deref(), Some("3.1.6-php7.4"));
        assert_eq!(xdebug_for(&c, "8.6.0"), None);
        // "8.1" must not match "PHP 8.10" and the like.
        assert_eq!(xdebug_for(&c, "8.1.0"), None);
    }

    #[test]
    fn ini_lines() {
        assert_eq!(ini_problem("", ""), None);
        assert!(ini_problem("", "1").is_some());
        assert!(ini_problem("a b", "1").is_some());
        assert!(ini_problem("a=b", "1").is_some());
        assert!(ini_problem("realpath_cache_size", "4096K\n").is_some());
        assert_eq!(ini_problem("realpath_cache_size", "4096K"), None);
    }
}
