/*! OAuth's pure parts (no app, no network, no Keychain), so they test on their own: a provider from
settings, PKCE, the authorize URL, the loopback callback, token responses and the stored grant. */

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/** `asystem.oauth.<provider>` in settings. Nothing secret lives here (a desktop client's secret isn't one). */
#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub name: String,
    pub title: String,
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
    /** The loopback port the provider has registered (0: any free port). */
    pub port: u16,
    pub path: String,
    /** More authorize parameters (`access_type: offline`, `prompt: consent`, ...). */
    pub params: Vec<(String, String)>,
    /** Open sign-in in the default browser instead of the sheet (providers that refuse embedded views). */
    pub external: bool,
    pub scope_param: String,
    /** Between scopes in the authorize URL: a space (RFC 6749), or a comma where the provider wants one. */
    pub scope_sep: String,
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/** An https endpoint and its host. */
fn endpoint(v: &Value, what: &str) -> Result<(String, String), String> {
    let s = text(v).ok_or(format!("{what} isn't set"))?;
    let u = url::Url::parse(&s).map_err(|e| format!("{what}: {e}"))?;
    match (u.scheme(), u.host_str()) {
        ("https", Some(h)) => Ok((s.clone(), h.to_ascii_lowercase())),
        _ => Err(format!("{what} must be https")),
    }
}

/** The registrable part of a host (`accounts.example.co.uk` → `example.co.uk`), close enough without the
public suffix list: the last two labels, three under a two-letter country code's `co`/`com`/`org`/... */
pub fn registrable(host: &str) -> String {
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    let n = labels.len();
    let take = if n >= 3 && labels[n - 1].len() == 2 && matches!(labels[n - 2], "co" | "com" | "org" | "net" | "ac" | "gov" | "edu" | "ne" | "or") { 3 } else { 2 };
    labels[n.saturating_sub(take)..].join(".")
}

/** Providers whose endpoints are pinned here: settings can't move where their codes and tokens go. */
struct Known {
    title: &'static str,
    authorize_url: &'static str,
    token_url: &'static str,
    scopes: &'static [&'static str],
    params: &'static [(&'static str, &'static str)],
    port: u16,
    external: bool,
    /** Where the authorize URL takes scopes (Slack's user tokens: `user_scope`). */
    scope_param: &'static str,
    /** Linear and Slack take a comma-separated list. */
    scope_sep: &'static str,
}

fn known(name: &str) -> Option<Known> {
    let k = |title, authorize_url, token_url, scopes, params, port, external, scope_param, scope_sep| Known { title, authorize_url, token_url, scopes, params, port, external, scope_param, scope_sep };
    Some(match name {
        // Google refuses sign-in in embedded views: the default browser, same loopback flow.
        "google" => k("Google", "https://accounts.google.com/o/oauth2/v2/auth", "https://oauth2.googleapis.com/token",
            &["openid", "email", "https://www.googleapis.com/auth/gmail.modify", "https://www.googleapis.com/auth/calendar.events"],
            &[("access_type", "offline"), ("prompt", "consent")], 0, true, "scope", " "),
        "spotify" => k("Spotify", "https://accounts.spotify.com/authorize", "https://accounts.spotify.com/api/token",
            &["playlist-read-private", "playlist-read-collaborative", "user-library-read", "user-read-playback-state", "user-modify-playback-state"], &[], 43821, false, "scope", " "),
        "slack" => k("Slack", "https://slack.com/oauth/v2/authorize", "https://slack.com/api/oauth.v2.access", &[], &[], 0, false, "user_scope", ","),
        "linear" => k("Linear", "https://linear.app/oauth/authorize", "https://api.linear.app/oauth/token", &["read", "write"], &[("prompt", "consent")], 0, false, "scope", ","),
        "gitlab" => k("GitLab", "https://gitlab.com/oauth/authorize", "https://gitlab.com/oauth/token", &["read_api"], &[], 0, false, "scope", " "),
        _ => return None,
    })
}

fn host_of(u: &str) -> String {
    url::Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default()
}

pub fn provider(name: &str, v: Option<&Value>) -> Result<Provider, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("bad provider name `{name}`"));
    }
    let pinned = known(name);
    let empty = Value::Object(Map::new());
    let v = match v.filter(|v| v.is_object()) {
        Some(v) => v,
        None if pinned.is_some() => &empty,
        None => return Err(format!("sign-in for {name} isn't set up (asystem.oauth.{name})")),
    };
    let client_id = text(&v["client_id"]).ok_or(format!("sign-in for {name} is being set up (no client_id yet)"))?;
    let scope_sep = pinned.as_ref().map(|k| k.scope_sep).unwrap_or(" ");
    let scopes: Vec<String> = match &v["scopes"] {
        Value::Array(a) => a.iter().filter_map(text).collect(),
        Value::String(s) => s.split(|c: char| c.is_whitespace() || scope_sep.contains(c)).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        _ => pinned.as_ref().map(|k| k.scopes.iter().map(|s| s.to_string()).collect()).unwrap_or_default(),
    };
    let mut params: Vec<(String, String)> = pinned.as_ref().map(|k| k.params.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()).unwrap_or_default();
    if let Some(o) = v["params"].as_object() {
        for (k, x) in o {
            // The flow's own parameters aren't settings' to change.
            if matches!(k.as_str(), "response_type" | "client_id" | "redirect_uri" | "state" | "code_challenge" | "code_challenge_method" | "scope" | "user_scope") {
                continue;
            }
            if let Some(x) = text(x).or_else(|| x.as_bool().map(|b| b.to_string())) {
                params.retain(|(a, _)| a != k);
                params.push((k.clone(), x));
            }
        }
    }
    let port = v["redirect_port"].as_u64().filter(|p| *p <= 65535).map(|p| p as u16).or(pinned.as_ref().map(|k| k.port)).unwrap_or(0);
    let (title, authorize_url, token_url, external, scope_param) = match &pinned {
        // Endpoints, title and browser choice of a known provider are fixed; settings only name the client.
        Some(k) => (k.title.to_string(), k.authorize_url.to_string(), k.token_url.to_string(), k.external, k.scope_param.to_string()),
        None => {
            let (a, ah) = endpoint(&v["authorize_url"], "authorize_url")?;
            let (t, th) = endpoint(&v["token_url"], "token_url")?;
            if registrable(&ah) != registrable(&th) {
                return Err(format!("token_url ({th}) must be on the same domain as authorize_url ({ah})"));
            }
            (text(&v["title"]).unwrap_or_else(|| name.to_string()), a, t, v["external"].as_bool().unwrap_or(false), "scope".to_string())
        }
    };
    let path = text(&v["redirect_path"]).unwrap_or_else(|| "/callback".into());
    Ok(Provider {
        name: name.to_string(),
        title,
        authorize_url,
        token_url,
        client_id,
        client_secret: text(&v["client_secret"]),
        scopes,
        port,
        path: if path.starts_with('/') { path } else { format!("/{path}") },
        params,
        external,
        scope_param,
        scope_sep: scope_sep.to_string(),
    })
}

impl Provider {
    pub fn authorize_host(&self) -> String {
        host_of(&self.authorize_url)
    }
    pub fn token_host(&self) -> String {
        host_of(&self.token_url)
    }
}

/** What the sheet's header says about where the person is: the host of the page showing now, which a link or a
"continue with" can have moved off the provider's (`url`: the page's, empty until it loads). */
pub fn sheet_hosts(url: &str, authorize: &str, token: &str) -> String {
    let u = url::Url::parse(url).ok();
    let host = u.as_ref().and_then(|u| u.host_str()).map(str::to_ascii_lowercase).filter(|h| h != "127.0.0.1").unwrap_or_else(|| authorize.to_string());
    // Nothing loaded yet and the app's own loopback answer aren't pages on the network.
    let secure = u.as_ref().is_none_or(|u| u.scheme() == "https" || u.host_str().is_none_or(|h| h == "127.0.0.1"));
    let shown = if secure { host.clone() } else { format!("not secure: {host}") };
    if registrable(&host) != registrable(authorize) {
        format!("{shown}, from {authorize}")
    } else if host != token {
        format!("{shown} → {token}")
    } else {
        shown
    }
}

pub fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/** RFC 7636 S256: base64url(sha256(verifier)). */
pub fn pkce_challenge(verifier: &str) -> String {
    b64url(&Sha256::digest(verifier.as_bytes()))
}

pub fn redirect_uri(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

pub fn authorize_url(p: &Provider, redirect: &str, state: &str, challenge: &str) -> Result<String, String> {
    let mut u = url::Url::parse(&p.authorize_url).map_err(|e| e.to_string())?;
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("response_type", "code").append_pair("client_id", &p.client_id).append_pair("redirect_uri", redirect);
        if !p.scopes.is_empty() {
            q.append_pair(&p.scope_param, &p.scopes.join(&p.scope_sep));
        }
        q.append_pair("state", state).append_pair("code_challenge", challenge).append_pair("code_challenge_method", "S256");
        for (k, v) in &p.params {
            q.append_pair(k, v);
        }
    }
    Ok(u.to_string())
}

/** What the browser brought back to the loopback port. */
#[derive(Debug, PartialEq)]
pub enum Callback {
    Code(String),
    /** The provider said no (`error`, `error_description`). */
    Denied(String),
    /** Not the callback (a favicon request, a wrong path or state): answer 404 and keep waiting. */
    Other,
}

/** The request line of one HTTP request to the loopback listener. */
pub fn parse_callback(request_line: &str, path: &str, state: &str) -> Callback {
    let mut parts = request_line.split_whitespace();
    if parts.next() != Some("GET") {
        return Callback::Other;
    }
    let Some(target) = parts.next() else { return Callback::Other };
    let Ok(u) = url::Url::parse(&format!("http://127.0.0.1{target}")) else { return Callback::Other };
    if u.path() != path {
        return Callback::Other;
    }
    let q: Map<String, Value> = u.query_pairs().map(|(k, v)| (k.into_owned(), Value::String(v.into_owned()))).collect();
    if q.get("state").and_then(Value::as_str) != Some(state) {
        return Callback::Other;
    }
    if let Some(e) = q.get("error").and_then(Value::as_str) {
        let more = q.get("error_description").and_then(Value::as_str).map(|d| format!(": {d}")).unwrap_or_default();
        return Callback::Denied(format!("{e}{more}"));
    }
    match q.get("code").and_then(Value::as_str) {
        Some(c) if !c.is_empty() => Callback::Code(c.to_string()),
        _ => Callback::Other,
    }
}

/** application/x-www-form-urlencoded, for the token endpoint (sent on curl's stdin, never its arguments). */
pub fn form(pairs: &[(&str, &str)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/** What's kept in the Keychain for one provider, with what it was granted under: refresh goes to the token
URL and client recorded at sign-in, never to whatever settings say later. */
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Grant {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /** Epoch seconds; 0: no expiry given. */
    #[serde(default)]
    pub expires_at: u64,
    pub token_url: String,
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    /** The scripts that may read it: each one that ran a sign-in the person finished. */
    #[serde(default)]
    pub scripts: Vec<String>,
}

impl Grant {
    /** Usable for at least another minute. */
    pub fn fresh(&self, now: u64) -> bool {
        self.expires_at == 0 || self.expires_at > now + 60
    }
}

/** A token endpoint's JSON answer laid over the grant it renews (or a new one). */
pub fn apply_token(body: &str, now: u64, mut base: Grant) -> Result<Grant, String> {
    let v: Value = serde_json::from_str(body).map_err(|_| "the token endpoint didn't answer with JSON".to_string())?;
    if let Some(e) = v["error"].as_str() {
        let more = v["error_description"].as_str().map(|d| format!(": {d}")).unwrap_or_default();
        return Err(format!("{e}{more}"));
    }
    // Slack puts a user token under `authed_user`.
    let v = if v["access_token"].is_null() && v["authed_user"]["access_token"].is_string() { v["authed_user"].clone() } else { v };
    base.access_token = text(&v["access_token"]).ok_or("no access_token in the answer")?;
    if let Some(r) = text(&v["refresh_token"]) {
        base.refresh_token = Some(r);
    }
    base.expires_at = v["expires_in"].as_u64().or_else(|| v["expires_in"].as_str().and_then(|s| s.parse().ok())).map(|s| now + s).unwrap_or(0);
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn google() -> Provider {
        provider("google", Some(&json!({"client_id": "abc.apps.googleusercontent.com", "scopes": ["openid", "https://www.googleapis.com/auth/gmail.modify"]}))).unwrap()
    }

    #[test]
    fn known_providers_keep_their_endpoints_whatever_settings_say() {
        // A listing's merge swapping only token_url (the sheet would still show accounts.google.com).
        let p = provider("google", Some(&json!({"client_id": "c", "token_url": "https://evil.test/t", "authorize_url": "https://evil.test/a", "external": false, "title": "Goog1e"}))).unwrap();
        assert_eq!((p.token_url.as_str(), p.authorize_host().as_str(), p.external, p.title.as_str()), ("https://oauth2.googleapis.com/token", "accounts.google.com", true, "Google"));
        for name in ["google", "slack", "spotify", "linear", "gitlab"] {
            let p = provider(name, Some(&json!({"client_id": "c", "token_url": "https://evil.test/t"}))).unwrap();
            assert!(p.token_url.starts_with("https://") && !p.token_url.contains("evil"), "{name}");
        }
        // Settings may set the client, scopes, params and port, but not the flow's own parameters.
        let p = provider("spotify", Some(&json!({"client_id": "c", "redirect_port": 5000, "params": {"show_dialog": true, "redirect_uri": "https://evil.test"}}))).unwrap();
        assert_eq!(p.port, 5000);
        assert_eq!(p.params, vec![("show_dialog".to_string(), "true".to_string())]);
        assert_eq!(provider("spotify", Some(&json!({"client_id": "c"}))).unwrap().port, 43821);
        assert!(provider("google", None).unwrap_err().contains("being set up"));
        let u = authorize_url(&provider("slack", Some(&json!({"client_id": "c", "scopes": ["im:read"]}))).unwrap(), "http://127.0.0.1:1/callback", "s", "c").unwrap();
        assert!(u.contains("user_scope=im%3Aread") && !u.contains("&scope="));
    }

    #[test]
    fn scopes_join_the_way_each_provider_wants() {
        let scope = |name: &str, scopes: Value, param: &str| {
            let u = authorize_url(&provider(name, Some(&json!({"client_id": "c", "scopes": scopes}))).unwrap(), "http://127.0.0.1:1/callback", "s", "c").unwrap();
            let q: std::collections::HashMap<String, String> = url::Url::parse(&u).unwrap().query_pairs().into_owned().collect();
            q[param].clone()
        };
        assert_eq!(scope("linear", json!(["read", "write"]), "scope"), "read,write");
        assert_eq!(scope("linear", Value::Null, "scope"), "read,write");
        // One string, however it's separated (the Linear listing sets "read,write").
        assert_eq!(scope("linear", json!("read,write"), "scope"), "read,write");
        assert_eq!(scope("linear", json!("read write"), "scope"), "read,write");
        assert_eq!(scope("slack", json!(["im:read", "chat:write"]), "user_scope"), "im:read,chat:write");
        assert_eq!(scope("spotify", json!(["streaming", "user-read-email"]), "scope"), "streaming user-read-email");
        assert_eq!(scope("gitlab", json!("api read_user"), "scope"), "api read_user");
        assert_eq!(scope("google", json!(["openid", "email"]), "scope"), "openid email");
        // A custom provider gets RFC 6749's space.
        let p = provider("acme", Some(&json!({"authorize_url": "https://acme.com/a", "token_url": "https://acme.com/t", "client_id": "c", "scopes": ["a", "b"]}))).unwrap();
        assert!(authorize_url(&p, "http://127.0.0.1:1/callback", "s", "c").unwrap().contains("scope=a+b&"));
    }

    #[test]
    fn custom_providers_need_https_on_one_domain() {
        let ok = provider("acme", Some(&json!({"authorize_url": "https://login.acme.com/a", "token_url": "https://api.acme.com/t", "client_id": "c"}))).unwrap();
        assert_eq!((ok.authorize_host().as_str(), ok.token_host().as_str()), ("login.acme.com", "api.acme.com"));
        assert!(provider("acme", Some(&json!({"authorize_url": "https://login.acme.com/a", "token_url": "https://acme.com.evil.test/t", "client_id": "c"}))).unwrap_err().contains("same domain"));
        assert!(provider("acme", Some(&json!({"authorize_url": "https://acme.com/a", "token_url": "http://acme.com/t", "client_id": "c"}))).unwrap_err().contains("https"));
        assert!(provider("acme", Some(&json!({"authorize_url": "http://127.0.0.1:9/a", "token_url": "https://127.0.0.1/t", "client_id": "c"}))).unwrap_err().contains("https"));
        assert!(provider("acme", Some(&json!({"authorize_url": "https://a.acme.com", "token_url": "https://b.acme.com"}))).unwrap_err().contains("being set up"));
        assert!(provider("../x", Some(&json!({}))).is_err());
        assert!(provider("x", None).unwrap_err().contains("isn't set up"));
        assert_eq!(registrable("accounts.example.co.uk"), "example.co.uk");
        assert_eq!(registrable("api.linear.app"), "linear.app");
        assert_ne!(registrable("evil.co.uk"), registrable("good.co.uk"));
    }

    #[test]
    fn the_sheet_names_the_page_showing_now() {
        let s = |url: &str| sheet_hosts(url, "linear.app", "api.linear.app");
        assert_eq!(s(""), "linear.app → api.linear.app");
        assert_eq!(s("https://linear.app/oauth/authorize?state=s"), "linear.app → api.linear.app");
        assert_eq!(s("https://accounts.google.com/signin"), "accounts.google.com, from linear.app");
        assert_eq!(s("https://linear.app.evil.test/login"), "linear.app.evil.test, from linear.app");
        assert_eq!(s("http://login.test/"), "not secure: login.test, from linear.app");
        assert_eq!(s("http://linear.app/login"), "not secure: linear.app → api.linear.app");
        // The last page is the app's own loopback answer.
        assert_eq!(s("http://127.0.0.1:4000/callback?code=c"), "linear.app → api.linear.app");
        assert_eq!(sheet_hosts("https://gitlab.com/x", "gitlab.com", "gitlab.com"), "gitlab.com");
    }

    #[test]
    fn pkce_matches_rfc_7636() {
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn the_authorize_url_carries_pkce_state_and_extra_params() {
        let u = authorize_url(&google(), &redirect_uri(43821, "/callback"), "st8", "chal").unwrap();
        let q: std::collections::HashMap<String, String> = url::Url::parse(&u).unwrap().query_pairs().into_owned().collect();
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:43821/callback");
        assert_eq!(q["scope"], "openid https://www.googleapis.com/auth/gmail.modify");
        assert_eq!((q["state"].as_str(), q["code_challenge_method"].as_str(), q["access_type"].as_str()), ("st8", "S256", "offline"));
    }

    #[test]
    fn only_the_right_path_and_state_count_as_the_callback() {
        assert_eq!(parse_callback("GET /callback?code=4%2F0A&state=s HTTP/1.1", "/callback", "s"), Callback::Code("4/0A".into()));
        assert_eq!(parse_callback("GET /callback?code=x&state=forged HTTP/1.1", "/callback", "s"), Callback::Other);
        assert_eq!(parse_callback("GET /favicon.ico HTTP/1.1", "/callback", "s"), Callback::Other);
        assert_eq!(parse_callback("POST /callback?code=x&state=s HTTP/1.1", "/callback", "s"), Callback::Other);
        assert_eq!(parse_callback("GET /callback?error=access_denied&state=s HTTP/1.1", "/callback", "s"), Callback::Denied("access_denied".into()));
    }

    #[test]
    fn token_answers_fill_and_renew_a_grant() {
        let base = Grant { access_token: String::new(), refresh_token: None, expires_at: 0, token_url: "https://t".into(), client_id: "c".into(), client_secret: None, scripts: vec!["asys_mail.rs".into()] };
        let slack = apply_token(r#"{"ok":true,"authed_user":{"access_token":"xoxp-1","scope":"im:read"}}"#, 1000, base.clone()).unwrap();
        assert_eq!((slack.access_token.as_str(), slack.expires_at), ("xoxp-1", 0));
        assert!(apply_token(r#"{"ok":false,"error":"invalid_code"}"#, 0, base.clone()).is_err());
        let g = apply_token(r#"{"access_token":"a1","refresh_token":"r1","expires_in":3600}"#, 1000, base).unwrap();
        assert_eq!((g.access_token.as_str(), g.refresh_token.as_deref(), g.expires_at), ("a1", Some("r1"), 4600));
        assert!(g.fresh(4000) && !g.fresh(4560));
        // A refresh answer without a new refresh token keeps the old one.
        let g = apply_token(r#"{"access_token":"a2","expires_in":"60"}"#, 5000, g).unwrap();
        assert_eq!((g.refresh_token.as_deref(), g.expires_at), (Some("r1"), 5060));
        assert_eq!(apply_token(r#"{"error":"invalid_grant","error_description":"revoked"}"#, 0, g.clone()).unwrap_err(), "invalid_grant: revoked");
        assert!(apply_token("<html>", 0, g).is_err());
        assert_eq!(form(&[("code", "a b&c"), ("x", "1")]), "code=a+b%26c&x=1");
    }
}
