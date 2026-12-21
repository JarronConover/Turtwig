/*! The app's HTTP client, so `image` nodes (and anything else in gpui) can load http(s) URLs. GETs only,
through curl like the scripts' `http`: no new TLS stack in the app. */

use http_client::{AsyncBody, HttpClient, Request, Response, Url, http::HeaderValue};
use std::future::Future;
use std::pin::Pin;

/** Bodies over this are refused (an image node never needs more). */
const MAX_BYTES: u64 = 25 << 20;

pub struct CurlClient;

/** curl's arguments for one GET, or why it isn't allowed. */
fn curl_args(method: &str, uri: &str) -> Result<Vec<String>, String> {
    if method != "GET" {
        return Err(format!("only GET is supported, not {method}"));
    }
    let url = Url::parse(uri).map_err(|e| format!("bad url {uri}: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("not an http(s) url: {uri}"));
    }
    Ok(["-sSL", "--fail", "--max-time", "30", "--max-redirs", "5", "--proto", "=http,https", "--max-filesize", &MAX_BYTES.to_string(), "--"]
        .iter()
        .map(|s| s.to_string())
        .chain([url.to_string()])
        .collect())
}

impl HttpClient for CurlClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        None
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(&self, req: Request<AsyncBody>) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send + 'static>> {
        let args = curl_args(req.method().as_str(), &req.uri().to_string());
        let (tx, rx) = flume::bounded(1);
        if let Ok(args) = &args {
            let args = args.clone();
            std::thread::spawn(move || {
                let out = std::process::Command::new("/usr/bin/curl").args(&args).stdin(std::process::Stdio::null()).output();
                tx.send(out).ok();
            });
        }
        Box::pin(async move {
            let args = args.map_err(anyhow::Error::msg)?;
            let out = rx.recv_async().await.map_err(|_| anyhow::anyhow!("curl went away"))??;
            let body = if out.status.success() {
                out.stdout
            } else {
                anyhow::bail!("curl {}: {}", args.last().map(String::as_str).unwrap_or(""), String::from_utf8_lossy(&out.stderr).trim())
            };
            Ok(Response::builder().status(200).body(AsyncBody::from(body))?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::curl_args;

    #[test]
    fn only_http_gets_reach_curl() {
        let args = curl_args("GET", "https://i.scdn.co/image/ab67;rm -rf").unwrap();
        assert_eq!(args.last().map(String::as_str), Some("https://i.scdn.co/image/ab67;rm%20-rf"));
        assert!(args.windows(2).any(|w| w[0] == "--proto" && w[1] == "=http,https"));
        assert!(curl_args("POST", "https://x.test").is_err());
        assert!(curl_args("GET", "file:///etc/passwd").is_err());
        assert!(curl_args("GET", "-K/etc/x").is_err());
    }
}
