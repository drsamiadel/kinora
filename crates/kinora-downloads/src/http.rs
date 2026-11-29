//! HTTP side: ureq agents (rustls; Windows' system proxy or `HTTPS_PROXY`, never for
//! loopback hosts), ranged GETs, `Content-Range` parsing and error classification.

use std::time::Duration;

use ureq::http::Response;
use ureq::{Agent, Body, ResponseExt};

/// Browser-like user agent (some servers refuse unknown clients).
pub const USER_AGENT: &str = concat!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Kinora/", env!("CARGO_PKG_VERSION"));

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetError {
    /// Worth retrying later (network down, timeout, 5xx, 429…). English message + detail.
    Retry(String),
    /// Retrying will not help (404, 403, bad address…). English message + detail.
    Fatal(String),
}

impl NetError {
    /// The message.
    pub fn message(&self) -> &str {
        match self {
            NetError::Retry(m) | NetError::Fatal(m) => m,
        }
    }
}

fn agent(proxy: Option<ureq::Proxy>) -> Agent {
    Agent::config_builder()
        .proxy(proxy)
        .http_status_as_error(false)
        .max_redirects(10)
        .timeout_resolve(Some(Duration::from_secs(15)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(25)))
        .max_idle_connections(64)
        .max_idle_connections_per_host(16)
        .user_agent(USER_AGENT)
        .build()
        .into()
}

/// Proxy settings of Windows (Settings › Network › Proxy, "Use a proxy server"): `(http,
/// https, bypass list)`. `None` when no manual proxy is on.
#[cfg(windows)]
pub fn system_proxy() -> Option<(Option<String>, Option<String>, Vec<String>)> {
    use kinora_shell_core::util::{reg_dword, reg_string};
    use kinora_shell_core::windows::Win32::System::Registry::HKEY_CURRENT_USER;
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    if reg_dword(HKEY_CURRENT_USER, KEY, "ProxyEnable") != Some(1) {
        return None;
    }
    let server = reg_string(HKEY_CURRENT_USER, KEY, "ProxyServer")?;
    let bypass = reg_string(HKEY_CURRENT_USER, KEY, "ProxyOverride").unwrap_or_default();
    let (http, https) = parse_proxy_server(&server);
    if http.is_none() && https.is_none() {
        return None;
    }
    Some((http, https, bypass.split(';').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()))
}

/// System proxy (Windows Internet settings only; none elsewhere).
#[cfg(not(windows))]
pub fn system_proxy() -> Option<(Option<String>, Option<String>, Vec<String>)> {
    None
}

/// `"host:port"` or `"http=h:p;https=h:p;socks=h:p"` → `(http proxy, https proxy)` URLs.
pub fn parse_proxy_server(s: &str) -> (Option<String>, Option<String>) {
    let s = s.trim();
    if s.is_empty() {
        return (None, None);
    }
    let url = |v: &str| if v.contains("://") { v.to_owned() } else { format!("http://{v}") };
    if !s.contains('=') {
        let u = url(s);
        return (Some(u.clone()), Some(u));
    }
    let (mut http, mut https) = (None, None);
    for part in s.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            match k.trim().to_ascii_lowercase().as_str() {
                "http" => http = Some(url(v.trim())),
                "https" => https = Some(url(v.trim())),
                _ => {}
            }
        }
    }
    (http, https)
}

/// Host of a URL, lower case, without port / credentials / brackets.
pub fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = auth.rsplit('@').next().unwrap_or("");
    let host = if let Some(h) = host.strip_prefix('[') { h.split(']').next().unwrap_or("") } else { host.split(':').next().unwrap_or("") };
    host.to_ascii_lowercase()
}

/// Loopback host (never proxied).
pub fn is_loopback(host: &str) -> bool {
    host == "localhost" || host.ends_with(".localhost") || host.starts_with("127.") || host == "::1"
}

/// Does a Windows `ProxyOverride` list exclude `host`? (`<local>` = names without a dot,
/// `*.corp.example` wildcards, exact names / addresses.)
pub fn bypassed(host: &str, list: &[String]) -> bool {
    list.iter().any(|p| {
        if p == "<local>" {
            return !host.contains('.');
        }
        if let Some(suffix) = p.strip_prefix('*') {
            return host.ends_with(suffix);
        }
        if let Some(prefix) = p.strip_suffix('*') {
            return host.starts_with(prefix);
        }
        host == p
    })
}

/// The agents of the engine: direct, and per-scheme proxied ones.
pub struct Net {
    direct: Agent,
    http: Option<Agent>,
    https: Option<Agent>,
    bypass: Vec<String>,
}

impl Net {
    /// Agents for `use_proxy` (Windows proxy settings, else `HTTPS_PROXY` / `ALL_PROXY`).
    pub fn new(use_proxy: bool) -> Net {
        let direct = agent(None);
        if !use_proxy {
            return Net { direct, http: None, https: None, bypass: vec![] };
        }
        if let Some((h, s, bypass)) = system_proxy() {
            let mk = |u: Option<String>| u.and_then(|u| ureq::Proxy::new(&u).ok()).map(|p| agent(Some(p)));
            return Net { direct, http: mk(h), https: mk(s), bypass };
        }
        match ureq::Proxy::try_from_env() {
            Some(p) => {
                let a = agent(Some(p));
                Net { direct, http: Some(a.clone()), https: Some(a), bypass: vec![] }
            }
            None => Net { direct, http: None, https: None, bypass: vec![] },
        }
    }

    /// The agent for `url`.
    pub fn agent_for(&self, url: &str) -> &Agent {
        let host = host_of(url);
        if is_loopback(&host) || bypassed(&host, &self.bypass) {
            return &self.direct;
        }
        let proxied = if url.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("https:")) { &self.https } else { &self.http };
        proxied.as_ref().unwrap_or(&self.direct)
    }

    /// `GET url` with `Range: bytes=from-[to]` when `range` is given (`to` inclusive).
    pub fn get(&self, url: &str, range: Option<(u64, Option<u64>)>) -> Result<Response<Body>, NetError> {
        let mut req = self.agent_for(url).get(url).header("Accept", "*/*").header("Accept-Encoding", "identity");
        if let Some((a, b)) = range {
            req = req.header("Range", match b {
                Some(b) => format!("bytes={a}-{b}"),
                None => format!("bytes={a}-"),
            });
        }
        req.call().map_err(classify)
    }
}

/// Sort a ureq error into retry / fatal.
pub fn classify(e: ureq::Error) -> NetError {
    use ureq::Error as E;
    let detail = e.to_string();
    match e {
        E::BadUri(_) | E::Http(_) | E::InvalidProxyUrl | E::TooManyRedirects | E::RedirectFailed => NetError::Fatal(format!("The address is not valid — {detail}")),
        E::HostNotFound => NetError::Retry(format!("Server not found (no internet?) — {detail}")),
        E::Timeout(_) => NetError::Retry(format!("The server stopped answering — {detail}")),
        _ => NetError::Retry(format!("Connection problem — {detail}")),
    }
}

/// Classify an HTTP status that is not the one expected.
pub fn status_error(status: u16) -> NetError {
    match status {
        408 | 425 | 429 | 500..=599 => NetError::Retry(format!("The server is busy — HTTP {status}")),
        401 | 403 | 404 | 410 => NetError::Fatal(format!("The server refused the download; the link may have expired (try Refresh address) — HTTP {status}")),
        _ => NetError::Fatal(format!("Unexpected server answer — HTTP {status}")),
    }
}

/// `Content-Range: bytes a-b/total` → `(a, b, total)` (`total` `None` for `*`).
pub fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let v = v.trim();
    let rest = v.strip_prefix("bytes").or_else(|| v.strip_prefix("Bytes"))?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.trim().split_once('-')?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    if b < a {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    if total.is_some_and(|t| b >= t) {
        return None;
    }
    Some((a, b, total))
}

/// What a response says about the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// HTTP status.
    pub status: u16,
    /// `Content-Range` of a 206.
    pub range: Option<(u64, u64, Option<u64>)>,
    /// `Content-Length`.
    pub length: Option<u64>,
    /// `ETag`.
    pub etag: Option<String>,
    /// `Last-Modified`.
    pub last_modified: Option<String>,
    /// File name from `Content-Disposition`.
    pub file_name: Option<String>,
    /// `Content-Type`.
    pub content_type: Option<String>,
    /// URL after redirects.
    pub final_url: String,
}

impl Info {
    /// Read the headers of a response.
    pub fn of(resp: &Response<Body>) -> Info {
        let h = resp.headers();
        let text = |k: &str| h.get(k).map(|v| crate::naming::header_text(v.as_bytes()).trim().to_owned()).filter(|s| !s.is_empty());
        Info {
            status: resp.status().as_u16(),
            range: text("content-range").as_deref().and_then(parse_content_range),
            length: text("content-length").and_then(|s| s.parse().ok()),
            etag: text("etag"),
            last_modified: text("last-modified"),
            file_name: h.get("content-disposition").and_then(|v| crate::naming::content_disposition_filename(v.as_bytes())),
            content_type: text("content-type"),
            final_url: resp.get_uri().to_string(),
        }
    }

    /// Size of the whole file: the `Content-Range` total of a 206, the length of a 200.
    pub fn total(&self) -> Option<u64> {
        match self.status {
            206 => self.range.and_then(|r| r.2),
            200 => self.length,
            _ => None,
        }
    }
}

/// Is the server's file still the one we were downloading? Strong ETags must match, else
/// Last-Modified must match; without validators only the size counts (checked by the caller).
pub fn same_entity(old_etag: Option<&str>, old_lm: Option<&str>, info: &Info) -> bool {
    match (old_etag, info.etag.as_deref()) {
        (Some(a), Some(b)) => return a.trim_start_matches("W/") == b.trim_start_matches("W/"),
        (Some(_), None) => {}
        _ => {}
    }
    match (old_lm, info.last_modified.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-999/1000"), Some((0, 999, Some(1000))));
        assert_eq!(parse_content_range("bytes 500-999/*"), Some((500, 999, None)));
        assert_eq!(parse_content_range("bytes 5-4/10"), None);
        assert_eq!(parse_content_range("bytes 0-10/10"), None);
        assert_eq!(parse_content_range("bytes */1000"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }

    #[test]
    fn proxy_settings() {
        assert_eq!(parse_proxy_server("10.0.0.1:8080"), (Some("http://10.0.0.1:8080".into()), Some("http://10.0.0.1:8080".into())));
        assert_eq!(parse_proxy_server("http=p1:80;https=p2:443;socks=p3:1080"), (Some("http://p1:80".into()), Some("http://p2:443".into())));
        assert_eq!(parse_proxy_server(""), (None, None));
        let list = vec!["<local>".to_owned(), "*.corp.example".to_owned(), "10.1.*".to_owned(), "intranet.org".to_owned()];
        assert!(bypassed("server", &list));
        assert!(bypassed("a.corp.example", &list));
        assert!(bypassed("10.1.2.3", &list));
        assert!(bypassed("intranet.org", &list));
        assert!(!bypassed("example.com", &list));
        assert_eq!(host_of("https://user:pw@Example.COM:8443/x?y"), "example.com");
        assert_eq!(host_of("http://[::1]:80/"), "::1");
        assert!(is_loopback("127.0.0.1") && is_loopback("localhost") && is_loopback("::1"));
        assert!(!is_loopback("example.com"));
    }

    #[test]
    fn statuses_and_validators() {
        assert!(matches!(status_error(503), NetError::Retry(_)));
        assert!(matches!(status_error(429), NetError::Retry(_)));
        assert!(matches!(status_error(404), NetError::Fatal(_)));
        assert!(matches!(status_error(403), NetError::Fatal(_)));
        let info = Info { etag: Some("\"v2\"".into()), last_modified: Some("Mon".into()), ..Default::default() };
        assert!(!same_entity(Some("\"v1\""), None, &info));
        assert!(same_entity(Some("W/\"v2\""), None, &info));
        assert!(same_entity(None, Some("Mon"), &info));
        assert!(!same_entity(None, Some("Tue"), &info));
        assert!(same_entity(None, None, &info));
    }
}
