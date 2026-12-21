/*! OAuth sign-in for scripts: `oauth.connect` runs the provider's sign-in (PKCE, redirect caught on a
127.0.0.1 port), keeps the tokens in the Keychain (service `a.system`, account = provider) and renews them.
A script reads its access token with `ab::secret(provider)`, and only if it ran a sign-in itself. Tokens
never reach settings, state, data, logs or inspect.json. Threat notes: design.md §OAuth. */

mod flow;

use abox_ext::{wake, AppExt, Caller, Host};
use flow::{Callback, Grant, Provider};
use gpui_kit::*;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const SERVICE: &str = "a.system";
/** Where settings hold each provider's client (`asystem.oauth.<provider>`). */
const SETTINGS: &str = "asystem.oauth";
/** How long a sign-in waits for the browser to come back. */
const WAIT: Duration = Duration::from_secs(300);

enum Msg {
    Connected { provider: String, refreshed: bool },
    Failed { provider: String, error: String },
}

fn channel() -> &'static (flume::Sender<Msg>, flume::Receiver<Msg>) {
    static C: OnceLock<(flume::Sender<Msg>, flume::Receiver<Msg>)> = OnceLock::new();
    C.get_or_init(flume::unbounded)
}

fn send(m: Msg) {
    let _ = channel().0.send(m);
    wake(NAME);
}

#[derive(Default)]
struct State {
    /** Grants read so far (None: looked up, there's none). */
    grants: HashMap<String, Option<Grant>>,
    /** Providers whose grant is being read from the Keychain. */
    loading: HashSet<String>,
    refreshing: HashSet<String>,
    /** Each sign-in in flight, by provider: set to stop it. */
    pending: HashMap<String, Arc<AtomicBool>>,
}

fn st() -> std::sync::MutexGuard<'static, State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn random(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).map_err(|e| format!("no randomness: {e}"))?;
    Ok(flow::b64url(&buf))
}

mod keychain {
    #[cfg(target_os = "macos")]
    pub fn get(account: &str) -> Option<String> {
        security_framework::passwords::get_generic_password(super::SERVICE, account).ok().and_then(|b| String::from_utf8(b).ok())
    }
    #[cfg(target_os = "macos")]
    pub fn set(account: &str, secret: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(super::SERVICE, account, secret.as_bytes()).map_err(|e| format!("Keychain: {e}"))
    }
    #[cfg(target_os = "macos")]
    pub fn delete(account: &str) {
        let _ = security_framework::passwords::delete_generic_password(super::SERVICE, account);
    }
    #[cfg(not(target_os = "macos"))]
    pub fn get(_: &str) -> Option<String> {
        None
    }
    #[cfg(not(target_os = "macos"))]
    pub fn set(_: &str, _: &str) -> Result<(), String> {
        Err("no Keychain on this system".into())
    }
    #[cfg(not(target_os = "macos"))]
    pub fn delete(_: &str) {}
}

fn load(provider: &str) -> Option<Grant> {
    if let Some(g) = st().grants.get(provider) {
        return g.clone();
    }
    let g = keychain::get(provider).and_then(|s| serde_json::from_str::<Grant>(&s).ok());
    st().grants.insert(provider.to_string(), g.clone());
    g
}

fn store(provider: &str, g: &Grant) -> Result<(), String> {
    keychain::set(provider, &serde_json::to_string(g).map_err(|e| e.to_string())?)?;
    st().grants.insert(provider.to_string(), Some(g.clone()));
    Ok(())
}

/** `ab::secret(provider)` for `script`: the access token while it's good. The first ask reads the Keychain on
a thread (it may show a macOS prompt) and an expired token renews there; both answer None for now, and
`oauth.connected {provider, refreshed: true}` follows when the token is ready. */
fn secret(script: &str, provider: &str) -> Option<String> {
    let cached = st().grants.get(provider).cloned();
    let g = match cached {
        Some(g) => g?,
        None => {
            if st().loading.insert(provider.to_string()) {
                let provider = provider.to_string();
                std::thread::spawn(move || {
                    let g = load(&provider);
                    st().loading.remove(&provider);
                    if g.is_some() {
                        send(Msg::Connected { provider, refreshed: true });
                    }
                });
            }
            return None;
        }
    };
    if !g.scripts.iter().any(|s| s == script) {
        return None;
    }
    if g.fresh(now()) {
        return Some(g.access_token);
    }
    if g.refresh_token.is_some() {
        refresh(provider);
    }
    None
}

fn refresh(provider: &str) {
    if !st().refreshing.insert(provider.to_string()) {
        return;
    }
    let provider = provider.to_string();
    std::thread::spawn(move || {
        let result = (|| {
            let g = load(&provider).ok_or("signed out")?;
            let r = g.refresh_token.clone().ok_or("no refresh token")?;
            let mut pairs = vec![("grant_type", "refresh_token"), ("refresh_token", r.as_str()), ("client_id", g.client_id.as_str())];
            if let Some(s) = &g.client_secret {
                pairs.push(("client_secret", s.as_str()));
            }
            let body = post_form(&g.token_url, &flow::form(&pairs))?;
            let g = flow::apply_token(&body, now(), g)?;
            store(&provider, &g)
        })();
        st().refreshing.remove(&provider);
        match result {
            Ok(()) => send(Msg::Connected { provider, refreshed: true }),
            Err(e) => {
                // A refused refresh token means signing in again; a network error just waits for the next ask.
                if e.starts_with("invalid_grant") || e == "signed out" {
                    disconnect(&provider);
                }
                send(Msg::Failed { provider, error: e });
            }
        }
    });
}

/** A sign-in that has begun: where the sheet (or the browser) goes. */
struct Started {
    pub url: String,
    /** Where the sign-in page is, and where the code goes: the sheet shows both. */
    pub host: String,
    pub token_host: String,
}

/** Starts `p`'s sign-in for `script`: listens on the loopback port and returns the authorize URL. The rest
happens on a thread; its outcome arrives as a `Msg`. */
fn connect(p: Provider, script: &str) -> Result<Started, String> {
    let replacing = replace(&p.name);
    let listener = bind(p.port, replacing).map_err(|e| format!("can't listen on 127.0.0.1:{}: {e}", p.port))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let (verifier, state) = (random(32)?, random(16)?);
    let redirect = flow::redirect_uri(port, &p.path);
    let url = flow::authorize_url(&p, &redirect, &state, &flow::pkce_challenge(&verifier))?;
    let (host, token_host) = (p.authorize_host(), p.token_host());
    let stop = Arc::new(AtomicBool::new(false));
    st().pending.insert(p.name.clone(), stop.clone());
    let script = script.to_string();
    std::thread::spawn(move || {
        let result = (|| {
            let code = wait_for_code(listener, &p, &state, &stop)?;
            let mut pairs = vec![("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", redirect.as_str()), ("client_id", p.client_id.as_str()), ("code_verifier", verifier.as_str())];
            if let Some(s) = &p.client_secret {
                pairs.push(("client_secret", s.as_str()));
            }
            let body = post_form(&p.token_url, &flow::form(&pairs))?;
            // Scripts that signed in before keep access only to a grant from the same endpoint and client.
            let mut scripts = load(&p.name).filter(|g| g.token_url == p.token_url && g.client_id == p.client_id).map(|g| g.scripts).unwrap_or_default();
            if !scripts.contains(&script) {
                scripts.push(script.clone());
            }
            let base = Grant { access_token: String::new(), refresh_token: None, expires_at: 0, token_url: p.token_url.clone(), client_id: p.client_id.clone(), client_secret: p.client_secret.clone(), scripts };
            let g = flow::apply_token(&body, now(), base)?;
            store(&p.name, &g)
        })();
        let mine = {
            let mut s = st();
            let mine = s.pending.get(&p.name).is_some_and(|x| Arc::ptr_eq(x, &stop));
            if mine {
                s.pending.remove(&p.name);
            }
            mine
        };
        match result {
            Ok(()) => send(Msg::Connected { provider: p.name, refreshed: false }),
            // A sign-in replaced by a newer one ends quietly.
            Err(_) if !mine => {}
            Err(error) => send(Msg::Failed { provider: p.name, error }),
        }
    });
    Ok(Started { url, host, token_host })
}

/** Stops `provider`'s sign-in in flight, if any (its thread reports `cancelled`). */
fn cancel(provider: &str) {
    if let Some(stop) = st().pending.get(provider) {
        stop.store(true, Ordering::SeqCst);
    }
}

/** Ends `provider`'s sign-in in flight for a newer one: quietly, as it's no longer the one pending. */
fn replace(provider: &str) -> bool {
    let old = st().pending.remove(provider);
    if let Some(stop) = &old {
        stop.store(true, Ordering::SeqCst);
    }
    old.is_some()
}

/** The loopback port. A sign-in just replaced may hold a fixed one until its next look at `stop` (100 ms). */
fn bind(port: u16, replacing: bool) -> std::io::Result<std::net::TcpListener> {
    let mut tries = if replacing { 25 } else { 0 };
    loop {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Err(e) if tries > 0 && e.kind() == std::io::ErrorKind::AddrInUse => {
                tries -= 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            r => return r,
        }
    }
}

fn disconnect(provider: &str) {
    st().grants.insert(provider.to_string(), None);
    let provider = provider.to_string();
    std::thread::spawn(move || keychain::delete(&provider));
}

fn page(title: &str, text: &str) -> String {
    let body = format!("<!doctype html><meta charset=utf-8><title>{title}</title><body style=\"font:15px -apple-system,sans-serif;color:#888;display:grid;place-items:center;height:90vh;margin:0\">{text}</body>");
    format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

fn wait_for_code(listener: std::net::TcpListener, p: &Provider, state: &str, stop: &AtomicBool) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if stop.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        let mut conn = match listener.accept() {
            Ok((c, _)) => c,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let _ = conn.set_nonblocking(false);
        let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = vec![0u8; 8192];
        let mut n = 0;
        while n < buf.len() && !buf[..n].windows(2).any(|w| w == b"\r\n") {
            match conn.read(&mut buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        let head = String::from_utf8_lossy(&buf[..n]);
        let line = head.lines().next().unwrap_or("");
        match flow::parse_callback(line, &p.path, state) {
            Callback::Code(code) => {
                let _ = conn.write_all(page(&p.title, &format!("Signed in to {}. You can close this.", p.title)).as_bytes());
                return Ok(code);
            }
            Callback::Denied(why) => {
                let _ = conn.write_all(page(&p.title, "Sign-in didn't finish. You can close this.").as_bytes());
                return Err(why);
            }
            Callback::Other => {
                let _ = conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        }
    }
    Err("timed out waiting for sign-in".into())
}

/** POSTs a form to a token endpoint with curl; the body (codes, secrets) goes on stdin, never in arguments.
Answers the response body whatever its status: token errors come back as JSON with a 400. */
fn post_form(url: &str, body: &str) -> Result<String, String> {
    let mut child = std::process::Command::new("/usr/bin/curl")
        .args(["-sS", "--max-time", "30", "--proto", "=https", "--proto-redir", "=https", "-X", "POST", "-H", "Content-Type: application/x-www-form-urlencoded", "-H", "Accept: application/json", "--data-binary", "@-", "--", url])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    if let Some(mut i) = child.stdin.take() {
        i.write_all(body.as_bytes()).map_err(|e| format!("curl: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(format!("token endpoint: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/** For inspect.json: who's signed in where, never a token. */
fn inspect() -> Value {
    let s = st();
    let t = now();
    let grants: serde_json::Map<String, Value> = s
        .grants
        .iter()
        .map(|(p, g)| {
            let v = match g {
                Some(g) => json!({"connected": true, "expires_in": (g.expires_at > 0).then(|| g.expires_at.saturating_sub(t)), "renewable": g.refresh_token.is_some(), "scripts": g.scripts}),
                None => json!({"connected": false}),
            };
            (p.clone(), v)
        })
        .collect();
    json!({"providers": grants, "refreshing": s.refreshing.iter().collect::<Vec<_>>(), "signing_in": s.pending.keys().collect::<Vec<_>>()})
}

const NAME: &str = "oauth";

/** The extension (rust/extensions.toml). It needs `webview`, whose private pages the sheet shows. */
pub static EXT: OAuth = OAuth;

pub struct OAuth;

/** The sign-in sheet, while one is open. */
#[derive(Clone)]
struct Sheet {
    provider: String,
    title: String,
    url: String,
    host: String,
    token_host: String,
}

impl Sheet {
    fn page(&self) -> String {
        format!("{}{}", abox_ext_webview::PRIVATE, self.provider)
    }
}

thread_local! {
    static SHEET: RefCell<Option<Sheet>> = const { RefCell::new(None) };
}

/** Closes the sheet if it's `provider`'s; its page ends at once. */
fn close_sheet(provider: &str) {
    if let Some(s) = SHEET.with(|s| s.borrow_mut().take_if(|s| s.provider == provider)) {
        abox_ext_webview::release_private(&s.page());
    }
}

impl AppExt for OAuth {
    fn name(&self) -> &'static str {
        NAME
    }
    fn capabilities(&self) -> Vec<(&'static str, &'static str)> {
        if !cfg!(target_os = "macos") {
            return vec![];
        }
        vec![("script:oauth", "`oauth.connect {provider}` signs in inside a sheet (PKCE, pinned endpoints); `ab::secret` gives the token to the script that signed in")]
    }
    fn actions(&self) -> &'static [(&'static str, &'static str)] {
        &[
            ("oauth.connect", "{provider}: sign in to `asystem.oauth.<provider>` (client_id, client_secret, scopes, params, redirect_port; google, slack, spotify, linear and gitlab have their endpoints built in, others also need https authorize_url and token_url on one domain, redirect_path, external, title) in a sheet, with PKCE and the redirect caught on 127.0.0.1. Only from a script (`ab::oauth_connect`): the token, kept in the Keychain, goes to that script alone (`ab::secret`). Events: `oauth.connected` {provider, refreshed}, `oauth.failed` {provider, error}"),
            ("oauth.cancel / oauth.disconnect", "{provider}: stop a sign-in in flight; forget the provider's tokens (event `oauth.disconnected` {provider})"),
        ]
    }
    fn action(&self, name: &str, a: &Map<String, Value>, caller: Caller, host: &mut dyn Host) {
        let provider = a.get("provider").and_then(Value::as_str).unwrap_or("");
        match (name, caller) {
            ("oauth.connect", Caller::Script(script)) => start(provider, script, host),
            // Only a script's own oauth.connect signs in: the token is granted to that script.
            ("oauth.connect", Caller::App) => host.note("oauth.connect: run it from the app's script (ab::oauth_connect)".into()),
            (_, _) if provider.is_empty() => {}
            ("oauth.cancel", _) => {
                cancel(provider);
                close_sheet(provider);
                host.refresh();
            }
            ("oauth.disconnect", _) => {
                disconnect(provider);
                host.event("oauth.disconnected", json!({"provider": provider}));
            }
            _ => {}
        }
    }
    fn sync_call(&self, script: &str, name: &str, args: &Value) -> Option<Result<Value, String>> {
        (name == "secret").then(|| Ok(json!(secret(script, args["provider"].as_str().unwrap_or("")))))
    }
    fn woken(&self, host: &mut dyn Host) {
        for m in channel().1.try_iter().collect::<Vec<_>>() {
            let (event, provider, v) = match m {
                Msg::Connected { provider, refreshed } => ("oauth.connected", provider.clone(), json!({"provider": provider, "refreshed": refreshed})),
                Msg::Failed { provider, error } => ("oauth.failed", provider.clone(), json!({"provider": provider, "error": error})),
            };
            close_sheet(&provider);
            host.event(event, v);
        }
        host.refresh();
    }
    fn layer(&self, host: &mut dyn Host) -> Option<AnyElement> {
        let sheet = SHEET.with(|s| s.borrow().clone());
        // While signing in, only the sheet's page shows.
        abox_ext_webview::only(sheet.as_ref().map(Sheet::page));
        sheet.map(|s| draw(s, host))
    }
    fn inspect(&self) -> Value {
        inspect()
    }
}

/** A script's sign-in: the sheet over the window (or the browser, for `external` providers). */
fn start(provider: &str, script: &str, host: &mut dyn Host) {
    let started = flow::provider(provider, host.setting(&format!("{SETTINGS}.{provider}")).as_ref())
        .and_then(|p| if script.is_empty() { Err("no script asked".into()) } else { Ok(p) })
        .and_then(|p| {
            let (title, external) = (p.title.clone(), p.external);
            connect(p, script).map(|s| (s, title, external))
        });
    match started {
        Ok((s, _, true)) => host.window().1.open_url(&s.url),
        Ok((s, title, false)) => {
            // A sheet still open gives way: its page (and cookies) go now, so the new one starts fresh even for the
            // same provider. Another provider's sign-in is cancelled with its sheet.
            if let Some(old) = SHEET.with(|x| x.borrow().as_ref().map(|o| o.provider.clone())) {
                if old != provider {
                    cancel(&old);
                }
                close_sheet(&old);
            }
            SHEET.with(|x| *x.borrow_mut() = Some(Sheet { provider: provider.to_string(), title, url: s.url, host: s.host, token_host: s.token_host }));
        }
        Err(error) => host.event("oauth.failed", json!({"provider": provider, "error": error})),
    }
    host.refresh();
}

/** The provider's page in a webview, with the host it's on now and the host the code goes to above it, so a
look-alike, a page it moved on to or a swapped token endpoint shows. */
fn draw(s: Sheet, host: &mut dyn Host) -> AnyElement {
    let (panel, muted, border) = (host.color("@window", "#212122"), host.color("@text_muted", "#898a8e"), host.color("@border", "#3a3a3c"));
    let hosts = flow::sheet_hosts(&abox_ext_webview::private_url(&s.page()), &s.host, &s.token_host);
    let page = abox_ext_webview::element(&s.page(), &s.url, 0., vec![]);
    let provider = s.provider;
    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .px(px(14.))
        .py(px(10.))
        .border_b_1()
        .border_color(border)
        .child(div().text_size(px(13.)).child(format!("Sign in to {}", s.title)))
        .child(div().flex_1().text_size(px(12.)).text_color(muted).truncate().child(hosts))
        .child(
            div()
                .id("oauth-cancel")
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(muted)
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .hover(|d| d.bg(rgba(0xffffff14)))
                .child("Cancel")
                .on_click(move |_, _, _| abox_ext::run_soon(json!({"do": "oauth.cancel", "provider": provider}))),
        );
    let sheet = div().flex().flex_col().w(px(520.)).h(px(680.)).max_h(relative(0.92)).bg(panel).rounded(px(12.)).border_1().border_color(border).overflow_hidden().child(header).child(div().flex_1().child(page));
    div().id("oauth-sheet").absolute().inset_0().flex().items_center().justify_center().bg(rgba(0x00000066)).occlude().child(sheet).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use abox_ext::{Daemon, Facts, Place};
    // GPUI's glob brings a `test` of its own.
    use std::prelude::v1::test;

    /** A host that only records, for actions that need no window. */
    #[derive(Default)]
    struct Told {
        notes: RefCell<Vec<String>>,
        events: Vec<(String, Value)>,
    }

    impl Facts for Told {
        fn setting(&self, _: &str) -> Option<Value> {
            None
        }
        fn theme(&self, _: &str) -> Option<Value> {
            None
        }
        fn color(&self, _: &str, _: &str) -> Hsla {
            Hsla::default()
        }
        fn text(&self, _: &str, default: &str, _: &[(&str, &str)]) -> String {
            default.into()
        }
        fn state(&self, _: &str) -> Option<Value> {
            None
        }
        fn note(&self, text: String) {
            self.notes.borrow_mut().push(text);
        }
        fn place(&self, _: Option<&str>) -> Option<Place> {
            None
        }
        fn recent_places(&self) -> Vec<String> {
            vec![]
        }
        fn online(&self, _: Option<&str>) -> bool {
            false
        }
        fn daemon(&self, _: &str) -> std::rc::Rc<dyn Daemon> {
            unreachable!("no daemon in this test")
        }
    }

    impl Host for Told {
        fn facts(&self) -> &dyn Facts {
            self
        }
        fn set_state(&mut self, _: &str, _: Value) {}
        fn event(&mut self, name: &str, payload: Value) {
            self.events.push((name.into(), payload));
        }
        fn run(&mut self, _: Value) {}
        fn then(&mut self, _: &Value, _: &[(&str, Value)]) {}
        fn reply(&mut self, _: u64, _: Value, _: Option<String>) {}
        fn refresh(&mut self) {}
        fn window(&mut self) -> (&mut Window, &mut App) {
            unreachable!("no window in this test")
        }
    }

    #[test]
    fn only_a_script_itself_may_start_a_sign_in() {
        let args = json!({"provider": "google", "script": "asys_mail.rs"});
        let args = args.as_object().unwrap();
        let mut host = Told::default();
        EXT.action("oauth.connect", args, Caller::App, &mut host);
        assert!(host.events.is_empty() && host.notes.borrow()[0].contains("from the app's script"));
        // From a script it goes as far as the settings, which name no client here.
        EXT.action("oauth.connect", args, Caller::Script("a.rs"), &mut host);
        assert_eq!(host.events[0].0, "oauth.failed");
        assert!(host.events[0].1["error"].as_str().unwrap().contains("client_id"));
    }

    #[test]
    fn a_token_answers_only_the_scripts_that_signed_in() {
        let g = Grant { access_token: "t".into(), refresh_token: None, expires_at: 0, token_url: "https://t".into(), client_id: "c".into(), client_secret: None, scripts: vec!["mine.rs".into()] };
        st().grants.insert("testprov".into(), Some(g));
        let ask = |script: &str| EXT.sync_call(script, "secret", &json!({"provider": "testprov", "script": "mine.rs"})).unwrap().unwrap();
        assert_eq!(ask("mine.rs"), json!("t"));
        assert_eq!(ask("other.rs"), Value::Null);
        assert!(EXT.sync_call("mine.rs", "read", &json!({})).is_none(), "other names are core's");
        let shown = inspect().to_string();
        assert!(shown.contains("testprov") && !shown.contains("\"t\""), "{shown}");
    }

    fn acme(name: &str, port: u16) -> Provider {
        flow::provider(name, Some(&json!({"authorize_url": "https://acme.test/a", "token_url": "https://acme.test/t", "client_id": "c", "redirect_port": port}))).unwrap()
    }

    fn get(port: u16, target: &str) -> String {
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
        let mut s = String::new();
        let _ = c.read_to_string(&mut s);
        s.lines().next().unwrap_or("").to_string()
    }

    fn state_of(url: &str) -> String {
        url::Url::parse(url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned()
    }

    /** Connecting again on a provider's fixed port takes over from the sign-in still waiting, which says nothing. */
    #[test]
    fn a_second_sign_in_replaces_the_first_on_a_fixed_port() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let first = connect(acme("t_replace", port), "a.rs").unwrap();
        std::thread::sleep(Duration::from_millis(150));
        let second = connect(acme("t_replace", port), "a.rs").unwrap();
        assert_ne!(state_of(&first.url), state_of(&second.url));
        // The first one's state is nobody's now; the second's is answered.
        assert!(get(port, &format!("/callback?error=access_denied&state={}", state_of(&first.url))).contains("404"));
        assert!(get(port, &format!("/callback?error=access_denied&state={}", state_of(&second.url))).contains("200"));
        let mut mine = vec![];
        while let Ok(m) = channel().1.recv_timeout(Duration::from_secs(2)) {
            if let Msg::Failed { provider, error } = m {
                if provider == "t_replace" {
                    mine.push(error);
                }
            }
        }
        assert_eq!(mine, vec!["access_denied".to_string()]);
    }

    /** A token goes only to a script in the grant, and inspect never shows it. */
    #[test]
    fn a_grant_is_read_only_by_its_own_scripts() {
        let g = Grant { access_token: "tok-7431".into(), refresh_token: Some("ref-7431".into()), expires_at: 0, token_url: "https://acme.test/t".into(), client_id: "c".into(), client_secret: None, scripts: vec!["a.rs".into()] };
        st().grants.insert("t_scope".into(), Some(g));
        assert_eq!(secret("a.rs", "t_scope").as_deref(), Some("tok-7431"));
        assert_eq!(secret("b.rs", "t_scope"), None);
        let seen = inspect().to_string();
        assert!(seen.contains("t_scope") && !seen.contains("7431"), "{seen}");
        disconnect("t_scope");
        assert_eq!(secret("a.rs", "t_scope"), None);
    }
}
