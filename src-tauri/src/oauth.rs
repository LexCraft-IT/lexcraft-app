//! The OAuth side of «Accedi a LexCraft online» (G-659): LexCraft's authorization server, as the desktop app talks to it.
//! Discovery, one registration per device, PKCE, the loopback listener and the code and refresh exchanges. Nothing
//! here touches the keychain, the server's stdin or a window: `online.rs` joins them.
//!
//! The contract is section 5 of G-659 (lexcraft-core's spec 2026-12-03-desktop-sources-token-design). Every call is
//! HTTPS with verified certificates, no redirect is followed, and every call has a timeout. No secret is ever logged:
//! errors carry words, never a token, a code or a verifier.

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::time::{Duration, Instant};
use tauri::Url;

/// What the app registers itself as (RFC 7591): the core tells the desktop app from any other client by this.
pub const SOFTWARE_ID: &str = "it.lexcraft.app";
/// What the desktop app asks for (G-659): reading the public sources, the community's glosse (`community:read`,
/// Guglielmo: «no io voglio le glosse anche nell'app»), and publishing there from the reader (`community:write`, G-850).
/// Asking for the last grants nothing: the web's page offers it as a box never ticked in advance (G-851), and the reply
/// names only what was given. An online server that does not know it refuses the whole sign-in, so the core goes online
/// first (lexcraft-core's spec 2026-12-22-app-community-writes-design §4). The server is told with
/// `LEXCRAFT_COMMUNITY_WRITE` (`sidecar::server_command`): the two go together.
pub const SCOPE: &str = "sources:read community:read community:write";
/// How long the loopback listener waits for the browser to come back.
pub const LISTEN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The most bytes of any reply read.
const MAX_REPLY: u64 = 64 * 1024;
/// The most bytes of the browser's request read: a callback's line is a few hundred.
const MAX_REQUEST_HEAD: usize = 8 * 1024;
const MAX_CLIENT_ID: usize = 200;
const MAX_REFRESH_TOKEN: usize = 2048;
const MAX_ACCESS_TOKEN: usize = 512;

// ---------------------------------------------------------------------------------------------------------------------
// The origin and discovery
// ---------------------------------------------------------------------------------------------------------------------

/// LexCraft online's origin, `https://host[:port]`: the only address the shell ever talks to for the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin(String);

impl Origin {
    /// An https origin with nothing after the host (no credentials, path, query or fragment); otherwise None.
    pub fn parse(text: &str) -> Option<Origin> {
        let url = Url::parse(text).ok()?;
        let bare = matches!(url.path(), "" | "/") && url.query().is_none() && url.fragment().is_none();
        let plain = url.username().is_empty() && url.password().is_none();
        (url.scheme() == "https" && url.host_str().is_some() && bare && plain).then(|| Origin(url.origin().ascii_serialization()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `url` is on this origin.
    fn owns(&self, url: &Url) -> bool {
        url.origin().ascii_serialization() == self.0
    }

    /// A plain-HTTP loopback origin, for the tests' stand-in server: the only way an `Origin` is not https.
    #[cfg(test)]
    pub fn loopback(port: u16) -> Origin {
        Origin(format!("http://127.0.0.1:{port}"))
    }

    fn is_https(&self) -> bool {
        self.0.starts_with("https://")
    }
}

/// What discovery (RFC 8414) says, checked: every address is on the build's origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// Exactly as the server writes it: the `iss` of a callback must equal it character for character (RFC 9207).
    pub issuer: String,
    pub authorization: String,
    pub token: String,
    pub registration: String,
    pub revocation: String,
    /// The sources' resource (RFC 8707), `{issuer}/sources`.
    pub resource: String,
}

/// The endpoints in discovery's JSON. The issuer's origin must be the build's; so must every endpoint's, so that a
/// document cannot send the sign-in, or the tokens, anywhere else. Anything missing or odd is an error in words.
pub fn parse_discovery(origin: &Origin, body: &str) -> Result<Endpoints, String> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| "discovery is not JSON".to_owned())?;
    let field = |name: &str| -> Result<(String, Url), String> {
        let text = value.get(name).and_then(|v| v.as_str()).ok_or_else(|| format!("discovery has no {name}"))?;
        let url = Url::parse(text).map_err(|_| format!("discovery's {name} is not an address"))?;
        if !origin.owns(&url) || url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
            return Err(format!("discovery's {name} is not on LexCraft's origin"));
        }
        Ok((text.to_owned(), url))
    };
    let (issuer, issuer_url) = field("issuer")?;
    if issuer_url.query().is_some() {
        return Err("discovery's issuer has a query".into());
    }
    Ok(Endpoints {
        resource: format!("{}/sources", issuer.trim_end_matches('/')),
        issuer,
        authorization: field("authorization_endpoint")?.0,
        token: field("token_endpoint")?.0,
        registration: field("registration_endpoint")?.0,
        revocation: field("revocation_endpoint")?.0,
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------------------------------

/// The one HTTP client: certificates verified (and https only, whatever the origin says), redirects never followed,
/// timeouts on every call, and a 4xx or 5xx answered as an answer, not an error (the caller reads the OAuth error).
pub fn agent(origin: &Origin) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(origin.is_https())
        // No proxy from the environment (HTTPS_PROXY, ALL_PROXY…): the tokens go to LexCraft's address, not through
        // a program the environment named (contract section 6, the same reason the server's variables are removed).
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(CALL_TIMEOUT))
        .user_agent("LexCraft-desktop")
        .build()
        .into()
}

struct Reply {
    status: u16,
    body: String,
}

impl Reply {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn read_reply(response: ureq::http::Response<ureq::Body>) -> Result<Reply, String> {
    let status = response.status().as_u16();
    let body = response.into_body().with_config().limit(MAX_REPLY).read_to_string().map_err(|e| format!("reading the reply: {e}"))?;
    Ok(Reply { status, body })
}

fn get(agent: &ureq::Agent, url: &str) -> Result<Reply, String> {
    read_reply(agent.get(url).header("Accept", "application/json").call().map_err(|e| e.to_string())?)
}

fn post_json(agent: &ureq::Agent, url: &str, body: &str) -> Result<Reply, String> {
    let request = agent.post(url).header("Accept", "application/json").header("Content-Type", "application/json");
    read_reply(request.send(body.as_bytes()).map_err(|e| e.to_string())?)
}

fn post_form(agent: &ureq::Agent, url: &str, form: &[(&str, &str)]) -> Result<Reply, String> {
    read_reply(agent.post(url).header("Accept", "application/json").send_form(form.iter().copied()).map_err(|e| e.to_string())?)
}

/// `GET {origin}/.well-known/oauth-authorization-server`, checked.
pub fn discover(agent: &ureq::Agent, origin: &Origin) -> Result<Endpoints, String> {
    let reply = get(agent, &format!("{}/.well-known/oauth-authorization-server", origin.as_str()))?;
    if !reply.ok() {
        return Err(format!("discovery answered {}", reply.status));
    }
    parse_discovery(origin, &reply.body)
}

// ---------------------------------------------------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------------------------------------------------

/// The registration's JSON (RFC 7591): one public client per device, redirecting to this computer's loopback only.
pub fn registration_body(client_name: &str) -> String {
    serde_json::json!({
        "client_name": client_name,
        "software_id": SOFTWARE_ID,
        "redirect_uris": ["http://127.0.0.1/callback"],
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
    })
    .to_string()
}

/// The `client_id` of a registration's answer: a short printable string.
pub fn parse_registration(body: &str) -> Result<String, String> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| "the registration's answer is not JSON".to_owned())?;
    let id = value.get("client_id").and_then(|v| v.as_str()).unwrap_or_default();
    if id.is_empty() || id.len() > MAX_CLIENT_ID || !id.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("the registration's answer has no usable client_id".into());
    }
    Ok(id.to_owned())
}

/// Registers this device and returns its `client_id`.
pub fn register(agent: &ureq::Agent, endpoints: &Endpoints, client_name: &str) -> Result<String, String> {
    let reply = post_json(agent, &endpoints.registration, &registration_body(client_name))?;
    if reply.status != 200 && reply.status != 201 {
        return Err(format!("the registration answered {}", reply.status));
    }
    parse_registration(&reply.body)
}

// ---------------------------------------------------------------------------------------------------------------------
// PKCE and the authorize request
// ---------------------------------------------------------------------------------------------------------------------

/// The S256 challenge of a verifier (RFC 7636): the base64url of its SHA-256.
pub fn pkce_challenge(verifier: &str) -> String {
    crate::key::base64url(&Sha256::digest(verifier.as_bytes()))
}

/// The address the system browser opens: response_type, client_id, redirect_uri, code_challenge(+method), scope,
/// state and the sources' resource, in that order.
pub fn authorize_url(endpoints: &Endpoints, client_id: &str, redirect_uri: &str, challenge: &str, state: &str) -> Result<String, String> {
    let mut url = Url::parse(&endpoints.authorization).map_err(|_| "the authorization endpoint is not an address".to_owned())?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("scope", SCOPE)
        .append_pair("state", state)
        .append_pair("resource", &endpoints.resource);
    Ok(url.into())
}

// ---------------------------------------------------------------------------------------------------------------------
// The loopback listener
// ---------------------------------------------------------------------------------------------------------------------

/// What the browser's request is.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// `GET /callback` with its parameters read (None where a known one is repeated).
    Callback(Option<Query>),
    /// Any other path.
    NotFound,
    /// `/callback` with a method other than GET.
    WrongMethod,
    /// Not an HTTP request line.
    Malformed,
}

/// The parameters of a callback that matter: each at most once.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub code: Option<String>,
    pub state: Option<String>,
    pub iss: Option<String>,
    pub error: Option<String>,
}

/// Reads the request line of the browser's request: only `GET /callback` is a callback.
pub fn parse_request_line(line: &str) -> Incoming {
    let mut parts = line.trim_end_matches(['\r', '\n']).split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Incoming::Malformed;
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Incoming::Malformed;
    }
    let (path, _) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return Incoming::NotFound;
    }
    if method != "GET" {
        return Incoming::WrongMethod;
    }
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
        return Incoming::Malformed;
    };
    let mut query = Query::default();
    for (key, value) in url.query_pairs() {
        let slot = match key.as_ref() {
            "code" => &mut query.code,
            "state" => &mut query.state,
            "iss" => &mut query.iss,
            "error" => &mut query.error,
            _ => continue,
        };
        if slot.replace(value.into_owned()).is_some() {
            return Incoming::Callback(None);
        }
    }
    Incoming::Callback(Some(query))
}

/// Why a sign-in did not complete.
#[derive(Debug, PartialEq, Eq)]
pub enum FlowError {
    /// The lawyer closed the confirmation, or signed out meanwhile.
    Cancelled,
    /// The browser did not come back within the time.
    TimedOut,
    /// The lawyer declined at LexCraft, or LexCraft refused (the OAuth `error`, as words).
    Declined(String),
    /// The callback's `state` or `iss` is not ours, or a parameter is missing or repeated.
    Mismatch(&'static str),
    /// The network, the listener or a reply that could not be read.
    Failed(String),
    /// LexCraft refused the code or the request.
    Rejected(String),
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The code of a callback, after the checks: `state` exactly ours, then the OAuth `error` if any, then `iss` exactly
/// the issuer's, then a code. The first failing check ends the sign-in.
pub fn check_callback(query: Option<&Query>, state: &str, issuer: &str) -> Result<String, FlowError> {
    let query = query.ok_or(FlowError::Mismatch("a parameter is repeated"))?;
    match &query.state {
        None => return Err(FlowError::Mismatch("no state")),
        Some(got) if !same(got, state) => return Err(FlowError::Mismatch("state is not ours")),
        Some(_) => {}
    }
    if let Some(error) = &query.error {
        return Err(FlowError::Declined(words(error)));
    }
    match &query.iss {
        None => return Err(FlowError::Mismatch("no iss")),
        Some(got) if !same(got, issuer) => return Err(FlowError::Mismatch("iss is not the issuer's")),
        Some(_) => {}
    }
    match &query.code {
        Some(code) if !code.is_empty() => Ok(code.clone()),
        _ => Err(FlowError::Mismatch("no code")),
    }
}

/// An OAuth error code kept as words: short, and only letters, digits and `_`; anything else is «unknown».
fn words(code: &str) -> String {
    if !code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        code.to_owned()
    } else {
        "unknown".into()
    }
}

/// The page's script, run only by the final page of a good sign-in: the browser may refuse to close a tab it did not
/// open, in which case the text on the page says what to do.
const CLOSE_SCRIPT: &str = "<script>setTimeout(function(){window.close()},1500)</script>";

/// The column of LexCraft's icon on its paper tile, inline (the app's own logo, all rights reserved: src-tauri/icons/
/// NOTICE), simplified from the icon's SVG: the tile and the column, without the shadow and the highlight edge.
const LOGO: &str = "<svg class=\"logo\" xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"100 100 824 824\" width=\"88\" height=\"88\" \
    role=\"img\" aria-label=\"LexCraft\"><defs><linearGradient id=\"carta\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\">\
    <stop offset=\"0\" stop-color=\"#F8F6F2\"/><stop offset=\"1\" stop-color=\"#ECE8E1\"/></linearGradient></defs>\
    <rect x=\"100\" y=\"100\" width=\"824\" height=\"824\" rx=\"237\" fill=\"url(#carta)\"/>\
    <g transform=\"translate(512,507) scale(9.5976,5.0514)\"><rect x=\"-12.90\" y=\"-53.45\" width=\"25.80\" height=\"3.85\" fill=\"#2B2A28\"/>\
    <path d=\"M-11.87 -49.90 L11.87 -49.90 L6.00 -43.72 L-6.00 -43.72 Z\" fill=\"#2B2A28\"/>\
    <path d=\"M-6.00 -43.72 L6.00 -43.72 L7.50 45.47 L-7.50 45.47 Z\" fill=\"#8A8478\"/>\
    <rect x=\"-2.74\" y=\"-40.72\" width=\"1.49\" height=\"82.89\" fill=\"#F1EEE8\"/><rect x=\"1.26\" y=\"-40.72\" width=\"1.49\" height=\"82.89\" fill=\"#F1EEE8\"/>\
    <rect x=\"-9.90\" y=\"45.17\" width=\"19.80\" height=\"4.43\" rx=\"2.01\" fill=\"#2B2A28\"/>\
    <rect x=\"-13.90\" y=\"49.30\" width=\"27.80\" height=\"4.15\" fill=\"#2B2A28\"/></g></svg>";

/// What the browser is shown at the end (contract G-659, section 7.4): LexCraft's look (the paper tile's colours, the
/// column, the system's font), a title and a plain sentence. Every word is fixed here: nothing of the request is ever
/// put in the page. `close` adds the script that tries to close the tab; `hint` is the second line, if any.
fn page(title: &str, message: &str, hint: Option<&str>, close: bool) -> String {
    let hint = hint.map(|text| format!("<p class=\"hint\">{text}</p>")).unwrap_or_default();
    format!(
        "<!doctype html><html lang=\"it\"><head><meta charset=\"utf-8\"><title>{title}</title>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <style>html{{height:100%}}\
         body{{margin:0;min-height:100%;display:flex;align-items:center;justify-content:center;\
         background:linear-gradient(#F8F6F2,#ECE8E1);color:#2B2A28;\
         font-family:system-ui,-apple-system,'Segoe UI',sans-serif;text-align:center}}\
         main{{max-width:30rem;padding:2rem 1.25rem}}\
         .logo{{filter:drop-shadow(0 6px 10px rgba(0,0,0,.18))}}\
         h1{{font-size:1.6rem;font-weight:600;margin:1.5rem 0 .75rem}}\
         p{{font-size:1.05rem;line-height:1.5;margin:.5rem 0}}\
         .hint{{color:#8A8478;font-size:.95rem}}</style></head>\
         <body><main>{LOGO}<h1>{title}</h1><p>{message}</p>{hint}</main>{script}</body></html>",
        script = if close { CLOSE_SCRIPT } else { "" }
    )
}

/// The page of a good sign-in.
fn done_page() -> String {
    page("Fatto", "LexCraft è collegato al tuo account. Puoi chiudere questa scheda e tornare all'app.", None, true)
}

/// The page of a sign-in that did not complete: a plain reason, and where to go on.
fn failed_page(reason: &str) -> String {
    page("Accesso non riuscito", reason, Some("Riprova dall'app."), false)
}

/// The page of any other request to the listener (a favicon, a stray program).
fn stray_page(message: &str) -> String {
    page("LexCraft", message, None, false)
}

/// The browser's final page is LexCraft's own: no network, no frame, no fonts or scripts but its own inline ones.
const PAGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:";

fn respond(mut stream: TcpStream, status: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: {PAGE_CSP}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body.as_bytes())).and_then(|_| stream.flush());
    let _ = stream.shutdown(Shutdown::Both);
}

/// How long one connection may take to send its request line, from the moment it is accepted: the limit is on the
/// connection, not on each read, so a client that sends a byte at a time cannot hold the wait for ever.
const CONNECTION_TIME: Duration = Duration::from_secs(3);
/// How often a read gives way to ask whether the sign-in was cancelled.
const READ_SLICE: Duration = Duration::from_millis(100);

/// Reads the head of the browser's request (up to the blank line, the limit, or `until`); None if the request line
/// never comes whole, or the sign-in is cancelled meanwhile.
fn read_head(stream: &mut TcpStream, until: Instant, cancelled: &dyn Fn() -> bool) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while head.len() < MAX_REQUEST_HEAD && !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || cancelled() {
            break;
        }
        let _ = stream.set_read_timeout(Some(left.min(READ_SLICE)));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => head.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted) => {}
            Err(_) => break,
        }
    }
    (head.contains(&b'\n')).then(|| String::from_utf8_lossy(&head).into_owned())
}

/// A good callback whose answer to the browser is still to come: the page says «Fatto» only once the code has been
/// exchanged (`answer`), never before. Dropped unanswered, the browser's connection closes.
#[derive(Debug)]
pub struct Pending {
    code: String,
    stream: TcpStream,
}

impl Pending {
    pub fn code(&self) -> &str {
        &self.code
    }

    #[cfg(test)]
    pub(crate) fn from_stream(code: &str, stream: TcpStream) -> Pending {
        Pending { code: code.to_owned(), stream }
    }

    /// Answers the browser: «Fatto» if the sign-in is done, else «Accesso non riuscito» with the plain `reason` (fixed
    /// words, never what the request or LexCraft said).
    pub fn answer(self, outcome: Result<(), &str>) {
        match outcome {
            Ok(()) => respond(self.stream, "200 OK", &done_page()),
            Err(reason) => respond(self.stream, "400 Bad Request", &failed_page(reason)),
        }
    }
}

/// One connection: Some(result) when it was the callback (the first one decides, once), None for anything else. A
/// callback that is refused is answered here; a good one is answered by the caller, after the exchange.
fn handle(mut stream: TcpStream, state: &str, issuer: &str, until: Instant, cancelled: &dyn Fn() -> bool) -> Option<Result<Pending, FlowError>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let head = read_head(&mut stream, until, cancelled)?;
    let line = head.lines().next().unwrap_or_default();
    match parse_request_line(line) {
        Incoming::NotFound => respond(stream, "404 Not Found", &stray_page("Pagina non trovata.")),
        Incoming::WrongMethod => respond(stream, "405 Method Not Allowed", &stray_page("Richiesta non valida.")),
        Incoming::Malformed => respond(stream, "400 Bad Request", &stray_page("Richiesta non valida.")),
        Incoming::Callback(query) => {
            return Some(match check_callback(query.as_ref(), state, issuer) {
                Ok(code) => Ok(Pending { code, stream }),
                Err(error) => {
                    match &error {
                        FlowError::Declined(_) => respond(stream, "200 OK", &failed_page("L'accesso è stato annullato o rifiutato.")),
                        _ => respond(stream, "400 Bad Request", &failed_page("La risposta non era quella attesa: non è stato salvato nulla.")),
                    }
                    Err(error)
                }
            });
        }
    }
    None
}

/// Waits for `GET /callback` on the listener, up to `deadline`, and returns its code with the browser's connection
/// still open. The first callback decides: its `state` and `iss` are checked, and a refused one is answered at once
/// with LexCraft's own error page; a good one is answered by the caller (`Pending::answer`) when the code's exchange
/// is over. Other requests (a favicon, a stray program) get an error page and do not end the wait. `cancelled` is
/// asked every 50 ms.
pub fn wait_for_callback(listener: &TcpListener, state: &str, issuer: &str, deadline: Instant, cancelled: &dyn Fn() -> bool) -> Result<Pending, FlowError> {
    wait_for_callback_within(listener, state, issuer, deadline, cancelled, CONNECTION_TIME)
}

/// `wait_for_callback` with the time one connection gets: that, and never past `deadline`.
fn wait_for_callback_within(
    listener: &TcpListener,
    state: &str,
    issuer: &str,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    connection_time: Duration,
) -> Result<Pending, FlowError> {
    listener.set_nonblocking(true).map_err(|e| FlowError::Failed(e.to_string()))?;
    loop {
        if cancelled() {
            return Err(FlowError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(FlowError::TimedOut);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(result) = handle(stream, state, issuer, (Instant::now() + connection_time).min(deadline), cancelled) {
                    return result;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(FlowError::Failed(e.to_string())),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------------------------------------

/// What the token endpoint gave.
#[derive(Debug, PartialEq, Eq)]
pub struct Tokens {
    /// base64url, at most 512 characters: what the server's stdin line takes.
    pub access: String,
    /// Always there from a code; a refresh may omit it (then the one held stays).
    pub refresh: Option<String>,
    /// Unix seconds.
    pub expires_at: u64,
    /// The reply's `scope` (space-separated in OAuth), each one `[a-z:]+`; None when the reply has none. See
    /// `granted_scopes`.
    pub scopes: Option<Vec<String>>,
}

impl Tokens {
    /// What the token grants for the server's line: the reply's scopes, else `fallback` (what a refresh already held),
    /// else `sources:read` only (contract G-659, section 7.4).
    pub fn granted_scopes(&self, fallback: Option<&[String]>) -> Vec<String> {
        match (&self.scopes, fallback) {
            (Some(scopes), _) if !scopes.is_empty() => scopes.clone(),
            (_, Some(held)) if !held.is_empty() => held.to_vec(),
            _ => vec![crate::sidecar::DEFAULT_SCOPE.to_owned()],
        }
    }
}

/// The scopes of a reply's `scope`: space-separated, those that are `[a-z:]+` kept once each, at most `MAX_SCOPES`.
/// A scope the server would not read is dropped here, never passed on.
fn parse_scopes(text: &str) -> Vec<String> {
    let mut scopes: Vec<String> = Vec::new();
    for scope in text.split_whitespace().filter(|scope| crate::sidecar::is_scope(scope)) {
        if scopes.len() < crate::sidecar::MAX_SCOPES && !scopes.iter().any(|known| known == scope) {
            scopes.push(scope.to_owned());
        }
    }
    scopes
}

/// Why a token request did not give tokens.
#[derive(Debug, PartialEq, Eq)]
pub enum TokenError {
    /// `invalid_grant`: the refresh token is no longer any good.
    Invalid,
    /// `invalid_client`: the server does not know this registration (and so no token made under it).
    InvalidClient,
    /// The network, a 5xx, a 429, or a reply that could not be read: try again later, keep what is held.
    Transient(String),
    /// Any other refusal: the OAuth error code as words.
    Rejected(String),
}

/// The tokens in a successful reply, checked: a Bearer token the server's stdin line can carry, a positive lifetime.
pub fn parse_tokens(body: &str, now: u64) -> Result<Tokens, String> {
    let value: serde_json::Value = serde_json::from_str(body).map_err(|_| "the token reply is not JSON".to_owned())?;
    let text = |name: &str| value.get(name).and_then(|v| v.as_str());
    let access = text("access_token").unwrap_or_default();
    if access.is_empty() || access.len() > MAX_ACCESS_TOKEN || !access.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err("the token reply has no usable access token".into());
    }
    if !text("token_type").is_some_and(|t| t.eq_ignore_ascii_case("bearer")) {
        return Err("the token reply is not a Bearer token".into());
    }
    let lifetime = value.get("expires_in").and_then(|v| v.as_u64()).filter(|s| (1..=86_400).contains(s)).ok_or("the token reply has no usable lifetime")?;
    let refresh = match value.get("refresh_token") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(r)) if !r.is_empty() && r.len() <= MAX_REFRESH_TOKEN && r.bytes().all(|b| b.is_ascii_graphic()) => Some(r.clone()),
        Some(_) => return Err("the token reply has an unusable refresh token".into()),
    };
    let scopes = match value.get("scope") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) => Some(parse_scopes(text)),
        Some(_) => return Err("the token reply has an unusable scope".into()),
    };
    Ok(Tokens { access: access.to_owned(), refresh, expires_at: now + lifetime, scopes })
}

fn token_result(reply: Result<Reply, String>, now: u64) -> Result<Tokens, TokenError> {
    let reply = reply.map_err(TokenError::Transient)?;
    if reply.ok() {
        return parse_tokens(&reply.body, now).map_err(TokenError::Transient);
    }
    if reply.status >= 500 || reply.status == 429 {
        return Err(TokenError::Transient(format!("the token endpoint answered {}", reply.status)));
    }
    let error = serde_json::from_str::<serde_json::Value>(&reply.body).ok().and_then(|v| v.get("error").and_then(|e| e.as_str()).map(words));
    match error.as_deref() {
        Some("invalid_grant") => Err(TokenError::Invalid),
        Some("invalid_client") => Err(TokenError::InvalidClient),
        Some(other) => Err(TokenError::Rejected(other.to_owned())),
        None => Err(TokenError::Rejected(format!("status {}", reply.status))),
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

/// The code's exchange (form: grant_type, code, code_verifier, redirect_uri, client_id, resource).
pub fn exchange_code(agent: &ureq::Agent, endpoints: &Endpoints, client_id: &str, code: &str, verifier: &str, redirect_uri: &str) -> Result<Tokens, TokenError> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("resource", endpoints.resource.as_str()),
    ];
    let tokens = token_result(post_form(agent, &endpoints.token, &form), now_unix())?;
    // A code's answer without a refresh token cannot be kept: nothing would come of the sign-in.
    match tokens.refresh {
        Some(_) => Ok(tokens),
        None => Err(TokenError::Rejected("no refresh token".into())),
    }
}

/// The refresh (form: grant_type, refresh_token, client_id, resource): the refresh token rotates at every use.
pub fn refresh_tokens(agent: &ureq::Agent, endpoints: &Endpoints, client_id: &str, refresh_token: &str) -> Result<Tokens, TokenError> {
    let form = [("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", client_id), ("resource", endpoints.resource.as_str())];
    token_result(post_form(agent, &endpoints.token, &form), now_unix())
}

/// Revokes a refresh token (RFC 7009), best effort: whatever happens, the shell forgets it.
pub fn revoke(agent: &ureq::Agent, endpoints: &Endpoints, client_id: &str, refresh_token: &str) -> Result<(), String> {
    let form = [("token", refresh_token), ("token_type_hint", "refresh_token"), ("client_id", client_id)];
    let reply = post_form(agent, &endpoints.revocation, &form)?;
    if reply.ok() {
        Ok(())
    } else {
        Err(format!("the revocation answered {}", reply.status))
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The whole sign-in
// ---------------------------------------------------------------------------------------------------------------------

/// A sign-in that got its tokens, and the browser still waiting for its answer: the caller answers it
/// (`Pending::answer`) once it has kept the tokens, so that «Fatto» is never said for a sign-in that did not hold.
#[derive(Debug)]
pub struct Signed {
    pub tokens: Tokens,
    pub browser: Pending,
}

/// The sign-in once the lawyer has confirmed: listener, authorize address, browser, callback, code exchange. `open`
/// opens an address in the system browser (it is given the same address again if the caller asks to bring the tab back,
/// so the caller keeps it while the listener lives); `listening_over` is called when the listener is closed, right
/// after the callback; `cancelled` ends the wait. Nothing is kept here: the tokens go back, with the browser's open
/// connection when the exchange succeeded (a failed exchange is answered here, «Accesso non riuscito»).
pub fn sign_in(
    agent: &ureq::Agent,
    endpoints: &Endpoints,
    client_id: &str,
    open: &dyn Fn(&str) -> Result<(), String>,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    listening_over: &dyn Fn(),
) -> Result<Signed, FlowError> {
    let random = |what: &str| crate::key::random_urlsafe().map_err(|e| FlowError::Failed(format!("{what}: {e}")));
    let verifier = random("verifier")?;
    let state = random("state")?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| FlowError::Failed(format!("the loopback listener: {e}")))?;
    let port = listener.local_addr().map_err(|e| FlowError::Failed(e.to_string()))?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let url = authorize_url(endpoints, client_id, &redirect_uri, &pkce_challenge(&verifier), &state).map_err(FlowError::Failed)?;
    open(&url).map_err(|e| FlowError::Failed(format!("the browser: {e}")))?;
    let pending = wait_for_callback(&listener, &state, &endpoints.issuer, Instant::now() + timeout, cancelled)?;
    // One callback only: nothing else is accepted from here on, while the browser waits for its answer.
    drop(listener);
    listening_over();
    let tokens = exchange_code(agent, endpoints, client_id, pending.code(), &verifier, &redirect_uri);
    // A refused exchange is told to the browser now, in plain, fixed words (it waited at most the token endpoint's
    // timeout). A good one is not: «Fatto» waits for the caller to have kept the tokens.
    match tokens {
        Ok(tokens) => Ok(Signed { tokens, browser: pending }),
        Err(error) => {
            pending.answer(Err(match &error {
                TokenError::Transient(_) => "Non riesco a raggiungere LexCraft online.",
                _ => "LexCraft non ha accettato l'accesso.",
            }));
            Err(match error {
                TokenError::Invalid => FlowError::Rejected("invalid_grant".into()),
                TokenError::InvalidClient => FlowError::Rejected("invalid_client".into()),
                TokenError::Transient(why) => FlowError::Failed(why),
                TokenError::Rejected(why) => FlowError::Rejected(why),
            })
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn endpoints(base: &str) -> Endpoints {
        Endpoints {
            issuer: base.into(),
            authorization: format!("{base}/oauth/authorize"),
            token: format!("{base}/oauth/token"),
            registration: format!("{base}/oauth/register"),
            revocation: format!("{base}/oauth/revoke"),
            resource: format!("{base}/sources"),
        }
    }

    #[test]
    fn the_origin_is_https_and_nothing_else() {
        let ok = |text: &str| Origin::parse(text).map(|o| o.as_str().to_owned());
        assert_eq!(ok("https://example.org").as_deref(), Some("https://example.org"));
        assert_eq!(ok("https://example.org/").as_deref(), Some("https://example.org"));
        assert_eq!(ok("https://example.org:8443").as_deref(), Some("https://example.org:8443"));
        assert_eq!(ok("HTTPS://Example.ORG:443").as_deref(), Some("https://example.org"));
        for bad in [
            "http://example.org",
            "ftp://example.org",
            "example.org",
            "https://",
            "https://user@example.org",
            "https://user:pw@example.org",
            "https://example.org/path",
            "https://example.org/?q=1",
            "https://example.org/#f",
            "http://127.0.0.1:3000",
            "",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn discovery_must_stay_on_the_origin() {
        let origin = Origin::parse("https://example.org").unwrap();
        let doc = |issuer: &str, token: &str| {
            serde_json::json!({
                "issuer": issuer,
                "authorization_endpoint": "https://example.org/oauth/authorize",
                "token_endpoint": token,
                "registration_endpoint": "https://example.org/oauth/register",
                "revocation_endpoint": "https://example.org/oauth/revoke",
                "introspection_endpoint": "https://example.org/oauth/introspect",
            })
            .to_string()
        };
        let found = parse_discovery(&origin, &doc("https://example.org", "https://example.org/oauth/token")).unwrap();
        assert_eq!(found, endpoints("https://example.org"));
        // A trailing slash on the issuer is kept for `iss`, not doubled in the resource.
        let slash = parse_discovery(&origin, &doc("https://example.org/", "https://example.org/oauth/token")).unwrap();
        assert_eq!((slash.issuer.as_str(), slash.resource.as_str()), ("https://example.org/", "https://example.org/sources"));
        // Another host for the issuer, or for any endpoint, or no https: refused.
        assert!(parse_discovery(&origin, &doc("https://evil.example", "https://example.org/oauth/token")).is_err());
        assert!(parse_discovery(&origin, &doc("https://example.org", "https://evil.example/oauth/token")).is_err());
        assert!(parse_discovery(&origin, &doc("https://example.org", "http://example.org/oauth/token")).is_err());
        assert!(parse_discovery(&origin, &doc("https://example.org", "https://example.org:444/oauth/token")).is_err());
        assert!(parse_discovery(&origin, &doc("https://example.org", "/oauth/token")).is_err());
        assert!(parse_discovery(&origin, &doc("https://example.org?x=1", "https://example.org/oauth/token")).is_err());
        assert!(parse_discovery(&origin, "[]").is_err());
        assert!(parse_discovery(&origin, "not json").is_err());
        assert!(parse_discovery(&origin, r#"{"issuer":"https://example.org"}"#).is_err());
    }

    #[test]
    fn the_registration_body_is_the_contracts() {
        let body: serde_json::Value = serde_json::from_str(&registration_body("LexCraft — MacBook (macOS 27.2)")).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "client_name": "LexCraft — MacBook (macOS 27.2)",
                "software_id": "it.lexcraft.app",
                "redirect_uris": ["http://127.0.0.1/callback"],
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
            })
        );
    }

    #[test]
    fn a_registration_answer_needs_a_plain_client_id() {
        assert_eq!(parse_registration(r#"{"client_id":"abc-123","client_id_issued_at":1}"#).as_deref(), Ok("abc-123"));
        for bad in [r#"{}"#, r#"{"client_id":""}"#, r#"{"client_id":"a b"}"#, r#"{"client_id":5}"#, "nope", &format!(r#"{{"client_id":"{}"}}"#, "a".repeat(201))] {
            assert!(parse_registration(bad).is_err(), "{bad}");
        }
    }

    /// base64url(SHA-256(verifier)), the value of a known verifier computed apart with `openssl dgst -sha256` and
    /// Python's hashlib.
    #[test]
    fn the_s256_challenge_is_base64url_of_the_sha256() {
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p0r_wW1gFWFOEjXk"), "RIjCl_XrVKA3UPW8CRaWD4HKf3uVoydIwP9tVM9tbo4");
        let verifier = crate::key::random_urlsafe().unwrap();
        assert_eq!(verifier.len(), 43);
        assert_eq!(pkce_challenge(&verifier).len(), 43);
    }

    #[test]
    fn the_authorize_url_carries_exactly_the_contracts_parameters() {
        let url = authorize_url(&endpoints("https://example.org"), "cid", "http://127.0.0.1:5555/callback", "CHAL", "ST_ATE").unwrap();
        assert_eq!(
            url,
            "https://example.org/oauth/authorize?response_type=code&client_id=cid&redirect_uri=http%3A%2F%2F127.0.0.1%3A5555%2Fcallback\
             &code_challenge=CHAL&code_challenge_method=S256&scope=sources%3Aread+community%3Aread+community%3Awrite&state=ST_ATE&resource=https%3A%2F%2Fexample.org%2Fsources"
        );
    }

    #[test]
    fn only_get_callback_is_a_callback() {
        assert_eq!(parse_request_line("GET /favicon.ico HTTP/1.1"), Incoming::NotFound);
        assert_eq!(parse_request_line("GET / HTTP/1.1"), Incoming::NotFound);
        assert_eq!(parse_request_line("GET /callback/ HTTP/1.1"), Incoming::NotFound);
        assert_eq!(parse_request_line("GET /x/callback HTTP/1.1"), Incoming::NotFound);
        assert_eq!(parse_request_line("POST /callback?code=a HTTP/1.1"), Incoming::WrongMethod);
        assert_eq!(parse_request_line("get /callback?code=a HTTP/1.1"), Incoming::WrongMethod);
        assert_eq!(parse_request_line("GET /callback?code=a"), Incoming::Malformed);
        assert_eq!(parse_request_line("GET /callback?code=a HTTP/1.1 extra"), Incoming::Malformed);
        assert_eq!(parse_request_line("GET callback HTTP/1.1"), Incoming::Malformed);
        assert_eq!(parse_request_line("GET http://127.0.0.1/callback HTTP/1.1"), Incoming::Malformed);
        assert_eq!(parse_request_line("GET /callback?code=a HTTP/2"), Incoming::Malformed);
        assert_eq!(parse_request_line(""), Incoming::Malformed);
    }

    #[test]
    fn the_callback_query_is_read_once_and_decoded() {
        let query = |line: &str| match parse_request_line(line) {
            Incoming::Callback(query) => query,
            other => panic!("{other:?}"),
        };
        let q = query("GET /callback?code=a%2Bb&state=S_1&iss=https%3A%2F%2Fexample.org&other=1 HTTP/1.1\r\n").unwrap();
        assert_eq!(
            q,
            Query { code: Some("a+b".into()), state: Some("S_1".into()), iss: Some("https://example.org".into()), error: None }
        );
        let q = query("GET /callback?error=access_denied&state=S HTTP/1.1").unwrap();
        assert_eq!((q.error.as_deref(), q.code), (Some("access_denied"), None));
        assert_eq!(query("GET /callback HTTP/1.1"), Some(Query::default()));
        // A known parameter twice, even with the same value, is refused.
        for line in [
            "GET /callback?code=a&code=b&state=S HTTP/1.1",
            "GET /callback?code=a&state=S&state=S HTTP/1.1",
            "GET /callback?state=S&iss=x&iss=x HTTP/1.1",
            "GET /callback?error=a&error=b HTTP/1.1",
        ] {
            assert_eq!(query(line), None, "{line}");
        }
    }

    #[test]
    fn the_callback_is_checked_for_state_then_error_then_issuer_then_code() {
        let issuer = "https://example.org";
        let good = Query { code: Some("c".into()), state: Some("S".into()), iss: Some(issuer.into()), error: None };
        assert_eq!(check_callback(Some(&good), "S", issuer), Ok("c".into()));
        let with = |f: &dyn Fn(&mut Query)| {
            let mut q = Query { code: Some("c".into()), state: Some("S".into()), iss: Some(issuer.into()), error: None };
            f(&mut q);
            check_callback(Some(&q), "S", issuer)
        };
        assert!(matches!(with(&|q| q.state = None), Err(FlowError::Mismatch("no state"))));
        assert!(matches!(with(&|q| q.state = Some("s".into())), Err(FlowError::Mismatch("state is not ours"))));
        assert!(matches!(with(&|q| q.state = Some("SS".into())), Err(FlowError::Mismatch(_))));
        assert!(matches!(with(&|q| q.iss = None), Err(FlowError::Mismatch("no iss"))));
        assert!(matches!(with(&|q| q.iss = Some("https://example.org/".into())), Err(FlowError::Mismatch(_))));
        assert!(matches!(with(&|q| q.iss = Some("https://evil.example".into())), Err(FlowError::Mismatch(_))));
        assert!(matches!(with(&|q| q.code = None), Err(FlowError::Mismatch("no code"))));
        assert!(matches!(with(&|q| q.code = Some(String::new())), Err(FlowError::Mismatch("no code"))));
        assert_eq!(with(&|q| q.error = Some("access_denied".into())), Err(FlowError::Declined("access_denied".into())));
        assert_eq!(with(&|q| q.error = Some("<script>".into())), Err(FlowError::Declined("unknown".into())));
        // An error with a wrong state is still a mismatch: nobody but us may end this sign-in.
        let wrong = Query { error: Some("access_denied".into()), state: Some("X".into()), ..Query::default() };
        assert!(matches!(check_callback(Some(&wrong), "S", issuer), Err(FlowError::Mismatch(_))));
        assert!(matches!(check_callback(None, "S", issuer), Err(FlowError::Mismatch(_))));
    }

    #[test]
    fn tokens_are_read_strictly() {
        let reply = |access: &str, extra: &str| format!(r#"{{"access_token":"{access}","token_type":"Bearer","expires_in":600{extra}}}"#);
        let t = parse_tokens(&reply("abc_DEF-123", r#","refresh_token":"r.t-1","scope":"sources:read""#), 1000).unwrap();
        assert_eq!(
            t,
            Tokens { access: "abc_DEF-123".into(), refresh: Some("r.t-1".into()), expires_at: 1600, scopes: Some(vec!["sources:read".into()]) }
        );
        assert_eq!(parse_tokens(&reply("abc", ""), 1000).unwrap().refresh, None);
        assert!(parse_tokens(&reply("a b", ""), 0).is_err());
        assert!(parse_tokens(&reply("a.b", ""), 0).is_err());
        assert!(parse_tokens(&reply("", ""), 0).is_err());
        assert!(parse_tokens(&reply(&"a".repeat(513), ""), 0).is_err());
        assert!(parse_tokens(&reply("abc", r#","refresh_token":"has space""#), 0).is_err());
        assert!(parse_tokens(&reply("abc", r#","refresh_token":5"#), 0).is_err());
        assert!(parse_tokens(r#"{"access_token":"abc","token_type":"mac","expires_in":600}"#, 0).is_err());
        assert!(parse_tokens(r#"{"access_token":"abc","token_type":"bearer","expires_in":600}"#, 0).is_ok());
        for lifetime in ["0", "-1", "86401", r#""600""#, "1.5", "null"] {
            let body = format!(r#"{{"access_token":"abc","token_type":"Bearer","expires_in":{lifetime}}}"#);
            assert!(parse_tokens(&body, 0).is_err(), "{lifetime}");
        }
        assert!(parse_tokens("nope", 0).is_err());
    }

    #[test]
    fn a_token_refusal_says_whether_the_grant_is_gone() {
        let refusal = |status: u16, body: &str| token_result(Ok(Reply { status, body: body.into() }), 0);
        assert_eq!(refusal(400, r#"{"error":"invalid_grant"}"#), Err(TokenError::Invalid));
        assert_eq!(refusal(401, r#"{"error":"invalid_client"}"#), Err(TokenError::InvalidClient));
        assert_eq!(refusal(400, r#"{"error":"invalid_target"}"#), Err(TokenError::Rejected("invalid_target".into())));
        assert_eq!(refusal(400, r#"{"error":"<b>"}"#), Err(TokenError::Rejected("unknown".into())));
        assert_eq!(refusal(400, "not json"), Err(TokenError::Rejected("status 400".into())));
        assert!(matches!(refusal(500, ""), Err(TokenError::Transient(_))));
        assert!(matches!(refusal(429, r#"{"error":"invalid_grant"}"#), Err(TokenError::Transient(_))));
        // A 3xx is no answer: never followed, never trusted.
        assert_eq!(refusal(302, ""), Err(TokenError::Rejected("status 302".into())));
        assert!(matches!(token_result(Err("timed out".into()), 0), Err(TokenError::Transient(_))));
    }

    // ---- the listener, on this computer's loopback --------------------------------------------------------------

    fn browser(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    fn listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[test]
    fn the_listener_returns_a_good_callbacks_code_and_answers_when_told() {
        let (listener, port) = listener();
        let client = std::thread::spawn(move || {
            // Strays first: they get a page and do not end the wait.
            let stray = browser(port, "GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            assert!(stray.starts_with("HTTP/1.1 404"), "{stray}");
            let post = browser(port, "POST /callback?code=c&state=S&iss=I HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n");
            assert!(post.starts_with("HTTP/1.1 405"), "{post}");
            browser(port, "GET /callback?code=the-code&state=S&iss=https%3A%2F%2Fexample.org HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        });
        let pending = wait_for_callback(&listener, "S", "https://example.org", soon(), &|| false).unwrap();
        assert_eq!(pending.code(), "the-code");
        // The browser waits: nothing has been said to it yet.
        std::thread::sleep(Duration::from_millis(200));
        assert!(!client.is_finished());
        pending.answer(Ok(()));
        let answer = client.join().unwrap();
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.contains("charset=utf-8"), "{answer}");
        assert!(answer.contains("<title>Fatto</title>"), "{answer}");
        assert!(answer.contains("LexCraft è collegato al tuo account. Puoi chiudere questa scheda e tornare all'app."), "{answer}");
        // The page is fixed text: nothing of the request is reflected.
        assert!(!answer.contains("the-code"), "{answer}");
    }

    #[test]
    fn the_listener_ends_at_the_first_callback_if_it_is_not_ours() {
        for (query, wanted) in [
            ("code=c&state=OTHER&iss=https%3A%2F%2Fexample.org", "state"),
            ("code=c&state=S&iss=https%3A%2F%2Fevil.example", "iss"),
            ("code=c&state=S", "iss"),
            ("code=c&code=d&state=S&iss=https%3A%2F%2Fexample.org", "repeated"),
            ("state=S&iss=https%3A%2F%2Fexample.org", "code"),
        ] {
            let (listener, port) = listener();
            let request = format!("GET /callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let client = std::thread::spawn(move || browser(port, &request));
            let error = wait_for_callback(&listener, "S", "https://example.org", soon(), &|| false).unwrap_err();
            assert!(matches!(error, FlowError::Mismatch(_)), "{query}: {error:?}");
            assert!(format!("{error:?}").contains(wanted), "{query}: {error:?}");
            let answer = client.join().unwrap();
            assert!(answer.starts_with("HTTP/1.1 400") && answer.contains("Accesso non riuscito") && answer.contains("Riprova dall'app."), "{answer}");
            assert!(!answer.contains("Fatto") && !answer.contains("<script"), "{answer}");
        }
    }

    #[test]
    fn a_refusal_at_lexcraft_is_a_quiet_end() {
        let (listener, port) = listener();
        let client = std::thread::spawn(move || browser(port, "GET /callback?error=access_denied&state=S&iss=x HTTP/1.1\r\n\r\n"));
        let error = wait_for_callback(&listener, "S", "https://example.org", soon(), &|| false).unwrap_err();
        assert_eq!(error, FlowError::Declined("access_denied".into()));
        let answer = client.join().unwrap();
        assert!(answer.contains("<title>Accesso non riuscito</title>") && answer.contains("annullato"), "{answer}");
        assert!(answer.contains("Riprova dall'app.") && !answer.contains("<script"), "{answer}");
    }

    #[test]
    fn the_listener_gives_up_on_time_and_when_cancelled() {
        let (listener, _) = listener();
        let t0 = Instant::now();
        let error = wait_for_callback(&listener, "S", "I", Instant::now() + Duration::from_millis(150), &|| false).unwrap_err();
        assert_eq!(error, FlowError::TimedOut);
        assert!(t0.elapsed() < Duration::from_secs(5));
        let error = wait_for_callback(&listener, "S", "I", soon(), &|| true).unwrap_err();
        assert_eq!(error, FlowError::Cancelled);
    }

    /// A client that sends one byte at a time, never finishing: `read` timeouts would restart at every byte.
    fn dripping(port: u16, for_how_long: Duration) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let end = Instant::now() + for_how_long;
            for byte in b"GET /callback?code=slow".iter().cycle() {
                if Instant::now() >= end || stream.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        })
    }

    #[test]
    fn a_slow_client_holds_the_wait_for_its_connection_time_only() {
        let (listener, port) = listener();
        let slow = dripping(port, Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(100));
        let real = std::thread::spawn(move || browser(port, "GET /callback?code=real&state=S&iss=I HTTP/1.1\r\n\r\n"));
        let t0 = Instant::now();
        let code = wait_for_callback_within(&listener, "S", "I", soon(), &|| false, Duration::from_millis(500)).unwrap().code().to_owned();
        assert_eq!(code, "real");
        assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
        real.join().unwrap();
        drop(slow);
    }

    #[test]
    fn a_slow_client_does_not_keep_a_cancelled_sign_in_waiting() {
        let (listener, port) = listener();
        let _slow = dripping(port, Duration::from_secs(8));
        let t0 = Instant::now();
        let cancelled = || t0.elapsed() > Duration::from_millis(400);
        let error = wait_for_callback_within(&listener, "S", "I", soon(), &cancelled, Duration::from_secs(30)).unwrap_err();
        assert_eq!(error, FlowError::Cancelled);
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_slow_client_does_not_run_past_the_whole_deadline() {
        let (listener, port) = listener();
        let _slow = dripping(port, Duration::from_secs(8));
        let t0 = Instant::now();
        let error = wait_for_callback_within(&listener, "S", "I", Instant::now() + Duration::from_millis(600), &|| false, Duration::from_secs(30)).unwrap_err();
        assert_eq!(error, FlowError::TimedOut);
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
    }

    #[test]
    fn a_silent_connection_does_not_stall_the_wait_for_ever() {
        let (listener, port) = listener();
        // A browser's speculative connection that never sends anything, then the real callback.
        let idle = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let client = std::thread::spawn(move || browser(port, "GET /callback?code=c&state=S&iss=I HTTP/1.1\r\n\r\n"));
        assert_eq!(wait_for_callback(&listener, "S", "I", soon(), &|| false).map(|pending| pending.code().to_owned()), Ok("c".into()));
        client.join().unwrap();
        drop(idle);
    }

    /// What the browser is told: the head and the body of an answer.
    fn split(answer: &str) -> (&str, &str) {
        answer.split_once("\r\n\r\n").expect("an HTTP answer")
    }

    #[test]
    fn the_final_page_is_lexcrafts_own_and_closes_itself() {
        let page = done_page();
        assert!(page.starts_with("<!doctype html><html lang=\"it\">") && page.contains("<meta charset=\"utf-8\">"));
        assert!(page.contains("<title>Fatto</title>") && page.contains("<h1>Fatto</h1>"));
        assert!(page.contains("<p>LexCraft è collegato al tuo account. Puoi chiudere questa scheda e tornare all'app.</p>"));
        // The look: the paper tile's colours, the text colour, the system font, the column logo inline.
        for wanted in ["#F8F6F2", "#ECE8E1", "#2B2A28", "system-ui", "<svg", "</svg>", "aria-label=\"LexCraft\""] {
            assert!(page.contains(wanted), "{wanted}");
        }
        // It tries to close the tab after 1.5 s, and loads nothing from anywhere.
        assert!(page.contains("setTimeout(function(){window.close()},1500)"));
        assert_eq!(page.matches("<script>").count(), 1);
        // The one address in it is the SVG's own namespace, which is no request; with it set aside, none is left.
        let xmlns = "xmlns=\"http://www.w3.org/2000/svg\"";
        assert_eq!(page.matches(xmlns).count(), 1);
        let rest = page.replace(xmlns, "");
        for outside in ["http://", "https://", "src=", "href=", "@import", "url(http", "<iframe", "<link"] {
            assert!(!rest.contains(outside), "{outside}");
        }
    }

    #[test]
    fn a_page_that_failed_says_why_and_never_closes_itself() {
        for page in [
            failed_page("L'accesso è stato annullato o rifiutato."),
            failed_page("La risposta non era quella attesa: non è stato salvato nulla."),
        ] {
            assert!(page.contains("<title>Accesso non riuscito</title>") && page.contains("<h1>Accesso non riuscito</h1>"));
            assert!(page.contains("Riprova dall'app.") && page.contains("<svg"));
            assert!(!page.contains("<script") && !page.contains("window.close") && !page.contains("Fatto"));
        }
        let stray = stray_page("Pagina non trovata.");
        assert!(stray.contains("Pagina non trovata.") && !stray.contains("<script") && !stray.contains("Fatto"));
    }

    #[test]
    fn the_browser_gets_the_contracts_csp_on_every_answer_and_nothing_of_its_request() {
        assert_eq!(PAGE_CSP, "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src data:");
        let hostile = "%3Cscript%3Ealert(1)%3C%2Fscript%3E%22%3E%3Cimg%20src%3Dx%3E";
        let payload = "<script>alert(1)</script>";
        for (query, status) in [
            (format!("code={hostile}&state=S&iss=https%3A%2F%2Fexample.org"), "200"),
            (format!("code={hostile}&state={hostile}&iss={hostile}"), "400"),
            (format!("error={hostile}&state=S&iss={hostile}"), "200"),
            (format!("error=access_denied&state=S&iss={hostile}&code={hostile}"), "200"),
            (format!("code=a&code={hostile}&state=S"), "400"),
        ] {
            let (listener, port) = listener();
            let request = format!("GET /callback?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            let client = std::thread::spawn(move || browser(port, &request));
            if let Ok(pending) = wait_for_callback(&listener, "S", "https://example.org", soon(), &|| false) {
                pending.answer(Ok(()));
            }
            let answer = client.join().unwrap();
            let (head, body) = split(&answer);
            assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{query}: {head}");
            assert!(head.contains(&format!("Content-Security-Policy: {PAGE_CSP}\r\n")), "{head}");
            assert!(head.contains("Cache-Control: no-store") && head.contains("X-Content-Type-Options: nosniff") && head.contains("Referrer-Policy: no-referrer"));
            assert!(head.contains(&format!("Content-Length: {}", body.len())), "{head}");
            for echoed in [payload, hostile, "alert(1)", "<img", "access_denied", "example.org"] {
                assert!(!answer.contains(echoed), "{query}: {echoed} is in the answer");
            }
        }
        // Strays get the same head and the same look.
        let (listener, port) = listener();
        let client = std::thread::spawn(move || {
            let stray = browser(port, &format!("GET /{hostile} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"));
            browser(port, "GET /callback?code=c&state=S&iss=I HTTP/1.1\r\n\r\n");
            stray
        });
        if let Ok(pending) = wait_for_callback(&listener, "S", "I", soon(), &|| false) {
            pending.answer(Ok(()));
        }
        let stray = client.join().unwrap();
        let (head, body) = split(&stray);
        assert!(head.starts_with("HTTP/1.1 404") && head.contains(PAGE_CSP) && body.contains("<svg") && !stray.contains("alert"));
    }

    #[test]
    fn scopes_are_read_from_the_reply_and_only_those_the_server_reads() {
        let reply = |extra: &str| format!(r#"{{"access_token":"abc","token_type":"Bearer","expires_in":600{extra}}}"#);
        let scopes = |extra: &str| parse_tokens(&reply(extra), 0).unwrap().scopes;
        assert_eq!(scopes(r#","scope":"sources:read community:read""#), Some(vec!["sources:read".into(), "community:read".into()]));
        assert_eq!(scopes(r#","scope":"  sources:read   sources:read ""#), Some(vec!["sources:read".into()]));
        // Ones the server would not read are dropped; what is left is what is granted.
        assert_eq!(scopes(r#","scope":"sources:read Evil,scope a=b""#), Some(vec!["sources:read".into()]));
        assert_eq!(scopes(r#","scope":"""#), Some(vec![]));
        assert_eq!(scopes(""), None);
        assert_eq!(scopes(r#","scope":null"#), None);
        assert!(parse_tokens(&reply(r#","scope":["sources:read"]"#), 0).is_err());
        assert!(parse_tokens(&reply(r#","scope":5"#), 0).is_err());
        let many = (0..40).map(|n| format!("a{}", ":".repeat(n + 1))).collect::<Vec<_>>().join(" ");
        assert!(parse_scopes(&many).len() <= crate::sidecar::MAX_SCOPES);
    }

    #[test]
    fn a_token_without_scope_grants_the_sources_only() {
        let tokens = |scopes: Option<Vec<String>>| Tokens { access: "a".into(), refresh: None, expires_at: 1, scopes };
        let words = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(tokens(None).granted_scopes(None), words(&["sources:read"]));
        assert_eq!(tokens(Some(vec![])).granted_scopes(None), words(&["sources:read"]));
        assert_eq!(tokens(Some(words(&["sources:read", "community:read"]))).granted_scopes(None), words(&["sources:read", "community:read"]));
        // A reply that says nothing keeps what a renewal already held; one that says something wins.
        let held = words(&["sources:read", "community:read"]);
        assert_eq!(tokens(None).granted_scopes(Some(&held)), held);
        assert_eq!(tokens(Some(words(&["sources:read"]))).granted_scopes(Some(&held)), words(&["sources:read"]));
        assert_eq!(tokens(None).granted_scopes(Some(&[])), words(&["sources:read"]));
    }

    // ---- the whole flow, against a stand-in authorization server on this computer's loopback ----------------------

    /// A one-thread HTTP server answering from a table of (method, path) to (status, body); it records each request's
    /// head and body. Plain HTTP, only in these tests (`Origin::loopback`).
    pub(crate) struct Stub {
        pub(crate) port: u16,
        pub(crate) seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    }

    impl Stub {
        pub(crate) fn start(routes: Vec<(&'static str, &'static str, u16, String)>) -> Stub {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            // «{base}» in a reply names the stand-in itself.
            let base = format!("http://127.0.0.1:{port}");
            let routes: Vec<_> = routes.into_iter().map(|(m, p, s, b)| (m, p, s, b.replace("{base}", &base))).collect();
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = std::sync::Arc::clone(&seen);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { return };
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head_end, length) = loop {
                        let n = stream.read(&mut chunk).unwrap_or(0);
                        raw.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&raw).into_owned();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let length = text[..end]
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if raw.len() >= end + 4 + length {
                                break (end + 4, length);
                            }
                        }
                        if n == 0 {
                            break (raw.len(), 0);
                        }
                    };
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    let body = text.get(head_end..head_end + length).unwrap_or_default().to_owned();
                    log.lock().unwrap().push((line.clone(), body));
                    let mut words = line.split(' ');
                    let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
                    let found = routes.iter().find(|(m, p, _, _)| *m == method && *p == path);
                    let (status, reply) = found.map(|(_, _, s, b)| (*s, b.clone())).unwrap_or((404, "{}".into()));
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                }
            });
            Stub { port, seen }
        }
    }

    fn form_value(body: &str, key: &str) -> Option<String> {
        Url::parse(&format!("http://x/?{body}")).unwrap().query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
    }

    #[test]
    fn the_whole_sign_in_against_a_stand_in_server() {
        let token_reply = r#"{"access_token":"ACC_tok-1","token_type":"Bearer","expires_in":600,"refresh_token":"REF.tok","scope":"sources:read"}"#;
        let stub = Stub::start(vec![("POST", "/oauth/token", 200, token_reply.into())]);
        let base = format!("http://127.0.0.1:{}", stub.port);
        let origin = Origin::loopback(stub.port);
        let eps = endpoints(&base);
        let agent = agent(&origin);

        // The "browser": reads the authorize address, checks it, and returns to the redirect with code, state and iss.
        let opened: std::sync::Arc<std::sync::Mutex<Option<String>>> = Default::default();
        let (seen, issuer) = (std::sync::Arc::clone(&opened), eps.issuer.clone());
        let open = move |url: &str| -> Result<(), String> {
            *seen.lock().unwrap() = Some(url.to_owned());
            let url = Url::parse(url).unwrap();
            let get = |k: &str| url.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.into_owned()).unwrap();
            assert_eq!(get("response_type"), "code");
            assert_eq!(get("code_challenge_method"), "S256");
            assert_eq!(get("scope"), "sources:read community:read community:write");
            assert_eq!(get("client_id"), "cid");
            assert_eq!(get("resource"), format!("{issuer}/sources"));
            let redirect = Url::parse(&get("redirect_uri")).unwrap();
            assert_eq!((redirect.scheme(), redirect.host_str(), redirect.path()), ("http", Some("127.0.0.1"), "/callback"));
            let port = redirect.port().unwrap();
            let mut back = Url::parse(&format!("http://127.0.0.1:{port}/callback")).unwrap();
            back.query_pairs_mut().append_pair("code", "CODE1").append_pair("state", &get("state")).append_pair("iss", &issuer);
            let request = format!("GET {}?{} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n", back.path(), back.query().unwrap());
            std::thread::spawn(move || {
                browser(port, &request);
            });
            Ok(())
        };
        let over = std::sync::atomic::AtomicUsize::new(0);
        let listening_over = || {
            over.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        };
        let Signed { tokens, browser } = sign_in(&agent, &eps, "cid", &open, Duration::from_secs(10), &|| false, &listening_over).unwrap();
        assert_eq!(over.load(std::sync::atomic::Ordering::SeqCst), 1, "the caller is told once that the listener is closed");
        browser.answer(Ok(()));
        assert_eq!(tokens.access, "ACC_tok-1");
        assert_eq!(tokens.refresh.as_deref(), Some("REF.tok"));
        assert!(tokens.expires_at > now_unix() + 590);

        // The exchange was a form with the contract's fields, and the verifier matches the challenge that was sent.
        let seen = stub.seen.lock().unwrap();
        let (line, body) = &seen[0];
        assert_eq!(line, "POST /oauth/token HTTP/1.1");
        assert_eq!(form_value(body, "grant_type").as_deref(), Some("authorization_code"));
        assert_eq!(form_value(body, "code").as_deref(), Some("CODE1"));
        assert_eq!(form_value(body, "client_id").as_deref(), Some("cid"));
        assert_eq!(form_value(body, "resource"), Some(format!("{base}/sources")));
        let redirect_uri = form_value(body, "redirect_uri").unwrap();
        assert!(redirect_uri.starts_with("http://127.0.0.1:") && redirect_uri.ends_with("/callback"));
        let url = Url::parse(opened.lock().unwrap().as_ref().unwrap()).unwrap();
        let challenge = url.query_pairs().find(|(k, _)| k == "code_challenge").unwrap().1.into_owned();
        assert_eq!(pkce_challenge(&form_value(body, "code_verifier").unwrap()), challenge);
    }

    /// The "browser" of a sign-in: follows the authorize address back to the redirect with a good callback, and keeps
    /// what it was answered, with whether the token endpoint had answered by then.
    fn returning_browser(
        issuer: String,
        answers: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>,
        exchanged: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> impl Fn(&str) -> Result<(), String> {
        move |url: &str| {
            let url = Url::parse(url).unwrap();
            let get = |k: &str| url.query_pairs().find(|(key, _)| key == k).map(|(_, v)| v.into_owned()).unwrap();
            let port = Url::parse(&get("redirect_uri")).unwrap().port().unwrap();
            let mut back = Url::parse(&format!("http://127.0.0.1:{port}/callback")).unwrap();
            back.query_pairs_mut().append_pair("code", "CODE1").append_pair("state", &get("state")).append_pair("iss", &issuer);
            let request = format!("GET {}?{} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n", back.path(), back.query().unwrap());
            let (answers, exchanged) = (std::sync::Arc::clone(&answers), std::sync::Arc::clone(&exchanged));
            std::thread::spawn(move || {
                let answer = browser(port, &request);
                answers.lock().unwrap().push((answer, exchanged.load(std::sync::atomic::Ordering::SeqCst)));
            });
            Ok(())
        }
    }

    #[test]
    fn the_browser_waits_for_the_caller_and_hears_fatto_only_when_told() {
        // A token endpoint that takes its time: the browser must still be waiting while it thinks.
        let token = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = token.local_addr().unwrap().port();
        let exchanged: std::sync::Arc<std::sync::atomic::AtomicBool> = Default::default();
        let flag = std::sync::Arc::clone(&exchanged);
        std::thread::spawn(move || {
            let (mut stream, _) = token.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
            let mut sink = [0u8; 4096];
            while stream.read(&mut sink).map(|n| n > 0).unwrap_or(false) {}
            std::thread::sleep(Duration::from_millis(400));
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            let reply = r#"{"access_token":"ACC","token_type":"Bearer","expires_in":600,"refresh_token":"REF"}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
        });
        let base = format!("http://127.0.0.1:{port}");
        let answers: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>> = Default::default();
        let open = returning_browser(base.clone(), std::sync::Arc::clone(&answers), std::sync::Arc::clone(&exchanged));
        let Signed { tokens, browser } =
            sign_in(&agent(&Origin::loopback(port)), &endpoints(&base), "cid", &open, Duration::from_secs(10), &|| false, &|| ()).unwrap();
        assert_eq!(tokens.access, "ACC");
        // The exchange is over and the tokens are in hand, but the caller has not kept them yet: the browser still waits.
        std::thread::sleep(Duration::from_millis(300));
        assert!(answers.lock().unwrap().is_empty(), "«Fatto» before the caller said so");
        browser.answer(Ok(()));
        wait_until_answered(&answers);
        let answers = answers.lock().unwrap();
        assert_eq!(answers.len(), 1);
        let (page, after_exchange) = &answers[0];
        assert!(*after_exchange, "the browser was answered before the token endpoint was");
        assert!(page.starts_with("HTTP/1.1 200 OK") && page.contains("<title>Fatto</title>"), "{page}");
        assert!(page.contains("window.close()") && page.contains(PAGE_CSP), "{page}");
        assert!(!page.contains("CODE1") && !page.contains("ACC"), "nothing of the code or the tokens is shown");
    }

    fn wait_until_answered(answers: &std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while answers.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the browser was never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_good_callback_whose_exchange_fails_is_told_so_not_fatto() {
        for (status, body, reason) in [
            (400, r#"{"error":"invalid_grant"}"#, "LexCraft non ha accettato l'accesso."),
            (401, r#"{"error":"invalid_client"}"#, "LexCraft non ha accettato l'accesso."),
            (400, r#"{"error":"<script>alert(1)</script>"}"#, "LexCraft non ha accettato l'accesso."),
            (503, "{}", "Non riesco a raggiungere LexCraft online."),
            // A reply that is a success but not usable (no refresh token) is no sign-in either.
            (200, r#"{"access_token":"ACC","token_type":"Bearer","expires_in":600}"#, "LexCraft non ha accettato l'accesso."),
        ] {
            let stub = Stub::start(vec![("POST", "/oauth/token", status, body.into())]);
            let base = format!("http://127.0.0.1:{}", stub.port);
            let answers: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>> = Default::default();
            let open = returning_browser(base.clone(), std::sync::Arc::clone(&answers), Default::default());
            let result = sign_in(&agent(&Origin::loopback(stub.port)), &endpoints(&base), "cid", &open, Duration::from_secs(10), &|| false, &|| ());
            assert!(result.is_err(), "{status} {body}");
            wait_until_answered(&answers);
            let answers = answers.lock().unwrap();
            let (page, _) = &answers[0];
            assert!(page.starts_with("HTTP/1.1 400"), "{page}");
            assert!(page.contains("<title>Accesso non riuscito</title>") && page.contains(reason) && page.contains("Riprova dall'app."), "{page}");
            assert!(!page.contains("Fatto") && !page.contains("<script>"), "{status} {body}: {page}");
            assert!(page.contains(PAGE_CSP) && !page.contains("alert(1)") && !page.contains("invalid_"), "{page}");
        }
    }

    #[test]
    fn a_wrong_callback_never_reaches_the_token_endpoint() {
        let stub = Stub::start(vec![("POST", "/oauth/token", 200, "{}".into())]);
        let origin = Origin::loopback(stub.port);
        let eps = endpoints(&format!("http://127.0.0.1:{}", stub.port));
        let open = |url: &str| -> Result<(), String> {
            let url = Url::parse(url).unwrap();
            let redirect = url.query_pairs().find(|(k, _)| k == "redirect_uri").unwrap().1.into_owned();
            let port = Url::parse(&redirect).unwrap().port().unwrap();
            std::thread::spawn(move || {
                browser(port, "GET /callback?code=C&state=forged&iss=x HTTP/1.1\r\n\r\n");
            });
            Ok(())
        };
        let error = sign_in(&agent(&origin), &eps, "cid", &open, Duration::from_secs(10), &|| false, &|| ()).unwrap_err();
        assert!(matches!(error, FlowError::Mismatch(_)), "{error:?}");
        assert!(stub.seen.lock().unwrap().is_empty());
    }

    fn discovery_doc(base: &str) -> String {
        serde_json::json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/oauth/authorize"),
            "token_endpoint": format!("{base}/oauth/token"),
            "registration_endpoint": format!("{base}/oauth/register"),
            "revocation_endpoint": format!("{base}/oauth/revoke"),
        })
        .to_string()
    }

    #[test]
    fn discovery_and_registration_over_the_wire() {
        let stub = Stub::start(vec![
            ("GET", "/.well-known/oauth-authorization-server", 200, discovery_doc("{base}")),
            ("POST", "/oauth/register", 201, r#"{"client_id":"device-1"}"#.into()),
            ("POST", "/oauth/revoke", 200, "{}".into()),
        ]);
        let origin = Origin::loopback(stub.port);
        let agent = agent(&origin);
        let found = discover(&agent, &origin).unwrap();
        assert_eq!(found, endpoints(origin.as_str()));
        assert_eq!(register(&agent, &found, "LexCraft — test").unwrap(), "device-1");
        assert!(revoke(&agent, &found, "device-1", "REF").is_ok());
        let seen = stub.seen.lock().unwrap();
        assert_eq!(seen[0].0, "GET /.well-known/oauth-authorization-server HTTP/1.1");
        assert_eq!(seen[1].0, "POST /oauth/register HTTP/1.1");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&seen[1].1).unwrap()["software_id"], "it.lexcraft.app");
        assert_eq!(form_value(&seen[2].1, "token").as_deref(), Some("REF"));
        assert_eq!(form_value(&seen[2].1, "token_type_hint").as_deref(), Some("refresh_token"));
        assert_eq!(form_value(&seen[2].1, "client_id").as_deref(), Some("device-1"));
    }

    #[test]
    fn a_redirect_is_never_followed() {
        // The stand-in answers 302 to any path; the client must report it, not go there.
        let target = Stub::start(vec![("GET", "/elsewhere", 200, "{}".into())]);
        let location = format!("http://127.0.0.1:{}/elsewhere", target.port);
        let redirecting = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = redirecting.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in redirecting.incoming() {
                let mut stream = stream.unwrap();
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = write!(stream, "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let origin = Origin::loopback(port);
        let error = discover(&agent(&origin), &origin).unwrap_err();
        assert!(error.contains("302"), "{error}");
        assert!(target.seen.lock().unwrap().is_empty());
    }
}
