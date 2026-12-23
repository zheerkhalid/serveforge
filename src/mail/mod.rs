//! The local mail catcher: an SMTP server that keeps every mail it is given
//! (nothing is ever delivered), the folder they are kept in, and a web viewer.
//!
//! It runs as its own background process (`ServeForge.exe --run-mail ...`,
//! see [`run_daemon`]); the window reads the same folder through [`Store`].

pub mod parse;
pub mod smtp;
pub mod store;
pub mod web;

pub use parse::{AttachmentInfo, Detail, Summary};
pub use smtp::{is_running, send_mail, send_test_mail};
pub use store::Store;

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Running servers, started by [`spawn_servers`].
pub struct Handle {
    /// The ports actually bound (useful when 0 was asked for).
    pub smtp_port: u16,
    pub web_port: u16,
    pub store: Arc<Store>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Handle {
    /// The web viewer's address.
    pub fn web_url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.web_port)
    }

    /// Stops accepting connections and waits for the accept loops to end.
    /// Open SMTP sessions are told to close at their next command.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        // Wake both accept loops so that they notice the flag.
        for port in [self.smtp_port, self.web_port] {
            let _ = TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(500),
            );
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }

    /// Blocks until the servers stop (they normally never do).
    pub fn wait(mut self) {
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.threads.is_empty() {
            self.shutdown();
        }
    }
}

fn bind(port: u16, what: &str) -> Result<TcpListener, String> {
    TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).map_err(|e| {
        format!("The mail catcher cannot use port {port} for {what} on 127.0.0.1: {e}")
    })
}

/// Starts the SMTP server and the web viewer on 127.0.0.1, each on its own
/// thread. Port 0 picks a free port (see [`Handle::smtp_port`]). `keep` is how
/// many mails are kept (0 = no limit).
pub fn spawn_servers(
    dir: &Path,
    smtp_port: u16,
    web_port: u16,
    keep: u32,
) -> Result<Handle, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let smtp_listener = bind(smtp_port, "SMTP")?;
    let web_listener = bind(web_port, "the web viewer")?;
    let smtp_port = smtp_listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    let web_port = web_listener.local_addr().map_err(|e| e.to_string())?.port();

    let store = Arc::new(Store::new(dir));
    let stop = Arc::new(AtomicBool::new(false));
    // Trim a folder that grew while the catcher was not running.
    store.retain(keep as usize);

    let smtp_server = Arc::new(smtp::Server {
        store: store.clone(),
        keep: keep as usize,
        stop: stop.clone(),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let web_server = Arc::new(web::Server {
        store: store.clone(),
        port: web_port,
        stop: stop.clone(),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let t1 = std::thread::Builder::new()
        .name("smtp-accept".into())
        .spawn(move || smtp::serve(smtp_listener, smtp_server))
        .map_err(|e| e.to_string())?;
    let t2 = std::thread::Builder::new()
        .name("mail-web-accept".into())
        .spawn(move || web::serve(web_listener, web_server))
        .map_err(|e| e.to_string())?;
    Ok(Handle {
        smtp_port,
        web_port,
        store,
        stop,
        threads: vec![t1, t2],
    })
}

/// The `--run-mail` background process: serves until it is killed. Returns
/// a non-zero exit code (after a message on stderr) when it cannot start.
pub fn run_daemon(dir: &Path, smtp_port: u16, web_port: u16, keep: u32) -> i32 {
    match spawn_servers(dir, smtp_port, web_port, keep) {
        Ok(handle) => {
            eprintln!(
                "ServeForge mail catcher: SMTP on 127.0.0.1:{}, web viewer on {}",
                handle.smtp_port,
                handle.web_url()
            );
            handle.wait();
            0
        }
        Err(e) => {
            eprintln!("{e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn http(port: u16, method: &str, path: &str, host: &str, extra: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        let status = text[9..12].parse().unwrap();
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        (status, body)
    }

    /// A raw SMTP conversation: sends each line, returns every reply line.
    fn smtp_talk(port: u16, script: &[&str]) -> Vec<String> {
        let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut w = s.try_clone().unwrap();
        let mut r = std::io::BufReader::new(s);
        let mut replies = Vec::new();
        let read_reply = |r: &mut std::io::BufReader<TcpStream>, replies: &mut Vec<String>| loop {
            let mut l = String::new();
            if std::io::BufRead::read_line(r, &mut l).unwrap() == 0 {
                return;
            }
            let done = l.as_bytes().get(3) != Some(&b'-');
            replies.push(l.trim_end().to_string());
            if done {
                return;
            }
        };
        read_reply(&mut r, &mut replies);
        for line in script {
            w.write_all(format!("{line}\r\n").as_bytes()).unwrap();
            // DATA content lines get no reply until the final dot.
            if replies.last().is_some_and(|l| l.starts_with("354")) && *line != "." {
                continue;
            }
            read_reply(&mut r, &mut replies);
        }
        replies
    }

    #[test]
    fn error_answers_arrive_without_a_reset() {
        // A request the viewer refuses before reading it all (headers too
        // large) must still get its answer, not a connection reset.
        let tmp = store::tests::TempDir::new("mail-431");
        let h = spawn_servers(&tmp.0, 0, 0, 3).expect("servers start");
        for _ in 0..20 {
            let mut s = TcpStream::connect(("127.0.0.1", h.web_port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let big = "x".repeat(64 * 1024);
            let _ = write!(s, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Big: {big}\r\n\r\n", h.web_port);
            let mut out = Vec::new();
            s.read_to_end(&mut out).expect("the answer, not a reset");
            assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 431"));
        }
    }

    #[test]
    fn answers_to_a_client_that_sends_everything_at_once_arrive() {
        let tmp = store::tests::TempDir::new("mail-pipeline");
        let h = spawn_servers(&tmp.0, 0, 0, 3).expect("servers start");
        for _ in 0..40 {
            let mut s = TcpStream::connect(("127.0.0.1", h.smtp_port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            // More after QUIT: closing with something unread resets.
            s.write_all(b"EHLO t\r\nQUIT\r\n").unwrap();
            let _ = s.write_all(b"NOOP\r\n");
            let mut out = String::new();
            s.read_to_string(&mut out).expect("the answers, not a reset");
            assert!(out.contains("221 "), "{out}");
        }
    }

    #[test]
    fn end_to_end() {
        let tmp = store::tests::TempDir::new("mail-e2e");
        let h = spawn_servers(&tmp.0, 0, 0, 3).expect("servers start");
        assert_ne!(h.smtp_port, 0);
        assert!(is_running(h.smtp_port));

        send_test_mail(h.smtp_port).unwrap();
        send_mail(
            &format!("127.0.0.1:{}", h.smtp_port),
            "shop@example.test",
            &["someone@example.com", "hidden@example.com"],
            "From: Shop <shop@example.test>\r\nTo: someone@example.com\r\nSubject: Order 1042\r\n\r\n.leading dot\r\nbody\r\n"
                .as_bytes(),
        )
        .unwrap();
        let list = h.store.list();
        assert_eq!(list.len(), 2);
        let order = &list[0];
        assert_eq!(order.subject, "Order 1042");
        assert_eq!(order.envelope_to.len(), 2);
        let raw = String::from_utf8(h.store.raw(&order.id).unwrap()).unwrap();
        assert!(raw.starts_with("Received: from localhost"), "{raw}");
        assert!(raw.contains("\r\n.leading dot\r\n"));
        let test = h.store.get(&list[1].id).unwrap();
        assert!(test.html.is_some() && test.text.is_some());
        assert_eq!(test.attachments.len(), 1);

        // Raw protocol: AUTH, STARTTLS refused, garbage, BDAT, RSET.
        let r = smtp_talk(
            h.smtp_port,
            &[
                "EHLO test",
                "STARTTLS",
                "AUTH PLAIN AHVzZXIAcGFzcw==",
                "AUTH LOGIN",
                "dXNlcg==",
                "cGFzcw==",
                "\u{1}\u{2}garbage",
                "RCPT TO:<x@example.test>",
                "MAIL FROM:<>",
                "RCPT TO:<a@example.test>",
                "DATA",
                "Subject: via data",
                "",
                "..",
                ".",
                "VRFY someone",
                "NOOP",
                "QUIT",
            ],
        );
        let joined = r.join("\n");
        assert!(joined.contains("250-AUTH PLAIN LOGIN"), "{joined}");
        assert!(!joined.contains("STARTTLS\n") && !joined.contains("250-STARTTLS"));
        assert!(joined.contains("502"));
        assert_eq!(
            r.iter().filter(|l| l.starts_with("235")).count(),
            2,
            "{joined}"
        );
        assert!(joined.contains("500 5.5.2 Command not recognised"));
        assert!(joined.contains("503 5.5.1 MAIL first"));
        assert!(joined.contains("252"));
        assert!(r.last().unwrap().starts_with("221"));
        let via = h
            .store
            .list()
            .into_iter()
            .find(|s| s.subject == "via data")
            .unwrap();
        assert!(String::from_utf8(h.store.raw(&via.id).unwrap())
            .unwrap()
            .ends_with("\r\n\r\n.\r\n"));

        // BDAT (CHUNKING).
        {
            let mut s = TcpStream::connect(("127.0.0.1", h.smtp_port)).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let body = b"Subject: chunked\r\n\r\nhello\r\n";
            let mut msg =
                b"EHLO t\r\nMAIL FROM:<a@example.test>\r\nRCPT TO:<b@example.test>\r\n".to_vec();
            msg.extend_from_slice(format!("BDAT {} LAST\r\n", body.len()).as_bytes());
            msg.extend_from_slice(body);
            msg.extend_from_slice(b"QUIT\r\n");
            s.write_all(&msg).unwrap(); // Pipelined.
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            assert!(out.contains("queued as"), "{out}");
        }
        // Retention: keep = 3.
        let all = h.store.list();
        assert_eq!(all.len(), 3);
        assert!(all.iter().any(|s| s.subject == "chunked"));
        assert!(!all.iter().any(|s| s.subject == "Test mail from ServeForge"));

        // Web API.
        let host = format!("127.0.0.1:{}", h.web_port);
        let (st, body) = http(h.web_port, "GET", "/", &host, "");
        assert_eq!(st, 200);
        assert!(body.contains("<title>ServeForge mail</title>"));
        let (st, _) = http(
            h.web_port,
            "GET",
            "/api/messages",
            &format!("attacker.example:{}", h.web_port),
            "",
        );
        assert_eq!(st, 403);
        let (st, body) = http(h.web_port, "GET", "/api/messages?q=order", &host, "");
        assert_eq!(st, 200);
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["total"], 3);
        let id = v["messages"][0]["id"].as_str().unwrap().to_string();
        let (st, body) = http(h.web_port, "GET", &format!("/api/messages/{id}"), &host, "");
        assert_eq!(st, 200);
        assert!(body.contains("Order 1042"));
        let (st, body) = http(
            h.web_port,
            "GET",
            &format!("/api/messages/{id}/raw"),
            &host,
            "",
        );
        assert_eq!(st, 200);
        assert!(body.contains("Subject: Order 1042"));
        let (st, _) = http(
            h.web_port,
            "DELETE",
            &format!("/api/messages/{id}"),
            &host,
            "",
        );
        assert_eq!(st, 403);
        let (st, _) = http(
            h.web_port,
            "DELETE",
            &format!("/api/messages/{id}"),
            &host,
            "X-Requested-With: test\r\n",
        );
        assert_eq!(st, 200);
        assert_eq!(h.store.list().len(), 2);
        let (st, body) = http(
            h.web_port,
            "DELETE",
            "/api/messages",
            &host,
            "X-Requested-With: test\r\n",
        );
        assert_eq!(st, 200, "{body}");
        assert!(h.store.list().is_empty());

        let smtp_port = h.smtp_port;
        h.stop();
        assert!(!is_running(smtp_port));
    }

    #[test]
    fn port_in_use_is_reported() {
        let tmp = store::tests::TempDir::new("mail-busy");
        let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = blocker.local_addr().unwrap().port();
        let err = spawn_servers(&tmp.0, port, 0, 10).err().unwrap();
        assert!(err.contains(&port.to_string()));
        assert_eq!(run_daemon(&tmp.0, 0, port, 10), 2);
    }
}
