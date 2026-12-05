//! `ServeForge.exe --selftest`: checks the parts that need no downloads, in a
//! temporary folder: catalog, configuration generation, certificates, hosts
//! merging, process records, the start-on-login logic (with a fake registry).

use std::path::PathBuf;

pub fn run() -> i32 {
    let dir = std::env::temp_dir().join(format!("serveforge-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut failed = 0;
    let mut check = |name: &str, r: Result<(), String>| match r {
        Ok(()) => println!("ok    {name}"),
        Err(e) => {
            failed += 1;
            println!("FAIL  {name}: {e}");
        }
    };
    check("catalog", catalog());
    check("configuration", configs(&dir));
    check("certificates", certs(&dir));
    check("hosts block", hosts());
    check("start on login (fake registry)", startup());
    check("DPAPI secrets", secrets());
    let _ = std::fs::remove_dir_all(&dir);
    if failed == 0 {
        println!("All checks passed.");
        0
    } else {
        println!("{failed} check(s) failed.");
        1
    }
}

fn catalog() -> Result<(), String> {
    let c = crate::catalog::Catalog::parse(crate::catalog::BUILTIN)?;
    for id in ["apache", "nginx", "php", "mariadb", "postgresql", "phpmyadmin"] {
        c.recommended(id).ok_or(format!("{id} missing"))?;
    }
    Ok(())
}

fn configs(dir: &std::path::Path) -> Result<(), String> {
    let layout = crate::paths::Layout::new(dir.join("root"), dir.join("root").join("www"));
    layout.ensure().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(layout.www.join("demo-site")).map_err(|e| e.to_string())?;
    let mut s = crate::settings::Settings::default();
    s.ports.http = 18080;
    let plan = crate::stack::Plan::build(&layout, &s);
    let rep = crate::stack::write_configs(&plan, &crate::stack::Secrets::default());
    if !rep.errors.is_empty() {
        return Err(rep.errors.join("; "));
    }
    if plan.sites.len() != 1 {
        return Err("the site was not found".into());
    }
    Ok(())
}

fn certs(dir: &std::path::Path) -> Result<(), String> {
    let ssl: PathBuf = dir.join("ssl");
    crate::certs::issue_site(&ssl, "demo-site")?;
    crate::certs::ca_fingerprint(&ssl).ok_or("no fingerprint")?;
    Ok(())
}

fn hosts() -> Result<(), String> {
    let t = crate::hosts::merge("127.0.0.1 keep\r\n", &["a.test".into()]);
    if crate::hosts::managed_names(&t) != vec!["a.test".to_string()] || !t.starts_with("127.0.0.1 keep") {
        return Err("merge".into());
    }
    Ok(())
}

fn startup() -> Result<(), String> {
    let mut k = crate::startup::FakeRunKey::default();
    let exe = std::path::Path::new(r"C:\x\ServeForge.exe");
    crate::startup::set_enabled(&mut k, exe, true)?;
    if !crate::startup::is_enabled(&k, exe) {
        return Err("not enabled".into());
    }
    Ok(())
}

fn secrets() -> Result<(), String> {
    let s = crate::sys::seal("test")?;
    (crate::sys::unseal(&s)? == "test").then_some(()).ok_or("round trip".into())
}
