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
use std::process::{ChildStdin, Command, Stdio};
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
/// The variables a process needs on Windows to start at all; nothing else of the shell's environment is passed.
const KEPT_VARIABLES: [&str; 4] = ["SystemRoot", "TEMP", "TMP", "PATH"];

/// Where the lawyer reads the sources (G-764).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unset,
    Local,
    Online,
}

/// The mode of `LEXCRAFT_SOURCES_MODE mode=<unset|local|online>`, or None for any other line.
pub fn parse_mode(line: &str) -> Option<Mode> {
    match line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_SOURCES_MODE mode=")? {
        "unset" => Some(Mode::Unset),
        "local" => Some(Mode::Local),
        "online" => Some(Mode::Online),
        _ => None,
    }
}

/// The server's stdin line for the lawyer's choice; None for `Unset`, which is never written.
pub fn mode_line(mode: Mode) -> Option<&'static str> {
    match mode {
        Mode::Local => Some("sources-mode=local"),
        Mode::Online => Some("sources-mode=online"),
        Mode::Unset => None,
    }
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
    /// Asks the lawyer where the sources are read; None when the question was put off.
    fn ask(&self, first: bool) -> Option<Mode>;
    fn log(&self, line: &str);
}

/// One run of the process: its stdin (closed to stop it) and the flag that says the stop was asked.
struct Run {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stopping: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    server: Option<ServerInput>,
    run: Option<Run>,
    wanted: bool,
    restarts: u32,
    /// The question of the first start is put once a launch: a lawyer who put it off is not asked again at each line.
    asked: bool,
    /// The window is on the server's page: a question shown before it is closed by the navigation, with its first
    /// button as the answer (measured, 13 December 2026). Until then the question waits.
    window_ready: bool,
    question_waiting: bool,
}

/// The scrapers' process and the lawyer's choice, for the life of the shell.
pub struct Sources<H: Host> {
    host: H,
    paths: Paths,
    state: Mutex<State>,
    generation: AtomicU64,
}

impl<H: Host> Sources<H> {
    pub fn new(host: H, paths: Paths) -> Arc<Self> {
        Arc::new(Sources { host, paths, state: Mutex::new(State::default()), generation: AtomicU64::new(0) })
    }

    /// The server's stdin, once it is ready: whatever waited for it (a handoff, a choice) goes now.
    pub fn attach(&self, input: ServerInput) {
        self.state.lock().unwrap().server = Some(input);
    }

    fn send(&self, line: &str) {
        // Up to ten seconds for the server's stdin: the mode line can arrive before `attach`.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(input) = self.state.lock().unwrap().server.clone() {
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

    /// The server's `LEXCRAFT_SOURCES_MODE` line. Runs its own thread: the question waits for the lawyer.
    pub fn mode_changed(self: &Arc<Self>, mode: Mode) {
        self.host.log(&format!("the sources' mode: {mode:?}"));
        let this = Arc::clone(self);
        std::thread::spawn(move || match mode {
            Mode::Unset => {
                let ask = {
                    let mut state = this.state.lock().unwrap();
                    let first = !std::mem::replace(&mut state.asked, true);
                    if first && !state.window_ready {
                        state.question_waiting = true;
                    }
                    first && state.window_ready
                };
                if ask {
                    this.choose(true);
                }
            }
            Mode::Local => this.want(true),
            Mode::Online => this.want(false),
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
                std::thread::sleep(QUESTION_DELAY);
                this.choose(true)
            });
        }
    }

    /// The menu's «Fonti…» (and the first start): the lawyer's answer goes to the server, which keeps it and says it
    /// back; only then does the process start or stop.
    pub fn choose(&self, first: bool) {
        if let Some(line) = self.host.ask(first).and_then(mode_line) {
            self.send(line);
        }
    }

    fn want(self: &Arc<Self>, wanted: bool) {
        let mut state = self.state.lock().unwrap();
        state.wanted = wanted;
        if wanted && state.run.is_none() {
            state.restarts = 0;
            drop(state);
            self.spawn();
        } else if !wanted {
            let run = state.run.take();
            drop(state);
            if let Some(run) = run {
                self.send(STOPPED_LINE);
                stop_run(&run);
            }
        }
    }

    /// Stops the process for good (the shell is quitting).
    pub fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.wanted = false;
        if let Some(run) = state.run.take() {
            stop_run(&run);
        }
    }

    fn spawn(self: &Arc<Self>) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(secret) = self.host.secret() else {
            return self.host.log("no random secret for the scrapers' process: not started");
        };
        let mut child = match command(&self.paths).spawn() {
            Ok(child) => child,
            Err(error) => return self.host.log(&format!("the scrapers' process did not start: {:?}", error.kind())),
        };
        let mut stdin = child.stdin.take().expect("piped stdin");
        if stdin.write_all(secret_line(&secret).as_bytes()).and_then(|()| stdin.flush()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return self.host.log("the scrapers' process closed its stdin at start");
        }
        let run = Run { stdin: Arc::new(Mutex::new(Some(stdin))), stopping: Arc::new(AtomicBool::new(false)) };
        let stdin = Arc::clone(&run.stdin);
        let stopping = Arc::clone(&run.stopping);
        {
            let mut state = self.state.lock().unwrap();
            if !state.wanted {
                drop(state);
                stop_run(&run);
                return;
            }
            state.run = Some(run);
        }
        let stderr = child.stderr.take().expect("piped stderr");
        let log = self.paths.logs.join("scrapers-stderr.log");
        std::thread::spawn(move || {
            let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(log) else { return };
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = writeln!(file, "{line}");
            }
        });
        let stdout = child.stdout.take().expect("piped stdout");
        let (ready, port) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(port) = parse_ready(&line) {
                    let _ = ready.send(port);
                }
            }
        });
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            match port.recv_timeout(READY_TIMEOUT) {
                Ok(port) if this.generation.load(Ordering::SeqCst) == generation && !stopping.load(Ordering::SeqCst) => {
                    this.send(&handoff_line(port, &secret));
                    this.host.log("the scrapers' process is ready");
                }
                Ok(_) => {}
                Err(_) => {
                    this.host.log("the scrapers' process gave no READY line in time");
                    stopping.store(true, Ordering::SeqCst);
                    let _ = stdin.lock().unwrap().take();
                }
            }
            // Its life: until it exits, or until it is asked to stop (its stdin closed), then killed past the grace.
            let mut asked_at: Option<Instant> = None;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {}
                    Err(_) => break,
                }
                if stopping.load(Ordering::SeqCst) {
                    let since = *asked_at.get_or_insert_with(Instant::now);
                    if since.elapsed() > STOP_GRACE {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if stopping.load(Ordering::SeqCst) {
                return;
            }
            // Gone on its own: the server forgets the port at once, then a new start with a new secret.
            this.send(STOPPED_LINE);
            let again = {
                let mut state = this.state.lock().unwrap();
                state.run = None;
                state.restarts += 1;
                (state.wanted && state.restarts <= MAX_RESTARTS).then_some(state.restarts)
            };
            match again {
                Some(attempt) => {
                    this.host.log(&format!("the scrapers' process stopped: start {attempt} of {MAX_RESTARTS}"));
                    std::thread::sleep(Duration::from_secs(2u64.pow(attempt)));
                    if this.state.lock().unwrap().wanted && this.generation.load(Ordering::SeqCst) == generation {
                        this.spawn();
                    }
                }
                None => this.host.log("the scrapers' process stopped and is not started again in this launch"),
            }
        });
    }
}

fn stop_run(run: &Run) {
    run.stopping.store(true, Ordering::SeqCst);
    let _ = run.stdin.lock().unwrap().take();
}

fn command(paths: &Paths) -> Command {
    let mut command = Command::new(&paths.python);
    command
        .arg("-I")
        .arg(&paths.script)
        .arg("--data-dir")
        .arg(&paths.data)
        .arg("--log-dir")
        .arg(&paths.logs)
        .arg("--cache-max-mb")
        .arg(CACHE_MAX_MB.to_string())
        .env_clear()
        .envs(KEPT_VARIABLES.iter().filter_map(|name| std::env::var_os(name).map(|value| (*name, value))))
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

/// The question's words (G-764): what each mode sends where. `online` says whether this build can reach LexCraft online.
pub fn question(online: bool) -> String {
    let hosted = if online {
        "• Con LexCraft online (abbonamento): le chiedono i server dell’associazione, e i testi arrivano più in fretta. Le parole cercate e le norme lette passano da LexCraft; serve l’accesso con il tuo account."
    } else {
        "• Con LexCraft online (abbonamento): le chiederanno i server dell’associazione, più in fretta. Non è ancora disponibile in questa versione."
    };
    format!(
        "LexCraft legge norme e sentenze dalle fonti pubbliche (Normattiva, EUR-Lex, le corti). Dove vuoi che le legga?\n\n\
         • Sul computer: le chiede questo computer, direttamente alle fonti e dal tuo indirizzo. Escono solo le richieste alle fonti pubbliche, senza account; la prima lettura di un testo è più lenta.\n\n\
         {hosted}\n\n\
         I dati delle pratiche non lasciano mai il computer. Puoi cambiare scelta in Impostazioni → Fonti…"
    )
}
pub const QUESTION_TITLE: &str = "Dove leggere le fonti";
/// The buttons, in the dialog's order. Return presses the first: the computer, the choice that sends nothing but the
/// sources' requests. Escape and the window's close button answer the third, which chooses nothing. Online is only
/// ever a click.
pub const BUTTONS: [&str; 3] = ["Sul computer", "Con LexCraft online", "Più tardi"];

/// The answer of the dialog's button `label`: only the exact labels count; anything else (closed, Esc) is no choice.
pub fn answer(label: &str) -> Option<Mode> {
    match label {
        l if l == BUTTONS[0] => Some(Mode::Local),
        l if l == BUTTONS[1] => Some(Mode::Online),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_mode_line_only() {
        assert_eq!(parse_mode("LEXCRAFT_SOURCES_MODE mode=unset"), Some(Mode::Unset));
        assert_eq!(parse_mode("LEXCRAFT_SOURCES_MODE mode=local\r"), Some(Mode::Local));
        assert_eq!(parse_mode("LEXCRAFT_SOURCES_MODE mode=online"), Some(Mode::Online));
        assert_eq!(parse_mode("LEXCRAFT_SOURCES_MODE mode=elsewhere"), None);
        assert_eq!(parse_mode("LEXCRAFT_READY port=47310 ready_ms=1"), None);
        assert_eq!(mode_line(Mode::Local), Some("sources-mode=local"));
        assert_eq!(mode_line(Mode::Online), Some("sources-mode=online"));
        assert_eq!(mode_line(Mode::Unset), None);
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
    fn only_the_exact_buttons_choose() {
        assert_eq!(answer("Sul computer"), Some(Mode::Local));
        assert_eq!(answer("Con LexCraft online"), Some(Mode::Online));
        assert_eq!(answer("Più tardi"), None);
        assert_eq!(answer("Cancel"), None);
        assert_eq!(answer(""), None);
    }

    #[test]
    fn the_question_says_what_goes_where() {
        let text = question(false);
        assert!(text.contains("Escono solo le richieste alle fonti pubbliche"));
        assert!(text.contains("I dati delle pratiche non lasciano mai il computer"));
        assert!(text.contains("Non è ancora disponibile"));
        assert!(question(true).contains("Le parole cercate e le norme lette passano da LexCraft"));
    }

    #[test]
    fn the_process_gets_no_environment_of_the_shell() {
        std::env::set_var("LEXCRAFT_TEST_SECRET_VAR", "nope");
        let paths = Paths { python: "py".into(), script: "s.py".into(), data: ".".into(), logs: ".".into() };
        let built = command(&paths);
        let names: Vec<String> = built.get_envs().filter_map(|(name, value)| value.map(|_| name.to_string_lossy().into_owned())).collect();
        assert!(names.iter().all(|name| KEPT_VARIABLES.contains(&name.as_str())), "{names:?}");
        let args: Vec<String> = built.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(args[0], "-I");
        assert!(!args.iter().any(|arg| arg.contains("secret")));
    }
}
