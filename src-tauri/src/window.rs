//! The window and the local server's page (lexcraft-core's spec §6; docs/plans/m2-shell.md, Part 2):
//! - the shell, not the page, proves the launch secret (`POST /__lexcraft/session`), and sets the cookies it gets in
//!   the window's own store with `set_cookie`; the secret never travels in a URL;
//! - the window stays on its starting page or on the server's exact origin. Cookies ignore ports, so any other
//!   address, another 127.0.0.1 port included, is refused; http(s) and mailto links open in the system browser.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use tauri::webview::cookie::{Cookie, SameSite};
use tauri::Url;

/// What the window does with a navigation.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Not in the window: in the system browser.
    External,
    Deny,
}

/// The shell's own starting page: `tauri://localhost` on macOS, `http(s)://tauri.localhost` on Windows.
fn is_start_page(url: &Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        _ => false,
    }
}

/// The window's first page on the local server: the practices (G-789, Guglielmo 14/12: «Pratiche»). The web's own
/// `/` is the search, a click away in the bar.
pub const FIRST_PAGE: &str = "/pratiche";

/// The address the window opens once the server is READY: the server's exact origin and `FIRST_PAGE`.
pub fn first_page(port: u16) -> Result<Url, String> {
    Url::parse(&format!("http://127.0.0.1:{port}{FIRST_PAGE}")).map_err(|e| e.to_string())
}

/// The server's exact origin: http, host 127.0.0.1, the READY line's port.
pub fn is_server(url: &Url, port: Option<u16>) -> bool {
    port.is_some()
        && url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port() == port
        && url.username().is_empty()
        && url.password().is_none()
}

pub fn decide(url: &Url, port: Option<u16>) -> Decision {
    if is_start_page(url) || is_server(url, port) {
        return Decision::Allow;
    }
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]" | "0.0.0.0"));
    match url.scheme() {
        "http" | "https" if !local => Decision::External,
        "mailto" => Decision::External,
        _ => Decision::Deny,
    }
}

/// The two cookies the shell's exchange returns, as name and value.
pub fn exchange(port: u16, launch: &str) -> Result<Vec<(String, String)>, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("exchange: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let request = format!(
        "POST /__lexcraft/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {launch}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|e| format!("exchange: {e}"))?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).map_err(|e| format!("exchange: {e}"))?;
    parse_exchange(&String::from_utf8_lossy(&response))
}

pub fn parse_exchange(response: &str) -> Result<Vec<(String, String)>, String> {
    let (head, body) = response.split_once("\r\n\r\n").ok_or("exchange: no HTTP answer")?;
    let status = head.lines().next().unwrap_or_default();
    if !status.starts_with("HTTP/1.1 200 ") {
        return Err(format!("exchange: {status}"));
    }
    let json: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("exchange: {e}"))?;
    let cookies: Vec<(String, String)> = json["cookies"]
        .as_array()
        .ok_or("exchange: no cookies")?
        .iter()
        .filter_map(|c| Some((c["name"].as_str()?.to_owned(), c["value"].as_str()?.to_owned())))
        .collect();
    let valid = |s: &str| !s.is_empty() && s.len() <= 200 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if cookies.len() != 2 || !cookies.iter().all(|(n, v)| valid(n) && valid(v)) {
        return Err("exchange: unexpected cookies".into());
    }
    Ok(cookies)
}

/// A cookie as the window must hold it: host 127.0.0.1, path /, HttpOnly, SameSite=Lax.
///
/// Lax, not Strict (measured on WebKit, 2 December 2026): the window goes from its starting page (`tauri://localhost`)
/// to `http://127.0.0.1`, which WebKit treats as another site, and it does not send a Strict cookie on that first
/// navigation. Lax adds nothing an attacker can use here: the cookie exists only in this window's store, the window
/// never goes to another site (`decide`), and the core's port refuses any request another site starts
/// (`Sec-Fetch-Site: cross-site` or `same-site` is a 403).
pub fn window_cookie(name: String, value: String) -> Cookie<'static> {
    Cookie::build((name, value)).domain("127.0.0.1").path("/").http_only(true).same_site(SameSite::Lax).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn the_window_stays_on_the_start_page_or_the_servers_exact_origin() {
        let port = Some(47310);
        for allowed in ["tauri://localhost/index.html", "http://tauri.localhost/", "http://127.0.0.1:47310/dossier/1"] {
            assert_eq!(decide(&url(allowed), port), Decision::Allow, "{allowed}");
        }
        for denied in [
            "http://127.0.0.1:47311/",
            "http://127.0.0.1:47310@evil.example/",
            "http://user:x@127.0.0.1:47310/",
            "https://127.0.0.1:47310/",
            "http://localhost:47310/",
            "http://[::1]:47310/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,x",
        ] {
            assert_ne!(decide(&url(denied), port), Decision::Allow, "{denied}");
        }
        assert_eq!(decide(&url("http://127.0.0.1:47310/"), None), Decision::Deny);
        assert_eq!(decide(&url("https://www.normattiva.it/"), port), Decision::External);
        assert_eq!(decide(&url("mailto:studio@example.it"), port), Decision::External);
        assert_eq!(decide(&url("http://localhost:3000/"), port), Decision::Deny);
    }

    #[test]
    fn the_window_opens_on_the_practices_of_the_servers_exact_origin() {
        let page = first_page(47310).unwrap();
        assert_eq!(page.as_str(), "http://127.0.0.1:47310/pratiche");
        assert_eq!(decide(&page, Some(47310)), Decision::Allow);
    }

    #[test]
    fn the_exchange_takes_exactly_two_plain_cookies() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"cookies\":[{\"name\":\"lexcraft_window\",\"value\":\"abc-_1\"},{\"name\":\"vx_session\",\"value\":\"def\"}],\"attributes\":{}}";
        assert_eq!(parse_exchange(ok).unwrap().len(), 2);
        assert!(parse_exchange("HTTP/1.1 403 Forbidden\r\n\r\nno").is_err());
        assert!(parse_exchange(&ok.replace("abc-_1", "a;b")).is_err());
        assert!(parse_exchange(&ok.replace(",{\"name\":\"vx_session\",\"value\":\"def\"}", "")).is_err());
    }

    #[test]
    fn a_window_cookie_is_for_127_0_0_1_lax_and_http_only() {
        let c = window_cookie("lexcraft_window".into(), "v".into());
        assert_eq!(c.domain(), Some("127.0.0.1"));
        assert_eq!(c.path(), Some("/"));
        assert_eq!(c.http_only(), Some(true));
        assert_eq!(c.same_site(), Some(SameSite::Lax));
    }
}
