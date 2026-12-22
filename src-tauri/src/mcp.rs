//! The AI applications' connection to Work (lexcraft-core's spec `2026-12-08-desktop-local-mcp-design`, sections 5
//! and 7): the native consent and the configuration of the lawyer's AI application.
//!
//! The local server tells the shell what the lawyer asked in the page (stdout lines, read strictly by `parse_line`);
//! the shell asks him in a native dialog, never in the page, makes the token and gives the server only its SHA-256 on
//! stdin. The token lives in memory until the server answers; then it is written in the application's configuration
//! and nowhere else (or, when the shell cannot write it, in a file of the app's data folder the lawyer copies from).
//! Never a log line carries the token, its hash, a configuration's contents or a path.
//!
//! Everything that touches the system (dialogs, the file manager, Claude Code's command) goes through `Host`, so the
//! flow is tested against a fake; the real one is `TauriHost`.

use crate::key;
use crate::mcp_file::{self, FileNotice, FileRequest, Reason};
use crate::sidecar::ServerInput;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The entry's name in every client's configuration: the server is «LexCraft (app)», `lexcraft-app` (lexcraft-core's
/// spec `2026-12-13-mcp-web-app-design.md`, T170), beside the online one, `lexcraft-web`.
pub const ENTRY_NAME: &str = "lexcraft-app";
/// The name this app wrote before T170: taken out when the new entry goes in or comes out, if it is this app's.
pub const OLD_ENTRY_NAME: &str = "lexcraft";
/// Where the MCP process the app ships lives, under the resources.
pub const SCRIPT_RESOURCE: &str = "mcp/lexcraft-mcp-local.mjs";
/// The folder of the shell's own files for the AI applications, under the app's data folder: the token files and the
/// text to copy. 0700.
const MCP_FOLDER: &str = "mcp";
/// The token of a connection lives in `<data>/mcp/token-<client>`, 0600; the configuration names the file, never the token.
const TOKEN_FILE_PREFIX: &str = "token-";
/// The copy of Claude desktop's configuration, beside it (spec section 7).
const BACKUP_SUFFIX: &str = ".lexcraft-backup";
/// A configuration larger than this is not one the shell edits.
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
/// How long Claude Code's own command may take.
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(30);
/// Tokens kept in memory at once (the server keeps one request per application, and three applications exist).
const MAX_PENDING: usize = 6;
/// A token whose request the server never answered is forgotten after this long (the server's own wait is 10 minutes).
const PENDING_FOR: Duration = Duration::from_secs(15 * 60);
/// The connections the shell itself asked the server to revoke, remembered to ignore their `REVOKED` echo.
const MAX_OWN_REVOKES: usize = 16;

// ---------------------------------------------------------------------------------------------------------------------
// The lines with the server
// ---------------------------------------------------------------------------------------------------------------------

/// The applications the page can connect: the server's `client` value, and nothing else is ever shown or run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    ClaudeDesktop,
    ClaudeCode,
    Cursor,
    VsCode,
    Windsurf,
    Codex,
    Gemini,
    LmStudio,
    Other,
}

/// How an application's configuration is written (T214, D6): a JSON file the shell edits, under this key (VS Code's is
/// `servers`, with a `type`); a command of its own (Claude Code, Codex); or the lawyer copies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    Json { key: &'static str, typed: bool },
    Command,
    ByHand,
}

impl Client {
    pub(crate) fn parse(text: &str) -> Option<Client> {
        match text {
            "claude-desktop" => Some(Client::ClaudeDesktop),
            "claude-code" => Some(Client::ClaudeCode),
            "cursor" => Some(Client::Cursor),
            "vscode" => Some(Client::VsCode),
            "windsurf" => Some(Client::Windsurf),
            "codex" => Some(Client::Codex),
            "gemini" => Some(Client::Gemini),
            "lm-studio" => Some(Client::LmStudio),
            "other" => Some(Client::Other),
            _ => None,
        }
    }

    /// The value on the server's lines.
    pub fn name(self) -> &'static str {
        match self {
            Client::ClaudeDesktop => "claude-desktop",
            Client::ClaudeCode => "claude-code",
            Client::Cursor => "cursor",
            Client::VsCode => "vscode",
            Client::Windsurf => "windsurf",
            Client::Codex => "codex",
            Client::Gemini => "gemini",
            Client::LmStudio => "lm-studio",
            Client::Other => "other",
        }
    }

    /// The fixed names the dialog uses (spec section 5, step 2): never text from a line.
    pub fn label(self) -> &'static str {
        match self {
            Client::ClaudeDesktop => "Claude (app da scrivania)",
            Client::ClaudeCode => "Claude Code",
            Client::Cursor => "Cursor",
            Client::VsCode => "VS Code (Copilot)",
            Client::Windsurf => "Windsurf",
            Client::Codex => "Codex",
            Client::Gemini => "Gemini CLI",
            Client::LmStudio => "LM Studio",
            Client::Other => "un'altra app AI",
        }
    }

    /// Every application, for what is done to all of them (the text to copy deleted at launch).
    pub const ALL: [Client; 9] = [
        Client::ClaudeDesktop,
        Client::ClaudeCode,
        Client::Cursor,
        Client::VsCode,
        Client::Windsurf,
        Client::Codex,
        Client::Gemini,
        Client::LmStudio,
        Client::Other,
    ];

    pub fn writer(self) -> Writer {
        match self {
            Client::ClaudeDesktop | Client::Cursor | Client::Windsurf | Client::Gemini | Client::LmStudio => Writer::Json { key: "mcpServers", typed: false },
            Client::VsCode => Writer::Json { key: "servers", typed: true },
            Client::ClaudeCode | Client::Codex => Writer::Command,
            Client::Other => Writer::ByHand,
        }
    }
}

/// What the lawyer lets the application do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Full,
    Read,
}

impl Access {
    fn parse(text: &str) -> Option<Access> {
        match text {
            "full" => Some(Access::Full),
            "read" => Some(Access::Read),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Access::Full => "full",
            Access::Read => "read",
        }
    }
}

/// A line of the server's stdout about a connection.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// `LEXCRAFT_MCP_CONNECT request=<22 base64url> client=<client> access=<full|read>`
    Connect { request: String, client: Client, access: Access },
    /// `LEXCRAFT_MCP_GRANTED request=<id> connection=<uuid> address=<base64url>`; the address is decoded here.
    Granted { request: String, connection: String, address: String },
    /// `LEXCRAFT_MCP_REFUSED request=<id>`
    Refused { request: String },
    /// `LEXCRAFT_MCP_REVOKED connection=<uuid> client=<client>`
    Revoked { connection: String, client: Client },
    /// `LEXCRAFT_MCP_FILE …`: a file to ask the lawyer about (`mcp_file`).
    File(FileRequest),
    /// `LEXCRAFT_MCP_FILE_REFUSED …`: nothing to ask, and why.
    FileRefused(FileNotice),
}

/// The values of `key=value key=value…`, exactly these keys in this order, single spaces, nothing after.
pub(crate) fn fields<'a, const N: usize>(rest: &'a str, keys: [&str; N]) -> Option<[&'a str; N]> {
    let mut out = [""; N];
    let mut parts = rest.split(' ');
    for (slot, key) in out.iter_mut().zip(keys) {
        *slot = parts.next()?.strip_prefix(key)?.strip_prefix('=')?;
    }
    parts.next().is_none().then_some(out)
}

/// A request id as the server makes it: 16 random bytes, base64url without padding.
pub(crate) fn is_request(text: &str) -> bool {
    text.len() == 22 && text.bytes().all(is_url_char)
}

fn is_url_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// A connection id: a UUID, 8-4-4-4-12 hexadecimal digits.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
}

/// The longest address read (the decoded path or pipe name, in bytes).
const MAX_ADDRESS: usize = 512;

/// Base64url without padding, strictly: its alphabet only, no length a whole number of bytes cannot make, no stray bits.
pub(crate) fn decode_base64url(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || text.len() % 4 == 1 || !text.bytes().all(is_url_char) {
        return None;
    }
    let value = |b: u8| -> u32 {
        match b {
            b'A'..=b'Z' => u32::from(b - b'A'),
            b'a'..=b'z' => u32::from(b - b'a') + 26,
            b'0'..=b'9' => u32::from(b - b'0') + 52,
            b'-' => 62,
            _ => 63,
        }
    };
    let (mut bits, mut have) = (0u32, 0u32);
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for b in text.bytes() {
        bits = (bits << 6) | value(b);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
            bits &= (1 << have) - 1;
        }
    }
    (bits == 0).then_some(out)
}

/// The socket's path (macOS) or the pipe's name (Windows), as the server's address line carries it: UTF-8, no control
/// character, and either an absolute path or `\\.\pipe\…`.
fn decode_address(text: &str) -> Option<String> {
    let bytes = decode_base64url(text)?;
    if bytes.len() > MAX_ADDRESS {
        return None;
    }
    let address = String::from_utf8(bytes).ok()?;
    let shaped = address.starts_with('/') || address.starts_with(r"\\.\pipe\");
    (shaped && !address.chars().any(char::is_control)).then_some(address)
}

/// The event of one stdout line, or None for any other line: anything malformed is ignored, never echoed.
pub fn parse_line(line: &str) -> Option<Event> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if let Some(rest) = line.strip_prefix("LEXCRAFT_MCP_CONNECT ") {
        let [request, client, access] = fields(rest, ["request", "client", "access"])?;
        return Some(Event::Connect {
            request: is_request(request).then(|| request.to_owned())?,
            client: Client::parse(client)?,
            access: Access::parse(access)?,
        });
    }
    if let Some(rest) = line.strip_prefix("LEXCRAFT_MCP_GRANTED ") {
        let [request, connection, address] = fields(rest, ["request", "connection", "address"])?;
        return Some(Event::Granted {
            request: is_request(request).then(|| request.to_owned())?,
            connection: is_uuid(connection).then(|| connection.to_owned())?,
            address: decode_address(address)?,
        });
    }
    if let Some(rest) = line.strip_prefix("LEXCRAFT_MCP_REFUSED ") {
        let [request] = fields(rest, ["request"])?;
        return Some(Event::Refused { request: is_request(request).then(|| request.to_owned())? });
    }
    if let Some(rest) = line.strip_prefix("LEXCRAFT_MCP_REVOKED ") {
        let [connection, client] = fields(rest, ["connection", "client"])?;
        return Some(Event::Revoked { connection: is_uuid(connection).then(|| connection.to_owned())?, client: Client::parse(client)? });
    }
    mcp_file::parse_file(line).map(Event::File).or_else(|| mcp_file::parse_notice(line).map(Event::FileRefused))
}

/// The token: 32 random bytes, base64url without padding (43 characters).
pub fn new_token() -> Result<String, key::KeyError> {
    key::random_urlsafe()
}

/// The token's SHA-256, 64 lower-case hex characters: the only thing of it the server ever sees.
pub fn token_hash(token: &str) -> String {
    key::hex(&Sha256::digest(token.as_bytes()))
}

/// `mcp-grant=<request> client=<client> access=<full|read> hash=<64 hex>`
pub fn grant_line(request: &str, client: Client, access: Access, hash: &str) -> String {
    format!("mcp-grant={request} client={} access={} hash={hash}", client.name(), access.name())
}

/// `mcp-deny=<request>`
pub fn deny_line(request: &str) -> String {
    format!("mcp-deny={request}")
}

/// `mcp-revoke=<connection>`
pub fn revoke_line(connection: &str) -> String {
    format!("mcp-revoke={connection}")
}

/// The consent's text (spec section 5, step 2). `read` says what the application may read, and nothing on changes.
pub fn consent_text(client: Client, access: Access) -> String {
    let (what, documents, changes) = match access {
        Access::Full => (
            "leggere e modificare",
            "leggere i documenti",
            " Le eliminazioni e le modifiche alle regole dei termini te le chiederà una per una; per importare un file dal computer te lo chiederà ogni volta LexCraft, in una finestra come questa.",
        ),
        Access::Read => ("leggere", "i documenti", ""),
    };
    format!(
        "Collegare {} al tuo Work?\n\nPotrà {what} pratiche, scadenze, soggetti, tempi e compensi e le impostazioni dello studio, \
         e {documents} delle pratiche, come fai tu dall'app. Quello che legge viene inviato al servizio dell'app AI che usi (per Claude, Anthropic): \
         non passa per LexCraft.{changes} Puoi scollegarla quando vuoi da Impostazioni.",
        client.label()
    )
}

// ---------------------------------------------------------------------------------------------------------------------
// The entry, and Claude desktop's configuration
// ---------------------------------------------------------------------------------------------------------------------

/// What the AI application launches: the node the app ships, running the MCP process the app ships.
#[derive(Clone, Debug)]
pub struct Launcher {
    pub node: PathBuf,
    pub script: PathBuf,
}

/// `{ command, args, env }` of spec section 7, with the token's file in place of the token: no configuration, command
/// line or text to copy ever holds the token itself. None when a path is not text.
pub fn entry_value(launcher: &Launcher, token_file: &Path, address: &str) -> Option<Value> {
    Some(json!({
        "command": launcher.node.to_str()?,
        "args": [launcher.script.to_str()?],
        "env": { "LEXCRAFT_MCP_TOKEN_FILE": token_file.to_str()?, "LEXCRAFT_MCP_ADDRESS": address },
    }))
}

/// The entry as an application reads it: VS Code's names its transport.
pub fn entry_for(entry: &Value, typed: bool) -> Value {
    let mut entry = entry.clone();
    if typed {
        if let Value::Object(map) = &mut entry {
            map.insert("type".into(), Value::String("stdio".into()));
        }
    }
    entry
}

/// The sentence that hands Codex's TOML over: where the file is, and that a second copy breaks it.
fn codex_toml_text(entry: &Value) -> String {
    let file = if cfg!(windows) { "%USERPROFILE%\\.codex\\config.toml" } else { "~/.codex/config.toml" };
    format!(
        "aggiungi queste righe a {file} (se la sezione [mcp_servers.{ENTRY_NAME}] c'è già, sostituiscila: due copie impediscono a Codex di partire):\n\n{}",
        codex_toml(entry)
    )
}

/// Codex's entry in `~/.codex/config.toml`, for the lawyer to copy when the shell cannot run Codex's command. Each
/// string written as a JSON string, which is a valid TOML basic string.
pub fn codex_toml(entry: &Value) -> String {
    let string = |value: Option<&Value>| serde_json::to_string(value.and_then(Value::as_str).unwrap_or_default()).unwrap_or_default();
    let args = entry.get("args").and_then(Value::as_array).map(|args| args.iter().map(|a| string(Some(a))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let env = entry
        .get("env")
        .and_then(Value::as_object)
        .map(|env| env.iter().map(|(k, v)| format!("{k} = {}", string(Some(v)))).collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    format!("[mcp_servers.{ENTRY_NAME}]\ncommand = {}\nargs = [{args}]\nenv = {{ {env} }}", string(entry.get("command")))
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// The application's folder is not there: it is not installed.
    NoApp,
    /// The file is not a JSON object (or its `mcpServers` is not one): left as it is.
    Unparsable,
    /// The file is a symbolic link: never followed.
    Symlink,
    /// The file changed while it was read: nothing was written.
    Changed,
    Io(io::ErrorKind),
}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        ConfigError::Io(error.kind())
    }
}

/// A file beside `path`, written whole and then renamed over it: a reader sees the old file or the new one, never half
/// of either. 0600 on unix. A rename replaces a symbolic link, it never writes through one.
fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let name = path.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let random = key::random_urlsafe().map_err(|_| io::Error::other("no randomness"))?;
    let mut temp_name = OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".lexcraft-tmp-{}", &random[..10]));
    let temp = dir.join(temp_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    #[cfg(unix)]
    {
        let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(OsString::from).unwrap_or_default();
    name.push(BACKUP_SUFFIX);
    path.with_file_name(name)
}

/// What a file looked like when it was read, to see whether another program wrote it meanwhile.
#[derive(PartialEq, Eq)]
struct Seen {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

fn seen(path: &Path) -> io::Result<Seen> {
    let meta = fs::symlink_metadata(path)?;
    Ok(Seen { len: meta.len(), modified: meta.modified().ok() })
}

/// Reads an application's JSON configuration, lets `edit` change its servers' section (`key`; returning whether it did), keeps a copy of
/// the file as it was, and writes the result atomically. Only `mcpServers.lexcraft` is ever touched by the callers;
/// every other key stays, in its order (serde_json's `preserve_order`), though the file is written with two-space
/// indentation. A file it cannot parse is not touched.
fn edit_config(path: &Path, key: &str, create: bool, edit: impl FnOnce(&mut Map<String, Value>) -> bool) -> Result<(), ConfigError> {
    let folder = path.parent().ok_or(ConfigError::Io(io::ErrorKind::InvalidInput))?;
    if !folder.is_dir() {
        return if create { Err(ConfigError::NoApp) } else { Ok(()) };
    }
    let existing = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => return Err(ConfigError::Symlink),
        Ok(meta) if !meta.is_file() || meta.len() > MAX_CONFIG_BYTES => return Err(ConfigError::Unparsable),
        Ok(_) => Some(fs::read(path)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let before = if existing.is_some() { Some(seen(path)?) } else { None };
    let mut root = match &existing {
        None => Value::Object(Map::new()),
        Some(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(|_| ConfigError::Unparsable)?;
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            // A file with nothing in it holds nothing to lose.
            if text.trim().is_empty() {
                Value::Object(Map::new())
            } else {
                serde_json::from_str::<Value>(text).map_err(|_| ConfigError::Unparsable)?
            }
        }
    };
    let Value::Object(root_map) = &mut root else { return Err(ConfigError::Unparsable) };
    if !root_map.contains_key(key) {
        if !create {
            return Ok(());
        }
        root_map.insert(key.into(), Value::Object(Map::new()));
    }
    let Some(Value::Object(servers)) = root_map.get_mut(key) else { return Err(ConfigError::Unparsable) };
    if !edit(servers) {
        return Ok(());
    }
    let mut out = serde_json::to_string_pretty(&root).map_err(|_| ConfigError::Unparsable)?;
    out.push('\n');
    if let Some(bytes) = &existing {
        atomic_write(&backup_path(path), bytes)?;
    }
    // Another program wrote the file while it was being read: its write is not ours to overwrite.
    let now = if before.is_some() { Some(seen(path)?) } else { None };
    if now != before || (before.is_none() && fs::symlink_metadata(path).is_ok()) {
        return Err(ConfigError::Changed);
    }
    atomic_write(path, out.as_bytes())?;
    Ok(())
}

/// Whether an entry is one this app wrote: it names the token file the app keeps (`LEXCRAFT_MCP_TOKEN_FILE`). Another
/// program's entry under the old name is never touched.
fn is_ours(entry: &Value) -> bool {
    entry.get("env").and_then(|env| env.get("LEXCRAFT_MCP_TOKEN_FILE")).is_some()
}

/// Takes out the entry this app wrote under its old name, if it is there and ours; whether it did.
fn remove_old(servers: &mut Map<String, Value>) -> bool {
    if servers.get(OLD_ENTRY_NAME).is_some_and(is_ours) {
        servers.shift_remove(OLD_ENTRY_NAME);
        true
    } else {
        false
    }
}

/// Adds or replaces `mcpServers.lexcraft-app`, and takes out the app's own entry under the old name; creates
/// `{ "mcpServers": {…} }` when the file is not there yet.
pub fn write_entry(path: &Path, entry: &Value) -> Result<(), ConfigError> {
    write_entry_in(path, "mcpServers", entry)
}

/// As `write_entry`, under another key (VS Code's `servers`).
pub fn write_entry_in(path: &Path, key: &str, entry: &Value) -> Result<(), ConfigError> {
    edit_config(path, key, true, |servers| {
        remove_old(servers);
        servers.insert(ENTRY_NAME.into(), entry.clone());
        true
    })
}

/// Takes `mcpServers.lexcraft-app` out, and the app's own entry under the old name; nothing to do (and nothing
/// written) when the file or the entries are not there.
pub fn remove_entry(path: &Path) -> Result<(), ConfigError> {
    remove_entry_in(path, "mcpServers")
}

/// As `remove_entry`, under another key.
pub fn remove_entry_in(path: &Path, key: &str) -> Result<(), ConfigError> {
    edit_config(path, key, false, |servers| {
        let old = remove_old(servers);
        servers.shift_remove(ENTRY_NAME).is_some() || old
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------------------------------------------------

/// `mcp add --scope user lexcraft-app -e … -e … -- <node> <script>`, as a list of arguments (never through a shell).
pub fn code_add_args(launcher: &Launcher, token_file: &Path, address: &str) -> Option<Vec<String>> {
    Some(
        [
            "mcp",
            "add",
            "--scope",
            "user",
            ENTRY_NAME,
            "-e",
            &format!("LEXCRAFT_MCP_TOKEN_FILE={}", token_file.to_str()?),
            "-e",
            &format!("LEXCRAFT_MCP_ADDRESS={address}"),
            "--",
            launcher.node.to_str()?,
            launcher.script.to_str()?,
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

/// Codex's `mcp add lexcraft-app --env … --env … -- <node> <script>`, as a list of arguments.
pub fn codex_add_args(launcher: &Launcher, token_file: &Path, address: &str) -> Option<Vec<String>> {
    Some(
        [
            "mcp",
            "add",
            ENTRY_NAME,
            "--env",
            &format!("LEXCRAFT_MCP_TOKEN_FILE={}", token_file.to_str()?),
            "--env",
            &format!("LEXCRAFT_MCP_ADDRESS={address}"),
            "--",
            launcher.node.to_str()?,
            launcher.script.to_str()?,
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

/// Codex's `mcp remove lexcraft-app`.
pub fn codex_remove_args() -> Vec<String> {
    ["mcp", "remove", ENTRY_NAME].map(str::to_owned).to_vec()
}

/// `mcp remove --scope user lexcraft-app`.
pub fn code_remove_args() -> Vec<String> {
    ["mcp", "remove", "--scope", "user", ENTRY_NAME].map(str::to_owned).to_vec()
}

/// One argument as a terminal reads it back: bare when it is plain, else in single quotes (a POSIX shell) or double
/// quotes (Windows).
fn quote(arg: &str, windows: bool) -> String {
    let plain = !arg.is_empty()
        && arg.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b) || (windows && b == b'\\'));
    if plain {
        arg.to_owned()
    } else if windows {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// The command the lawyer can copy when the shell cannot run Claude Code's.
pub fn code_command_text(args: &[String], windows: bool) -> String {
    command_text("claude", args, windows)
}

/// A command the lawyer can copy, the program first.
pub fn command_text(program: &str, args: &[String], windows: bool) -> String {
    std::iter::once(program.to_owned()).chain(args.iter().map(|arg| quote(arg, windows))).collect::<Vec<_>>().join(" ")
}

/// `claude` in these folders, in order: the executable file of that name that `trusted` accepts (on Windows only
/// `claude.exe`: a `.cmd` is never run, a batch file reads its arguments through the command interpreter).
pub fn find_in(dirs: impl IntoIterator<Item = PathBuf>, windows: bool, trusted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    find_program_in(dirs, "claude", windows, trusted)
}

/// As `find_in`, for another program's name.
pub fn find_program_in(dirs: impl IntoIterator<Item = PathBuf>, program: &str, windows: bool, trusted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let name = if windows { format!("{program}.exe") } else { program.to_owned() };
    dirs.into_iter().map(|dir| dir.join(&name)).find(|candidate| is_executable(candidate) && trusted(candidate))
}

/// Whether a program the shell is about to run with a connection's address is one only the user (or root) could have
/// put there: a regular file, after any symbolic link, and its folder and the link's folder, all owned by `uid` or by
/// root and writable by neither the group nor everyone. A `claude` in a folder another program can write to is not
/// run: the lawyer is given the command to copy instead.
#[cfg(unix)]
pub fn trusted_executable(path: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let sound = |meta: &fs::Metadata| (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0;
    let Ok(resolved) = fs::canonicalize(path) else { return false };
    let Ok(file) = fs::metadata(&resolved) else { return false };
    if !file.is_file() || !sound(&file) {
        return false;
    }
    let folders = [path.parent(), resolved.parent()];
    let verdict = folders.into_iter().flatten().all(|dir| fs::metadata(dir).is_ok_and(|meta| meta.is_dir() && sound(&meta)));
    verdict
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Runs a program with these arguments, no shell, no input and no output kept; true when it ended with success in time.
fn run_program(program: &Path, args: &[String], timeout: Duration) -> bool {
    let mut command = std::process::Command::new(program);
    command.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let Ok(mut child) = command.spawn() else { return false };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// What the shell does with the system
// ---------------------------------------------------------------------------------------------------------------------

/// Everything the flow asks of the system, so that a test can stand in for it.
pub trait Host: Send + Sync + 'static {
    /// The consent dialog (`CONSENT_BUTTONS`); true only when the lawyer pressed «Collega». Blocks.
    fn ask(&self, title: &str, text: &str) -> bool;
    /// The question about a file (`FILE_BUTTONS`), with the app brought forward: the lawyer is in another application.
    /// True only when he pressed «Importa». Blocks.
    fn ask_file(&self, title: &str, text: &str) -> bool;
    /// Brings the app forward, for a notice about what another application asked.
    fn come_forward(&self);
    /// A native dialog with one button. Blocks.
    fn tell(&self, title: &str, text: &str);
    /// Shows a file in the system's file manager.
    fn reveal(&self, path: &Path);
    /// The configuration file of an application the shell edits (`Writer::Json`); its folder is there only when the
    /// application is installed.
    fn config_file(&self, client: Client) -> Option<PathBuf>;
    /// An application's own command (`claude`, `codex`), if there is one the shell may run.
    fn find_program(&self, program: &str) -> Option<PathBuf>;
    /// Runs it; true on success.
    fn run(&self, program: &Path, args: &[String]) -> bool;
}

pub struct TauriHost {
    handle: tauri::AppHandle,
}

impl TauriHost {
    pub fn new(handle: tauri::AppHandle) -> Self {
        TauriHost { handle }
    }
}

const DIALOG_TITLE: &str = "LexCraft";
/// Less than it takes to read whose file it is.
const HASTY: Duration = if cfg!(test) { Duration::from_millis(40) } else { Duration::from_millis(1000) };
const FILE_TITLE: &str = "LexCraft: un'app AI chiede un file";

/// The consent's three buttons, in the order the dialog shows them. The first is the one Return presses (the dialog
/// plugin cannot name another default), so it is the refusal; the second is the only way to accept; the third is what
/// Escape or the window's close button answers. Three, not two, because the plugin turns a dismissed two-button dialog
/// into its second label: with «Annulla» first and «Collega» second, closing the dialog would have accepted.
pub const CONSENT_BUTTONS: [&str; 3] = ["Non collegare", "Collega", "Annulla"];

/// The question about a file, for the same reasons: the lawyer may be typing when it comes, and Return must refuse.
pub const FILE_BUTTONS: [&str; 3] = ["Non importare", "Importa", "Annulla"];

/// Whether a dialog's answer is a yes: only the click on its second button. Anything else, a dismissed dialog included,
/// is not.
pub fn accepted(result: &tauri_plugin_dialog::MessageDialogResult, buttons: &[&str; 3]) -> bool {
    matches!(result, tauri_plugin_dialog::MessageDialogResult::Custom(label) if label == buttons[1])
}

impl TauriHost {
    fn question(&self, title: &str, text: &str, buttons: &[&str; 3]) -> bool {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
        let [default, accept, dismiss] = *buttons;
        let mut dialog = self
            .handle
            .dialog()
            .message(text)
            .title(title)
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::YesNoCancelCustom(default.into(), accept.into(), dismiss.into()));
        // On the window: on macOS this is an NSAlert, where Return is the first button and Escape never the second.
        // Without a parent the plugin opens a system notification instead, whose Escape is not documented.
        if let Some(window) = tauri::Manager::get_webview_window(&self.handle, "main") {
            dialog = dialog.parent(&window);
        }
        let result = dialog.blocking_show_with_result();
        accepted(&result, buttons)
    }
}

impl Host for TauriHost {
    fn ask(&self, title: &str, text: &str) -> bool {
        self.come_forward();
        self.question(title, text, &CONSENT_BUTTONS)
    }

    fn ask_file(&self, title: &str, text: &str) -> bool {
        self.come_forward();
        self.question(title, text, &FILE_BUTTONS)
    }

    fn come_forward(&self) {
        crate::show_window(&self.handle);
    }

    fn tell(&self, title: &str, text: &str) {
        use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
        self.handle.dialog().message(text).title(title).kind(MessageDialogKind::Info).blocking_show();
    }

    fn reveal(&self, path: &Path) {
        use tauri_plugin_opener::OpenerExt;
        let _ = self.handle.opener().reveal_item_in_dir(path);
    }

    fn config_file(&self, client: Client) -> Option<PathBuf> {
        use tauri::Manager;
        // ~/Library/Application Support on macOS, %APPDATA% on Windows; the others in the home folder on both. Read on
        // each application's documentation on 21 December 2026 (T214).
        let data = || self.handle.path().data_dir().ok();
        let home = || self.handle.path().home_dir().ok();
        Some(match client {
            Client::ClaudeDesktop => data()?.join("Claude").join("claude_desktop_config.json"),
            Client::VsCode => data()?.join("Code").join("User").join("mcp.json"),
            Client::Cursor => home()?.join(".cursor").join("mcp.json"),
            Client::Windsurf => home()?.join(".codeium").join("windsurf").join("mcp_config.json"),
            Client::Gemini => home()?.join(".gemini").join("settings.json"),
            Client::LmStudio => home()?.join(".lmstudio").join("mcp.json"),
            Client::ClaudeCode | Client::Codex | Client::Other => return None,
        })
    }

    fn find_program(&self, program: &str) -> Option<PathBuf> {
        use tauri::Manager;
        // An app opened from the Dock or Explorer has a short PATH: the usual places of the installers too.
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
        if let Ok(home) = self.handle.path().home_dir() {
            dirs.extend([home.join(".local").join("bin"), home.join(".claude").join("local"), home.join(".npm-global").join("bin")]);
        }
        if cfg!(not(windows)) {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        }
        // Run only what the user (or root) alone could have put there; the user is the owner of the home folder.
        #[cfg(unix)]
        let trusted = {
            use std::os::unix::fs::MetadataExt;
            let uid = fs::metadata(self.handle.path().home_dir().ok()?).ok()?.uid();
            move |path: &Path| trusted_executable(path, uid)
        };
        #[cfg(not(unix))]
        let trusted = |_: &Path| true;
        find_program_in(dirs.into_iter().filter(|dir| dir.is_absolute()), program, cfg!(windows), trusted)
    }

    fn run(&self, program: &Path, args: &[String]) -> bool {
        run_program(program, args, CLAUDE_TIMEOUT)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------------------------------------------------

/// What `Mcp` keeps between the lawyer's yes and the server's answer. Not `Debug`: it holds the token.
struct Pending {
    token: String,
    client: Client,
    since: Instant,
}

/// Why Claude desktop's configuration could not be written, in words for the lawyer.
fn why(error: &ConfigError, client: Client) -> String {
    let label = client.label();
    match error {
        ConfigError::NoApp => format!("Non trovo {label} su questo computer."),
        ConfigError::Unparsable => format!("Il file di configurazione di {label} non è leggibile come dovrebbe, e non l'ho toccato."),
        ConfigError::Symlink => format!("Il file di configurazione di {label} è un collegamento (un alias), e non lo seguo."),
        ConfigError::Changed => format!("Il file di configurazione di {label} è cambiato mentre lo leggevo, e non l'ho toccato."),
        ConfigError::Io(_) => format!("Non sono riuscito a scrivere il file di configurazione di {label}."),
    }
}

/// What the lawyer is told once an application's configuration is written: when it starts using it.
fn connected_text(client: Client) -> String {
    match client {
        Client::ClaudeDesktop => "Claude (app da scrivania) è collegata al tuo Work. Chiudila e riaprila per usarla.".into(),
        Client::ClaudeCode => "Claude Code è collegato al tuo Work. Apri una nuova sessione di Claude Code per usarlo.".into(),
        Client::Codex => "Codex è collegato al tuo Work. Apri una nuova sessione di Codex per usarlo.".into(),
        Client::Gemini => "Gemini CLI è collegato al tuo Work. Apri una nuova sessione di Gemini CLI per usarlo.".into(),
        Client::VsCode => "VS Code è collegato al tuo Work. Chiudilo e riaprilo per usarlo.".into(),
        other => format!("{} è collegata al tuo Work. Chiudila e riaprila per usarla.", other.label()),
    }
}

/// The kind of a failure, for the log: never a path or a value.
fn kind(error: &ConfigError) -> &'static str {
    match error {
        ConfigError::NoApp => "no-app",
        ConfigError::Unparsable => "unparsable",
        ConfigError::Symlink => "symlink",
        ConfigError::Changed => "changed",
        ConfigError::Io(_) => "io",
    }
}

fn note(what: &str) {
    eprintln!("[lexcraft] mcp: {what}");
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct Mcp<H: Host> {
    host: H,
    launcher: Option<Launcher>,
    /// The app's data folder, where the text to copy is kept when the shell cannot write the configuration.
    data: PathBuf,
    input: OnceLock<ServerInput>,
    /// One question at a time, a consent or a file.
    dialog_open: AtomicBool,
    pending: Mutex<HashMap<String, Pending>>,
    own_revokes: Mutex<Vec<String>>,
    /// Configuration files and Claude Code's command, one writer at a time.
    writing: Mutex<()>,
    worker: OnceLock<Sender<Event>>,
    /// A yes to a file sooner than this is not one (`HASTY`; the tests shorten it).
    hasty: Duration,
}

/// Opens `dialog_open` again when the consent ends, however it ends.
struct DialogGuard<'a>(&'a AtomicBool);

impl Drop for DialogGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl<H: Host> Mcp<H> {
    /// Without its worker: `dispatch` runs events on the calling thread (what the tests use).
    pub fn new(host: H, launcher: Option<Launcher>, data: PathBuf) -> Arc<Self> {
        // The token's file is named in the configuration by an absolute path.
        let data = std::path::absolute(&data).unwrap_or(data);
        let mcp = Mcp {
            host,
            launcher,
            data,
            input: OnceLock::new(),
            dialog_open: AtomicBool::new(false),
            pending: Mutex::default(),
            own_revokes: Mutex::default(),
            writing: Mutex::new(()),
            worker: OnceLock::new(),
            hasty: HASTY,
        };
        // The text to copy is for one use: the next launch deletes what an earlier one left.
        for client in Client::ALL {
            let _ = fs::remove_file(mcp.hand_over_path(client));
        }
        Arc::new(mcp)
    }

    /// As `new`, with one worker thread that takes the events but the consent in order, so a `REVOKED` never overtakes
    /// the `GRANTED` before it, and a dialog waiting for the lawyer never holds back the stdout reader.
    pub fn start(host: H, launcher: Option<Launcher>, data: PathBuf) -> Arc<Self> {
        let mcp = Self::new(host, launcher, data);
        let (sender, receiver) = mpsc::channel::<Event>();
        let worker = Arc::clone(&mcp);
        if std::thread::Builder::new().name("lexcraft-mcp".into()).spawn(move || receiver.iter().for_each(|event| worker.process(event))).is_ok() {
            let _ = mcp.worker.set(sender);
        }
        mcp
    }

    /// The server's stdin, once it runs. Without it nothing is answered.
    pub fn attach(&self, input: ServerInput) {
        let _ = self.input.set(input);
    }

    /// One event of the server's stdout. Never blocks: a question to the lawyer has a thread of its own, the rest the worker.
    pub fn dispatch(self: &Arc<Self>, event: Event) {
        let question = matches!(event, Event::Connect { .. } | Event::File(_) | Event::FileRefused(_));
        match self.worker.get() {
            Some(worker) if !question => {
                let _ = worker.send(event);
            }
            _ => {
                let me = Arc::clone(self);
                if std::thread::Builder::new().spawn(move || me.process(event)).is_err() {
                    note("no thread");
                }
            }
        }
    }

    /// One event, to its end (a dialog included).
    pub fn process(&self, event: Event) {
        match event {
            Event::Connect { request, client, access } => self.connect(&request, client, access),
            Event::Granted { request, connection, address } => self.granted(&request, &connection, &address),
            Event::Refused { request } => self.refused(&request),
            Event::Revoked { connection, client } => self.revoked(&connection, client),
            Event::File(asked) => self.file(&asked),
            Event::FileRefused(notice) => self.file_refused(&notice),
        }
    }

    /// A file an AI application asked for (`mcp_file`): the lawyer's answer, and only his, goes to the server. While
    /// another question is open the answer is no: he is asked one thing at a time.
    fn file(&self, asked: &FileRequest) {
        if self.dialog_open.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            note("a file asked while a dialog is open: refused");
            self.send(&mcp_file::answer_line(&asked.request, false));
            return;
        }
        let _open = DialogGuard(&self.dialog_open);
        let yes = if mcp_file::is_hidden(Path::new(&asked.path)) {
            self.host.come_forward();
            self.host.tell(FILE_TITLE, &mcp_file::notice_text(asked.client, &asked.practice, Reason::Blocked));
            false
        } else {
            let question = mcp_file::question(asked);
            loop {
                let shown = Instant::now();
                let yes = self.host.ask_file(FILE_TITLE, &question);
                // A yes this quick read nothing: the second click of a double one, meant for the dialog before. Asked again.
                if !yes || shown.elapsed() >= self.hasty {
                    break yes;
                }
            }
        };
        self.send(&mcp_file::answer_line(&asked.request, yes));
    }

    /// Nothing to ask: the lawyer is told why, and the server, when it waits, hears a no once he has read it.
    fn file_refused(&self, notice: &FileNotice) {
        let text = mcp_file::notice_text(notice.client, &notice.practice, notice.reason);
        if !notice.reason.awaits() {
            self.host.come_forward();
            self.host.tell(FILE_TITLE, &text);
            return;
        }
        if self.dialog_open.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            let _open = DialogGuard(&self.dialog_open);
            self.host.come_forward();
            self.host.tell(FILE_TITLE, &text);
        }
        self.send(&mcp_file::answer_line(&notice.request, false));
    }

    fn send(&self, line: &str) -> bool {
        self.input.get().is_some_and(|input| input.send_lines(&[line]).is_ok())
    }

    /// The lawyer's consent, then the token and the grant line.
    fn connect(&self, request: &str, client: Client, access: Access) {
        if self.input.get().is_none() {
            return;
        }
        // A second request while one dialog is open is denied: the lawyer answers one question at a time.
        if self.dialog_open.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            note("a request while a dialog is open: denied");
            self.send(&deny_line(request));
            return;
        }
        let _open = DialogGuard(&self.dialog_open);
        // Without the MCP process in the app there is nothing to configure: no question, no token.
        if !self.launcher.as_ref().is_some_and(|launcher| launcher.script.is_file()) {
            note("the MCP process is not in this build: denied");
            self.send(&deny_line(request));
            self.host.tell(
                DIALOG_TITLE,
                "Questa versione di LexCraft non include ancora il collegamento alle app AI. Non è stato collegato nulla.",
            );
            return;
        }
        if !self.host.ask("Collega la tua app AI", &consent_text(client, access)) {
            self.send(&deny_line(request));
            return;
        }
        let Ok(token) = new_token() else {
            note("no randomness: denied");
            self.send(&deny_line(request));
            self.host.tell(DIALOG_TITLE, "Non sono riuscito a preparare il collegamento. Non è stato collegato nulla.");
            return;
        };
        let line = grant_line(request, client, access, &token_hash(&token));
        {
            // In memory first: the server's answer may come before this thread is done.
            let mut pending = lock(&self.pending);
            pending.retain(|_, held| held.since.elapsed() < PENDING_FOR);
            if pending.len() >= MAX_PENDING {
                drop(pending);
                self.send(&deny_line(request));
                return;
            }
            pending.insert(request.to_owned(), Pending { token, client, since: Instant::now() });
        }
        if !self.send(&line) {
            lock(&self.pending).remove(request);
        }
    }

    /// The server kept no grant: the token was written nowhere (its file is written only on GRANTED), so it is only
    /// forgotten. A token file already there belongs to an earlier, live connection of the same application: it stays.
    fn refused(&self, request: &str) {
        if lock(&self.pending).remove(request).is_some() {
            note("the server kept no grant");
            self.host.tell(DIALOG_TITLE, "LexCraft non ha accettato il collegamento (la richiesta è scaduta o è stata sostituita). Riprova da Impostazioni.");
        }
    }

    fn granted(&self, request: &str, connection: &str, address: &str) {
        let Some(held) = lock(&self.pending).remove(request) else { return };
        let client = held.client;
        // The token goes to its file first and nowhere else: every configuration below names the file.
        let token_file = self.token_path(client);
        let written = self.private_folder().is_some() && atomic_write(&token_file, held.token.as_bytes()).is_ok();
        if !written {
            note("the token's file could not be written: revoked");
            self.give_up(connection, client, "Non sono riuscito a salvare la chiave del collegamento.");
            return;
        }
        let entry = self.launcher.as_ref().and_then(|launcher| entry_value(launcher, &token_file, address));
        let Some(entry) = entry else {
            note("no entry: revoked");
            self.give_up(connection, client, "Non sono riuscito a preparare la configurazione.");
            return;
        };
        let _one_writer = lock(&self.writing);
        match client.writer() {
            Writer::Json { key, typed } => {
                let entry = entry_for(&entry, typed);
                let outcome = match self.host.config_file(client) {
                    Some(path) => write_entry_in(&path, key, &entry),
                    None => Err(ConfigError::NoApp),
                };
                match outcome {
                    Ok(()) => self.host.tell(DIALOG_TITLE, &connected_text(client)),
                    Err(error) => {
                        note(&format!("{}'s configuration not written ({})", client.name(), kind(&error)));
                        let body = format!(
                            "Nel file di configurazione di {}, dentro \"{key}\", aggiungi questa voce:\n\n{}",
                            client.label(),
                            snippet(&entry)
                        );
                        self.hand_over(connection, client, &why(&error, client), &body);
                    }
                }
            }
            Writer::Command => {
                let (program_name, args, remove) = match client {
                    Client::Codex => ("codex", self.launcher.as_ref().and_then(|launcher| codex_add_args(launcher, &token_file, address)), codex_remove_args()),
                    _ => ("claude", self.launcher.as_ref().and_then(|launcher| code_add_args(launcher, &token_file, address)), code_remove_args()),
                };
                let Some(args) = args else {
                    self.give_up(connection, client, &format!("Non sono riuscito a preparare il comando di {}.", client.label()));
                    return;
                };
                match self.host.find_program(program_name) {
                    None => {
                        note(&format!("{program_name} not found"));
                        let mut body = format!("Esegui questo comando in un terminale:\n\n{}", command_text(program_name, &args, cfg!(windows)));
                        if client == Client::Codex {
                            body.push_str(&format!("\n\noppure {}", codex_toml_text(&entry)));
                        }
                        self.hand_over(connection, client, &format!("Non ho trovato {} su questo computer.", client.label()), &body);
                    }
                    Some(program) => {
                        // An older entry would make `add` fail: out of the way first, whatever the answer. The entry under
                        // the old name (`lexcraft`, before T170) is left: nothing here can tell it is this app's.
                        let _ = self.host.run(&program, &remove);
                        if self.host.run(&program, &args) {
                            self.host.tell(DIALOG_TITLE, &connected_text(client));
                        } else if client == Client::Codex {
                            // Codex installed by npm is a Node script: from an app opened by the Dock its `node` may not be
                            // on the PATH. The connection stays, and the lawyer gets what to copy.
                            note("codex mcp add failed: handed over");
                            let body = format!(
                                "Esegui questo comando in un terminale:\n\n{}\n\noppure {}",
                                command_text(program_name, &args, cfg!(windows)),
                                codex_toml_text(&entry)
                            );
                            self.hand_over(connection, client, "Il comando di Codex («codex mcp add») non è andato a buon fine.", &body);
                        } else {
                            note(&format!("{program_name} mcp add failed: revoked"));
                            self.give_up(connection, client, &format!("Il comando di {} («{program_name} mcp add») non è andato a buon fine.", client.label()));
                        }
                    }
                }
            }
            Writer::ByHand => {
                let body = format!("Nella configurazione della tua app AI, tra i server MCP (di solito \"mcpServers\"), aggiungi questa voce:\n\n{}", snippet(&entry));
                self.hand_over(connection, client, "Per un'altra app AI la voce va aggiunta a mano.", &body);
            }
        }
    }

    /// The connection is taken back: no application holds it. The server is told, the lawyer too.
    fn give_up(&self, connection: &str, client: Client, reason: &str) {
        self.revoke_own(connection, client);
        self.host.tell(DIALOG_TITLE, &format!("{reason} Il collegamento è stato annullato: puoi riprovare da Impostazioni."));
    }

    fn revoke_own(&self, connection: &str, client: Client) {
        // No application holds this connection: its token's file goes too.
        let _ = fs::remove_file(self.token_path(client));
        {
            let mut own = lock(&self.own_revokes);
            if own.len() == MAX_OWN_REVOKES {
                own.remove(0);
            }
            own.push(connection.to_owned());
        }
        if !self.send(&revoke_line(connection)) {
            note("the revocation could not be sent");
        }
    }

    /// The text the lawyer copies from: a file of the app's data folder, 0600, shown in the file manager, because a
    /// native dialog's text cannot be relied on to be selectable. When even that fails the connection is taken back.
    fn hand_over(&self, connection: &str, client: Client, reason: &str, body: &str) {
        let path = self.hand_over_path(client);
        let content = format!(
            "LexCraft: collegamento di {}\n\n{reason}\n\n{body}\n\nLa chiave del collegamento non è in questo file: sta nel file indicato nella voce, che non va cancellato né condiviso.\n",
            client.label()
        );
        let saved = self.private_folder().is_some() && atomic_write(&path, content.as_bytes()).is_ok();
        if !saved {
            note("the text to copy could not be saved: revoked");
            self.give_up(connection, client, &format!("{reason} E non sono riuscito a salvare le istruzioni."));
            return;
        }
        self.host.reveal(&path);
        self.host.tell(
            DIALOG_TITLE,
            &format!(
                "{reason}\n\nHo salvato qui le istruzioni da copiare:\n{}",
                path.display()
            ),
        );
    }

    fn hand_over_path(&self, client: Client) -> PathBuf {
        self.data.join(MCP_FOLDER).join(format!("{}.txt", client.name()))
    }

    fn token_path(&self, client: Client) -> PathBuf {
        self.data.join(MCP_FOLDER).join(format!("{TOKEN_FILE_PREFIX}{}", client.name()))
    }

    /// `<data>/mcp`, made if it is not there and 0700 in any case (a folder that already existed is narrowed too).
    /// None when it cannot be made private.
    fn private_folder(&self) -> Option<PathBuf> {
        let folder = self.data.join(MCP_FOLDER);
        fs::create_dir_all(&folder).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).ok()?;
        }
        folder.is_dir().then_some(folder)
    }

    /// The lawyer revoked a connection in the page (or the shell did, `revoke_own`): the entry goes out of the
    /// application's configuration when it can, and what it cannot is told.
    fn revoked(&self, connection: &str, client: Client) {
        let _ = fs::remove_file(self.hand_over_path(client));
        let _ = fs::remove_file(self.token_path(client));
        {
            let mut own = lock(&self.own_revokes);
            if let Some(at) = own.iter().position(|id| id == connection) {
                own.remove(at);
                return;
            }
        }
        let _one_writer = lock(&self.writing);
        match client.writer() {
            Writer::Json { key, .. } => {
                let outcome = self.host.config_file(client).map_or(Ok(()), |path| remove_entry_in(&path, key));
                if let Err(error) = outcome {
                    note(&format!("{}'s entry not removed ({})", client.name(), kind(&error)));
                    self.host.tell(
                        DIALOG_TITLE,
                        &format!(
                            "Il collegamento di {} è revocato e non funziona più, ma non sono riuscito a togliere la voce \"{ENTRY_NAME}\" \
                             dal suo file di configurazione: puoi toglierla a mano da \"{key}\".",
                            client.label()
                        ),
                    );
                }
            }
            Writer::Command => {
                let (program_name, remove) = if client == Client::Codex { ("codex", codex_remove_args()) } else { ("claude", code_remove_args()) };
                match self.host.find_program(program_name) {
                    Some(program) => {
                        // A failure here most often means the entry was not there any more: the token is dead anyway.
                        if !self.host.run(&program, &remove) {
                            note(&format!("{program_name} mcp remove did not succeed"));
                        }
                    }
                    None => self.host.tell(
                        DIALOG_TITLE,
                        &format!(
                            "Il collegamento di {} è revocato e non funziona più, ma non ho trovato {} per togliere la voce: \
                             puoi farlo con «{}».",
                            client.label(),
                            client.label(),
                            command_text(program_name, &remove, cfg!(windows))
                        ),
                    ),
                }
            }
            Writer::ByHand => {}
        }
    }
}

/// `"lexcraft-app": { … }`, the entry as it is pasted.
fn snippet(entry: &Value) -> String {
    format!("\"{ENTRY_NAME}\": {}", serde_json::to_string_pretty(entry).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    const REQUEST: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_REQUEST: &str = "BBBBBBBBBBBBBBBBBBBBBB";
    const CONNECTION: &str = "123e4567-e89b-42d3-a456-426614174000";

    // ---- the lines ----

    #[test]
    fn reads_the_lines_the_server_writes() {
        assert_eq!(
            parse_line(&format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=claude-desktop access=full")),
            Some(Event::Connect { request: REQUEST.into(), client: Client::ClaudeDesktop, access: Access::Full })
        );
        assert_eq!(
            parse_line(&format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=read\r")),
            Some(Event::Connect { request: REQUEST.into(), client: Client::Other, access: Access::Read })
        );
        // The very line of the core's test (`mcpChannel.test.ts`): base64url of '/tmp/x/mcp.sock'.
        assert_eq!(
            parse_line(&format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=L3RtcC94L21jcC5zb2Nr")),
            Some(Event::Granted { request: REQUEST.into(), connection: CONNECTION.into(), address: "/tmp/x/mcp.sock".into() })
        );
        assert_eq!(
            parse_line(&format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=XFwuXHBpcGVcbGV4Y3JhZnQtbWNwLWFiMTI")),
            Some(Event::Granted { request: REQUEST.into(), connection: CONNECTION.into(), address: r"\\.\pipe\lexcraft-mcp-ab12".into() })
        );
        assert_eq!(parse_line(&format!("LEXCRAFT_MCP_REFUSED request={REQUEST}")), Some(Event::Refused { request: REQUEST.into() }));
        assert_eq!(
            parse_line(&format!("LEXCRAFT_MCP_REVOKED connection={CONNECTION} client=claude-code")),
            Some(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeCode })
        );
    }

    #[test]
    fn ignores_every_malformed_line() {
        let good_address = "L3RtcC94L21jcC5zb2Nr";
        let lines = [
            // not ours, or not exactly the line
            String::new(),
            "LEXCRAFT_MCP_CONNECT".into(),
            format!(" LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=full"),
            format!("[lexcraft] LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=full"),
            format!("lexcraft_mcp_connect request={REQUEST} client=other access=full"),
            format!("LEXCRAFT_MCP_CONNECT  request={REQUEST} client=other access=full"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=full "),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=full extra=1"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=full\n"),
            // fields out of order, missing, or of the wrong shape
            format!("LEXCRAFT_MCP_CONNECT client=other request={REQUEST} access=full"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other"),
            "LEXCRAFT_MCP_CONNECT request=short client=other access=full".into(),
            format!("LEXCRAFT_MCP_CONNECT request={}= client=other access=full", &REQUEST[1..]),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=Other access=full"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=chatgpt access=full"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access=write"),
            format!("LEXCRAFT_MCP_CONNECT request={REQUEST} client=other access="),
            // granted
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection=not-a-uuid address={good_address}"),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION}"),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address="),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=L3RtcC94L21jcC5zb2NrA"), // a length no bytes make
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=L3RtcC94L21jcC5zb2N"), // stray bits
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=L3RtcC94L21jcC5zb2Nr="),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address=L3RtcC94+21jcC5zb2Nr"),
            // an address that is no absolute path nor pipe: "tmp/x", "a\nb" as a path, a relative "x"
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address={}", key::base64url(b"tmp/x/mcp.sock")),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address={}", key::base64url(b"/tmp/x\nmcp.sock")),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address={}", key::base64url(&[b'/', 0xff, 0xfe])),
            format!("LEXCRAFT_MCP_GRANTED request={REQUEST} connection={CONNECTION} address={}", key::base64url(format!("/{}", "a".repeat(512)).as_bytes())),
            // refused and revoked
            "LEXCRAFT_MCP_REFUSED request=".into(),
            format!("LEXCRAFT_MCP_REFUSED request={REQUEST} x"),
            format!("LEXCRAFT_MCP_REVOKED connection={CONNECTION}"),
            format!("LEXCRAFT_MCP_REVOKED connection={CONNECTION} client=other2"),
            format!("LEXCRAFT_MCP_REVOKED connection={}x client=other", &CONNECTION[1..]),
        ];
        for line in lines {
            assert_eq!(parse_line(&line), None, "{line:?}");
        }
    }

    #[test]
    fn an_address_that_leaves_stray_bits_is_not_one() {
        // "/" is `Lw`; `Lx` decodes to the same byte with a bit left over.
        assert_eq!(decode_base64url("Lw"), Some(b"/".to_vec()));
        assert_eq!(decode_base64url("Lx"), None);
    }

    #[test]
    fn the_token_and_its_hash_have_the_shapes_the_server_reads() {
        let token = new_token().unwrap();
        assert_eq!(token.len(), 43);
        assert!(token.bytes().all(is_url_char));
        assert_ne!(token, new_token().unwrap());
        let hash = token_hash(&token);
        assert!(key::is_key(&hash), "64 lower-case hex: {hash}");
        // A known vector, computed apart with `shasum -a 256`.
        assert_eq!(token_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn the_stdin_lines_are_the_ones_the_server_reads() {
        let hash = "a".repeat(64);
        assert_eq!(
            grant_line(REQUEST, Client::ClaudeCode, Access::Read, &hash),
            format!("mcp-grant={REQUEST} client=claude-code access=read hash={hash}")
        );
        assert_eq!(deny_line(REQUEST), format!("mcp-deny={REQUEST}"));
        assert_eq!(revoke_line(CONNECTION), format!("mcp-revoke={CONNECTION}"));
    }

    #[test]
    fn the_consent_says_what_the_spec_says() {
        let full = consent_text(Client::ClaudeDesktop, Access::Full);
        assert_eq!(
            full,
            "Collegare Claude (app da scrivania) al tuo Work?\n\nPotrà leggere e modificare pratiche, scadenze, soggetti, tempi e compensi e le impostazioni dello studio, \
             e leggere i documenti delle pratiche, come fai tu dall'app. Quello che legge viene inviato al servizio dell'app AI che usi (per Claude, Anthropic): non passa per LexCraft. \
             Le eliminazioni e le modifiche alle regole dei termini te le chiederà una per una; per importare un file dal computer te lo chiederà ogni volta LexCraft, in una finestra come questa. Puoi scollegarla quando vuoi da Impostazioni."
        );
        let read = consent_text(Client::Other, Access::Read);
        assert!(read.starts_with("Collegare un'altra app AI al tuo Work?\n\nPotrà leggere pratiche, scadenze"));
        assert!(read.contains("e i documenti delle pratiche, come fai tu dall'app."));
        assert!(!read.contains("modificare") && !read.contains("eliminazioni"));
        assert!(read.contains("Anthropic") && read.ends_with("Puoi scollegarla quando vuoi da Impostazioni."));
        assert!(consent_text(Client::ClaudeCode, Access::Full).starts_with("Collegare Claude Code al tuo Work?"));
    }

    // ---- the configuration writer ----

    /// A folder of its own, removed when dropped.
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Dir {
            let dir = std::env::temp_dir().join(format!("lexcraft-mcp-test-{}", key::random_urlsafe().unwrap()));
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn launcher() -> Launcher {
        Launcher { node: "/Applications/LexCraft.app/Contents/MacOS/node".into(), script: "/Applications/LexCraft.app/Contents/Resources/mcp/lexcraft-mcp-local.mjs".into() }
    }

    /// The entry, naming the token's file `/data/mcp/token-<name>`.
    fn entry(name: &str) -> Value {
        entry_value(&launcher(), Path::new(&format!("/data/mcp/token-{name}")), "/data/mcp.sock").unwrap()
    }

    fn read_json(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn the_entry_is_the_one_of_the_spec() {
        assert_eq!(
            entry("T"),
            json!({
                "command": "/Applications/LexCraft.app/Contents/MacOS/node",
                "args": ["/Applications/LexCraft.app/Contents/Resources/mcp/lexcraft-mcp-local.mjs"],
                "env": { "LEXCRAFT_MCP_TOKEN_FILE": "/data/mcp/token-T", "LEXCRAFT_MCP_ADDRESS": "/data/mcp.sock" },
            })
        );
    }

    #[test]
    fn a_missing_file_is_created_with_the_entry() {
        let dir = Dir::new();
        let path = dir.join("claude_desktop_config.json");
        write_entry(&path, &entry("T1")).unwrap();
        assert_eq!(read_json(&path), json!({ "mcpServers": { "lexcraft-app": entry("T1") } }));
        assert!(!backup_path(&path).exists(), "there was nothing to keep");
    }

    #[test]
    fn a_missing_folder_means_the_app_is_not_there() {
        let dir = Dir::new();
        let path = dir.join("Claude").join("claude_desktop_config.json");
        assert_eq!(write_entry(&path, &entry("T")), Err(ConfigError::NoApp));
        assert!(!dir.join("Claude").exists(), "no folder is made for an app that is not installed");
        assert_eq!(remove_entry(&path), Ok(()));
    }

    #[test]
    fn an_empty_object_and_an_empty_file_get_the_section() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        fs::write(&path, "{}").unwrap();
        write_entry(&path, &entry("T")).unwrap();
        assert_eq!(read_json(&path), json!({ "mcpServers": { "lexcraft-app": entry("T") } }));
        fs::write(&path, "  \n").unwrap();
        write_entry(&path, &entry("T2")).unwrap();
        assert_eq!(read_json(&path), json!({ "mcpServers": { "lexcraft-app": entry("T2") } }));
    }

    #[test]
    fn other_servers_and_other_keys_stay_in_their_order() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        let original = r#"{"theme":"dark","mcpServers":{"zeta":{"command":"z"},"alpha":{"command":"a","args":["1","2"]}},"numbers":[1,2.5,3],"last":null}"#;
        fs::write(&path, original).unwrap();
        write_entry(&path, &entry("T")).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&value), ["theme", "mcpServers", "numbers", "last"]);
        assert_eq!(keys(&value["mcpServers"]), ["zeta", "alpha", "lexcraft-app"]);
        let mut expected: Value = serde_json::from_str(original).unwrap();
        expected["mcpServers"]["lexcraft-app"] = entry("T");
        assert_eq!(value, expected);
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn an_existing_lexcraft_entry_is_replaced_in_place() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        fs::write(&path, r#"{"mcpServers":{"a":{},"lexcraft-app":{"command":"old"},"b":{}}}"#).unwrap();
        write_entry(&path, &entry("NEW")).unwrap();
        let value = read_json(&path);
        assert_eq!(value["mcpServers"]["lexcraft-app"], entry("NEW"));
        assert_eq!(value["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a", "lexcraft-app", "b"]);
    }

    #[test]
    fn the_apps_entry_under_the_old_name_goes_and_another_programs_stays() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        // Before T170 the app wrote `lexcraft`: its own (it names the token file) goes when the new one goes in.
        let old = serde_json::to_string(&entry("OLD")).unwrap();
        fs::write(&path, format!(r#"{{"mcpServers":{{"a":{{}},"lexcraft":{old}}}}}"#)).unwrap();
        write_entry(&path, &entry("NEW")).unwrap();
        let value = read_json(&path);
        assert_eq!(value["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a", "lexcraft-app"]);
        // And when the app's entry is taken out.
        fs::write(&path, format!(r#"{{"mcpServers":{{"lexcraft":{old},"b":{{}}}}}}"#)).unwrap();
        remove_entry(&path).unwrap();
        assert_eq!(read_json(&path), json!({ "mcpServers": { "b": {} } }));
        // Someone else's `lexcraft` is not the app's to touch.
        fs::write(&path, r#"{"mcpServers":{"lexcraft":{"command":"altro"}}}"#).unwrap();
        write_entry(&path, &entry("NEW")).unwrap();
        assert_eq!(read_json(&path)["mcpServers"]["lexcraft"], json!({ "command": "altro" }));
        remove_entry(&path).unwrap();
        assert_eq!(read_json(&path), json!({ "mcpServers": { "lexcraft": { "command": "altro" } } }));
    }

    #[test]
    fn a_copy_of_the_file_as_it_was_is_kept_beside_it() {
        let dir = Dir::new();
        let path = dir.join("claude_desktop_config.json");
        let original = "{ \"mcpServers\": { \"a\": { \"command\": \"x\" } } }\n";
        fs::write(&path, original).unwrap();
        write_entry(&path, &entry("T")).unwrap();
        let backup = dir.join("claude_desktop_config.json.lexcraft-backup");
        assert_eq!(backup_path(&path), backup);
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        // Written again: the copy is the file as it was just before.
        let second = fs::read_to_string(&path).unwrap();
        write_entry(&path, &entry("T2")).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), second);
    }

    #[cfg(unix)]
    #[test]
    fn the_file_and_its_copy_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let path = dir.join("c.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_entry(&path, &entry("T")).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&backup_path(&path)), 0o600);
        // A new file too.
        let fresh = dir.join("new.json");
        write_entry(&fresh, &entry("T")).unwrap();
        assert_eq!(mode(&fresh), 0o600);
    }

    #[test]
    fn a_file_that_does_not_parse_is_left_alone() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        for broken in ["{ \"mcpServers\": ", "not json", "[]", "\"x\"", "{\"mcpServers\": []}", "{\"mcpServers\": null}", "{\"a\":1,}"] {
            fs::write(&path, broken).unwrap();
            assert_eq!(write_entry(&path, &entry("T")), Err(ConfigError::Unparsable), "{broken}");
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
            assert_eq!(remove_entry(&path), Err(ConfigError::Unparsable), "{broken}");
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        }
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(write_entry(&path, &entry("T")), Err(ConfigError::Unparsable));
        assert!(!backup_path(&path).exists(), "nothing was changed, so nothing is kept");
        // Only the file is in the folder: no temporary file was left.
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_symbolic_link_is_never_followed() {
        let dir = Dir::new();
        let target = dir.join("target.json");
        fs::write(&target, "{}").unwrap();
        let link = dir.join("c.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(write_entry(&link, &entry("T")), Err(ConfigError::Symlink));
        assert_eq!(remove_entry(&link), Err(ConfigError::Symlink));
        assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        // A link where the copy goes is replaced, not written through.
        let plain = dir.join("p.json");
        fs::write(&plain, "{}").unwrap();
        let decoy = dir.join("decoy");
        fs::write(&decoy, "keep").unwrap();
        std::os::unix::fs::symlink(&decoy, backup_path(&plain)).unwrap();
        write_entry(&plain, &entry("T")).unwrap();
        assert_eq!(fs::read_to_string(&decoy).unwrap(), "keep");
        assert_eq!(fs::read_to_string(backup_path(&plain)).unwrap(), "{}");
    }

    #[test]
    fn revoking_takes_only_the_entry_out() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        fs::write(&path, r#"{"x":1,"mcpServers":{"a":{"command":"a"},"lexcraft-app":{"command":"l"},"b":{"command":"b"}}}"#).unwrap();
        remove_entry(&path).unwrap();
        let value = read_json(&path);
        assert_eq!(value, json!({ "x": 1, "mcpServers": { "a": { "command": "a" }, "b": { "command": "b" } } }));
        assert_eq!(value["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["a", "b"], "the others keep their order");
        assert!(fs::read_to_string(backup_path(&path)).unwrap().contains("lexcraft"));
    }

    #[test]
    fn revoking_where_there_is_nothing_writes_nothing() {
        let dir = Dir::new();
        let path = dir.join("c.json");
        assert_eq!(remove_entry(&path), Ok(()));
        assert!(!path.exists());
        for content in ["{}", r#"{"mcpServers":{}}"#, r#"{"mcpServers":{"a":{}}}"#] {
            fs::write(&path, content).unwrap();
            remove_entry(&path).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), content);
            assert!(!backup_path(&path).exists());
        }
    }

    // ---- Claude Code ----

    #[test]
    fn claude_codes_command_is_a_list_of_arguments() {
        let args = code_add_args(&launcher(), Path::new("/data/mcp/token-claude-code"), "/data/mcp.sock").unwrap();
        assert_eq!(
            args,
            [
                "mcp", "add", "--scope", "user", "lexcraft-app", "-e", "LEXCRAFT_MCP_TOKEN_FILE=/data/mcp/token-claude-code", "-e", "LEXCRAFT_MCP_ADDRESS=/data/mcp.sock", "--",
                "/Applications/LexCraft.app/Contents/MacOS/node", "/Applications/LexCraft.app/Contents/Resources/mcp/lexcraft-mcp-local.mjs",
            ]
        );
        assert_eq!(code_remove_args(), ["mcp", "remove", "--scope", "user", "lexcraft-app"]);
    }

    #[test]
    fn the_command_to_copy_is_quoted_for_the_terminal() {
        let spaced = Launcher { node: "/Applications/My LexCraft.app/node".into(), script: "/it's/x.mjs".into() };
        let args = code_add_args(&spaced, Path::new("/data dir/mcp/token-claude-code"), "/data dir/mcp.sock").unwrap();
        let unix = code_command_text(&args, false);
        assert!(unix.starts_with("claude mcp add --scope user lexcraft-app -e 'LEXCRAFT_MCP_TOKEN_FILE=/data dir/mcp/token-claude-code' -e 'LEXCRAFT_MCP_ADDRESS=/data dir/mcp.sock' -- "));
        assert!(unix.ends_with("'/Applications/My LexCraft.app/node' '/it'\\''s/x.mjs'"));
        let windows = Launcher { node: r"C:\Program Files\LexCraft\node.exe".into(), script: r"C:\Program Files\LexCraft\resources\mcp\lexcraft-mcp-local.mjs".into() };
        let args = code_add_args(&windows, Path::new(r"C:\Users\a\AppData\Local\it.lexcraft.app\mcp\token-claude-code"), r"\\.\pipe\lexcraft-mcp-ab12").unwrap();
        let text = code_command_text(&args, true);
        assert!(text.contains(r"-e LEXCRAFT_MCP_TOKEN_FILE=C:\Users\a\AppData\Local\it.lexcraft.app\mcp\token-claude-code -e LEXCRAFT_MCP_ADDRESS=\\.\pipe\lexcraft-mcp-ab12 -- "));
        assert!(text.ends_with(r#""C:\Program Files\LexCraft\node.exe" "C:\Program Files\LexCraft\resources\mcp\lexcraft-mcp-local.mjs""#));
    }

    #[cfg(unix)]
    fn our_uid(dir: &Dir) -> u32 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&dir.0).unwrap().uid()
    }

    #[cfg(unix)]
    #[test]
    fn claude_is_found_only_as_an_executable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("claude"), "#!/bin/sh\n").unwrap(); // not executable
        assert_eq!(find_in([a.clone(), b.clone()], false, |_| true), None);
        fs::write(b.join("claude"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(b.join("claude"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_in([a.clone(), b.clone()], false, |_| true), Some(b.join("claude")));
        assert_eq!(find_in([a.clone(), b.clone()], false, |_| false), None, "what is not trusted is skipped");
        assert_eq!(find_in([a, b], true, |_| true), None, "on Windows only claude.exe counts");
    }

    #[cfg(unix)]
    #[test]
    fn claude_is_run_only_when_the_user_alone_could_have_put_it_there() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Dir::new();
        let uid = our_uid(&dir);
        let mode = |path: &Path, mode: u32| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        let folder = dir.join("bin");
        fs::create_dir_all(&folder).unwrap();
        mode(&folder, 0o755);
        let claude = folder.join("claude");
        fs::write(&claude, "#!/bin/sh\n").unwrap();
        mode(&claude, 0o755);
        assert!(trusted_executable(&claude, uid), "ours, nobody else may write");
        assert!(!trusted_executable(&claude, uid.wrapping_add(1)) || uid == 0, "owned by someone else");
        // The file writable by the group or everyone.
        for bad in [0o775, 0o757, 0o777] {
            mode(&claude, bad);
            assert!(!trusted_executable(&claude, uid), "file {bad:o}");
        }
        mode(&claude, 0o755);
        // The folder writable by the group or everyone.
        for bad in [0o775, 0o757, 0o777] {
            mode(&folder, bad);
            assert!(!trusted_executable(&claude, uid), "folder {bad:o}");
        }
        mode(&folder, 0o755);
        assert!(trusted_executable(&claude, uid));
        // Not a regular file.
        let as_dir = dir.join("d");
        fs::create_dir_all(as_dir.join("claude")).unwrap();
        assert!(!trusted_executable(&as_dir.join("claude"), uid));
        assert!(!trusted_executable(&dir.join("nothing"), uid));
        // A link is judged by where it leads and by its own folder: a good target through a link in a bad folder is refused.
        let loose = dir.join("loose");
        fs::create_dir_all(&loose).unwrap();
        mode(&loose, 0o777);
        std::os::unix::fs::symlink(&claude, loose.join("claude")).unwrap();
        assert!(!trusted_executable(&loose.join("claude"), uid));
        let tight = dir.join("tight");
        fs::create_dir_all(&tight).unwrap();
        mode(&tight, 0o755);
        std::os::unix::fs::symlink(&claude, tight.join("claude")).unwrap();
        assert!(trusted_executable(&tight.join("claude"), uid));
        // ... and a bad target through a link in a good folder too.
        mode(&claude, 0o777);
        assert!(!trusted_executable(&tight.join("claude"), uid));
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_hangs_is_killed_and_one_that_fails_is_a_failure() {
        let sh = Path::new("/bin/sh");
        assert!(run_program(sh, &["-c".into(), "exit 0".into()], Duration::from_secs(5)));
        assert!(!run_program(sh, &["-c".into(), "exit 3".into()], Duration::from_secs(5)));
        let t0 = Instant::now();
        assert!(!run_program(sh, &["-c".into(), "sleep 30".into()], Duration::from_millis(200)));
        assert!(t0.elapsed() < Duration::from_secs(10));
        assert!(!run_program(Path::new("/nonexistent/claude"), &[], Duration::from_secs(1)));
    }

    // ---- the flow, against a fake system ----

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Sink {
        fn lines(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap().lines().map(str::to_owned).collect()
        }
    }

    #[derive(Default)]
    struct World {
        /// The answers to the consent, one per dialog (true when none is left).
        answers: Mutex<VecDeque<bool>>,
        /// The consent waits for this before it answers.
        gate: Mutex<Option<mpsc::Receiver<()>>>,
        asked: AtomicUsize,
        told: Mutex<Vec<String>>,
        revealed: Mutex<Vec<PathBuf>>,
        config: Mutex<Option<PathBuf>>,
        /// The configuration files of the other applications (T214), by the server's name.
        configs: Mutex<std::collections::HashMap<&'static str, PathBuf>>,
        claude: Mutex<Option<PathBuf>>,
        codex: Mutex<Option<PathBuf>>,
        runs: Mutex<Vec<Vec<String>>>,
        run_ok: AtomicBool,
        hasty: AtomicBool,
    }

    #[derive(Clone)]
    struct Fake(Arc<World>);

    impl Host for Fake {
        fn ask(&self, _title: &str, text: &str) -> bool {
            assert!(text.starts_with("Collegare "));
            self.0.asked.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = self.0.gate.lock().unwrap().take() {
                let _ = gate.recv_timeout(Duration::from_secs(10));
            }
            self.0.answers.lock().unwrap().pop_front().unwrap_or(true)
        }
        fn ask_file(&self, _title: &str, text: &str) -> bool {
            assert!(text.starts_with("Richiesta da "));
            self.0.asked.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = self.0.gate.lock().unwrap().take() {
                let _ = gate.recv_timeout(Duration::from_secs(10));
            }
            // A yes takes the time of reading, but for the first when the test makes it hasty.
            if !self.0.hasty.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(60));
            }
            self.0.answers.lock().unwrap().pop_front().expect("an answer")
        }
        fn come_forward(&self) {}
        fn tell(&self, _title: &str, text: &str) {
            self.0.told.lock().unwrap().push(text.to_owned());
        }
        fn reveal(&self, path: &Path) {
            self.0.revealed.lock().unwrap().push(path.to_owned());
        }
        fn config_file(&self, client: Client) -> Option<PathBuf> {
            if client == Client::ClaudeDesktop {
                return self.0.config.lock().unwrap().clone();
            }
            self.0.configs.lock().unwrap().get(client.name()).cloned()
        }
        fn find_program(&self, program: &str) -> Option<PathBuf> {
            match program {
                "claude" => self.0.claude.lock().unwrap().clone(),
                "codex" => self.0.codex.lock().unwrap().clone(),
                _ => None,
            }
        }
        fn run(&self, _program: &Path, args: &[String]) -> bool {
            self.0.runs.lock().unwrap().push(args.to_vec());
            // Removing is allowed to fail; adding follows `run_ok`.
            args.get(1).map(String::as_str) != Some("add") || self.0.run_ok.load(Ordering::SeqCst)
        }
    }

    struct Rig {
        _dir: Dir,
        world: Arc<World>,
        mcp: Arc<Mcp<Fake>>,
        sink: Sink,
        config: PathBuf,
        data: PathBuf,
    }

    fn rig() -> Rig {
        let dir = Dir::new();
        let world = Arc::new(World { run_ok: AtomicBool::new(true), ..World::default() });
        let config = dir.join("claude_desktop_config.json");
        *world.config.lock().unwrap() = Some(config.clone());
        let script = dir.join("lexcraft-mcp-local.mjs");
        fs::write(&script, "// the MCP process").unwrap();
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let mcp = Mcp::new(Fake(Arc::clone(&world)), Some(Launcher { node: "/app/node".into(), script }), data.clone());
        let sink = Sink::default();
        mcp.attach(ServerInput::new(sink.clone()));
        Rig { _dir: dir, world, mcp, sink, config, data }
    }

    impl Rig {
        fn connect(&self, request: &str, client: Client, access: Access) {
            self.mcp.process(Event::Connect { request: request.into(), client, access });
        }
        /// The token the shell made, from the hash it sent: only the hash is in the grant line, so a test finds the
        /// token where the flow holds it.
        fn token_of(&self, request: &str) -> String {
            lock(&self.mcp.pending).get(request).map(|held| held.token.clone()).expect("a token is held")
        }
        fn grant(&self, request: &str, connection: &str, address: &str) {
            self.mcp.process(Event::Granted { request: request.into(), connection: connection.into(), address: address.into() });
        }
        fn told(&self) -> Vec<String> {
            self.world.told.lock().unwrap().clone()
        }
    }

    #[test]
    fn yes_makes_a_token_sends_only_its_hash_and_keeps_it_until_the_server_answers() {
        let rig = rig();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Read);
        let token = rig.token_of(REQUEST);
        assert_eq!(token.len(), 43);
        let lines = rig.sink.lines();
        assert_eq!(lines, [grant_line(REQUEST, Client::ClaudeDesktop, Access::Read, &token_hash(&token))]);
        assert!(!lines[0].contains(&token), "the token never reaches the server");
        assert!(!rig.config.exists(), "nothing is written before the server grants");
        // The server's answer: the entry goes in, the token leaves memory.
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert!(lock(&rig.mcp.pending).is_empty());
        let value = read_json(&rig.config);
        let token_file = rig.data.join("mcp").join("token-claude-desktop");
        assert_eq!(
            value["mcpServers"]["lexcraft-app"]["env"],
            json!({ "LEXCRAFT_MCP_TOKEN_FILE": token_file.to_str().unwrap(), "LEXCRAFT_MCP_ADDRESS": "/data/mcp.sock" })
        );
        assert_eq!(value["mcpServers"]["lexcraft-app"]["command"], "/app/node");
        // The token is in its file and in no other file of the rig, the configuration included.
        assert_eq!(fs::read_to_string(&token_file).unwrap(), token);
        assert!(!fs::read_to_string(&rig.config).unwrap().contains(&token));
        assert!(!fs::read_to_string(backup_path(&rig.config)).unwrap_or_default().contains(&token));
        assert_eq!(rig.sink.lines().len(), 1, "no revocation");
        assert_eq!(rig.told().len(), 1);
        assert!(rig.told()[0].starts_with("Claude (app da scrivania) è collegata"));
    }

    #[test]
    fn no_sends_the_denial_and_makes_no_token() {
        let rig = rig();
        rig.world.answers.lock().unwrap().push_back(false);
        rig.connect(REQUEST, Client::Other, Access::Full);
        assert_eq!(rig.sink.lines(), [deny_line(REQUEST)]);
        assert!(lock(&rig.mcp.pending).is_empty());
        // The dialog is free again.
        rig.connect(OTHER_REQUEST, Client::Other, Access::Full);
        assert_eq!(rig.sink.lines().len(), 2);
    }

    #[test]
    fn a_second_request_while_a_dialog_is_open_is_denied() {
        let rig = rig();
        let (open, hold) = mpsc::channel();
        *rig.world.gate.lock().unwrap() = Some(hold);
        let first = {
            let mcp = Arc::clone(&rig.mcp);
            std::thread::spawn(move || mcp.process(Event::Connect { request: REQUEST.into(), client: Client::ClaudeDesktop, access: Access::Full }))
        };
        while rig.world.asked.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        rig.connect(OTHER_REQUEST, Client::ClaudeCode, Access::Full);
        assert_eq!(rig.sink.lines(), [deny_line(OTHER_REQUEST)]);
        assert_eq!(rig.world.asked.load(Ordering::SeqCst), 1, "the second never became a dialog");
        open.send(()).unwrap();
        first.join().unwrap();
        let lines = rig.sink.lines();
        assert_eq!(lines.len(), 2);
        assert!(lines[1].starts_with(&format!("mcp-grant={REQUEST} client=claude-desktop access=full hash=")));
    }

    #[test]
    fn a_refusal_forgets_the_token_and_writes_nothing() {
        let rig = rig();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        rig.mcp.process(Event::Refused { request: REQUEST.into() });
        assert!(lock(&rig.mcp.pending).is_empty());
        assert!(!rig.config.exists());
        assert_eq!(rig.told().len(), 1);
        // A grant for a request the shell holds no token for is ignored.
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        rig.grant("CCCCCCCCCCCCCCCCCCCCCC", CONNECTION, "/data/mcp.sock");
        assert!(!rig.config.exists());
        assert_eq!(rig.told().len(), 1);
    }

    #[test]
    fn a_build_without_the_mcp_process_connects_nothing() {
        let rig = rig();
        fs::remove_file(&rig.mcp.launcher.as_ref().unwrap().script).unwrap();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        assert_eq!(rig.sink.lines(), [deny_line(REQUEST)]);
        assert_eq!(rig.world.asked.load(Ordering::SeqCst), 0, "no question the lawyer cannot get anything from");
        assert_eq!(rig.told().len(), 1);
    }

    #[test]
    fn a_configuration_that_cannot_be_edited_is_handed_over_as_text_and_the_connection_stays() {
        let rig = rig();
        fs::write(&rig.config, "{ broken").unwrap();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        let token = rig.token_of(REQUEST);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert_eq!(fs::read_to_string(&rig.config).unwrap(), "{ broken", "left as it was");
        let file = rig.data.join("mcp").join("claude-desktop.txt");
        let text = fs::read_to_string(&file).unwrap();
        assert!(!text.contains(&token), "the text to copy never holds the token");
        assert!(text.contains("LEXCRAFT_MCP_TOKEN_FILE") && text.contains("\"lexcraft-app\": {") && text.contains("mcpServers"));
        assert_eq!(fs::read_to_string(rig.data.join("mcp").join("token-claude-desktop")).unwrap(), token);
        assert_eq!(*rig.world.revealed.lock().unwrap(), [file.clone()]);
        assert!(rig.told()[0].contains("non l'ho toccato") && rig.told()[0].contains(&file.display().to_string()));
        assert!(!rig.told()[0].contains(&token), "the dialog never shows the key");
        assert_eq!(rig.sink.lines().len(), 1, "the lawyer can paste it: no revocation");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Revoking in the page removes the file.
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeDesktop });
        assert!(!file.exists());
    }

    #[test]
    fn another_app_gets_the_text_to_copy() {
        let rig = rig();
        rig.connect(REQUEST, Client::Other, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let text = fs::read_to_string(rig.data.join("mcp").join("other.txt")).unwrap();
        assert!(text.contains("\"lexcraft-app\": {") && text.contains("LEXCRAFT_MCP_ADDRESS"));
        assert!(!rig.config.exists(), "no configuration of Claude desktop is touched");
        assert_eq!(rig.sink.lines().len(), 1);
    }

    #[test]
    fn a_text_that_cannot_be_saved_takes_the_connection_back() {
        let rig = rig();
        // A folder where the text's file should be: the token's file is written, the text cannot be.
        fs::create_dir_all(rig.data.join("mcp").join("other.txt")).unwrap();
        rig.connect(REQUEST, Client::Other, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert_eq!(rig.sink.lines().last().unwrap(), &revoke_line(CONNECTION));
        assert!(rig.told()[0].contains("annullato"));
        assert!(!rig.data.join("mcp").join("token-other").exists(), "the connection is gone, so is its token");
        // The server's echo of that revocation is not acted on.
        let told = rig.told().len();
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::Other });
        assert_eq!(rig.told().len(), told);
        assert!(lock(&rig.mcp.own_revokes).is_empty());
    }

    #[test]
    fn claude_code_is_configured_through_its_own_command() {
        let rig = rig();
        *rig.world.claude.lock().unwrap() = Some("/bin/claude".into());
        rig.connect(REQUEST, Client::ClaudeCode, Access::Full);
        let token = rig.token_of(REQUEST);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let runs = rig.world.runs.lock().unwrap().clone();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0], code_remove_args(), "an older entry first");
        assert!(runs.iter().all(|run| run[..] != ["mcp", "remove", "--scope", "user", "lexcraft"]), "the old name is not the app's to remove");
        assert_eq!(runs[1][..5], ["mcp", "add", "--scope", "user", "lexcraft-app"]);
        let token_file = rig.data.join("mcp").join("token-claude-code");
        assert!(runs[1].contains(&format!("LEXCRAFT_MCP_TOKEN_FILE={}", token_file.display())));
        assert!(runs.iter().flatten().all(|arg| !arg.contains(&token)), "the token is on no command line");
        assert_eq!(fs::read_to_string(&token_file).unwrap(), token);
        assert!(runs[1].contains(&"LEXCRAFT_MCP_ADDRESS=/data/mcp.sock".to_owned()));
        assert_eq!(rig.sink.lines().len(), 1);
        assert!(rig.told()[0].starts_with("Claude Code è collegato"));
        // Revoked in the page: its own `remove`.
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeCode });
        assert_eq!(rig.world.runs.lock().unwrap().last().unwrap(), &code_remove_args());
    }

    #[test]
    fn a_failed_claude_code_command_takes_the_connection_back() {
        let rig = rig();
        *rig.world.claude.lock().unwrap() = Some("/bin/claude".into());
        rig.world.run_ok.store(false, Ordering::SeqCst);
        rig.connect(REQUEST, Client::ClaudeCode, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert_eq!(rig.sink.lines().last().unwrap(), &revoke_line(CONNECTION));
        assert!(rig.told()[0].contains("annullato"));
        // Its echo does not run `remove` again.
        let runs = rig.world.runs.lock().unwrap().len();
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeCode });
        assert_eq!(rig.world.runs.lock().unwrap().len(), runs);
    }

    #[test]
    fn without_claude_code_the_command_is_handed_over() {
        let rig = rig();
        rig.connect(REQUEST, Client::ClaudeCode, Access::Full);
        let token = rig.token_of(REQUEST);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let text = fs::read_to_string(rig.data.join("mcp").join("claude-code.txt")).unwrap();
        assert!(text.contains("claude mcp add --scope user lexcraft") && text.contains("LEXCRAFT_MCP_TOKEN_FILE=") && !text.contains(&token));
        assert!(rig.world.runs.lock().unwrap().is_empty());
        assert_eq!(rig.sink.lines().len(), 1);
    }

    #[test]
    fn revoking_claude_desktop_removes_its_entry_and_keeps_the_rest() {
        let rig = rig();
        fs::write(&rig.config, r#"{"mcpServers":{"other":{"command":"o"}}}"#).unwrap();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert!(read_json(&rig.config)["mcpServers"]["lexcraft-app"].is_object());
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeDesktop });
        assert_eq!(read_json(&rig.config), json!({ "mcpServers": { "other": { "command": "o" } } }));
        // Another application: nothing to take out.
        let told = rig.told().len();
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::Other });
        assert_eq!(rig.told().len(), told);
    }

    #[test]
    fn a_revocation_that_cannot_edit_the_file_is_told_and_not_fatal() {
        let rig = rig();
        fs::write(&rig.config, "{ broken").unwrap();
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeDesktop });
        assert_eq!(fs::read_to_string(&rig.config).unwrap(), "{ broken");
        assert_eq!(rig.told().len(), 1);
        assert!(rig.told()[0].contains("revocato"));
        // Claude Code is not there to ask.
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeCode });
        assert_eq!(rig.told().len(), 2);
    }

    #[test]
    fn the_consents_default_button_is_the_refusal_and_only_one_click_accepts() {
        use tauri_plugin_dialog::MessageDialogResult as R;
        // Return presses the first button, Escape and the close button answer the third: neither accepts.
        assert_eq!(CONSENT_BUTTONS, ["Non collegare", "Collega", "Annulla"]);
        assert!(!accepted(&R::Custom(CONSENT_BUTTONS[0].into()), &CONSENT_BUTTONS));
        assert!(accepted(&R::Custom(CONSENT_BUTTONS[1].into()), &CONSENT_BUTTONS));
        assert!(!accepted(&R::Custom(CONSENT_BUTTONS[2].into()), &CONSENT_BUTTONS));
        for other in [R::Cancel, R::Ok, R::Yes, R::No, R::Custom(String::new()), R::Custom("collega".into()), R::Custom("Collega ".into())] {
            assert!(!accepted(&other, &CONSENT_BUTTONS), "{other:?}");
        }
        assert_eq!(FILE_BUTTONS, ["Non importare", "Importa", "Annulla"]);
        for (button, yes) in FILE_BUTTONS.into_iter().zip([false, true, false]) {
            assert_eq!(accepted(&R::Custom(button.into()), &FILE_BUTTONS), yes, "{button}");
        }
        assert!(!accepted(&R::Custom("Collega".into()), &FILE_BUTTONS) && !accepted(&R::Cancel, &FILE_BUTTONS));
    }

    /// A file that is there and not hidden, as the server names it.
    fn asked(name: &str) -> (PathBuf, Event) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(format!("file-test-{}", key::launch_secret().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        fs::write(&file, "atto").unwrap();
        let event = parse_line(&mcp_file::tests::line("import", "Tizio c. Caio", "", file.to_str().unwrap())).expect("a file event");
        (dir, event)
    }

    #[test]
    fn a_file_goes_in_only_by_the_lawyers_click() {
        let rig = rig();
        for yes in [true, false] {
            let (dir, event) = asked("atto.pdf");
            rig.world.answers.lock().unwrap().push_back(yes);
            rig.mcp.process(event);
            assert_eq!(rig.sink.lines().last().unwrap(), &mcp_file::answer_line(REQUEST, yes));
            let _ = fs::remove_dir_all(dir);
        }
        // Gone meanwhile: a notice, no question, and the same no.
        let (dir, event) = asked("atto.pdf");
        fs::remove_dir_all(dir).unwrap();
        rig.mcp.process(event);
        assert_eq!(rig.sink.lines().last().unwrap(), &mcp_file::answer_line(REQUEST, false));
        assert_eq!((rig.world.asked.load(Ordering::SeqCst), rig.told().len()), (2, 1));
    }

    #[test]
    fn the_second_click_of_a_double_one_is_no_yes() {
        let rig = rig();
        let (dir, event) = asked("atto.pdf");
        rig.world.hasty.store(true, Ordering::SeqCst);
        rig.world.answers.lock().unwrap().extend([true, false]);
        rig.mcp.process(event);
        assert_eq!(rig.world.asked.load(Ordering::SeqCst), 2, "asked again");
        assert_eq!(rig.sink.lines(), [mcp_file::answer_line(REQUEST, false)]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_asked_while_a_dialog_is_open_is_refused_without_a_second_one() {
        let rig = rig();
        let (open, gate) = mpsc::channel();
        *rig.world.gate.lock().unwrap() = Some(gate);
        let (dir, event) = asked("atto.pdf");
        rig.world.answers.lock().unwrap().push_back(true);
        let first = Arc::clone(&rig.mcp);
        let first = std::thread::spawn(move || first.process(event));
        while rig.world.asked.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (other, event) = asked("altro.pdf");
        rig.mcp.process(event);
        rig.mcp.process(parse_line(&format!("LEXCRAFT_MCP_FILE_REFUSED request={OTHER_REQUEST} client=other practice=P-001 reason=missing")).unwrap());
        assert_eq!(rig.sink.lines(), [mcp_file::answer_line(REQUEST, false), mcp_file::answer_line(OTHER_REQUEST, false)]);
        assert!(rig.told().is_empty());
        open.send(()).unwrap();
        first.join().unwrap();
        assert_eq!(rig.sink.lines().last().unwrap(), &mcp_file::answer_line(REQUEST, true));
        let _ = (fs::remove_dir_all(dir), fs::remove_dir_all(other));
    }

    #[test]
    fn a_notice_answers_no_only_when_the_server_waits_for_one() {
        let rig = rig();
        for (reason, answers) in [("missing", 1), ("blocked", 2), ("empty", 3), ("too_large", 4), ("failed", 4), ("expired", 4)] {
            rig.mcp.process(parse_line(&format!("LEXCRAFT_MCP_FILE_REFUSED request={REQUEST} client=other practice=P-001 reason={reason}")).unwrap());
            assert_eq!(rig.sink.lines().len(), answers, "{reason}");
        }
        assert!(rig.sink.lines().iter().all(|line| line == &mcp_file::answer_line(REQUEST, false)));
        assert_eq!(rig.told().len(), 6);
    }

    #[cfg(unix)]
    #[test]
    fn the_token_is_in_a_private_file_in_a_private_folder_even_when_the_folder_was_there() {
        use std::os::unix::fs::PermissionsExt;
        let rig = rig();
        let folder = rig.data.join("mcp");
        fs::create_dir_all(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        rig.connect(REQUEST, Client::Other, Access::Full);
        let token = rig.token_of(REQUEST);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        let file = folder.join("token-other");
        assert_eq!(mode(&file), 0o600);
        assert_eq!(fs::read_to_string(&file).unwrap(), token);
        // Nothing else in the folder holds it, and no temporary file is left.
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            if entry.path() != file {
                assert!(!fs::read_to_string(entry.path()).unwrap().contains(&token), "{:?}", entry.file_name());
            }
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2, "the token's file and the text to copy");
    }

    #[test]
    fn a_revocation_takes_the_token_file_and_the_text_away_but_a_refusal_leaves_an_earlier_one() {
        let rig = rig();
        let file = rig.data.join("mcp").join("token-claude-desktop");
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert!(file.is_file());
        // A later request of the same application that the server does not keep: the live connection's file stays.
        rig.connect(OTHER_REQUEST, Client::ClaudeDesktop, Access::Full);
        let before = fs::read_to_string(&file).unwrap();
        rig.mcp.process(Event::Refused { request: OTHER_REQUEST.into() });
        assert_eq!(fs::read_to_string(&file).unwrap(), before);
        // The lawyer revokes it in the page.
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::ClaudeDesktop });
        assert!(!file.exists());
        assert!(!rig.data.join("mcp").join("claude-desktop.txt").exists());
    }

    #[test]
    fn a_connection_given_up_leaves_no_token_file() {
        let rig = rig();
        *rig.world.claude.lock().unwrap() = Some("/bin/claude".into());
        rig.world.run_ok.store(false, Ordering::SeqCst);
        rig.connect(REQUEST, Client::ClaudeCode, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert!(!rig.data.join("mcp").join("token-claude-code").exists());
        assert_eq!(rig.sink.lines().last().unwrap(), &revoke_line(CONNECTION));
    }

    #[test]
    fn a_token_file_that_cannot_be_written_takes_the_connection_back_and_writes_no_configuration() {
        let rig = rig();
        // A file where the folder should be.
        fs::write(rig.data.join("mcp"), "x").unwrap();
        rig.connect(REQUEST, Client::ClaudeDesktop, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert_eq!(rig.sink.lines().last().unwrap(), &revoke_line(CONNECTION));
        assert!(!rig.config.exists());
        assert!(rig.told()[0].contains("chiave") && rig.told()[0].contains("annullato"));
    }

    #[test]
    fn the_next_launch_deletes_the_text_to_copy_and_keeps_the_token_files() {
        let rig = rig();
        let folder = rig.data.join("mcp");
        fs::create_dir_all(&folder).unwrap();
        for name in ["claude-desktop.txt", "claude-code.txt", "other.txt", "token-other", "token-claude-code"] {
            fs::write(folder.join(name), "x").unwrap();
        }
        let again = Mcp::new(Fake(Arc::clone(&rig.world)), None, rig.data.clone());
        drop(again);
        let mut left: Vec<_> = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["token-claude-code", "token-other"]);
    }

    #[test]
    fn nothing_is_answered_before_the_server_is_attached() {
        let rig = rig();
        let loose = Mcp::new(Fake(Arc::clone(&rig.world)), None, rig.data.clone());
        loose.process(Event::Connect { request: REQUEST.into(), client: Client::Other, access: Access::Full });
        assert_eq!(rig.world.asked.load(Ordering::SeqCst), 0);
        assert!(lock(&loose.pending).is_empty());
    }

    // ---- every AI application the shell configures (T214, D6) ----

    /// An application whose folder is there (installed), its configuration file not yet.
    fn installed(rig: &Rig, client: Client, folder: &str, file: &str) -> PathBuf {
        let dir = rig.data.parent().unwrap().join(folder);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file);
        rig.world.configs.lock().unwrap().insert(client.name(), path.clone());
        path
    }

    #[test]
    fn writes_cursor_windsurf_gemini_and_lm_studio_under_mcp_servers_keeping_the_rest() {
        for (client, folder, file) in [
            (Client::Cursor, ".cursor", "mcp.json"),
            (Client::Windsurf, "windsurf", "mcp_config.json"),
            (Client::Gemini, ".gemini", "settings.json"),
            (Client::LmStudio, ".lmstudio", "mcp.json"),
        ] {
            let rig = rig();
            let path = installed(&rig, client, folder, file);
            fs::write(&path, r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#).unwrap();
            rig.connect(REQUEST, client, Access::Full);
            rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
            let value = read_json(&path);
            assert_eq!(value["theme"], "dark", "{client:?}: the rest of the file stays");
            assert_eq!(value["mcpServers"]["other"]["command"], "x");
            assert_eq!(value["mcpServers"]["lexcraft-app"]["command"], "/app/node", "{client:?}");
            assert!(value["mcpServers"]["lexcraft-app"].get("type").is_none());
            assert!(rig.told()[0].contains("collegat"), "{client:?}: {:?}", rig.told());
            // Revoked: the entry goes, the rest stays.
            rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client });
            let value = read_json(&path);
            assert!(value["mcpServers"].get("lexcraft-app").is_none(), "{client:?}");
            assert_eq!(value["mcpServers"]["other"]["command"], "x");
        }
    }

    #[test]
    fn writes_vs_code_under_servers_with_its_transport() {
        let rig = rig();
        let path = installed(&rig, Client::VsCode, "Code-User", "mcp.json");
        rig.connect(REQUEST, Client::VsCode, Access::Read);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let value = read_json(&path);
        assert_eq!(value["servers"]["lexcraft-app"]["type"], "stdio");
        assert_eq!(value["servers"]["lexcraft-app"]["command"], "/app/node");
        assert!(value.get("mcpServers").is_none());
        assert_eq!(rig.told(), ["VS Code è collegato al tuo Work. Chiudilo e riaprilo per usarlo."]);
    }

    #[test]
    fn an_application_that_is_not_installed_gets_the_entry_to_copy_and_nothing_is_created() {
        let rig = rig();
        let path = rig.data.parent().unwrap().join(".cursor").join("mcp.json");
        rig.world.configs.lock().unwrap().insert("cursor", path.clone());
        rig.connect(REQUEST, Client::Cursor, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert!(!path.parent().unwrap().exists(), "no folder is made for an application that is not there");
        let text = fs::read_to_string(rig.data.join("mcp").join("cursor.txt")).unwrap();
        assert!(text.contains("Non trovo Cursor su questo computer"));
        assert!(text.contains("\"lexcraft-app\""));
    }

    #[test]
    fn connects_codex_with_its_own_command_and_takes_it_out_on_revocation() {
        let rig = rig();
        *rig.world.codex.lock().unwrap() = Some(PathBuf::from("/usr/local/bin/codex"));
        rig.connect(REQUEST, Client::Codex, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let runs = rig.world.runs.lock().unwrap().clone();
        let token_file = rig.data.join("mcp").join("token-codex");
        assert_eq!(runs[0], ["mcp", "remove", "lexcraft-app"]);
        assert_eq!(
            runs[1],
            [
                "mcp".to_owned(),
                "add".into(),
                "lexcraft-app".into(),
                "--env".into(),
                format!("LEXCRAFT_MCP_TOKEN_FILE={}", token_file.to_str().unwrap()),
                "--env".into(),
                "LEXCRAFT_MCP_ADDRESS=/data/mcp.sock".into(),
                "--".into(),
                "/app/node".into(),
                rig.data.parent().unwrap().join("lexcraft-mcp-local.mjs").to_str().unwrap().into(),
            ]
        );
        assert_eq!(rig.told(), ["Codex è collegato al tuo Work. Apri una nuova sessione di Codex per usarlo."]);
        rig.mcp.process(Event::Revoked { connection: CONNECTION.into(), client: Client::Codex });
        assert_eq!(rig.world.runs.lock().unwrap().last().unwrap(), &["mcp", "remove", "lexcraft-app"]);
    }

    #[test]
    fn without_codex_the_lawyer_gets_the_command_and_the_toml_to_copy() {
        let rig = rig();
        rig.connect(REQUEST, Client::Codex, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        let text = fs::read_to_string(rig.data.join("mcp").join("codex.txt")).unwrap();
        assert!(text.contains("Non ho trovato Codex"));
        assert!(text.contains("codex mcp add lexcraft-app --env"));
        assert!(text.contains("[mcp_servers.lexcraft-app]"));
        assert!(text.contains("sostituiscila"));
        assert!(text.contains("command = \"/app/node\""));
        assert!(!text.contains(&fs::read_to_string(rig.data.join("mcp").join("token-codex")).unwrap()), "the token is not in the text");
    }

    #[test]
    fn a_failed_codex_command_hands_the_entry_over_and_keeps_the_connection() {
        let rig = rig();
        *rig.world.codex.lock().unwrap() = Some(PathBuf::from("/usr/local/bin/codex"));
        rig.world.run_ok.store(false, Ordering::SeqCst);
        rig.connect(REQUEST, Client::Codex, Access::Full);
        rig.grant(REQUEST, CONNECTION, "/data/mcp.sock");
        assert_eq!(rig.sink.lines().len(), 1, "no revocation: the lawyer can still copy the entry");
        let text = fs::read_to_string(rig.data.join("mcp").join("codex.txt")).unwrap();
        assert!(text.contains("non è andato a buon fine"));
        assert!(text.contains("[mcp_servers.lexcraft-app]"));
        assert!(rig.data.join("mcp").join("token-codex").exists());
    }

    #[test]
    fn every_client_the_server_names_is_one_the_shell_knows() {
        // Exhaustive: a new variant left out of ALL fails to compile here first.
        let position = |client: Client| match client {
            Client::ClaudeDesktop => 0,
            Client::ClaudeCode => 1,
            Client::Cursor => 2,
            Client::VsCode => 3,
            Client::Windsurf => 4,
            Client::Codex => 5,
            Client::Gemini => 6,
            Client::LmStudio => 7,
            Client::Other => 8,
        };
        for (at, client) in Client::ALL.into_iter().enumerate() {
            assert_eq!(position(client), at);
            assert_eq!(Client::parse(client.name()), Some(client));
        }
        assert_eq!(Client::parse("chatgpt"), None);
    }
}
