//! «Accedi a LexCraft online» (G-659): the lawyer's account, for the public sources only.
//!
//! The local server answers the sources through LexCraft's online server with an access token this module keeps
//! fresh: the sign-in in the system browser (`oauth.rs`), the refresh token in the system's keychain, the access
//! token in memory and on the server's stdin (`sidecar::ServerInput`). Practice data never goes through here.
//!
//! One worker thread owns every refresh. Refresh tokens rotate and a reused one revokes the whole grant, so two
//! refreshes at once would sign the lawyer out: the worker does them one at a time, in the order events arrive.
//! The sign-in waits for a browser for minutes, so it runs on a thread of its own and hands its tokens to the worker.

use crate::oauth::{self, Endpoints, FlowError, Origin, Pending, Signed, TokenError, Tokens};
use crate::sidecar::{access_lines, AccessReason, ServerInput, SIGNED_OUT_LINE};
use keyring_core::{Entry, Error as KeyringError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The keychain account of the refresh token, beside the database key's (same service).
pub const ACCOUNT: &str = "online-refresh";
/// The file in the app's config folder that remembers this device's registration (not a secret).
const CLIENT_FILE: &str = "online-client.json";
/// The sign-in's dialog, when the server asks for it, comes at most this often.
const PROMPT_EVERY: Duration = Duration::from_secs(120);
/// The page's «Collega» (`reason=user`) starts a sign-in at most this often.
const USER_EVERY: Duration = Duration::from_secs(2);
/// A `refused` answer does not renew again within this time of the last renewal.
const REFUSED_GAP: Duration = Duration::from_secs(10);

/// The build's origin (`LEXCRAFT_ONLINE_ORIGIN`, set when the app is built); the online features exist only with it.
/// A value that is not a bare https origin is as good as none, and the build refuses a value that is not https.
pub fn build_origin() -> Option<Origin> {
    const BUILT: Option<&str> = option_env!("LEXCRAFT_ONLINE_ORIGIN");
    const _: () = assert!(is_https_prefix(BUILT), "LEXCRAFT_ONLINE_ORIGIN must be an https origin");
    Origin::parse(BUILT?)
}

/// Compile-time check: unset, or starting with `https://`.
const fn is_https_prefix(value: Option<&str>) -> bool {
    let Some(text) = value else { return true };
    let (text, prefix) = (text.as_bytes(), b"https://");
    if text.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if text[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

// ---------------------------------------------------------------------------------------------------------------------
// This device's name
// ---------------------------------------------------------------------------------------------------------------------

/// This device's registration name, as «App collegate» and the consent page show it until the lawyer renames it there:
/// «LexCraft — Mac», «LexCraft — Windows». Neutral on purpose (G-679, D5): no computer name, which is often a person's
/// or a firm's, and no exact system version, which would single the device out.
pub fn client_name(os: &str) -> String {
    let system = match os {
        "macos" => "Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        _ => "computer",
    };
    format!("LexCraft — {system}")
}

fn device_client_name() -> String {
    client_name(std::env::consts::OS)
}

// ---------------------------------------------------------------------------------------------------------------------
// What is kept: the device's registration (a file) and the refresh token (the keychain)
// ---------------------------------------------------------------------------------------------------------------------

/// The `client_id` kept for this origin, if any. A different origin is a different registration.
fn load_client(dir: &Path, origin: &Origin) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(CLIENT_FILE)).ok()?).ok()?;
    if value.get("origin")?.as_str()? != origin.as_str() {
        return None;
    }
    oauth::parse_registration(&serde_json::json!({ "client_id": value.get("client_id")? }).to_string()).ok()
}

fn save_client(dir: &Path, origin: &Origin, client_id: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let body = serde_json::json!({ "origin": origin.as_str(), "client_id": client_id }).to_string();
    let temporary = dir.join(format!("{CLIENT_FILE}.tmp"));
    std::fs::write(&temporary, body)?;
    std::fs::rename(&temporary, dir.join(CLIENT_FILE))
}

/// What both threads share: where LexCraft online is, the HTTP client, the keychain entry, the registration.
struct Core {
    origin: Origin,
    agent: ureq::Agent,
    config_dir: PathBuf,
    refresh_entry: Entry,
    endpoints: Mutex<Option<Endpoints>>,
}

impl Core {
    fn new(origin: Origin, config_dir: PathBuf, refresh_entry: Entry) -> Core {
        Core { agent: oauth::agent(&origin), origin, config_dir, refresh_entry, endpoints: Mutex::new(None) }
    }

    /// Discovery, once per run: what the origin says, checked.
    fn endpoints(&self) -> Result<Endpoints, String> {
        let mut cached = self.endpoints.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(found) = cached.as_ref() {
            return Ok(found.clone());
        }
        let found = oauth::discover(&self.agent, &self.origin)?;
        *cached = Some(found.clone());
        Ok(found)
    }

    fn forget_endpoints(&self) {
        *self.endpoints.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn stored_client_id(&self) -> Option<String> {
        load_client(&self.config_dir, &self.origin)
    }

    /// This device's `client_id`: the one kept, or a new registration (kept).
    fn client_id(&self, endpoints: &Endpoints) -> Result<String, String> {
        if let Some(id) = self.stored_client_id() {
            return Ok(id);
        }
        let id = oauth::register(&self.agent, endpoints, &device_client_name())?;
        save_client(&self.config_dir, &self.origin, &id).map_err(|e| format!("keeping the registration: {e}"))?;
        Ok(id)
    }

    fn forget_client(&self) {
        let _ = std::fs::remove_file(self.config_dir.join(CLIENT_FILE));
    }

    fn stored_refresh(&self) -> Result<Option<String>, String> {
        match self.refresh_entry.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn store_refresh(&self, token: &str) -> Result<(), String> {
        self.refresh_entry.set_password(token).map_err(|e| e.to_string())
    }

    fn delete_refresh(&self) -> Result<(), String> {
        match self.refresh_entry.delete_credential() {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The lawyer's windows
// ---------------------------------------------------------------------------------------------------------------------

/// What the lawyer sees and what opens the browser, apart so that the flow can be tested without a window.
trait Ui: Send + Sync + 'static {
    /// The confirmation before the browser opens, in the words of what started it (a search, the menu, the glosse).
    fn confirm_sign_in(&self, start: Start) -> bool;
    fn open_browser(&self, url: &str) -> Result<(), String>;
    /// A message the lawyer reads and dismisses.
    fn tell(&self, message: &str);
    /// The LexCraft window, in front: the sign-in is done and the lawyer is in the browser.
    fn bring_to_front(&self);
}

const TITLE: &str = "Accedi a LexCraft online";

/// The words of the confirmation: that the browser opens, and what leaves the computer and what never does.
fn confirmation_text(start: Start) -> String {
    let why = match start {
        Start::Server => "Per cercare le norme e le sentenze serve l'accesso al tuo account LexCraft online.",
        Start::Glosse => {
            "Per leggere le glosse della comunità collega il tuo account LexCraft online. Le tue pratiche restano su questo computer."
        }
        _ => "Per cercare le norme e le sentenze LexCraft usa il tuo account LexCraft online.",
    };
    format!(
        "{why}\n\nSi aprirà il browser per l'accesso a LexCraft.\n\n\
         Le parole che cerchi escono dal computer verso LexCraft, come sul web; i dati delle pratiche non escono mai."
    )
}

/// What the lawyer is told when a sign-in did not complete; None where nothing needs saying (they chose it).
fn failure_message(error: &FlowError) -> Option<&'static str> {
    match error {
        FlowError::Cancelled | FlowError::Declined(_) => None,
        FlowError::TimedOut => Some("Il tempo per accedere è scaduto. Puoi riprovare dal menu Impostazioni → Accedi a LexCraft online…"),
        FlowError::Mismatch(_) => Some("L'accesso non è andato a buon fine: la risposta del browser non era quella attesa. Non è stato salvato nulla."),
        FlowError::Failed(_) => Some("Non riesco a raggiungere LexCraft online. Controlla la connessione e riprova."),
        FlowError::Rejected(_) => Some("LexCraft online non ha accettato l'accesso. Riprova tra poco."),
    }
}

struct WindowUi(tauri::AppHandle);

impl Ui for WindowUi {
    fn confirm_sign_in(&self, start: Start) -> bool {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
        let (yes, no) = if start == Start::Glosse { ("Collega ora", "Più tardi") } else { ("Apri il browser", "Annulla") };
        self.0
            .dialog()
            .message(confirmation_text(start))
            .title(TITLE)
            .buttons(MessageDialogButtons::OkCancelCustom(yes.into(), no.into()))
            .blocking_show()
    }

    fn open_browser(&self, url: &str) -> Result<(), String> {
        use tauri_plugin_opener::OpenerExt;
        self.0.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
    }

    fn tell(&self, message: &str) {
        use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
        self.0.dialog().message(message).title(TITLE).kind(MessageDialogKind::Warning).blocking_show();
    }

    fn bring_to_front(&self) {
        crate::show_window(&self.0);
    }
}

/// How a sign-in began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    /// The menu item: the confirmation, always.
    Menu,
    /// A search needed the account (`reason=missing`): the confirmation, in its words.
    Server,
    /// The lawyer pressed «Collega» in the page, which has already said what leaves the computer (`reason=user`): the
    /// browser opens at once.
    User,
    /// The first start, right after «Leggile online» with no account connected (T201): the offer, in the glosse' words.
    Glosse,
}

// ---------------------------------------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------------------------------------

enum Event {
    /// The server is running: its stdin, to write the token to.
    Attach(ServerInput),
    /// The server asks for a token.
    Needed(AccessReason),
    /// The menu: «Accedi a LexCraft online…».
    SignIn,
    /// The menu: «Esci da LexCraft online».
    SignOut,
    /// The first start's «Leggile online» (T201): a sign-in offered, if no account is connected.
    Offer,
    /// «Cancella i dati di questo computer» (T201): the refresh token revoked at LexCraft, nothing forgotten here (the
    /// keychain item goes with the deletion's own step); answered when done.
    Revoke(Sender<()>),
    /// A sign-in ended with tokens, started at the epoch given, with the browser still waiting for its answer (it is
    /// told «Fatto» only once the tokens are kept here, or «Accesso non riuscito» if they were not).
    Granted(Tokens, u64, Option<Pending>),
}

/// How the rest of the shell talks to the worker.
#[derive(Clone)]
pub struct Online {
    events: Sender<Event>,
}

impl Online {
    /// Starts the worker. The system's keychain store must already be the default one (`key::use_system_store`).
    pub fn start(handle: &tauri::AppHandle, origin: Origin, service: &str, config_dir: PathBuf) -> Result<Online, String> {
        let entry = crate::key::entry(service, ACCOUNT).map_err(|e| e.to_string())?;
        let core = Arc::new(Core::new(origin, config_dir, entry));
        Ok(Online::spawn(core, Arc::new(WindowUi(handle.clone()))))
    }

    fn spawn(core: Arc<Core>, ui: Arc<dyn Ui>) -> Online {
        let (events, inbox) = mpsc::channel();
        let worker = Worker::new(core, ui, events.clone());
        std::thread::spawn(move || worker.run(inbox));
        Online { events }
    }

    /// The server is running: hand it the token it should have, if the lawyer is signed in.
    pub fn attach(&self, input: ServerInput) {
        let _ = self.events.send(Event::Attach(input));
    }

    /// The server's `LEXCRAFT_ACCESS_NEEDED`; never blocks.
    pub fn needed(&self, reason: AccessReason) {
        let _ = self.events.send(Event::Needed(reason));
    }

    pub fn sign_in(&self) {
        let _ = self.events.send(Event::SignIn);
    }

    pub fn sign_out(&self) {
        let _ = self.events.send(Event::SignOut);
    }

    /// After the first start's «Leggile online»: with no account connected, the offer to connect one (T201).
    pub fn offer_sign_in(&self) {
        let _ = self.events.send(Event::Offer);
    }

    /// The refresh token revoked at LexCraft, waiting at most `wait` (T201). A failure is logged: the token is deleted
    /// from the keychain all the same, and dies at its expiry.
    pub fn revoke(&self, wait: std::time::Duration) {
        let (done, answer) = mpsc::channel();
        if self.events.send(Event::Revoke(done)).is_ok() && answer.recv_timeout(wait).is_err() {
            eprintln!("[lexcraft] online: the revocation did not answer in time");
        }
    }
}

/// The access token in use, when it ends (unix seconds) and what it grants.
struct Access {
    token: String,
    expires: u64,
    scopes: Vec<String>,
}

struct Worker {
    core: Arc<Core>,
    ui: Arc<dyn Ui>,
    events: Sender<Event>,
    input: Option<ServerInput>,
    access: Option<Access>,
    /// A rotated refresh token the keychain refused to keep: used until the app ends, so the grant is not lost.
    unsaved_refresh: Option<String>,
    last_refresh: Option<Instant>,
    last_prompt: Option<Instant>,
    /// The last sign-in the page asked for.
    last_user: Option<Instant>,
    /// The authorize address of the sign-in that is open, while its listener lives: the page's «Collega» again brings
    /// the browser tab back with it (same state, same PKCE), for a lawyer who closed the tab.
    open_url: Arc<Mutex<Option<String>>>,
    signing_in: Arc<AtomicBool>,
    /// Bumped by signing out: a sign-in that began earlier is stale and its tokens are dropped.
    epoch: Arc<AtomicU64>,
}

impl Worker {
    fn new(core: Arc<Core>, ui: Arc<dyn Ui>, events: Sender<Event>) -> Worker {
        Worker {
            core,
            ui,
            events,
            input: None,
            access: None,
            unsaved_refresh: None,
            last_refresh: None,
            last_prompt: None,
            last_user: None,
            open_url: Arc::default(),
            signing_in: Arc::default(),
            epoch: Arc::default(),
        }
    }

    /// Renewal on use (G-678 §6 #4): the worker renews only when the server asks, for a search or the glosse, never at
    /// start-up nor on a timer while the lawyer is idle. The server holds the request a few seconds for the renewal.
    fn run(mut self, inbox: mpsc::Receiver<Event>) {
        for event in inbox {
            self.handle(event);
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Attach(input) => {
                self.input = Some(input);
                if self.holds_valid_access() {
                    // Signed in before the server was there to hear it.
                    self.push_access();
                }
                // A kept refresh token is not used now: the first search asks for it (renewal on use).
            }
            Event::Needed(reason) => self.needed(reason),
            Event::SignIn => {
                // Signed in is a usable token or a kept refresh token: renewal waits for a search (G-678), so at start-up
                // or after a pause only the refresh token says so.
                if self.holds_valid_access() || self.current_refresh().is_some() {
                    // Already in: another sign-in would only put the grant at risk (see `run_sign_in`).
                    let ui = Arc::clone(&self.ui);
                    std::thread::spawn(move || ui.tell("Sei già collegato a LexCraft online."));
                    return;
                }
                self.last_prompt = Some(Instant::now());
                self.spawn_sign_in(Start::Menu);
            }
            Event::SignOut => self.sign_out(),
            Event::Offer => {
                // Only with no account at all: one already connected needs nothing, and is told nothing.
                if !self.holds_valid_access() && self.current_refresh().is_none() {
                    self.last_prompt = Some(Instant::now());
                    self.spawn_sign_in(Start::Glosse);
                }
            }
            Event::Revoke(done) => {
                self.revoke_remote();
                let _ = done.send(());
            }
            Event::Granted(tokens, epoch, browser) => self.granted(tokens, epoch, browser),
        }
    }

    fn needed(&mut self, reason: AccessReason) {
        if reason == AccessReason::User {
            return self.user_sign_in();
        }
        match reason {
            // The token the server lost or let lapse may be the one held, not yet delivered: send it again.
            AccessReason::Missing | AccessReason::Expired | AccessReason::Quiet if self.holds_valid_access() => return self.push_access(),
            // The server was refused with a token that was just renewed: the account has a problem, not the token.
            AccessReason::Refused if self.last_refresh.is_some_and(|at| at.elapsed() < REFUSED_GAP) => return,
            _ => {}
        }
        if self.current_refresh().is_some() {
            return self.refresh();
        }
        // Nothing to renew with: the server's waiting request is answered at once, not after its wait.
        self.send(&[SIGNED_OUT_LINE]);
        // The glosse ask quietly: never a sign-in for them.
        if reason == AccessReason::Quiet {
            return;
        }
        if !self.signing_in.load(Ordering::SeqCst) && self.last_prompt.is_none_or(|at| at.elapsed() >= PROMPT_EVERY) {
            self.last_prompt = Some(Instant::now());
            self.spawn_sign_in(Start::Server);
        }
    }

    /// «Collega» in the page: the lawyer asked, so the browser opens at once, with no confirmation and whether or not a
    /// token is held (the page also asks to be linked again for a scope the held token lacks). A second press within
    /// `USER_EVERY` of the last is ignored. With a sign-in already open no other starts: the same authorize address is
    /// opened again, for a lawyer who closed the tab (contract section 7.2); once the listener is closed, nothing.
    fn user_sign_in(&mut self) {
        if self.last_user.is_some_and(|at| at.elapsed() < USER_EVERY) {
            return;
        }
        if self.signing_in.load(Ordering::SeqCst) {
            let url = self.open_url.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(url) = url {
                self.last_user = Some(Instant::now());
                if let Err(why) = self.ui.open_browser(&url) {
                    eprintln!("[lexcraft] online: the browser would not open again: {why}");
                }
            }
            return;
        }
        self.last_user = Some(Instant::now());
        // The dialog of a search with no token does not follow at once on the heels of the lawyer's own sign-in.
        self.last_prompt = Some(Instant::now());
        self.spawn_sign_in(Start::User);
    }

    fn holds_valid_access(&self) -> bool {
        self.access.as_ref().is_some_and(|access| access.expires > oauth::now_unix() + 35)
    }

    /// The refresh token to use: one the keychain could not keep, or the keychain's.
    fn current_refresh(&self) -> Option<String> {
        if let Some(token) = &self.unsaved_refresh {
            return Some(token.clone());
        }
        self.core.stored_refresh().unwrap_or_else(|why| {
            eprintln!("[lexcraft] online: the keychain: {why}");
            None
        })
    }

    fn send(&self, lines: &[&str]) {
        if let Some(input) = &self.input {
            if let Err(error) = input.send_lines(lines) {
                eprintln!("[lexcraft] online: the server's input: {error}");
            }
        }
    }

    fn push_access(&self) {
        if let Some(access) = &self.access {
            // Two lines, the plain one first, for a core that does not read `scopes=` (see `access_lines`).
            match access_lines(&access.token, access.expires, &access.scopes) {
                Some([plain, scoped]) => self.send(&[&plain, &scoped]),
                None => eprintln!("[lexcraft] online: the access token cannot be sent to the server"),
            }
        }
    }

    /// The access token is in use: remembered and sent. Its renewal waits for the server to ask.
    fn use_access(&mut self, token: String, expires_at: u64, scopes: Vec<String>) {
        self.access = Some(Access { token, expires: expires_at, scopes });
        self.push_access();
    }

    /// Signed out, here and at the server: the refresh token deleted, the access token forgotten.
    fn forget_grant(&mut self) -> Result<(), String> {
        let deleted = self.core.delete_refresh();
        self.unsaved_refresh = None;
        self.access = None;
        self.send(&[SIGNED_OUT_LINE]);
        deleted
    }

    fn refresh(&mut self) {
        let Some(old) = self.current_refresh() else {
            return;
        };
        self.last_refresh = Some(Instant::now());
        // Not tried again on a timer: the next search asks again (renewal on use).
        let retry = |_: &mut Worker, why: &str| {
            eprintln!("[lexcraft] online: the access token was not renewed: {why}");
        };
        let endpoints = match self.core.endpoints() {
            Ok(endpoints) => endpoints,
            Err(why) => return retry(self, &why),
        };
        let Some(client_id) = self.core.stored_client_id() else {
            // The registration this refresh token belongs to is gone: the token is no use to anyone.
            let _ = self.forget_grant();
            return;
        };
        match oauth::refresh_tokens(&self.core.agent, &endpoints, &client_id, &old) {
            Ok(tokens) => {
                // The rotated refresh token is kept before the new access token is used.
                let new = tokens.refresh.clone().unwrap_or(old.clone());
                if new != old || self.unsaved_refresh.is_some() {
                    match self.core.store_refresh(&new) {
                        Ok(()) => self.unsaved_refresh = None,
                        Err(why) => {
                            eprintln!("[lexcraft] online: the keychain would not keep the new refresh token: {why}");
                            self.unsaved_refresh = Some(new);
                        }
                    }
                }
                // A renewal that names no scope grants what the token renewed already did; a sign-in that names none, the
                // sources only (contract G-659, section 7.4).
                let scopes = tokens.granted_scopes(self.access.as_ref().map(|access| access.scopes.as_slice()));
                self.use_access(tokens.access, tokens.expires_at, scopes);
            }
            Err(TokenError::Invalid) => {
                let _ = self.forget_grant();
            }
            Err(TokenError::InvalidClient) => {
                // The server does not know this registration: neither it nor its tokens are any use, and the next
                // sign-in registers again at once.
                self.core.forget_client();
                let _ = self.forget_grant();
            }
            Err(TokenError::Transient(why)) => retry(self, &why),
            Err(TokenError::Rejected(why)) => {
                self.core.forget_endpoints();
                retry(self, &why);
            }
        }
    }

    fn spawn_sign_in(&mut self, start: Start) {
        if self.signing_in.swap(true, Ordering::SeqCst) {
            return;
        }
        // With a refresh token kept, the registration it was made under must outlive a sign-in that fails.
        let keep_client = self.current_refresh().is_some();
        let (core, ui, events) = (Arc::clone(&self.core), Arc::clone(&self.ui), self.events.clone());
        let (signing_in, epoch, open_url) = (Arc::clone(&self.signing_in), Arc::clone(&self.epoch), Arc::clone(&self.open_url));
        let started = epoch.load(Ordering::SeqCst);
        std::thread::spawn(move || {
            let cancelled = || epoch.load(Ordering::SeqCst) != started;
            let result = run_sign_in(&core, ui.as_ref(), start, keep_client, oauth::LISTEN_TIMEOUT, &cancelled, &open_url);
            *open_url.lock().unwrap_or_else(|p| p.into_inner()) = None;
            signing_in.store(false, Ordering::SeqCst);
            match result {
                Ok(Signed { tokens, browser }) => {
                    let _ = events.send(Event::Granted(tokens, started, Some(browser)));
                }
                Err(error) => {
                    eprintln!("[lexcraft] online: the sign-in did not complete: {error:?}");
                    if let Some(message) = failure_message(&error) {
                        ui.tell(message);
                    }
                }
            }
        });
    }

    fn granted(&mut self, tokens: Tokens, epoch: u64, browser: Option<Pending>) {
        // The browser is answered once the outcome is known: «Fatto» only if the tokens are kept and the sign-in still
        // stands, else «Accesso non riuscito» with the reason (fixed words). Dropped unanswered, its connection closes.
        let answer = |browser: Option<Pending>, outcome: Result<(), &str>| {
            if let Some(browser) = browser {
                browser.answer(outcome);
            }
        };
        let revoke_quietly = |worker: &Worker, refresh: &str| {
            if let (Ok(endpoints), Some(client_id)) = (worker.core.endpoints(), worker.core.stored_client_id()) {
                let _ = oauth::revoke(&worker.core.agent, &endpoints, &client_id, refresh);
            }
        };
        let Some(refresh) = tokens.refresh.clone() else {
            return answer(browser, Err("LexCraft non ha accettato l'accesso."));
        };
        if epoch != self.epoch.load(Ordering::SeqCst) {
            // Signed out while the browser was open: the grant just made is given back.
            answer(browser, Err("Sei uscito da LexCraft online mentre l'accesso era aperto."));
            return revoke_quietly(self, &refresh);
        }
        // A new sign-in does not leave the old refresh token alive: it is given back before the new one is kept.
        if let Some(old) = self.current_refresh().filter(|old| *old != refresh) {
            revoke_quietly(self, &old);
        }
        if let Err(why) = self.core.store_refresh(&refresh) {
            eprintln!("[lexcraft] online: the keychain would not keep the refresh token: {why}");
            answer(browser, Err("LexCraft non è riuscito a salvare l'accesso nel portachiavi del computer."));
            revoke_quietly(self, &refresh);
            let ui = Arc::clone(&self.ui);
            std::thread::spawn(move || ui.tell("LexCraft non è riuscito a salvare l'accesso nel portachiavi del computer. Non hai effettuato l'accesso."));
            return;
        }
        self.unsaved_refresh = None;
        let scopes = tokens.granted_scopes(None);
        self.use_access(tokens.access, tokens.expires_at, scopes);
        answer(browser, Ok(()));
        // The lawyer is in the browser: the window comes back in front, signed in.
        self.ui.bring_to_front();
    }

    /// The refresh token, if any, revoked at LexCraft; a failure is logged (the token is forgotten here all the same).
    fn revoke_remote(&self) {
        if let Some(refresh) = self.current_refresh() {
            let revoked = self.core.endpoints().and_then(|endpoints| {
                let client_id = self.core.stored_client_id().ok_or("no registration")?;
                oauth::revoke(&self.core.agent, &endpoints, &client_id, &refresh)
            });
            if let Err(why) = revoked {
                eprintln!("[lexcraft] online: the refresh token was not revoked (forgotten here all the same): {why}");
            }
        }
    }

    fn sign_out(&mut self) {
        // A sign-in still waiting for its browser ends here, and the grant it might still make is given back.
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.last_prompt = Some(Instant::now());
        self.revoke_remote();
        let message = match self.forget_grant() {
            Ok(()) => "Hai effettuato l'uscita da LexCraft online.".to_owned(),
            Err(why) => {
                eprintln!("[lexcraft] online: the keychain would not delete the refresh token: {why}");
                "Hai effettuato l'uscita da LexCraft online, ma il portachiavi non ha cancellato l'accesso salvato.".to_owned()
            }
        };
        let ui = Arc::clone(&self.ui);
        std::thread::spawn(move || ui.tell(&message));
    }
}

/// The sign-in up to its tokens: the confirmation (not for `Start::User`), discovery, this device's registration, the browser. The
/// registration is made anew for a sign-in with no refresh token kept, and dropped when the browser never came back or
/// LexCraft refused; but not with `keep_client`, when a refresh token made under it is kept (dropping it would strand
/// that grant).
///
/// `open_url` holds the authorize address from the moment the browser is asked to open it until the listener is closed.
fn run_sign_in(
    core: &Core,
    ui: &dyn Ui,
    start: Start,
    keep_client: bool,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    open_url: &Mutex<Option<String>>,
) -> Result<Signed, FlowError> {
    if start != Start::User && !ui.confirm_sign_in(start) {
        return Err(FlowError::Cancelled);
    }
    let endpoints = core.endpoints().map_err(FlowError::Failed)?;
    // Signed out, this device registers again: LexCraft online deletes a registration thirty days after its connection
    // was revoked (its OAuth sweep, G-678), and one it no longer knows would fail this sign-in in the browser.
    if !keep_client {
        core.forget_client();
    }
    let client_id = core.client_id(&endpoints).map_err(FlowError::Failed)?;
    let open = |url: &str| {
        *open_url.lock().unwrap_or_else(|p| p.into_inner()) = Some(url.to_owned());
        ui.open_browser(url)
    };
    let listening_over = || *open_url.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let result = oauth::sign_in(&core.agent, &endpoints, &client_id, &open, timeout, cancelled, &listening_over);
    if !keep_client && matches!(result, Err(FlowError::TimedOut | FlowError::Rejected(_))) {
        core.forget_client();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::tests::Stub;
    use keyring_core::api::CredentialStoreApi;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_name_of_a_device_is_neutral_no_computer_name_no_version() {
        assert_eq!(client_name("macos"), "LexCraft — Mac");
        assert_eq!(client_name("windows"), "LexCraft — Windows");
        assert_eq!(client_name("linux"), "LexCraft — Linux");
        assert_eq!(client_name("freebsd"), "LexCraft — computer");
        let name = device_client_name();
        assert!(name.starts_with("LexCraft — ") && !name.chars().any(|c| c.is_ascii_digit()), "{name}");
    }

    #[test]
    fn the_build_origin_check_wants_https() {
        assert!(is_https_prefix(None));
        assert!(is_https_prefix(Some("https://example.org")));
        assert!(!is_https_prefix(Some("http://example.org")));
        assert!(!is_https_prefix(Some("https:/")));
        assert!(!is_https_prefix(Some("")));
        assert!(!is_https_prefix(Some("example.org")));
        // This build has no origin unless the environment gave one at build time.
        assert_eq!(build_origin().is_some(), option_env!("LEXCRAFT_ONLINE_ORIGIN").is_some_and(|o| Origin::parse(o).is_some()));
    }

    #[test]
    fn the_confirmation_says_what_leaves_the_computer() {
        for start in [Start::Menu, Start::Server, Start::Glosse] {
            let text = confirmation_text(start);
            assert!(text.contains("Le parole che cerchi escono dal computer verso LexCraft, come sul web; i dati delle pratiche non escono mai."));
            assert!(text.contains("browser"));
        }
        assert!(confirmation_text(Start::Server).contains("serve l'accesso"));
        // T201: the first start's offer says what it is for, and that the practices stay.
        let glosse = confirmation_text(Start::Glosse);
        assert!(glosse.contains("glosse della comunità") && glosse.contains("Le tue pratiche restano su questo computer."));
    }

    #[test]
    fn a_registration_is_kept_per_origin() {
        let dir = std::env::temp_dir().join(format!("lexcraft-online-test-{}", crate::key::random_urlsafe().unwrap()));
        let a = Origin::parse("https://a.example").unwrap();
        let b = Origin::parse("https://b.example").unwrap();
        assert_eq!(load_client(&dir, &a), None);
        save_client(&dir, &a, "device-1").unwrap();
        assert_eq!(load_client(&dir, &a).as_deref(), Some("device-1"));
        assert_eq!(load_client(&dir, &b), None, "another origin is another registration");
        std::fs::write(dir.join(CLIENT_FILE), r#"{"origin":"https://a.example","client_id":"a b"}"#).unwrap();
        assert_eq!(load_client(&dir, &a), None, "an odd client_id is not used");
        std::fs::write(dir.join(CLIENT_FILE), "nonsense").unwrap();
        assert_eq!(load_client(&dir, &a), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the worker, on a stand-in server, a mock keychain and a fake window ------------------------------------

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
    impl Sink {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    #[derive(Default)]
    struct FakeUi {
        confirmed: AtomicUsize,
        /// How many times the browser was asked to open, and with which address.
        opened: AtomicUsize,
        urls: Mutex<Vec<String>>,
        /// How many times the window was brought to the front.
        fronted: AtomicUsize,
        said: Mutex<Vec<String>>,
        /// Whether the lawyer answers «Apri il browser» (default: «Annulla»).
        agree: bool,
    }
    impl Ui for FakeUi {
        fn confirm_sign_in(&self, _: Start) -> bool {
            self.confirmed.fetch_add(1, Ordering::SeqCst);
            self.agree
        }
        fn open_browser(&self, url: &str) -> Result<(), String> {
            self.urls.lock().unwrap().push(url.to_owned());
            self.opened.fetch_add(1, Ordering::SeqCst);
            // The browser opens and nothing ever comes back from it.
            if self.agree { Ok(()) } else { Err("not in tests".into()) }
        }
        fn tell(&self, message: &str) {
            self.said.lock().unwrap().push(message.to_owned());
        }
        fn bring_to_front(&self) {
            self.fronted.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Rig {
        worker: Worker,
        stub: Stub,
        sink: Sink,
        ui: Arc<FakeUi>,
        dir: PathBuf,
    }

    impl Rig {
        fn new(routes: Vec<(&'static str, &'static str, u16, String)>, refresh: Option<&str>, registered: bool) -> Rig {
            Rig::with_browser(routes, refresh, registered, false)
        }

        /// `browser_opens`: the lawyer's browser opens and nothing comes back from it (the sign-in stays open until it
        /// times out or the lawyer signs out); otherwise the browser cannot be opened and the sign-in ends at once.
        fn with_browser(routes: Vec<(&'static str, &'static str, u16, String)>, refresh: Option<&str>, registered: bool, browser_opens: bool) -> Rig {
            let mut all = vec![(
                "GET",
                "/.well-known/oauth-authorization-server",
                200,
                serde_json::json!({
                    "issuer": "{base}", "authorization_endpoint": "{base}/oauth/authorize", "token_endpoint": "{base}/oauth/token",
                    "registration_endpoint": "{base}/oauth/register", "revocation_endpoint": "{base}/oauth/revoke",
                })
                .to_string(),
            )];
            all.extend(routes);
            // A new registration, for a sign-in made with no refresh token kept (a test's own route comes first).
            all.push(("POST", "/oauth/register", 201, r#"{"client_id":"device-2"}"#.to_owned()));
            let stub = Stub::start(all);
            let origin = Origin::loopback(stub.port);
            let dir = std::env::temp_dir().join(format!("lexcraft-online-rig-{}", crate::key::random_urlsafe().unwrap()));
            if registered {
                save_client(&dir, &origin, "device-1").unwrap();
            }
            let entry = keyring_core::mock::Store::new().unwrap().build("test", ACCOUNT, None).unwrap();
            if let Some(token) = refresh {
                entry.set_password(token).unwrap();
            }
            let ui = Arc::new(FakeUi { agree: browser_opens, ..FakeUi::default() });
            let (events, _inbox) = mpsc::channel();
            let worker = Worker::new(Arc::new(Core::new(origin, dir.clone(), entry)), ui.clone(), events);
            let sink = Sink::default();
            Rig { worker, stub, sink, ui, dir }
        }

        fn attach(&mut self) {
            self.worker.handle(Event::Attach(ServerInput::new(self.sink.clone())));
        }

        /// The server is up and the lawyer's first search asks for a token (renewal on use).
        fn search(&mut self) {
            self.attach();
            self.worker.handle(Event::Needed(AccessReason::Missing));
        }

        fn kept(&self) -> Option<String> {
            self.worker.core.stored_refresh().unwrap()
        }

        fn requests(&self) -> Vec<(String, String)> {
            self.stub.seen.lock().unwrap().clone()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn token_reply(access: &str, refresh: &str) -> String {
        format!(r#"{{"access_token":"{access}","token_type":"Bearer","expires_in":600,"refresh_token":"{refresh}","scope":"sources:read"}}"#)
    }

    fn form_value(body: &str, key: &str) -> Option<String> {
        tauri::Url::parse(&format!("http://x/?{body}")).unwrap().query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
    }

    #[test]
    fn the_first_search_renews_with_the_kept_refresh_token_and_rotates() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW.refresh"))], Some("OLD.refresh"), true);
        rig.search();
        let requests = rig.requests();
        let token_call = requests.iter().find(|(line, _)| line.starts_with("POST /oauth/token")).unwrap();
        assert_eq!(form_value(&token_call.1, "grant_type").as_deref(), Some("refresh_token"));
        assert_eq!(form_value(&token_call.1, "refresh_token").as_deref(), Some("OLD.refresh"));
        assert_eq!(form_value(&token_call.1, "client_id").as_deref(), Some("device-1"));
        assert_eq!(form_value(&token_call.1, "resource"), Some(format!("http://127.0.0.1:{}/sources", rig.stub.port)));
        // The rotated token replaced the old one, and the server got its line.
        assert_eq!(rig.kept().as_deref(), Some("NEW.refresh"));
        let sent = rig.sink.text();
        assert!(sent.starts_with("access=ACC-1 expires=") && sent.ends_with('\n'), "{sent:?}");
        // The plain line, then the one with the scopes (none in the reply: the sources only).
        let lines: Vec<&str> = sent.lines().collect();
        assert_eq!(lines.len(), 2, "{sent:?}");
        assert!(lines[1].ends_with(" scopes=sources:read") && lines[1].starts_with(lines[0]), "{sent:?}");
        let expires: u64 = lines[0].split(" expires=").nth(1).unwrap().parse().unwrap();
        assert!(expires > oauth::now_unix() + 590 && expires <= oauth::now_unix() + 600);
    }

    #[test]
    fn start_up_with_a_kept_refresh_token_renews_nothing_until_a_search_asks() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.attach();
        assert!(rig.requests().is_empty(), "no renewal at start-up (G-678 §6 #4)");
        assert_eq!(rig.sink.text(), "");
        assert_eq!(rig.kept().as_deref(), Some("OLD"));
        rig.worker.handle(Event::Needed(AccessReason::Expired));
        assert_eq!(rig.requests().iter().filter(|(l, _)| l.starts_with("POST /oauth/token")).count(), 1);
        assert_eq!(rig.kept().as_deref(), Some("NEW"));
    }

    #[test]
    fn the_glosse_renew_quietly_and_never_open_a_sign_in() {
        // With a refresh token kept: renewed, no dialog.
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.attach();
        rig.worker.handle(Event::Needed(AccessReason::Quiet));
        assert!(rig.sink.text().starts_with("access=ACC-1 expires="));
        // Without one: the server is answered at once that nobody is signed in, and nobody is asked anything.
        let mut rig = Rig::new(vec![], None, true);
        rig.attach();
        rig.worker.handle(Event::Needed(AccessReason::Quiet));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.sink.text(), "access=\n");
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 0);
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn with_no_refresh_token_a_search_is_answered_at_once_and_the_sign_in_registers_the_device_again() {
        let mut rig = Rig::with_browser(vec![], None, true, true);
        rig.attach();
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        // The server's waiting request is told at once.
        assert_eq!(rig.sink.text(), "access=\n");
        wait_until("the browser", || rig.ui.opened.load(Ordering::SeqCst) == 1);
        // The old registration may be gone online (deleted thirty days after its connection): a new one is made.
        assert!(rig.requests().iter().any(|(line, _)| line.starts_with("POST /oauth/register")));
        assert_eq!(rig.worker.core.stored_client_id().as_deref(), Some("device-2"));
        rig.worker.handle(Event::SignOut);
    }

    #[test]
    fn without_a_refresh_token_start_up_asks_for_nothing() {
        let mut rig = Rig::new(vec![], None, false);
        rig.attach();
        assert_eq!(rig.sink.text(), "");
        assert!(rig.requests().is_empty());
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_revoked_grant_is_forgotten_and_the_server_is_told() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 400, r#"{"error":"invalid_grant"}"#.into())], Some("OLD"), true);
        rig.search();
        assert_eq!(rig.kept(), None, "deleted from the keychain");
        assert_eq!(rig.sink.text(), "access=\n");
        assert!(rig.worker.access.is_none());
    }

    #[test]
    fn a_network_or_server_failure_keeps_the_grant_and_the_next_search_tries_again() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 503, "{}".into())], Some("OLD"), true);
        rig.search();
        assert_eq!(rig.kept().as_deref(), Some("OLD"));
        assert_eq!(rig.sink.text(), "");
        let token_calls = |rig: &Rig| rig.requests().iter().filter(|(l, _)| l.starts_with("POST /oauth/token")).count();
        assert_eq!(token_calls(&rig), 1, "nothing planned on a timer");
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        assert_eq!(token_calls(&rig), 2);
    }

    #[test]
    fn an_access_token_the_server_lost_is_sent_again_not_renewed() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.search();
        let first = rig.sink.text();
        let calls = rig.requests().len();
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        rig.worker.handle(Event::Needed(AccessReason::Expired));
        assert_eq!(rig.sink.text(), format!("{first}{first}{first}"));
        assert_eq!(rig.requests().len(), calls, "no renewal: the token held is still good");
    }

    #[test]
    fn a_refused_token_is_renewed_but_not_in_a_loop() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.search();
        let token_calls = |rig: &Rig| rig.requests().iter().filter(|(l, _)| l.starts_with("POST /oauth/token")).count();
        assert_eq!(token_calls(&rig), 1);
        // Refused right after a renewal: the account has a problem; renewing again would only rotate in a circle.
        rig.worker.handle(Event::Needed(AccessReason::Refused));
        assert_eq!(token_calls(&rig), 1);
        rig.worker.last_refresh = Some(Instant::now() - REFUSED_GAP - Duration::from_secs(1));
        rig.worker.handle(Event::Needed(AccessReason::Refused));
        assert_eq!(token_calls(&rig), 2);
    }

    fn wait_until(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn with_no_token_a_search_asks_for_the_sign_in_at_most_once_in_two_minutes() {
        let mut rig = Rig::new(vec![], None, false);
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        wait_until("the confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 1);
        wait_until("the sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        // «Annulla»: the server asks again at once, and the lawyer is not asked again.
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        rig.worker.handle(Event::Needed(AccessReason::Refused));
        rig.worker.handle(Event::Needed(AccessReason::Expired));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 1);
        // Two minutes on, once more.
        rig.worker.last_prompt = Some(Instant::now() - PROMPT_EVERY - Duration::from_secs(1));
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        wait_until("the second confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 2);
        // Nothing was registered or fetched: the lawyer said no first.
        assert!(rig.requests().is_empty());
        assert!(rig.ui.said.lock().unwrap().is_empty(), "declining the confirmation is not an error");
    }

    #[test]
    fn the_menu_sign_in_is_not_throttled_but_a_second_one_while_open_is_ignored() {
        let mut rig = Rig::new(vec![], None, false);
        rig.worker.last_prompt = Some(Instant::now());
        rig.worker.handle(Event::SignIn);
        wait_until("the confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 1);
        wait_until("the sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        rig.worker.handle(Event::SignIn);
        wait_until("the second confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 2);
    }

    // T201: after the first start's «Leggile online», a sign-in is offered only to an app with no account.
    #[test]
    fn the_glosse_offer_asks_only_an_app_with_no_account() {
        let mut rig = Rig::new(vec![], None, false);
        rig.worker.handle(Event::Offer);
        wait_until("the offer", || rig.ui.confirmed.load(Ordering::SeqCst) == 1);
        wait_until("the offer to end", || !rig.worker.signing_in.load(Ordering::SeqCst));

        let mut kept = Rig::new(vec![], Some("OLD"), false);
        kept.worker.handle(Event::Offer);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(kept.ui.confirmed.load(Ordering::SeqCst), 0, "an account already connected is asked nothing");
        assert!(kept.ui.said.lock().unwrap().is_empty(), "and told nothing");
    }

    #[test]
    fn signing_out_revokes_deletes_and_tells_the_server() {
        let mut rig = Rig::new(
            vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW")), ("POST", "/oauth/revoke", 200, "{}".into())],
            Some("OLD"),
            true,
        );
        rig.search();
        rig.sink.0.lock().unwrap().clear();
        rig.worker.handle(Event::SignOut);
        let requests = rig.requests();
        let revoke = requests.iter().find(|(line, _)| line.starts_with("POST /oauth/revoke")).unwrap();
        assert_eq!(form_value(&revoke.1, "token").as_deref(), Some("NEW"), "the current refresh token, not the old one");
        assert_eq!(rig.kept(), None);
        assert_eq!(rig.sink.text(), "access=\n");
        assert!(rig.worker.access.is_none());
        wait_until("the message", || !rig.ui.said.lock().unwrap().is_empty());
        // The client_id stays on disk; the next sign-in, with no refresh token, registers again.
        assert_eq!(rig.worker.core.stored_client_id().as_deref(), Some("device-1"));
    }

    #[test]
    fn signing_out_offline_still_forgets_everything() {
        let mut rig = Rig::new(vec![], None, false);
        // An origin nothing answers on: discovery fails, so nothing can be revoked.
        let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
        let origin = Origin::loopback(closed);
        save_client(&rig.dir, &origin, "device-1").unwrap();
        let entry = keyring_core::mock::Store::new().unwrap().build("t", ACCOUNT, None).unwrap();
        entry.set_password("OLD").unwrap();
        rig.worker.core = Arc::new(Core::new(origin, rig.dir.clone(), entry));
        rig.worker.input = Some(ServerInput::new(rig.sink.clone()));
        rig.worker.handle(Event::SignOut);
        assert_eq!(rig.kept(), None);
        assert_eq!(rig.sink.text(), "access=\n");
    }

    #[test]
    fn tokens_of_a_sign_in_signed_out_meanwhile_are_given_back_not_used() {
        let mut rig = Rig::new(vec![("POST", "/oauth/revoke", 200, "{}".into())], None, true);
        rig.attach();
        rig.worker.handle(Event::SignOut);
        let tokens = Tokens { access: "ACC".into(), refresh: Some("LATE".into()), expires_at: oauth::now_unix() + 600, scopes: None };
        rig.worker.handle(Event::Granted(tokens, 0, None)); // started before the sign-out bumped the epoch
        assert_eq!(rig.kept(), None);
        assert!(rig.worker.access.is_none());
        let requests = rig.requests();
        let revoke = requests.iter().find(|(line, _)| line.starts_with("POST /oauth/revoke")).unwrap();
        assert_eq!(form_value(&revoke.1, "token").as_deref(), Some("LATE"));
    }

    #[test]
    fn a_second_sign_in_that_fails_does_not_strand_the_grant_it_leaves() {
        for (keep_client, registration_stays) in [(true, true), (false, false)] {
            let rig = Rig::new(vec![], Some("KEPT"), true);
            let ui = FakeUi { agree: true, ..FakeUi::default() };
            let error = run_sign_in(&rig.worker.core, &ui, Start::Menu, keep_client, Duration::from_millis(200), &|| false, &Mutex::new(None)).unwrap_err();
            assert_eq!(error, FlowError::TimedOut);
            assert_eq!(rig.worker.core.stored_client_id().is_some(), registration_stays, "keep_client={keep_client}");
        }
    }

    #[test]
    fn the_menu_says_signed_in_with_a_kept_refresh_token_even_before_a_search() {
        let mut rig = Rig::new(vec![], Some("OLD"), true);
        rig.attach();
        rig.worker.handle(Event::SignIn);
        wait_until("the message", || !rig.ui.said.lock().unwrap().is_empty());
        assert_eq!(rig.ui.said.lock().unwrap()[0], "Sei già collegato a LexCraft online.");
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
        assert!(rig.requests().is_empty());
    }

    #[test]
    fn signing_in_again_while_in_says_so_and_the_next_renewal_works() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.search();
        // The lawyer is in; the menu item says so instead of starting another sign-in.
        rig.worker.handle(Event::SignIn);
        wait_until("the message", || !rig.ui.said.lock().unwrap().is_empty());
        assert_eq!(rig.ui.said.lock().unwrap()[0], "Sei già collegato a LexCraft online.");
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
        assert!(!rig.worker.signing_in.load(Ordering::SeqCst));
        // The registration is still there, so the next renewal works.
        rig.worker.access = None;
        rig.worker.handle(Event::Needed(AccessReason::Expired));
        assert_eq!(rig.kept().as_deref(), Some("NEW"));
    }

    #[test]
    fn a_new_sign_in_gives_back_the_refresh_token_it_replaces() {
        let mut rig = Rig::new(vec![("POST", "/oauth/revoke", 200, "{}".into())], Some("OLD"), true);
        let tokens = Tokens { access: "ACC-2".into(), refresh: Some("FRESH".into()), expires_at: oauth::now_unix() + 600, scopes: None };
        rig.worker.handle(Event::Granted(tokens, 0, None));
        let requests = rig.requests();
        let revoke = requests.iter().find(|(line, _)| line.starts_with("POST /oauth/revoke")).unwrap();
        assert_eq!(form_value(&revoke.1, "token").as_deref(), Some("OLD"));
        assert_eq!(rig.kept().as_deref(), Some("FRESH"));
    }

    #[test]
    fn an_unknown_registration_is_dropped_with_its_grant() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 401, r#"{"error":"invalid_client"}"#.into())], Some("OLD"), true);
        rig.search();
        assert_eq!(rig.kept(), None);
        assert_eq!(rig.worker.core.stored_client_id(), None, "the next sign-in registers again at once");
        assert_eq!(rig.sink.text(), "access=\n");
    }

    /// The keychain that will not keep a rotated refresh token: it is held in memory, used for the next renewal, and
    /// handed back to the keychain as soon as it will take it.
    #[test]
    fn a_refresh_token_the_keychain_would_not_keep_is_held_in_memory() {
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], None, true);
        rig.worker.unsaved_refresh = Some("OLD".into());
        // The first keychain operation of the renewal is the write of the rotated token: make it fail, once.
        let credential = rig.worker.core.refresh_entry.as_any().downcast_ref::<keyring_core::mock::Cred>().unwrap();
        credential.set_error(KeyringError::NoStorageAccess("denied".into()));
        rig.search();
        assert_eq!(rig.worker.unsaved_refresh.as_deref(), Some("NEW"));
        assert_eq!(rig.kept(), None, "nothing reached the keychain");
        assert!(rig.sink.text().starts_with("access=ACC-1 expires="), "the session goes on");
        // Next renewal: the memory's token is the one presented, and this time the keychain keeps the new one.
        rig.worker.handle(Event::Needed(AccessReason::Refused));
        rig.worker.last_refresh = None;
        rig.worker.access = None;
        rig.worker.handle(Event::Needed(AccessReason::Refused));
        let requests = rig.requests();
        let calls: Vec<_> = requests.iter().filter(|(l, _)| l.starts_with("POST /oauth/token")).collect();
        assert_eq!(form_value(&calls[1].1, "refresh_token").as_deref(), Some("NEW"));
        assert_eq!(rig.worker.unsaved_refresh, None);
        assert_eq!(rig.kept().as_deref(), Some("NEW"));
    }

    // ---- the page's «Collega» (reason=user), and the window coming back --------------------------------------------

    #[test]
    fn the_pages_button_signs_in_at_once_without_the_confirmation() {
        let mut rig = Rig::new(vec![], None, true);
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("the browser", || rig.ui.opened.load(Ordering::SeqCst) == 1);
        wait_until("the sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0, "the page has already said what leaves the computer");
        // The menu keeps its dialog, and so does a search that needs the account.
        rig.worker.handle(Event::SignIn);
        wait_until("the menu's confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 1);
        wait_until("the sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        rig.worker.last_prompt = None;
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        wait_until("the search's confirmation", || rig.ui.confirmed.load(Ordering::SeqCst) == 2);
    }

    #[test]
    fn the_pages_button_signs_in_again_for_a_lawyer_who_is_in() {
        // «Ricollega LexCraft per leggerle qui»: a token that lacks a scope is not a reason to refuse.
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, token_reply("ACC-1", "NEW"))], Some("OLD"), true);
        rig.search();
        assert!(rig.worker.holds_valid_access());
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("the browser", || rig.ui.opened.load(Ordering::SeqCst) == 1);
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
        assert!(rig.ui.said.lock().unwrap().iter().all(|m| !m.contains("già collegato")));
    }

    #[test]
    fn the_button_again_brings_the_open_tab_back_with_the_same_address() {
        let mut rig = Rig::with_browser(vec![], None, true, true);
        let long_ago = Instant::now() - USER_EVERY - Duration::from_secs(1);
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("the browser", || rig.ui.opened.load(Ordering::SeqCst) == 1);
        // A second press at once: throttled, nothing opens.
        rig.worker.handle(Event::Needed(AccessReason::User));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 1);
        // Past the throttle, the lawyer who closed the tab gets it back: the same address (same state, same PKCE),
        // no second sign-in and no dialog.
        rig.worker.last_user = Some(long_ago);
        rig.worker.handle(Event::Needed(AccessReason::User));
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 2);
        rig.worker.handle(Event::Needed(AccessReason::User));
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 2, "the 2 s limit holds for the reopening too");
        rig.worker.last_user = Some(long_ago);
        rig.worker.handle(Event::Needed(AccessReason::User));
        let urls = rig.ui.urls.lock().unwrap().clone();
        assert_eq!(urls.len(), 3);
        assert!(urls[0] == urls[1] && urls[1] == urls[2], "{urls:?}");
        assert!(urls[0].contains("code_challenge=") && urls[0].contains("state="), "{}", urls[0]);
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
        assert!(rig.worker.signing_in.load(Ordering::SeqCst));
        // The lawyer signs out: the open sign-in ends, its address is forgotten, and a press then starts a new sign-in
        // with an address of its own.
        rig.worker.handle(Event::SignOut);
        wait_until("the open sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        assert_eq!(*rig.worker.open_url.lock().unwrap(), None);
        rig.worker.last_user = Some(long_ago);
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("a new sign-in", || rig.ui.opened.load(Ordering::SeqCst) == 4);
        assert_ne!(rig.ui.urls.lock().unwrap()[3], urls[0]);
        rig.worker.handle(Event::SignOut);
        wait_until("the open sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
    }

    #[test]
    fn a_press_with_the_address_gone_reopens_nothing() {
        // A sign-in whose listener is closed (the address is gone) is not reopened, however the press comes.
        let mut rig = Rig::with_browser(vec![], None, true, true);
        rig.worker.signing_in.store(true, Ordering::SeqCst);
        rig.worker.handle(Event::Needed(AccessReason::User));
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 0);
        assert_eq!(rig.ui.confirmed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_pages_button_starts_a_sign_in_at_most_every_two_seconds() {
        let mut rig = Rig::new(vec![], None, true);
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("the browser", || rig.ui.opened.load(Ordering::SeqCst) == 1);
        wait_until("the sign-in to end", || !rig.worker.signing_in.load(Ordering::SeqCst));
        // That sign-in is over (the browser could not open), but two seconds have not passed.
        rig.worker.handle(Event::Needed(AccessReason::User));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rig.ui.opened.load(Ordering::SeqCst), 1);
        rig.worker.last_user = Some(Instant::now() - USER_EVERY - Duration::from_millis(10));
        rig.worker.handle(Event::Needed(AccessReason::User));
        wait_until("the second sign-in", || rig.ui.opened.load(Ordering::SeqCst) == 2);
    }

    #[test]
    fn the_server_is_told_the_scopes_and_the_window_comes_to_the_front_when_the_token_arrives() {
        let mut rig = Rig::new(vec![], None, true);
        rig.attach();
        let tokens = Tokens {
            access: "ACC-4".into(),
            refresh: Some("FRESH".into()),
            expires_at: oauth::now_unix() + 600,
            scopes: Some(vec!["sources:read".into(), "community:read".into()]),
        };
        rig.worker.handle(Event::Granted(tokens, 0, None));
        let sent = rig.sink.text();
        assert!(sent.starts_with("access=ACC-4 expires=") && sent.ends_with(" scopes=sources:read,community:read\n"), "{sent:?}");
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 1);
        // A token that came back for the wrong sign-in (signed out meanwhile) brings nothing to the front.
        rig.worker.handle(Event::SignOut);
        let late = Tokens { access: "ACC-5".into(), refresh: Some("LATE".into()), expires_at: oauth::now_unix() + 600, scopes: None };
        rig.worker.handle(Event::Granted(late, 0, None));
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 1);
    }

    /// The core pinned today reads only `access=<token> expires=<n>` and drops any other line: the plain line goes first
    /// so that it has its token, the scoped one after, which a newer core takes as the one that stands.
    #[test]
    fn every_new_token_is_written_twice_the_plain_line_first_and_signing_out_once() {
        let mut rig = Rig::new(vec![], None, true);
        rig.attach();
        let tokens = Tokens {
            access: "ACC-6".into(),
            refresh: Some("FRESH".into()),
            expires_at: 1_900_000_000,
            scopes: Some(vec!["sources:read".into(), "community:read".into()]),
        };
        rig.worker.handle(Event::Granted(tokens, 0, None));
        assert_eq!(
            rig.sink.text(),
            "access=ACC-6 expires=1900000000\naccess=ACC-6 expires=1900000000 scopes=sources:read,community:read\n"
        );
        // The first of the two is exactly what the older core accepts.
        let plain = rig.sink.text().lines().next().unwrap().to_owned();
        assert!(plain.strip_prefix("access=ACC-6 expires=").is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())));
        // Sent again (the server lost it): again both, in the same order.
        rig.sink.0.lock().unwrap().clear();
        rig.worker.handle(Event::Needed(AccessReason::Missing));
        assert_eq!(rig.sink.text().lines().count(), 2);
        assert!(rig.sink.text().lines().nth(1).unwrap().contains(" scopes="));
        // Signing out stays one line.
        rig.sink.0.lock().unwrap().clear();
        rig.worker.handle(Event::SignOut);
        assert_eq!(rig.sink.text(), "access=\n");
    }

    #[test]
    fn a_renewal_does_not_bring_the_window_forward_and_keeps_what_the_token_granted() {
        let reply = |scope: &str| {
            format!(r#"{{"access_token":"ACC-2","token_type":"Bearer","expires_in":600,"refresh_token":"NEW"{scope}}}"#)
        };
        // A renewal's reply that names no scope: the scopes the sign-in was granted stay.
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, reply(""))], Some("OLD"), true);
        rig.search();
        let first = rig.sink.text();
        assert!(first.ends_with(" scopes=sources:read\n"), "nothing held yet: the sources only: {first:?}");
        rig.sink.0.lock().unwrap().clear();
        rig.worker.access.as_mut().unwrap().scopes = vec!["sources:read".into(), "community:read".into()];
        rig.worker.last_refresh = None;
        rig.worker.refresh();
        assert!(rig.sink.text().ends_with(" scopes=sources:read,community:read\n"), "{:?}", rig.sink.text());
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 0, "a renewal is no sign-in");

        // A renewal's reply that names its scopes: those are what the token grants now.
        let mut rig = Rig::new(vec![("POST", "/oauth/token", 200, reply(r#","scope":"sources:read""#))], Some("OLD"), true);
        rig.search();
        rig.worker.access.as_mut().unwrap().scopes = vec!["sources:read".into(), "community:read".into()];
        rig.sink.0.lock().unwrap().clear();
        rig.worker.last_refresh = None;
        rig.worker.refresh();
        assert!(rig.sink.text().ends_with(" scopes=sources:read\n"), "{:?}", rig.sink.text());
    }

    /// A browser waiting on a connection, as the listener holds it after a good callback: what it is finally answered
    /// comes back from the thread.
    fn waiting_browser() -> (std::thread::JoinHandle<String>, Pending) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let browser = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            answer
        });
        let (stream, _) = listener.accept().unwrap();
        (browser, Pending::from_stream("CODE", stream))
    }

    fn fresh_tokens() -> Tokens {
        Tokens { access: "ACC-7".into(), refresh: Some("FRESH".into()), expires_at: oauth::now_unix() + 600, scopes: None }
    }

    #[test]
    fn the_browser_hears_fatto_when_the_tokens_are_kept() {
        let mut rig = Rig::new(vec![], None, true);
        rig.attach();
        let (browser, pending) = waiting_browser();
        rig.worker.handle(Event::Granted(fresh_tokens(), 0, Some(pending)));
        let page = browser.join().unwrap();
        assert!(page.contains("<title>Fatto</title>") && !page.contains("Accesso non riuscito"), "{page}");
        assert_eq!(rig.kept().as_deref(), Some("FRESH"));
        assert!(rig.sink.text().starts_with("access=ACC-7 expires="));
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_browser_is_not_told_fatto_when_the_lawyer_signed_out_meanwhile() {
        let mut rig = Rig::new(vec![("POST", "/oauth/revoke", 200, "{}".into())], None, true);
        rig.attach();
        rig.worker.handle(Event::SignOut); // bumps the epoch: the sign-in below began before it
        let (browser, pending) = waiting_browser();
        rig.worker.handle(Event::Granted(fresh_tokens(), 0, Some(pending)));
        let page = browser.join().unwrap();
        assert!(page.contains("<title>Accesso non riuscito</title>") && page.contains("Sei uscito da LexCraft online"), "{page}");
        assert!(!page.contains("Fatto") && page.contains("Riprova dall'app."), "{page}");
        assert_eq!(rig.kept(), None);
        assert!(rig.worker.access.is_none());
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_browser_is_not_told_fatto_when_the_keychain_would_not_keep_the_token() {
        let mut rig = Rig::new(vec![("POST", "/oauth/revoke", 200, "{}".into())], None, true);
        rig.attach();
        // The keychain is not read first (a token held in memory), so its next operation, the write, is the one to fail.
        rig.worker.unsaved_refresh = Some("OLD".into());
        let credential = rig.worker.core.refresh_entry.as_any().downcast_ref::<keyring_core::mock::Cred>().unwrap();
        credential.set_error(KeyringError::NoStorageAccess("denied".into()));
        let (browser, pending) = waiting_browser();
        rig.worker.handle(Event::Granted(fresh_tokens(), 0, Some(pending)));
        let page = browser.join().unwrap();
        assert!(page.contains("<title>Accesso non riuscito</title>") && page.contains("portachiavi"), "{page}");
        assert!(!page.contains("Fatto") && !page.contains("FRESH") && !page.contains("ACC-7"), "{page}");
        assert_eq!(rig.kept(), None);
        assert!(rig.worker.access.is_none());
        assert_eq!(rig.ui.fronted.load(Ordering::SeqCst), 0);
        // The lawyer is told in the app too.
        wait_until("the message", || !rig.ui.said.lock().unwrap().is_empty());
    }

    #[test]
    fn a_sign_in_that_ended_before_the_server_was_up_is_sent_when_it_is() {
        let mut rig = Rig::new(vec![], None, true);
        let tokens = Tokens { access: "ACC-3".into(), refresh: Some("FRESH".into()), expires_at: oauth::now_unix() + 600, scopes: None };
        rig.worker.handle(Event::Granted(tokens, 0, None));
        assert_eq!(rig.sink.text(), "");
        rig.search();
        assert!(rig.sink.text().starts_with("access=ACC-3 expires="));
        assert!(rig.requests().is_empty(), "nothing renewed: the token is fresh");
    }

    #[test]
    fn a_granted_sign_in_keeps_the_refresh_token_and_gives_the_server_the_access_token() {
        let mut rig = Rig::new(vec![], None, true);
        rig.attach();
        let tokens = Tokens { access: "ACC-2".into(), refresh: Some("FRESH".into()), expires_at: oauth::now_unix() + 600, scopes: None };
        rig.worker.handle(Event::Granted(tokens, 0, None));
        assert_eq!(rig.kept().as_deref(), Some("FRESH"));
        assert!(rig.sink.text().starts_with("access=ACC-2 expires="));
    }
}
