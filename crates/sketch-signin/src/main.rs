//! `sketch-signin <provider>`: signs in to a cloud drive for rclone.
//!
//! It runs `rclone authorize`, which waits for the provider's answer on a
//! local callback, and shows the provider's own sign-in page in a WebKit
//! window that can reach only the provider's domains and that callback. The
//! window has a temporary profile: no cookies or cache outlive it. The text
//! rclone prints, with the token, goes to standard output.
//!
//! Providers: `google-drive`, `onedrive`, `dropbox`.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use webkit6::prelude::*;
use webkit6::{
    NavigationPolicyDecision, NetworkSession, PolicyDecisionType, UserContentFilterStore, WebView,
    glib, gtk,
};

/// rclone's local callback for the provider's answer.
const CALLBACK: [&str; 2] = ["http://127.0.0.1:53682/", "http://localhost:53682/"];

struct Provider {
    /// rclone backend name.
    backend: &'static str,
    title: &'static str,
    /// The provider's sign-in domains, with their subdomains.
    domains: &'static [&'static str],
    /// Options for `rclone authorize`, base64 JSON.
    options: Option<&'static str>,
}

fn provider(name: &str) -> Option<Provider> {
    Some(match name {
        "google-drive" => Provider {
            backend: "drive",
            title: "Google Drive",
            domains: &[
                "google.com",
                "gstatic.com",
                "googleapis.com",
                "googleusercontent.com",
            ],
            // {"scope":"drive.file"}: only the files rclone makes.
            options: Some("eyJzY29wZSI6ImRyaXZlLmZpbGUifQ=="),
        },
        "onedrive" => Provider {
            backend: "onedrive",
            title: "OneDrive",
            domains: &[
                "microsoftonline.com",
                "live.com",
                "microsoft.com",
                "msauth.net",
                "msftauth.net",
                "msocdn.com",
            ],
            options: None,
        },
        "dropbox" => Provider {
            backend: "dropbox",
            title: "Dropbox",
            domains: &["dropbox.com", "dropboxstatic.com"],
            options: None,
        },
        _ => return None,
    })
}

/// Whether the window may open `uri`.
fn allowed(uri: &str, domains: &[&str]) -> bool {
    if CALLBACK.iter().any(|c| uri.starts_with(c)) || uri == "about:blank" {
        return true;
    }
    let Some(rest) = uri.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(h, port)| {
            if port.bytes().all(|c| c.is_ascii_digit()) {
                h
            } else {
                authority
            }
        })
        .to_ascii_lowercase();
    domains
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// A WebKit content blocker that blocks every load except the provider's
/// domains, the callback, and data the page makes itself.
fn filter_json(domains: &[&str]) -> String {
    let mut rules = vec![serde_json::json!({
        "trigger": { "url-filter": ".*" },
        "action": { "type": "block" }
    })];
    let mut allow = |pattern: String| {
        rules.push(serde_json::json!({
            "trigger": { "url-filter": pattern },
            "action": { "type": "ignore-previous-rules" }
        }));
    };
    for d in domains {
        let d = d.replace('.', "\\.");
        allow(format!("^https://{d}[:/]"));
        allow(format!("^https://[a-z0-9.-]*\\.{d}[:/]"));
    }
    for c in CALLBACK {
        allow(format!("^{}", c.replace('.', "\\.")));
    }
    for scheme in ["data:", "blob:", "about:blank"] {
        allow(format!("^{scheme}"));
    }
    serde_json::Value::Array(rules).to_string()
}

/// The callback address in a line rclone prints.
fn auth_url(line: &str) -> Option<String> {
    line.split_whitespace()
        .find(|w| CALLBACK.iter().any(|c| w.starts_with(c)) && w.contains("/auth"))
        .map(str::to_owned)
}

enum Msg {
    Url(String),
    Done(Result<String, String>),
}

fn start_rclone(p: &Provider, tx: mpsc::Sender<Msg>) -> Result<Child, String> {
    let mut cmd = Command::new("rclone");
    cmd.arg("authorize").arg(p.backend);
    if let Some(o) = p.options {
        cmd.arg(o);
    }
    let mut child = cmd
        .arg("--auth-no-open-browser")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("rclone: {e}"))?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err("rclone: no output pipes".into());
    };
    // rclone prints the link on stderr and the token on stdout.
    let txe = tx.clone();
    std::thread::spawn(move || {
        let mut last = String::new();
        for line in BufReader::new(err).lines().map_while(Result::ok) {
            if let Some(u) = auth_url(&line) {
                let _ = txe.send(Msg::Url(u));
            } else if !line.trim().is_empty() {
                last = line;
            }
        }
        let _ = txe.send(Msg::Done(Err(last)));
    });
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = BufReader::new(out).read_to_string(&mut text);
        let _ = tx.send(Msg::Done(Ok(text)));
    });
    Ok(child)
}

struct State {
    child: Option<Child>,
    url: Option<String>,
    filtered: bool,
    token: Option<String>,
    error: Option<String>,
}

fn scratch() -> Result<PathBuf, String> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!("sketch-signin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

fn run(p: &'static Provider) -> Result<String, String> {
    gtk::init().map_err(|e| format!("no display: {e}"))?;
    let dir = scratch()?;
    let main = glib::MainLoop::new(None, false);
    let (tx, rx) = mpsc::channel();
    let state = Rc::new(RefCell::new(State {
        child: Some(start_rclone(p, tx)?),
        url: None,
        filtered: false,
        token: None,
        error: None,
    }));

    let session = NetworkSession::new_ephemeral();
    session.connect_download_started(|_, d| d.cancel());
    let view = WebView::builder().network_session(&session).build();
    view.connect_decide_policy(move |_, decision, kind| {
        let open = match kind {
            PolicyDecisionType::NavigationAction => decision
                .downcast_ref::<NavigationPolicyDecision>()
                .and_then(|d| d.navigation_action())
                .and_then(|a| a.request())
                .and_then(|r| r.uri())
                .is_some_and(|u| allowed(&u, p.domains)),
            // New windows never open; responses were already filtered.
            PolicyDecisionType::NewWindowAction => false,
            _ => return false,
        };
        if !open {
            decision.ignore();
        }
        !open
    });

    let window = gtk::Window::builder()
        .title(format!("Sign in to {} · Sketch", p.title))
        .default_width(520)
        .default_height(720)
        .child(&view)
        .build();
    {
        let (main, state) = (main.clone(), state.clone());
        window.connect_close_request(move |_| {
            let mut s = state.borrow_mut();
            if s.token.is_none() && s.error.is_none() {
                s.error = Some("sign-in closed".into());
            }
            main.quit();
            glib::Propagation::Proceed
        });
    }

    let load = {
        let (view, state) = (view.clone(), state.clone());
        move || {
            let s = state.borrow();
            if let (true, Some(u)) = (s.filtered, &s.url) {
                view.load_uri(u);
            }
        }
    };
    let load = Rc::new(load);

    let store = UserContentFilterStore::new(&dir.to_string_lossy());
    let rules = glib::Bytes::from_owned(filter_json(p.domains).into_bytes());
    {
        let (view, state, main, load) = (view.clone(), state.clone(), main.clone(), load.clone());
        store.save(
            "sketch-signin",
            &rules,
            None::<&gtk::gio::Cancellable>,
            move |r| match r {
                Ok(filter) => {
                    if let Some(m) = view.user_content_manager() {
                        m.add_filter(&filter);
                        state.borrow_mut().filtered = true;
                        load();
                    } else {
                        state.borrow_mut().error = Some("no content manager".into());
                        main.quit();
                    }
                }
                Err(e) => {
                    state.borrow_mut().error = Some(format!("page filter: {e}"));
                    main.quit();
                }
            },
        );
    }

    {
        let (state, main, window) = (state.clone(), main.clone(), window.clone());
        glib::timeout_add_local(Duration::from_millis(100), move || {
            while let Ok(m) = rx.try_recv() {
                let mut s = state.borrow_mut();
                match m {
                    Msg::Url(u) => {
                        s.url = Some(u);
                        drop(s);
                        load();
                    }
                    Msg::Done(Ok(text)) if text.contains("--->") => {
                        s.token = Some(text);
                        drop(s);
                        window.close();
                        main.quit();
                        return glib::ControlFlow::Break;
                    }
                    Msg::Done(Ok(_)) => {}
                    Msg::Done(Err(e)) => {
                        // stderr ended: rclone is done; stdout may follow.
                        if s.token.is_none() {
                            s.error.get_or_insert(if e.is_empty() {
                                "rclone stopped".into()
                            } else {
                                e
                            });
                        }
                    }
                }
            }
            let finished = state
                .borrow_mut()
                .child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
            if finished && state.borrow().error.is_some() {
                window.close();
                main.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    window.present();
    main.run();

    let mut s = state.borrow_mut();
    if let Some(mut c) = s.child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_dir_all(&dir);
    match (s.token.take(), s.error.take()) {
        (Some(t), _) => Ok(t),
        (None, e) => Err(e.unwrap_or_else(|| "sign-in closed".into())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let p = match args.as_slice() {
        [name] => provider(name),
        _ => None,
    };
    let Some(p) = p else {
        eprintln!("usage: sketch-signin google-drive|onedrive|dropbox");
        return ExitCode::from(2);
    };
    // The window callbacks need the provider for the whole run.
    let p: &'static Provider = Box::leak(Box::new(p));
    match run(p) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: &[&str] = &["google.com", "gstatic.com"];

    #[test]
    fn opens_only_the_provider_and_the_callback() {
        for ok in [
            "https://accounts.google.com/o/oauth2/auth?x=1",
            "https://google.com/",
            "https://ssl.gstatic.com:443/a.js",
            "http://127.0.0.1:53682/auth?state=abc",
            "about:blank",
        ] {
            assert!(allowed(ok, G), "{ok}");
        }
        for bad in [
            "http://accounts.google.com/",
            "https://google.com.example.org/",
            "https://evilgoogle.com/",
            "https://accounts.google.com@example.org/",
            "https://example.org/?u=https://google.com/",
            "http://127.0.0.1:8080/",
            "file:///etc/passwd",
            "data:text/html,x",
        ] {
            assert!(!allowed(bad, G), "{bad}");
        }
    }

    #[test]
    fn finds_the_link_and_builds_the_filter() {
        let line = "NOTICE: go to the following link: http://127.0.0.1:53682/auth?state=Xy";
        assert_eq!(
            auth_url(line).as_deref(),
            Some("http://127.0.0.1:53682/auth?state=Xy")
        );
        assert_eq!(auth_url("NOTICE: Waiting for code..."), None);
        let f = filter_json(&["google.com"]);
        assert!(f.starts_with(r#"[{"action":{"type":"block"}"#) || f.contains(r#""type":"block""#));
        assert!(f.contains(r#"^https://[a-z0-9.-]*\\.google\\.com[:/]"#));
        assert!(!f.contains('|'), "WebKit filters have no alternation");
        for p in ["google-drive", "onedrive", "dropbox"] {
            assert!(provider(p).is_some());
        }
        assert!(provider("box").is_none());
    }
}
