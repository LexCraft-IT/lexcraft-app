//! The local server (lexcraft-core's `src/local/main.ts`), started and stopped by the shell (lexcraft-core's spec §6;
//! docs/plans/m2-shell.md, Part 2).
//!
//! It is spawned from Rust with `std::process`, not through the shell plugin:
//! - the page gets no permission to spawn anything;
//! - the shell holds the server's stdin, whose end is the server's signal to stop (and, after the launch line, the way
//!   the online sign-in hands it the access token: `ServerInput`);
//! - on Windows no job object ties the server's life to the shell's (spec §10.3): the stdin contract does.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The fixed port, so the page's origin and its local storage stay the same across launches (the server tries the
/// next four if it is taken).
pub const PREFERRED_PORT: u16 = 47310;
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_GRACE: Duration = Duration::from_secs(3);
const TAIL_LINES: usize = 20;

/// Where the server and its data are.
pub struct Paths {
    pub node: PathBuf,
    pub main: PathBuf,
    pub web: PathBuf,
    pub data: PathBuf,
    pub log: PathBuf,
    /// The practices' folder (G-629); without it the server keeps folders off.
    pub folder: Option<PathBuf>,
    /// LexCraft online's origin (G-659), an https origin the build was given; without it the server never forwards.
    pub online_origin: Option<String>,
}

/// A running server, stopped when dropped.
pub struct Server {
    pub port: u16,
    child: Child,
    input: ServerInput,
}

/// The server's stdin, shared: the shell writes lines to it after the launch line, and closing it stops the server.
/// Cloning gives another way to write, never another way to close: only the server's own `stop` closes it.
#[derive(Clone)]
pub struct ServerInput(Arc<Mutex<Option<Box<dyn Write + Send>>>>);

impl ServerInput {
    pub(crate) fn new(writer: impl Write + Send + 'static) -> Self {
        ServerInput(Arc::new(Mutex::new(Some(Box::new(writer)))))
    }

    /// Writes one line (the text without its newline) and flushes. An error when the server has stopped.
    #[cfg(test)]
    pub fn send_line(&self, line: &str) -> std::io::Result<()> {
        self.send_lines(&[line])
    }

    /// Writes these lines, in order, in one write under one lock (nothing can come between them), and flushes. An error
    /// when the server has stopped.
    pub fn send_lines(&self, lines: &[&str]) -> std::io::Result<()> {
        debug_assert!(lines.iter().all(|line| !line.contains('\n')));
        let mut guard = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let writer = guard.as_mut().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the server has stopped"))?;
        writer.write_all(lines.iter().map(|line| format!("{line}\n")).collect::<String>().as_bytes())?;
        writer.flush()
    }

    /// Closes it: the server's signal to stop. Waits for a writer for a moment only: a writer blocked on a server that
    /// reads nothing must not keep the shell from stopping it (the kill that follows frees the writer).
    fn close(&self, patience: Duration) {
        let deadline = Instant::now() + patience;
        loop {
            match self.0.try_lock() {
                Ok(mut guard) => return drop(guard.take()),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => return drop(poisoned.into_inner().take()),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                Err(std::sync::TryLockError::WouldBlock) => return,
            }
        }
    }

    fn is_open(&self) -> bool {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some()
    }
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are read through Debug, into the log
pub enum StartError {
    Io(std::io::Error),
    /// The server ended before READY; its last lines of stderr (it logs no secret).
    Exited { code: Option<i32>, stderr: String },
    NoReady,
}

impl From<std::io::Error> for StartError {
    fn from(error: std::io::Error) -> Self {
        StartError::Io(error)
    }
}

/// The port of `LEXCRAFT_READY port=<n> ready_ms=<t>`, or None for any other line.
pub fn parse_ready(line: &str) -> Option<u16> {
    let rest = line.trim().strip_prefix("LEXCRAFT_READY port=")?;
    let (port, ready) = rest.split_once(" ready_ms=")?;
    ready.parse::<u64>().ok()?;
    port.parse::<u16>().ok().filter(|port| *port > 0)
}

/// The first line on the server's stdin.
pub fn launch_line(key: &str, launch: &str) -> String {
    format!("key={key} launch={launch}\n")
}

/// Why the server asks for an access token (`LEXCRAFT_ACCESS_NEEDED reason=…`, G-659).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessReason {
    /// It holds none.
    Missing,
    /// The one it holds is past its time.
    Expired,
    /// LexCraft online answered 401 to a forwarded request.
    Refused,
    /// The lawyer pressed «Collega» in the page: sign in at once, without the native confirmation (the page has
    /// already shown the privacy sentence), whether or not a token is held (the page may ask for more scopes).
    User,
    /// The glosse need a token (lexcraft-core's local contract, G-678): renew with the refresh token kept, and never open
    /// a sign-in for them.
    Quiet,
}

/// The longest path of LexCraft online the page may ask to open (the core's `OPEN_WEB_MAX_LENGTH`).
const OPEN_WEB_MAX: usize = 512;

/// Whether a path may be joined to LexCraft online's origin and opened (the core's `webPagePath`, checked again here):
/// one leading `/` (never `//` or `/\`, which a browser reads as another host), printable ASCII with no space or
/// backslash, at most `OPEN_WEB_MAX` bytes.
pub fn web_page_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= OPEN_WEB_MAX
        && bytes[0] == b'/'
        && !matches!(bytes.get(1), Some(b'/' | b'\\'))
        && bytes.iter().all(|byte| (0x21..=0x7e).contains(byte) && *byte != b'\\')
}

/// The path of `LEXCRAFT_OPEN_WEB path=<path>` (the page asked to open a page of LexCraft online, spec
/// 2026-12-13-search-two-views §3.3), when it is one `web_page_path` allows; None for any other line.
pub fn parse_open_web(line: &str) -> Option<String> {
    let path = line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_OPEN_WEB path=")?;
    web_page_path(path).then(|| path.to_owned())
}

/// The address to open: the build's online origin (bare, `https://host`) and the checked path.
pub fn web_page_url(origin: &str, path: &str) -> Option<String> {
    web_page_path(path).then(|| format!("{origin}{path}"))
}

/// The reason of `LEXCRAFT_ACCESS_NEEDED reason=<missing|expired|refused|user|quiet>`, or None for any other line.
pub fn parse_access_needed(line: &str) -> Option<AccessReason> {
    match line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_ACCESS_NEEDED reason=")? {
        "missing" => Some(AccessReason::Missing),
        "expired" => Some(AccessReason::Expired),
        "refused" => Some(AccessReason::Refused),
        "user" => Some(AccessReason::User),
        "quiet" => Some(AccessReason::Quiet),
        _ => None,
    }
}

/// The longest access token the server reads (base64url).
const MAX_ACCESS_TOKEN: usize = 512;

/// What a token without a `scope` in its reply is taken to grant (contract G-659, section 7.4).
pub const DEFAULT_SCOPE: &str = "sources:read";
/// The longest scope the server reads, and the most it takes on one line (contract section 7.1: the core reads
/// `[a-z:]{1,40}(,[a-z:]{1,40}){0,7}` and drops the whole line for more).
pub const MAX_SCOPE_LEN: usize = 40;
pub const MAX_SCOPES: usize = 8;

/// A scope as the server reads it: `[a-z:]+`.
pub fn is_scope(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_SCOPE_LEN && text.bytes().all(|b| b.is_ascii_lowercase() || b == b':')
}

/// `access=<token> expires=<unix seconds> scopes=<scope>[,<scope>…]`: the current access token and what it grants, as
/// the server reads it (section 7.1). No scopes means `sources:read`. None for a token that is not base64url or is too
/// long, or a scope that is not `[a-z:]+`: the server would ignore the line, so it is never sent.
pub fn access_line(token: &str, expires: u64, scopes: &[String]) -> Option<String> {
    let valid = !token.is_empty() && token.len() <= MAX_ACCESS_TOKEN && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid || scopes.len() > MAX_SCOPES || !scopes.iter().all(|scope| is_scope(scope)) {
        return None;
    }
    let scopes = if scopes.is_empty() { DEFAULT_SCOPE.to_owned() } else { scopes.join(",") };
    Some(format!("access={token} expires={expires} scopes={scopes}"))
}

/// `access=<token> expires=<unix seconds>`: the line as the first version of the contract has it, with no scopes.
pub fn plain_access_line(token: &str, expires: u64) -> Option<String> {
    access_line(token, expires, &[]).map(|_| format!("access={token} expires={expires}"))
}

/// The two lines that give the server an access token, in the order they are written: the plain one, then the one with
/// `scopes=`. Two lines because the shell may run with a core that does not yet read `scopes=`: that core (lexcraft-core
/// v1.74.0, which accepts only `access=<token> expires=<n>` and drops any other line with a warning on stderr that
/// never carries the token) takes the first and drops the second, so it still has its token; a core that reads
/// `scopes=` takes both, and the last, with the scopes, is the one that stands. None for what `access_line` refuses.
pub fn access_lines(token: &str, expires: u64, scopes: &[String]) -> Option<[String; 2]> {
    Some([plain_access_line(token, expires)?, access_line(token, expires, scopes)?])
}

/// `access=`: signed out, the server forgets the token at once.
pub const SIGNED_OUT_LINE: &str = "access=";

/// The environment variables that weaken Node's TLS or reroute its traffic. The server talks to LexCraft online with
/// the lawyer's access token: if the environment this shell was started from turned certificate checks off, added a
/// certificate authority or a proxy, that token could be read on the way. They are removed from the server's
/// environment, on every platform (G-659, contract section 6).
pub const NODE_TLS_VARIABLES: [&str; 4] = ["NODE_TLS_REJECT_UNAUTHORIZED", "NODE_EXTRA_CA_CERTS", "NODE_OPTIONS", "NODE_USE_ENV_PROXY"];

/// The command that runs the server, with its environment: what it needs, and nothing that weakens its TLS.
/// V8's flags for the server (G-618: the cap is read on private bytes, with the window open and used). A young
/// generation of 1 MB per semi-space: measured on macOS at rest, Node's footprint goes from 141 to 106 MB and start-up
/// stays as quick; the write-heavy peak drops with it. `--jitless` and `--lite-mode` were tried and refused: the server
/// does not start without WebAssembly (Prisma).
pub const NODE_FLAGS: [&str; 1] = ["--max-semi-space-size=1"];

fn server_command(paths: &Paths) -> Command {
    let mut command = Command::new(&paths.node);
    command
        .args(NODE_FLAGS)
        .arg(&paths.main)
        .env("LEXCRAFT_DATA_DIR", &paths.data)
        .env("LEXCRAFT_WEB_DIR", &paths.web)
        .env("LEXCRAFT_PORT", PREFERRED_PORT.to_string())
        .envs(paths.folder.iter().map(|folder| ("LEXCRAFT_FOLDER_DIR", folder.as_os_str())))
        .current_dir(&paths.data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in NODE_TLS_VARIABLES {
        command.env_remove(name);
    }
    // The server forwards to LexCraft online only where the build says so: a variable of the same name in the
    // environment this shell was started from never turns that on.
    match &paths.online_origin {
        Some(origin) => command.env("LEXCRAFT_ONLINE_ORIGIN", origin),
        None => command.env_remove("LEXCRAFT_ONLINE_ORIGIN"),
    };
    // The sign-in asks for the permission to publish in the community (`oauth::SCOPE`, G-850), so the server offers it.
    // It says nothing without an online origin.
    command.env("LEXCRAFT_COMMUNITY_WRITE", "1");
    // «Impostazioni → Informazioni» (Guglielmo, 17 Dec 2026): this app's version and the day it was built (build.rs),
    // which the server's /version gives the web; never one from the environment the shell was started from.
    command.env("LEXCRAFT_APP_VERSION", env!("CARGO_PKG_VERSION"));
    command.env("LEXCRAFT_APP_BUILT", env!("LEXCRAFT_BUILD_DATE"));
    // Whether this build updates itself: the page then shows «Cerca aggiornamenti» (`LEXCRAFT_UPDATES_CHECK`).
    if crate::updater::enabled() {
        command.env("LEXCRAFT_APP_UPDATES", "1");
    } else {
        command.env_remove("LEXCRAFT_APP_UPDATES");
    }
    command
}

/// Starts the server and waits for its READY line. Its notices (`LEXCRAFT_NOTIFY`) go to `on_notice`, its asks for
/// an access token (`LEXCRAFT_ACCESS_NEEDED`) to `on_needed`, its asks for a file (`LEXCRAFT_PICK`) to `on_pick`, and
/// its lines about the AI applications' connections (`LEXCRAFT_MCP_*`, read strictly by `mcp::parse_line`) to `on_mcp`,
/// the lawyer's choices about the sources (`LEXCRAFT_SOURCES_SETTINGS`, `scrapers::parse_settings`) to `on_settings`,
/// «Cancella i dati di questo computer» (`LEXCRAFT_WIPE`, `wipe::parse_line`) to `on_wipe`, and the password of an archive
/// of «Esporta tutto» to keep (`LEXCRAFT_ARCHIVE_PASSWORD`, `archive::parse_line`) to `on_archive`;
/// all run on the thread that reads its stdout, so they must not block.
pub fn start(
    paths: &Paths,
    key: &str,
    launch: &str,
    on_notice: impl Fn(crate::notify::Notice) + Send + 'static,
    on_needed: impl Fn(AccessReason) + Send + 'static,
    on_pick: impl Fn(crate::pick::Request) + Send + 'static,
    on_mcp: impl Fn(crate::mcp::Event) + Send + 'static,
    on_open_web: impl Fn(String) + Send + 'static,
    on_settings: impl Fn(crate::scrapers::Settings) + Send + 'static,
    on_wipe: impl Fn(crate::wipe::Request) + Send + 'static,
    on_account: impl Fn(crate::account::Line) + Send + 'static,
    on_archive: impl Fn(crate::archive::Request) + Send + 'static,
) -> Result<Server, StartError> {
    std::fs::create_dir_all(&paths.data)?;
    if let Some(dir) = paths.log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut command = server_command(paths);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin.write_all(launch_line(key, launch).as_bytes())?;
    stdin.flush()?;
    let input = ServerInput::new(stdin);

    // stderr to the log for the server's whole life, its last lines kept for an error message.
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let mut log = OpenOptions::new().create(true).append(true).open(&paths.log)?;
    let stderr = child.stderr.take().expect("piped stderr");
    let kept = Arc::clone(&tail);
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = writeln!(log, "{line}");
            let mut kept = kept.lock().unwrap();
            if kept.len() == TAIL_LINES {
                kept.pop_front();
            }
            kept.push_back(line);
        }
    });
    // stdout: the READY line, then drained so the server never blocks on a full pipe.
    let stdout = child.stdout.take().expect("piped stdout");
    let (ready, port) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(port) = parse_ready(&line) {
                let _ = ready.send(port);
            } else if let Some(notice) = crate::notify::parse_notify(&line) {
                on_notice(notice);
            } else if let Some(reason) = parse_access_needed(&line) {
                on_needed(reason);
            } else if let Some(request) = crate::pick::parse_pick(&line) {
                on_pick(request);
            } else if let Some(event) = crate::mcp::parse_line(&line) {
                on_mcp(event);
            } else if let Some(path) = parse_open_web(&line) {
                on_open_web(path);
            } else if let Some(settings) = crate::scrapers::parse_settings(&line) {
                on_settings(settings);
            } else if let Some(request) = crate::wipe::parse_line(&line) {
                on_wipe(request);
            } else if let Some(account) = crate::account::parse_line(&line) {
                on_account(account);
            } else if let Some(request) = crate::archive::parse_line(&line) {
                on_archive(request);
            }
        }
    });

    let deadline = Instant::now() + READY_TIMEOUT;
    let tail_text = |tail: &Arc<Mutex<VecDeque<String>>>| {
        std::thread::sleep(Duration::from_millis(100));
        tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
    };
    loop {
        match port.recv_timeout(Duration::from_millis(100)) {
            Ok(port) => return Ok(Server { port, child, input }),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait()? {
                    return Err(StartError::Exited { code: status.code(), stderr: tail_text(&tail) });
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(StartError::NoReady);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let status = child.wait()?;
                return Err(StartError::Exited { code: status.code(), stderr: tail_text(&tail) });
            }
        }
    }
}

impl Server {
    /// The way to write lines to the server's stdin (the access token); it does not close it.
    pub fn input(&self) -> ServerInput {
        self.input.clone()
    }

    /// Closes the server's stdin, its signal to stop, and waits up to 3 s; past that, kills it. Its exit code.
    pub fn stop(mut self) -> Option<i32> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Option<i32> {
        self.input.close(STOP_GRACE / 3);
        let deadline = Instant::now() + STOP_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = self.child.kill();
                    return self.child.wait().ok().and_then(|status| status.code());
                }
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.input.is_open() {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_the_ready_line() {
        assert_eq!(parse_ready("LEXCRAFT_READY port=47310 ready_ms=812"), Some(47310));
        assert_eq!(parse_ready("LEXCRAFT_READY port=47311 ready_ms=5\r\n"), Some(47311));
        assert_eq!(parse_ready("LEXCRAFT_READY port=0 ready_ms=5"), None);
        assert_eq!(parse_ready("LEXCRAFT_READY port=47310"), None);
        assert_eq!(parse_ready("LEXCRAFT_READY port=x ready_ms=5"), None);
        assert_eq!(parse_ready("[lexcraft] LEXCRAFT_READY port=47310 ready_ms=5"), None);
    }

    fn test_paths(online_origin: Option<&str>) -> Paths {
        Paths {
            node: "node".into(),
            main: "main.cjs".into(),
            web: "web".into(),
            data: ".".into(),
            log: "server.log".into(),
            folder: None,
            online_origin: online_origin.map(str::to_owned),
        }
    }

    /// What the command does to the child's environment: Some(value) set, None removed (not mentioned: absent).
    fn env_of(command: &Command, name: &str) -> Option<Option<String>> {
        command.get_envs().find(|(key, _)| *key == name).map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn the_servers_environment_never_weakens_its_tls() {
        // The list is exactly the contract's (section 6): a change here is a change of the contract.
        assert_eq!(NODE_TLS_VARIABLES, ["NODE_TLS_REJECT_UNAUTHORIZED", "NODE_EXTRA_CA_CERTS", "NODE_OPTIONS", "NODE_USE_ENV_PROXY"]);
        for origin in [None, Some("https://example.org")] {
            let command = server_command(&test_paths(origin));
            for name in NODE_TLS_VARIABLES {
                assert_eq!(env_of(&command, name), Some(None), "{name} must be removed from the server's environment");
            }
        }
    }

    #[test]
    fn the_server_starts_with_the_memory_flag_before_its_script() {
        let command = server_command(&test_paths(None));
        let args: Vec<_> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args.first().map(String::as_str), Some("--max-semi-space-size=1"));
        assert!(args[1].ends_with("main.cjs"), "the flag goes to Node, before the script: {args:?}");
    }

    #[test]
    fn the_server_is_told_the_apps_version_and_build_day() {
        let command = server_command(&test_paths(None));
        assert_eq!(env_of(&command, "LEXCRAFT_APP_VERSION"), Some(Some(env!("CARGO_PKG_VERSION").to_owned())));
        // A test build has no updates, whatever the environment says.
        assert_eq!(env_of(&command, "LEXCRAFT_APP_UPDATES"), Some(None));
        let built = env_of(&command, "LEXCRAFT_APP_BUILT").flatten().expect("the build day");
        assert_eq!(built.len(), 10);
        assert!(built.chars().enumerate().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() }), "{built}");
    }

    #[test]
    fn the_online_origin_is_given_only_by_the_build() {
        assert_eq!(env_of(&server_command(&test_paths(None)), "LEXCRAFT_ONLINE_ORIGIN"), Some(None));
        assert_eq!(
            env_of(&server_command(&test_paths(Some("https://example.org"))), "LEXCRAFT_ONLINE_ORIGIN"),
            Some(Some("https://example.org".to_owned()))
        );
    }

    #[test]
    fn the_server_offers_publishing_only_because_the_sign_in_asks_for_it() {
        assert!(crate::oauth::SCOPE.split(' ').any(|scope| scope == "community:write"));
        assert_eq!(env_of(&server_command(&test_paths(None)), "LEXCRAFT_COMMUNITY_WRITE"), Some(Some("1".to_owned())));
    }

    #[test]
    fn reads_only_a_page_of_the_web_to_open() {
        assert_eq!(parse_open_web("LEXCRAFT_OPEN_WEB path=/forum/community"), Some("/forum/community".to_owned()));
        assert_eq!(parse_open_web("LEXCRAFT_OPEN_WEB path=/?q=art.%202043#x\r"), Some("/?q=art.%202043#x".to_owned()));
        assert_eq!(parse_open_web("LEXCRAFT_OPEN_WEB path=/"), Some("/".to_owned()));
        for line in [
            "LEXCRAFT_OPEN_WEB",
            "LEXCRAFT_OPEN_WEB path=",
            "LEXCRAFT_OPEN_WEB path=forum",
            "LEXCRAFT_OPEN_WEB path=//evil.example/x",
            "LEXCRAFT_OPEN_WEB path=/\\evil.example",
            "LEXCRAFT_OPEN_WEB path=https://evil.example/",
            "LEXCRAFT_OPEN_WEB path=/a b",
            "LEXCRAFT_OPEN_WEB path=/città",
            "LEXCRAFT_OPEN_WEB path=/a\tb",
            "[lexcraft] LEXCRAFT_OPEN_WEB path=/forum",
            "LEXCRAFT_OPEN_WEB  path=/forum",
        ] {
            assert_eq!(parse_open_web(line), None, "{line:?}");
        }
        assert_eq!(parse_open_web(&format!("LEXCRAFT_OPEN_WEB path=/{}", "a".repeat(OPEN_WEB_MAX))), None);
    }

    #[test]
    fn opens_only_on_the_build_origin() {
        assert_eq!(web_page_url("https://app.lexcraft.it", "/forum"), Some("https://app.lexcraft.it/forum".to_owned()));
        // What would read as another host or user never joins the origin.
        for path in ["//evil.example", "/\\evil.example", "evil.example", "@evil.example", ""] {
            assert_eq!(web_page_url("https://app.lexcraft.it", path), None, "{path:?}");
        }
        // An encoded double slash is a path, not another host: it stays on the origin.
        assert_eq!(web_page_url("https://app.lexcraft.it", "/%2F%2Fevil.example"), Some("https://app.lexcraft.it/%2F%2Fevil.example".to_owned()));
        // A user-info lookalike stays a path on the origin's host.
        assert_eq!(web_page_url("https://app.lexcraft.it", "/@evil.example"), Some("https://app.lexcraft.it/@evil.example".to_owned()));
    }

    #[test]
    fn the_launch_line_is_one_line() {
        assert_eq!(launch_line("ab", "cd"), "key=ab launch=cd\n");
    }

    #[test]
    fn reads_only_the_access_needed_line() {
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=missing"), Some(AccessReason::Missing));
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=expired"), Some(AccessReason::Expired));
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=refused\r"), Some(AccessReason::Refused));
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=user"), Some(AccessReason::User));
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=user\r"), Some(AccessReason::User));
        assert_eq!(parse_access_needed("LEXCRAFT_ACCESS_NEEDED reason=quiet"), Some(AccessReason::Quiet));
        for line in [
            "LEXCRAFT_ACCESS_NEEDED",
            "LEXCRAFT_ACCESS_NEEDED reason=",
            "LEXCRAFT_ACCESS_NEEDED reason=other",
            "LEXCRAFT_ACCESS_NEEDED reason=missing ",
            "LEXCRAFT_ACCESS_NEEDED reason=missing extra",
            "LEXCRAFT_ACCESS_NEEDED reason=Missing",
            "LEXCRAFT_ACCESS_NEEDED reason=User",
            "LEXCRAFT_ACCESS_NEEDED reason=user ",
            "LEXCRAFT_ACCESS_NEEDED reason=user extra",
            "LEXCRAFT_ACCESS_NEEDED reason=users",
            "LEXCRAFT_ACCESS_NEEDED reason=missing,user",
            "[lexcraft] LEXCRAFT_ACCESS_NEEDED reason=user",
            "LEXCRAFT_ACCESS_NEEDED  reason=missing",
            " LEXCRAFT_ACCESS_NEEDED reason=missing",
            "[lexcraft] LEXCRAFT_ACCESS_NEEDED reason=missing",
            "lexcraft_access_needed reason=missing",
            "LEXCRAFT_ACCESS_NEEDED reason=missing\n",
        ] {
            assert_eq!(parse_access_needed(line), None, "{line:?}");
        }
    }

    /// The very lines the core's server reads (contract G-659, sections 2 and 7.1): base64url token of at most 512
    /// characters, then the scopes, comma-separated, each `[a-z:]+`.
    #[test]
    fn the_access_line_is_the_one_the_server_reads() {
        let scopes = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            access_line("abc-DEF_123", 1_800_000_000, &scopes(&["sources:read"])).as_deref(),
            Some("access=abc-DEF_123 expires=1800000000 scopes=sources:read")
        );
        assert_eq!(
            access_line("abc", 1, &scopes(&["sources:read", "community:read"])).as_deref(),
            Some("access=abc expires=1 scopes=sources:read,community:read")
        );
        // No scopes at all is `sources:read` only, as the server reads a line without `scopes=`.
        assert_eq!(access_line("abc", 1, &[]).as_deref(), Some("access=abc expires=1 scopes=sources:read"));
        assert_eq!(access_line(&"a".repeat(512), 1, &[]).map(|line| line.len()), Some("access= expires=1 scopes=sources:read".len() + 512));
        assert_eq!(access_line(&"a".repeat(513), 1, &[]), None);
        for token in ["", "a b", "a=b", "a+b", "a/b", "a\nb", "tökén", "a.b"] {
            assert_eq!(access_line(token, 1, &[]), None, "{token:?}");
        }
        // A scope the server would not read is never sent, and nothing is smuggled into the line through one.
        for scope in ["", "Sources:read", "sources read", "sources:read,x", "a\nb", "a=b", "sources:read\r", "è", "sources_read", &"a".repeat(41)] {
            assert_eq!(access_line("abc", 1, &scopes(&["sources:read", scope])), None, "{scope:?}");
        }
        // At most 8 scopes of at most 40 characters: past that the core would drop the whole line.
        let many: Vec<String> = (0..9).map(|n| format!("a{}", ":".repeat(n))).collect();
        assert_eq!(access_line("abc", 1, &many), None);
        assert!(access_line("abc", 1, &many[..8]).is_some());
        assert!(access_line("abc", 1, &[ "a".repeat(40) ]).is_some());
        assert_eq!(access_line("abc", 1, &[ "a".repeat(41) ]), None);
        assert_eq!(SIGNED_OUT_LINE, "access=");
    }

    #[test]
    fn a_token_is_given_in_two_lines_the_plain_one_first() {
        let scopes = vec!["sources:read".to_owned(), "community:read".to_owned()];
        assert_eq!(
            access_lines("abc-DEF_1", 1_800_000_000, &scopes),
            Some(["access=abc-DEF_1 expires=1800000000".to_owned(), "access=abc-DEF_1 expires=1800000000 scopes=sources:read,community:read".to_owned()])
        );
        // The first is exactly what the first version of the contract reads: `^access=([A-Za-z0-9_-]{1,512}) expires=(\d{1,15})$`.
        let [plain, scoped] = access_lines(&"a".repeat(512), 123_456_789_012_345, &[]).unwrap();
        assert_eq!(plain, format!("access={} expires=123456789012345", "a".repeat(512)));
        assert!(scoped.ends_with(" scopes=sources:read") && scoped.starts_with(&plain));
        // Nothing is sent when either line would be refused.
        assert_eq!(access_lines("a b", 1, &[]), None);
        assert_eq!(access_lines("abc", 1, &["Bad".to_owned()]), None);
        assert_eq!(plain_access_line("", 1), None);
    }

    #[test]
    fn two_lines_go_in_one_write_in_order() {
        let sink = Sink::default();
        let input = ServerInput::new(sink.clone());
        input.send_lines(&["access=a expires=1", "access=a expires=1 scopes=sources:read"]).unwrap();
        assert_eq!(String::from_utf8(sink.0.lock().unwrap().clone()).unwrap(), "access=a expires=1\naccess=a expires=1 scopes=sources:read\n");
        input.close(Duration::from_millis(50));
        assert_eq!(input.send_lines(&["access="]).unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    }

    /// A writer the test can read back.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_are_written_whole_and_the_input_closes_once() {
        let sink = Sink::default();
        let input = ServerInput::new(sink.clone());
        let other = input.clone();
        input.send_line("access=a expires=1").unwrap();
        other.send_line(SIGNED_OUT_LINE).unwrap();
        assert_eq!(String::from_utf8(sink.0.lock().unwrap().clone()).unwrap(), "access=a expires=1\naccess=\n");
        assert!(input.is_open());
        input.close(Duration::from_millis(50));
        assert!(!other.is_open());
        assert_eq!(other.send_line("access=b expires=2").unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn closing_does_not_wait_for_ever_for_a_blocked_writer() {
        let input = ServerInput::new(Sink::default());
        let guard = input.0.lock().unwrap();
        let t0 = Instant::now();
        input.close(Duration::from_millis(60));
        assert!(t0.elapsed() < Duration::from_secs(2));
        drop(guard);
        assert!(input.is_open(), "not closed: the caller kills the server instead");
    }

    /// The real server, as task 2 builds it: CI runs this after `scripts/build-resources.mjs` and
    /// `scripts/fetch-node.mjs`, with `cargo test -- --ignored the_local_server`.
    #[test]
    #[ignore]
    fn the_local_server_starts_stops_and_keeps_one_process_per_folder() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let triple = if cfg!(windows) { "x86_64-pc-windows-msvc.exe" } else { "aarch64-apple-darwin" };
        let work = std::env::temp_dir().join(format!("lexcraft-shell-test-{}", crate::key::launch_secret().unwrap()));
        let paths = Paths {
            node: root.join(format!("binaries/node-{triple}")),
            main: root.join("resources/server/main.cjs"),
            web: root.join("resources/web"),
            data: work.join("data"),
            log: work.join("server.log"),
            folder: None,
            online_origin: None,
        };
        let key = crate::key::new_key().unwrap();

        let first = start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| ()).expect("READY");
        assert!(first.port >= PREFERRED_PORT);
        // A second process on the same folder is refused, with the server's own words.
        match start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| ()) {
            Err(StartError::Exited { stderr, .. }) => assert!(stderr.contains("another LexCraft process"), "{stderr}"),
            Err(other) => panic!("unexpected: {other:?}"),
            Ok(_) => panic!("a second server started on the same folder"),
        }
        // Closing stdin stops it within the grace period, by itself (exit code 0, not a kill).
        let t0 = Instant::now();
        assert_eq!(first.stop(), Some(0));
        assert!(t0.elapsed() < STOP_GRACE);
        // The folder opens again, with the same key.
        let again = start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| (), |_| ()).expect("READY again");
        drop(again);
        let _ = std::fs::remove_dir_all(&work);
    }
}
