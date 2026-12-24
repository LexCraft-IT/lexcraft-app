//! The sources on the lawyer's computer (lexcraft-core's spec 2026-12-12-desktop-self-hosted-sources, §1 to §3): the
//! scrapers' process (the core's `services/visualex/local_app.py`, run by the Python the app ships), started and stopped
//! by the shell beside the local server, and the lawyer's choice of where the sources are read (G-764).
//!
//! The contract with the scrapers' process:
//! - argv: `-I <local_app.py> --data-dir <folder> --log-dir <folder> --cache-max-mb <n>`; an environment with nothing
//!   of the shell's but what Windows needs to start a process;
//! - stdin, first line: `secret=<s>`, a new secret for each start, never written anywhere else; stdin stays open, and
//!   its end is the process's signal to stop;
//! - stdout: `VISUALEX_READY port=<n>` once it listens on 127.0.0.1; stderr to `scrapers-stderr.log`.
//!
//! And with the local server (the core's `src/local/main.ts`):
//! - stdout `LEXCRAFT_SOURCES_MODE mode=<unset|local|online>` after READY and after each change: `unset` asks the
//!   lawyer (first start), `local` starts the scrapers' process, `online` stops it;
//! - stdin `sources-mode=<local|online>`: the lawyer's answer, which the server keeps and announces back;
//! - stdin `scrapers port=<n> secret=<s>` once the process is ready, `scrapers=` as soon as it is gone, so the server
//!   never sends the secret and the bodies to a port another process may have taken since.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sidecar::ServerInput;

/// The scrapers' entry point, under the app's resources (scripts/fetch-python.mjs lays it out).
pub const SCRIPT_RESOURCE: &str = "scrapers/services/visualex/local_app.py";
/// The interpreter, under the app's resources.
pub const PYTHON_RESOURCE: &str = if cfg!(windows) { "python/python.exe" } else { "python/bin/python3" };
/// The Normattiva pages' ceiling on a computer (G-767).
pub const CACHE_MAX_MB: u32 = 1024;
/// The first start imports the whole service: a slow disk takes a while.
const READY_TIMEOUT: Duration = Duration::from_secs(90);
const STOP_GRACE: Duration = Duration::from_secs(3);
/// A process that dies is started again this many times in a launch, with a growing pause; then the sources say
/// «starting» until the next launch, and the log says why.
const MAX_RESTARTS: u32 = 3;
/// How long after the window is on its page the first start's question comes: a sheet shown while the page is still
/// loading was answered by itself with its first button (measured, 13 December 2026).
const QUESTION_DELAY: Duration = Duration::from_secs(3);
/// Less than it takes to read the question (as `mcp::HASTY`).
const HASTY: Duration = Duration::from_millis(1000);
/// `scrapers-stderr.log` is started afresh past this.
const STDERR_LOG_MAX: u64 = 5 * 1024 * 1024;
/// The variables a process needs on Windows to start at all; nothing else of the shell's environment is passed.
const KEPT_VARIABLES: [&str; 4] = ["SystemRoot", "TEMP", "TMP", "PATH"];

/// The sources this version never reads automatically on the computer, by the core's names, comma-separated
/// (`"giustizia_amministrativa"`); empty, none. The lawyer's cache is still read. Decided by the two owners and fixed in
/// the package: only a new version changes it. Read through LexCraft online, the server's own switch decides.
/// Before a name is written, `core` and `web` must be at the tags that know it (1.92.1 or later): the core obeys it as
/// `SOURCES_OFF` (`scripts/check-pins.mjs` refuses one that would not), the web tells the lawyer and links the official
/// search (not checked: an older web only says that the source does not answer).
const SUSPENDED_SOURCES: &str = "";

/// Where the lawyer reads the sources (G-764).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unset,
    Local,
    Online,
}

/// The lawyer's three choices as the server says them (`LEXCRAFT_SOURCES_SETTINGS`, 13 December 2026: «granulare»):
/// where the sources are read, whether the glosse are read online, whether anonymous counts may be sent. None is an
/// answer still to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    pub glosse: Option<bool>,
    pub counts: Option<bool>,
}

/// `LEXCRAFT_SOURCES_SETTINGS mode=<unset|local|online> glosse=<unset|on|off> counts=<unset|on|off>`, or None.
pub fn parse_settings(line: &str) -> Option<Settings> {
    let rest = line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_SOURCES_SETTINGS ")?;
    let mut parts = rest.split(' ');
    let mode = match parts.next()?.strip_prefix("mode=")? {
        "unset" => Mode::Unset,
        "local" => Mode::Local,
        "online" => Mode::Online,
        _ => return None,
    };
    let switch = |part: Option<&str>, name: &str| -> Option<Option<bool>> {
        match part?.strip_prefix(name)? {
            "unset" => Some(None),
            "on" => Some(Some(true)),
            "off" => Some(Some(false)),
            _ => None,
        }
    };
    let glosse = switch(parts.next(), "glosse=")?;
    let counts = switch(parts.next(), "counts=")?;
    parts.next().is_none().then_some(Settings { mode, glosse, counts })
}

/// The three questions, each its own dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    Mode,
    Glosse,
    Counts,
}

/// One question's dialog: its title, its words and its buttons, in the order shown. Return presses the first, which is
/// always the choice that sends the least; Escape and the close button answer the last («Più tardi»), which chooses
/// nothing (Windows; on macOS Escape does nothing here). What sends more is only ever a click.
pub struct Dialog {
    pub title: &'static str,
    pub text: String,
    pub buttons: Vec<&'static str>,
}

const LATER: &str = "Più tardi";

/// The dialog of a question. `online`: this build can reach LexCraft online.
pub fn dialog(question: Question, online: bool) -> Dialog {
    match question {
        Question::Mode => Dialog {
            title: "Dove leggere le fonti",
            text: mode_text(online),
            buttons: if online { vec!["Sul computer", "Con LexCraft online", LATER] } else { vec!["Sul computer", LATER] },
        },
        Question::Glosse => Dialog {
            title: "Discussioni della comunità",
            text: "Accanto a un articolo LexCraft può mostrare le glosse e le discussioni della comunità, lette da LexCraft online. \
                   Per leggerle, l’app dice a LexCraft quale articolo stai leggendo (non chi sei, se non hai fatto l’accesso).\n\n\
                   Puoi cambiare scelta in Impostazioni → Fonti e dati…"
                .into(),
            buttons: vec!["Non leggerle", "Leggile online", LATER],
        },
        Question::Counts => Dialog {
            title: "Conteggi anonimi",
            text: "Vuoi aiutare LexCraft a sapere quali norme si cercano di più? L’app invierebbe solo quale norma è stata cercata e in che giorno: \
                   LexCraft somma i conteggi e non conserva da chi vengono (né indirizzo, né account, né ora). Restano spenti finché non li accendi.\n\n\
                   Puoi cambiare scelta in Impostazioni → Fonti e dati…"
                .into(),
            buttons: vec!["Non inviare", "Invia i conteggi", LATER],
        },
    }
}

/// The server's stdin line for the button `label` of a question's dialog; None for «Più tardi» and anything else
/// (a dialog closed, a label not of this dialog).
pub fn line_for(question: Question, label: &str) -> Option<&'static str> {
    match (question, label) {
        (Question::Mode, "Sul computer") => Some("sources-mode=local"),
        (Question::Mode, "Con LexCraft online") => Some("sources-mode=online"),
        (Question::Glosse, "Non leggerle") => Some("glosse-online=off"),
        (Question::Glosse, "Leggile online") => Some("glosse-online=on"),
        (Question::Counts, "Non inviare") => Some("anonymous-counts=off"),
        (Question::Counts, "Invia i conteggi") => Some("anonymous-counts=on"),
        _ => None,
    }
}

/// The questions to put: all of them from the menu, the unanswered ones at the first start. The glosse and the counts
/// only where the build can reach LexCraft online: without it neither can be read or sent.
pub fn questions(settings: Option<Settings>, all: bool, online: bool) -> Vec<Question> {
    let open = |answered: bool| all || !answered;
    let settings = settings.unwrap_or(Settings { mode: Mode::Unset, glosse: None, counts: None });
    let mut asked = Vec::new();
    if open(settings.mode != Mode::Unset) {
        asked.push(Question::Mode);
    }
    if online && open(settings.glosse.is_some()) {
        asked.push(Question::Glosse);
    }
    if online && open(settings.counts.is_some()) {
        asked.push(Question::Counts);
    }
    asked
}

/// The port of `VISUALEX_READY port=<n>`, or None for any other line (and for a port below 1024).
pub fn parse_ready(line: &str) -> Option<u16> {
    let port: u16 = line.trim_end_matches(['\r', '\n']).strip_prefix("VISUALEX_READY port=")?.parse().ok()?;
    (port >= 1024).then_some(port)
}

/// The scrapers' first stdin line.
pub fn secret_line(secret: &str) -> String {
    format!("secret={secret}\n")
}

/// The server's stdin line once the process is ready.
pub fn handoff_line(port: u16, secret: &str) -> String {
    format!("scrapers port={port} secret={secret}")
}

/// The server's stdin line once the process is gone.
pub const STOPPED_LINE: &str = "scrapers=";

/// Where the process and its data are.
#[derive(Clone)]
pub struct Paths {
    pub python: PathBuf,
    pub script: PathBuf,
    /// The scrapers' own data folder (caches, indices), inside the app's.
    pub data: PathBuf,
    pub logs: PathBuf,
}

/// What the scrapers need from the rest of the shell: a new secret, and the question to the lawyer.
pub trait Host: Send + Sync + 'static {
    fn secret(&self) -> Option<String>;
    /// Shows a question's dialog and returns the label of the button pressed; None when it could not be shown.
    fn ask(&self, dialog: &Dialog) -> Option<String>;
    /// Whether this build can reach LexCraft online.
    fn online(&self) -> bool;
    fn log(&self, line: &str);
    /// The lawyer just chose «Leggile online» (T201): the host may offer to connect an account.
    fn glosse_turned_on(&self) {}
}

/// Why the local sources' data were not cleared (T201).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleared {
    /// The sources are read on the computer: nothing was touched.
    NotOnline,
    /// Some of it stayed; removed again at the next start.
    Partly(String),
}

/// Where the sources are read after leaving the account (T201).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Back {
    /// They were read online: on the computer again.
    Computer,
    /// They were read online and this build has no local sources: the searches will ask to connect again.
    NoLocal,
    /// They were not read online: nothing changes.
    Unchanged,
}

/// The waits, shortened by the tests.
#[derive(Clone, Copy)]
pub struct Timings {
    pub ready: Duration,
    pub grace: Duration,
    /// The pause before the n-th restart is `backoff * 2^n`.
    pub backoff: Duration,
    pub question_delay: Duration,
    /// An answer to the question sooner than this is not one (as `mcp::HASTY`): it is asked again.
    pub hasty: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings { ready: READY_TIMEOUT, grace: STOP_GRACE, backoff: Duration::from_secs(1), question_delay: QUESTION_DELAY, hasty: HASTY }
    }
}

/// One run of the process: its id, the child (shared with its supervisor), its stdin (closed to stop it) and the flag
/// that says the stop was asked.
#[derive(Clone)]
struct Run {
    id: u64,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stopping: Arc<AtomicBool>,
}

impl Run {
    /// Asks it to stop (its stdin closed), waits up to `grace`, then kills it; never leaves a process behind.
    fn stop(&self, grace: Duration) {
        self.stopping.store(true, Ordering::SeqCst);
        let _ = self.stdin.lock().unwrap().take();
        let deadline = Instant::now() + grace;
        loop {
            let mut child = self.child.lock().unwrap();
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {}
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
            drop(child);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn exited(&self) -> bool {
        !matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }
}

#[derive(Default)]
struct State {
    server: Option<ServerInput>,
    run: Option<Run>,
    /// A start is under way: no second one begins (two `want(true)` at once, a restart and a choice).
    starting: bool,
    wanted: bool,
    restarts: u32,
    /// The questions of the first start are put once a launch: a lawyer who put them off is not asked again at each line.
    asked: bool,
    /// The choices as the server last said them.
    settings: Option<Settings>,
    /// The window is on the server's page: a question shown before it was answered by itself with its first button
    /// (measured, 13 December 2026). Until then the question waits.
    window_ready: bool,
    question_waiting: bool,
    /// One question at a time: the menu's and the first start's never open two dialogs.
    asking: bool,
}

/// The scrapers' process and the lawyer's choice, for the life of the shell.
pub struct Sources<H: Host> {
    host: H,
    paths: Paths,
    timings: Timings,
    state: Mutex<State>,
    /// The order of the lines about the process on the server's stdin: a handoff and the `scrapers=` of a stop are
    /// decided and written under it, so the server never keeps the port of a process that was stopped.
    lines: Mutex<()>,
    next_id: AtomicU64,
}

impl<H: Host> Sources<H> {
    pub fn new(host: H, paths: Paths) -> Arc<Self> {
        Self::with_timings(host, paths, Timings::default())
    }

    pub fn with_timings(host: H, paths: Paths, timings: Timings) -> Arc<Self> {
        Arc::new(Sources { host, paths, timings, state: Mutex::new(State::default()), lines: Mutex::new(()), next_id: AtomicU64::new(0) })
    }

    /// The server's stdin, once it is ready.
    pub fn attach(&self, input: ServerInput) {
        self.state.lock().unwrap().server = Some(input);
    }

    /// Writes a line to the server, waiting up to ten seconds for its stdin (the mode line can come before `attach`).
    /// Never under the state's lock: a full pipe must not hold the shell's stop.
    fn send(&self, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let input = self.state.lock().unwrap().server.clone();
            if let Some(input) = input {
                if input.send_lines(&[line]).is_err() {
                    self.host.log("the server's stdin is closed: a scrapers' line was not sent");
                }
                return;
            }
            if Instant::now() > deadline {
                return self.host.log("no server stdin in time: a scrapers' line was not sent");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The server's `LEXCRAFT_SOURCES_SETTINGS` line. Runs its own thread: the questions wait for the lawyer.
    pub fn settings_changed(self: &Arc<Self>, settings: Settings) {
        self.host.log(&format!("the sources' settings: {settings:?}"));
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let ask = {
                let mut state = this.state.lock().unwrap();
                state.settings = Some(settings);
                let open = !questions(Some(settings), false, this.host.online()).is_empty();
                let first = open && !std::mem::replace(&mut state.asked, true);
                if first && !state.window_ready {
                    state.question_waiting = true;
                }
                first && state.window_ready
            };
            match settings.mode {
                Mode::Local => this.want(true),
                Mode::Online => this.want(false),
                Mode::Unset => {}
            }
            if ask {
                std::thread::sleep(this.timings.question_delay);
                this.choose(false);
            }
        });
    }

    /// The window is on the server's page: the first start's question, if it waited, is asked now.
    pub fn window_ready(self: &Arc<Self>) {
        let waiting = {
            let mut state = self.state.lock().unwrap();
            state.window_ready = true;
            std::mem::take(&mut state.question_waiting)
        };
        if waiting {
            let this = Arc::clone(self);
            std::thread::spawn(move || {
                std::thread::sleep(this.timings.question_delay);
                this.choose(false)
            });
        }
    }

    /// The menu's «Fonti e dati…» (`all`: every question) and the first start (the unanswered ones). Each answer goes to
    /// the server, which keeps it and says it back; only then does the process start or stop. One round at a time; an
    /// answer sooner than `hasty` is no answer (a dialog that ended by itself), and the question is put again, twice at
    /// most.
    pub fn choose(&self, all: bool) {
        let settings = {
            let mut state = self.state.lock().unwrap();
            if std::mem::replace(&mut state.asking, true) {
                return;
            }
            state.settings
        };
        let online = self.host.online();
        // The offer to connect an account comes after the last question: never two dialogs at once.
        let mut glosse_on = false;
        for question in questions(settings, all, online) {
            let shown = dialog(question, online);
            for _ in 0..3 {
                let asked_at = Instant::now();
                let label = self.host.ask(&shown);
                if asked_at.elapsed() < self.timings.hasty {
                    self.host.log("a sources' question ended at once: asked again");
                    continue;
                }
                if let Some(line) = label.and_then(|label| line_for(question, &label)) {
                    self.send(line);
                    glosse_on |= line == "glosse-online=on";
                }
                break;
            }
        }
        self.state.lock().unwrap().asking = false;
        if glosse_on {
            self.host.glosse_turned_on();
        }
    }

    fn want(self: &Arc<Self>, wanted: bool) {
        let mut state = self.state.lock().unwrap();
        state.wanted = wanted;
        if wanted {
            if state.run.is_none() && !state.starting {
                state.starting = true;
                state.restarts = 0;
                drop(state);
                self.spawn();
            }
            return;
        }
        let run = state.run.take();
        drop(state);
        if let Some(run) = run {
            {
                let _order = self.lines.lock().unwrap();
                run.stopping.store(true, Ordering::SeqCst);
                self.send(STOPPED_LINE);
            }
            run.stop(self.timings.grace);
        }
    }

    /// After «Esci da LexCraft online» (T201): sources read online go back to the computer, if this build carries them.
    pub fn back_to_computer(&self) -> Back {
        let online = self.state.lock().unwrap().settings.is_some_and(|settings| settings.mode == Mode::Online);
        if !online {
            return Back::Unchanged;
        }
        if !self.paths.python.exists() {
            return Back::NoLocal;
        }
        self.send("sources-mode=local");
        Back::Computer
    }

    /// The page's «Rimuovi i dati delle fonti locali» (T201): only while the sources are read online, the process stopped
    /// first, then the sources' data folder renamed aside and removed, and made again empty. Never the program.
    pub fn clear_data(self: &Arc<Self>, stamp: u64) -> Result<(), Cleared> {
        let online = self.state.lock().unwrap().settings.is_some_and(|settings| settings.mode == Mode::Online);
        if !online {
            return Err(Cleared::NotOnline);
        }
        self.shutdown();
        let removed = crate::wipe::remove_folder(&self.paths.data, &[], stamp);
        // Made again whatever happened: the scrapers work in it. What could not be removed is swept at the next start.
        let made = std::fs::create_dir_all(&self.paths.data);
        // The lawyer went back to the computer meanwhile (leaving the account): the scrapers start again.
        if self.state.lock().unwrap().settings.is_some_and(|settings| settings.mode == Mode::Local) {
            self.want(true);
        }
        removed.map_err(Cleared::Partly)?;
        made.map_err(|e| Cleared::Partly(format!("making the folder again: {e}")))
    }

    /// Stops the process for good and waits for it (the shell is quitting, or an update replaces the app): it returns
    /// once no process of the scrapers is left.
    pub fn shutdown(&self) {
        let run = {
            let mut state = self.state.lock().unwrap();
            state.wanted = false;
            state.run.take()
        };
        if let Some(run) = run {
            run.stop(self.timings.grace);
        }
        // A start under way sees `wanted` false and stops its own process (`spawn`).
    }

    /// Starts one process; called with `starting` set, which it clears.
    fn spawn(self: &Arc<Self>) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let fail = |this: &Self, line: &str| {
            this.state.lock().unwrap().starting = false;
            this.host.log(line);
        };
        let Some(secret) = self.host.secret() else {
            return fail(self, "no random secret for the scrapers' process: not started");
        };
        let mut child = match command(&self.paths).spawn() {
            Ok(child) => child,
            Err(error) => return fail(self, &format!("the scrapers' process did not start: {:?}", error.kind())),
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let written = stdin.write_all(secret_line(&secret).as_bytes()).and_then(|()| stdin.flush());
        let run = Run { id, child: Arc::new(Mutex::new(child)), stdin: Arc::new(Mutex::new(Some(stdin))), stopping: Arc::new(AtomicBool::new(false)) };
        let keep = {
            let mut state = self.state.lock().unwrap();
            state.starting = false;
            let keep = state.wanted && written.is_ok();
            if keep {
                state.run = Some(run.clone());
            }
            keep
        };
        if !keep {
            if written.is_err() {
                self.host.log("the scrapers' process closed its stdin at start");
            }
            return run.stop(self.timings.grace);
        }
        let log = self.paths.logs.join("scrapers-stderr.log");
        std::thread::spawn(move || {
            // Started afresh when it grew past its ceiling: it holds what Python printed, not a history.
            if std::fs::metadata(&log).map(|meta| meta.len() > STDERR_LOG_MAX).unwrap_or(false) {
                let _ = std::fs::remove_file(&log);
            }
            let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) else { return };
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = writeln!(file, "{line}");
            }
        });
        let (ready, port) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = parse_ready(&line) {
                    let _ = ready.send(port);
                }
            }
        });
        let this = Arc::clone(self);
        std::thread::spawn(move || this.supervise(run, secret, port));
    }

    /// One run's life: its READY handed to the server, then its end. A run that ends on its own (before READY too)
    /// is forgotten, the server told, and started again `MAX_RESTARTS` times at most in a launch.
    fn supervise(self: &Arc<Self>, run: Run, secret: String, port: mpsc::Receiver<u16>) {
        match port.recv_timeout(self.timings.ready) {
            Ok(port) => {
                let _order = self.lines.lock().unwrap();
                let current = self.state.lock().unwrap().run.as_ref().map(|r| r.id) == Some(run.id);
                if current && !run.stopping.load(Ordering::SeqCst) && !run.exited() {
                    self.send(&handoff_line(port, &secret));
                    self.host.log("the scrapers' process is ready");
                }
            }
            // Its stdout ended: it died before READY.
            Err(mpsc::RecvTimeoutError::Disconnected) => self.host.log("the scrapers' process ended before it was ready"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.host.log("the scrapers' process gave no READY line in time");
                // Killed, not asked: `stopping` stays false, so it counts as gone on its own and is started again.
                let mut child = run.child.lock().unwrap();
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        while !run.exited() {
            if run.stopping.load(Ordering::SeqCst) {
                // The one who asked the stop waits for it and kills past the grace (`Run::stop`).
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if run.stopping.load(Ordering::SeqCst) {
            return;
        }
        // Gone on its own: the server forgets the port at once, then a new start with a new secret.
        {
            let _order = self.lines.lock().unwrap();
            let mine = self.state.lock().unwrap().run.as_ref().map(|r| r.id) == Some(run.id);
            if !mine {
                return;
            }
            self.send(STOPPED_LINE);
        }
        let again = {
            let mut state = self.state.lock().unwrap();
            if state.run.as_ref().map(|r| r.id) == Some(run.id) {
                state.run = None;
            }
            state.restarts += 1;
            let again = state.wanted && state.restarts <= MAX_RESTARTS && state.run.is_none() && !state.starting;
            if again {
                state.starting = true;
            }
            again.then_some(state.restarts)
        };
        let Some(attempt) = again else {
            return self.host.log("the scrapers' process stopped and is not started again in this launch");
        };
        self.host.log(&format!("the scrapers' process stopped: start {attempt} of {MAX_RESTARTS}"));
        std::thread::sleep(self.timings.backoff * 2u32.pow(attempt));
        if self.state.lock().unwrap().wanted {
            self.spawn();
        } else {
            self.state.lock().unwrap().starting = false;
        }
    }
}

fn command(paths: &Paths) -> Command {
    let mut command = Command::new(&paths.python);
    command
        // -I: nothing of PYTHON* or the user's site; -B: no bytecode written into the app (it is compiled at build).
        .arg("-I")
        .arg("-B")
        .arg(&paths.script)
        .arg("--data-dir")
        .arg(&paths.data)
        .arg("--log-dir")
        .arg(&paths.logs)
        .arg("--cache-max-mb")
        .arg(CACHE_MAX_MB.to_string())
        .env_clear()
        .envs(KEPT_VARIABLES.iter().filter_map(|name| std::env::var_os(name).map(|value| (*name, value))))
        .env("SOURCES_OFF", SUSPENDED_SOURCES)
        .current_dir(&paths.data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Nanoseconds since the epoch: a test folder's name.
#[cfg(test)]
fn now_nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

fn mode_text(online: bool) -> String {
    let hosted = if online {
        "• Con LexCraft online (abbonamento): le chiedono i server dell’associazione, e i testi arrivano più in fretta. Le parole cercate e le norme lette passano da LexCraft; serve l’accesso con il tuo account."
    } else {
        "• Con LexCraft online (abbonamento): le chiederanno i server dell’associazione, più in fretta. Non è ancora disponibile in questa versione."
    };
    format!(
        "LexCraft legge norme e sentenze dalle fonti pubbliche (Normattiva, EUR-Lex, le corti). Dove vuoi che le legga?\n\n\
         • Sul computer: le chiede questo computer, direttamente alle fonti e dal tuo indirizzo. Escono solo le richieste alle fonti pubbliche, senza account; la prima lettura di un testo è più lenta.\n\n\
         {hosted}\n\n\
         I dati delle pratiche non lasciano mai il computer. Puoi cambiare scelta in Impostazioni → Fonti e dati…"
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_settings_line_only() {
        assert_eq!(
            parse_settings("LEXCRAFT_SOURCES_SETTINGS mode=unset glosse=unset counts=unset"),
            Some(Settings { mode: Mode::Unset, glosse: None, counts: None })
        );
        assert_eq!(
            parse_settings("LEXCRAFT_SOURCES_SETTINGS mode=local glosse=off counts=on\r"),
            Some(Settings { mode: Mode::Local, glosse: Some(false), counts: Some(true) })
        );
        for bad in [
            "LEXCRAFT_SOURCES_SETTINGS mode=elsewhere glosse=on counts=on",
            "LEXCRAFT_SOURCES_SETTINGS mode=local glosse=yes counts=on",
            "LEXCRAFT_SOURCES_SETTINGS mode=local glosse=on",
            "LEXCRAFT_SOURCES_SETTINGS mode=local glosse=on counts=on more=1",
            "LEXCRAFT_SOURCES_MODE mode=local",
            "LEXCRAFT_READY port=47310 ready_ms=1",
        ] {
            assert_eq!(parse_settings(bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_the_ready_line_only() {
        assert_eq!(parse_ready("VISUALEX_READY port=52020"), Some(52020));
        assert_eq!(parse_ready("VISUALEX_READY port=52020\r\n"), Some(52020));
        assert_eq!(parse_ready("VISUALEX_READY port=80"), None);
        assert_eq!(parse_ready("VISUALEX_READY port=99999"), None);
        assert_eq!(parse_ready("LEXCRAFT_READY port=52020 ready_ms=3"), None);
    }

    #[test]
    fn the_lines_match_the_core_contract() {
        let secret = "a".repeat(43);
        assert_eq!(secret_line(&secret), format!("secret={secret}\n"));
        assert_eq!(handoff_line(52020, &secret), format!("scrapers port=52020 secret={secret}"));
        assert_eq!(STOPPED_LINE, "scrapers=");
    }

    #[test]
    fn return_sends_the_least_and_only_a_click_sends_more() {
        for (question, online) in [(Question::Mode, true), (Question::Mode, false), (Question::Glosse, true), (Question::Counts, true)] {
            let shown = dialog(question, online);
            assert_eq!(*shown.buttons.last().unwrap(), "Più tardi");
            assert_eq!(line_for(question, "Più tardi"), None);
            let first = line_for(question, shown.buttons[0]).unwrap();
            assert!(["sources-mode=local", "glosse-online=off", "anonymous-counts=off"].contains(&first), "{first}");
        }
        assert_eq!(dialog(Question::Mode, false).buttons, vec!["Sul computer", "Più tardi"]);
        assert_eq!(line_for(Question::Mode, "Con LexCraft online"), Some("sources-mode=online"));
        assert_eq!(line_for(Question::Glosse, "Leggile online"), Some("glosse-online=on"));
        assert_eq!(line_for(Question::Counts, "Invia i conteggi"), Some("anonymous-counts=on"));
        // A label of another dialog, or none, is no answer.
        assert_eq!(line_for(Question::Counts, "Leggile online"), None);
        assert_eq!(line_for(Question::Mode, ""), None);
        assert_eq!(line_for(Question::Mode, "sul computer"), None);
    }

    #[test]
    fn the_first_start_asks_only_what_is_open_and_the_menu_everything() {
        let none = Settings { mode: Mode::Unset, glosse: None, counts: None };
        let done = Settings { mode: Mode::Local, glosse: Some(false), counts: Some(false) };
        assert_eq!(questions(Some(none), false, true), vec![Question::Mode, Question::Glosse, Question::Counts]);
        assert_eq!(questions(Some(none), false, false), vec![Question::Mode]);
        assert!(questions(Some(done), false, true).is_empty());
        assert_eq!(questions(Some(done), true, true), vec![Question::Mode, Question::Glosse, Question::Counts]);
        assert_eq!(questions(Some(Settings { glosse: None, ..done }), false, true), vec![Question::Glosse]);
    }

    #[test]
    fn the_words_say_what_goes_where() {
        assert!(dialog(Question::Mode, false).text.contains("Escono solo le richieste alle fonti pubbliche"));
        assert!(dialog(Question::Mode, false).text.contains("I dati delle pratiche non lasciano mai il computer"));
        assert!(dialog(Question::Mode, true).text.contains("Le parole cercate e le norme lette passano da LexCraft"));
        assert!(dialog(Question::Glosse, true).text.contains("quale articolo stai leggendo"));
        let counts = dialog(Question::Counts, true).text;
        assert!(counts.contains("solo quale norma è stata cercata e in che giorno"));
        assert!(counts.contains("non conserva da chi"));
        assert!(counts.contains("Restano spenti finché non li accendi"));
    }

    #[test]
    fn the_process_gets_no_environment_of_the_shell() {
        std::env::set_var("LEXCRAFT_TEST_SECRET_VAR", "nope");
        let paths = Paths { python: "py".into(), script: "s.py".into(), data: ".".into(), logs: ".".into() };
        let built = command(&paths);
        let names: Vec<String> = built.get_envs().filter_map(|(name, value)| value.map(|_| name.to_string_lossy().into_owned())).collect();
        assert!(names.iter().all(|name| name == "SOURCES_OFF" || KEPT_VARIABLES.contains(&name.as_str())), "{names:?}");
        // the owners' switch, from the package and never from the computer
        let off = built.get_envs().find(|(name, _)| *name == "SOURCES_OFF").and_then(|(_, value)| value);
        assert_eq!(off, Some(std::ffi::OsStr::new(SUSPENDED_SOURCES)));
        let args: Vec<String> = built.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(&args[..2], ["-I", "-B"]);
        assert!(!args.iter().any(|arg| arg.contains("secret")));
    }

    // --- The process's life, with the Python the app ships (`scripts/fetch-python.mjs`). -------------------------
    // `cargo test -- --ignored the_scrapers`, after fetch-python; CI runs them on macOS and Windows.

    use std::io::Read;

    /// A host that answers nothing, counts the secrets it gave, and keeps its log.
    #[derive(Default)]
    struct Quiet {
        secrets: AtomicU64,
        logged: Mutex<Vec<String>>,
    }

    impl Host for Arc<Quiet> {
        fn secret(&self) -> Option<String> {
            let n = self.secrets.fetch_add(1, Ordering::SeqCst);
            Some(format!("test_secret_{n:02}_abcdefghijklmnopqrstuvwxyz0123"))
        }
        fn ask(&self, _dialog: &Dialog) -> Option<String> {
            None
        }
        fn online(&self) -> bool {
            false
        }
        fn log(&self, line: &str) {
            self.logged.lock().unwrap().push(line.to_owned());
        }
    }

    /// The server's stdin as the test sees it.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn lines(&self) -> Vec<String> {
            String::from_utf8_lossy(&self.0.lock().unwrap()).lines().map(str::to_owned).collect()
        }
    }

    fn resources() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources")
    }

    fn rig(script: PathBuf) -> (Arc<Sources<Arc<Quiet>>>, Arc<Quiet>, Captured, tempdir::Dir) {
        let dir = tempdir::Dir::new();
        let host = Arc::new(Quiet::default());
        let timings = Timings { ready: Duration::from_secs(240), grace: Duration::from_secs(3), backoff: Duration::from_millis(50), question_delay: Duration::ZERO, hasty: Duration::ZERO };
        let paths = Paths { python: resources().join(PYTHON_RESOURCE), script, data: dir.0.join("data"), logs: dir.0.join("logs") };
        std::fs::create_dir_all(&paths.data).unwrap();
        std::fs::create_dir_all(&paths.logs).unwrap();
        let sources = Sources::with_timings(Arc::clone(&host), paths, timings);
        let captured = Captured::default();
        sources.attach(ServerInput::new(captured.clone()));
        (sources, host, captured, dir)
    }

    // --- T201: leaving the account, the local sources' data, the first start's offer. ---------------------------------

    fn rig_with_python(python: PathBuf) -> (Arc<Sources<Arc<Quiet>>>, Captured, tempdir::Dir) {
        let dir = tempdir::Dir::new();
        let paths = Paths { python, script: dir.0.join("local_app.py"), data: dir.0.join("data"), logs: dir.0.join("logs") };
        std::fs::create_dir_all(&paths.data).unwrap();
        let timings = Timings { ready: Duration::from_secs(1), grace: Duration::from_millis(100), backoff: Duration::from_millis(10), question_delay: Duration::ZERO, hasty: Duration::ZERO };
        let sources = Sources::with_timings(Arc::new(Quiet::default()), paths, timings);
        let captured = Captured::default();
        sources.attach(ServerInput::new(captured.clone()));
        (sources, captured, dir)
    }

    fn set_mode(sources: &Sources<Arc<Quiet>>, mode: Mode) {
        sources.state.lock().unwrap().settings = Some(Settings { mode, glosse: Some(true), counts: Some(false) });
    }

    #[test]
    fn leaving_the_account_brings_the_sources_back_to_the_computer_only_when_they_were_online_and_are_here() {
        let probe = tempdir::Dir::new();
        let python = probe.0.join("python3");
        std::fs::write(&python, "").unwrap();
        let (sources, captured, _dir) = rig_with_python(python);
        set_mode(&sources, Mode::Local);
        assert_eq!(sources.back_to_computer(), Back::Unchanged);
        set_mode(&sources, Mode::Online);
        assert_eq!(sources.back_to_computer(), Back::Computer);
        assert_eq!(captured.lines(), ["sources-mode=local"]);
        // A build without the program: nothing to go back to, and said.
        let (bare, bare_lines, _bare_dir) = rig_with_python(probe.0.join("missing"));
        set_mode(&bare, Mode::Online);
        assert_eq!(bare.back_to_computer(), Back::NoLocal);
        assert!(bare_lines.lines().is_empty());
    }

    #[test]
    fn the_local_sources_data_goes_only_while_the_sources_are_read_online_and_the_folder_is_made_again() {
        let (sources, _captured, dir) = rig_with_python(PathBuf::from("python3"));
        let data = dir.0.join("data");
        std::fs::create_dir_all(data.join("download").join("cache").join("normattiva")).unwrap();
        std::fs::write(data.join("download").join("cache").join("normattiva").join("x"), "[PROVA]").unwrap();
        set_mode(&sources, Mode::Local);
        assert_eq!(sources.clear_data(5), Err(Cleared::NotOnline));
        assert!(data.join("download").exists());
        set_mode(&sources, Mode::Online);
        sources.clear_data(5).unwrap();
        assert!(data.is_dir());
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        assert!(!dir.0.join("data.cancellazione-5").exists());
    }

    /// A host that answers «Leggile online» to every question and records the offer.
    #[derive(Default)]
    struct Glossing {
        offered: AtomicU64,
        /// The questions asked when the offer came: all of them, never one still open.
        asked: AtomicU64,
        asked_at_offer: AtomicU64,
    }

    impl Host for Arc<Glossing> {
        fn secret(&self) -> Option<String> {
            None
        }
        fn ask(&self, _dialog: &Dialog) -> Option<String> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Some("Leggile online".into())
        }
        fn online(&self) -> bool {
            true
        }
        fn log(&self, _line: &str) {}
        fn glosse_turned_on(&self) {
            self.offered.fetch_add(1, Ordering::SeqCst);
            self.asked_at_offer.store(self.asked.load(Ordering::SeqCst), Ordering::SeqCst);
        }
    }

    #[test]
    fn choosing_the_glosse_online_lets_the_host_offer_an_account() {
        let dir = tempdir::Dir::new();
        let paths = Paths { python: dir.0.join("python3"), script: dir.0.join("s.py"), data: dir.0.join("data"), logs: dir.0.join("logs") };
        let host = Arc::new(Glossing::default());
        let timings = Timings { ready: Duration::from_secs(1), grace: Duration::from_millis(100), backoff: Duration::from_millis(10), question_delay: Duration::ZERO, hasty: Duration::ZERO };
        let sources = Sources::with_timings(Arc::clone(&host), paths, timings);
        let captured = Captured::default();
        sources.attach(ServerInput::new(captured.clone()));
        sources.choose(true);
        assert_eq!(host.offered.load(Ordering::SeqCst), 1);
        // After the last question (the counts), never while one is open.
        assert_eq!(host.asked_at_offer.load(Ordering::SeqCst), host.asked.load(Ordering::SeqCst));
        assert_eq!(host.asked.load(Ordering::SeqCst), 3);
        assert!(captured.lines().contains(&"glosse-online=on".to_owned()));
    }

    fn wait_for(what: &str, ms: u64, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_millis(ms);
        while !done() {
            assert!(Instant::now() < end, "not in time: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    mod tempdir {
        pub struct Dir(pub std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                let path = std::env::temp_dir().join(format!("lexcraft-scrapers-{}-{}", std::process::id(), super::super::now_nanos()));
                std::fs::create_dir_all(&path).unwrap();
                Dir(path)
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn handoff_port(lines: &[String]) -> Option<u16> {
        lines.iter().rev().find_map(|line| line.strip_prefix("scrapers port=")?.split(' ').next()?.parse().ok())
    }

    fn get(port: u16, secret: Option<&str>) -> Option<String> {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
        let header = secret.map(|s| format!("X-Lexcraft-Secret: {s}\r\n")).unwrap_or_default();
        write!(stream, "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}Connection: close\r\n\r\n").ok()?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).ok()?;
        answer.lines().next().map(str::to_owned)
    }

    #[test]
    #[ignore]
    fn the_scrapers_start_are_handed_over_and_stop_with_nothing_left() {
        let (sources, host, captured, dir) = rig(resources().join(SCRIPT_RESOURCE));
        sources.want(true);
        // A cold runner (Windows, its scanner on 250 MB of new files) imports the service slowly: what it said, if not.
        let end = Instant::now() + Duration::from_secs(240);
        while handoff_port(&captured.lines()).is_none() {
            if Instant::now() > end {
                let read = |name: &str| std::fs::read_to_string(dir.0.join("logs").join(name)).unwrap_or_default();
                panic!(
                    "no handoff in time\nhost: {:?}\nserver lines: {:?}\nstderr: {}\nlog: {}",
                    host.logged.lock().unwrap(),
                    captured.lines(),
                    read("scrapers-stderr.log"),
                    read("scrapers.log")
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let port = handoff_port(&captured.lines()).unwrap();
        let secret = captured.lines().iter().rev().find_map(|l| l.split("secret=").nth(1).map(str::to_owned)).unwrap();
        assert!(get(port, None).unwrap().contains(" 401"), "no secret, refused");
        assert!(get(port, Some(&secret)).unwrap().contains(" 200"), "the secret, served");
        // The menu's «online»: the server is told first, then the process stops and nothing is left on the port.
        sources.want(false);
        assert_eq!(captured.lines().last().unwrap(), STOPPED_LINE);
        wait_for("the port closed", 10_000, || get(port, Some(&secret)).is_none());
        assert_eq!(host.secrets.load(Ordering::SeqCst), 1);
        // Back to the computer: a new process with a new secret.
        sources.want(true);
        wait_for("a second handoff", 240_000, || captured.lines().iter().filter(|l| l.starts_with("scrapers port=")).count() == 2);
        assert_eq!(host.secrets.load(Ordering::SeqCst), 2);
        let port = handoff_port(&captured.lines()).unwrap();
        // The shell quits: shutdown returns with the process gone.
        sources.shutdown();
        assert!(get(port, None).is_none(), "nothing listens once shutdown returned");
    }

    #[test]
    #[ignore]
    fn the_scrapers_that_die_before_ready_are_started_again_then_given_up() {
        let dir = tempdir::Dir::new();
        let dying = dir.0.join("dying.py");
        std::fs::write(&dying, "import sys\nsys.stdin.readline()\nsys.exit(3)\n").unwrap();
        let (sources, host, captured, _rig) = rig(dying);
        sources.want(true);
        // The first start and three more, then no more: each told to the server, none handed over.
        wait_for("the restarts", 30_000, || host.logged.lock().unwrap().iter().any(|l| l.contains("not started again")));
        assert_eq!(host.secrets.load(Ordering::SeqCst), 1 + MAX_RESTARTS as u64);
        assert!(handoff_port(&captured.lines()).is_none());
        assert_eq!(captured.lines().iter().filter(|l| *l == STOPPED_LINE).count(), 1 + MAX_RESTARTS as usize);
        // The run is forgotten: the lawyer's choice starts it again.
        sources.want(true);
        wait_for("a new start", 10_000, || host.secrets.load(Ordering::SeqCst) == 2 + MAX_RESTARTS as u64);
        sources.shutdown();
    }

    #[test]
    #[ignore]
    fn the_scrapers_shutdown_during_a_start_leaves_no_process() {
        let dir = tempdir::Dir::new();
        let slow = dir.0.join("slow.py");
        let marker = dir.0.join("alive");
        std::fs::write(&slow, format!("import sys, time\nsys.stdin.readline()\nopen(r'{}', 'w').close()\ntime.sleep(60)\n", marker.display())).unwrap();
        let (sources, _host, captured, _rig) = rig(slow);
        sources.want(true);
        wait_for("the process alive", 10_000, || marker.exists());
        let started = Instant::now();
        sources.shutdown();
        // It never reads stdin again, so it is killed past the grace; shutdown returns only then.
        assert!(started.elapsed() >= Duration::from_secs(2), "{:?}", started.elapsed());
        assert!(handoff_port(&captured.lines()).is_none());
        assert!(sources.state.lock().unwrap().run.is_none());
    }
}
