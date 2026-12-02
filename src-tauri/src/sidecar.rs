//! The local server (lexcraft-core's `src/local/main.ts`), started and stopped by the shell (lexcraft-core's spec §6;
//! docs/plans/m2-shell.md, Part 2).
//!
//! It is spawned from Rust with `std::process`, not through the shell plugin:
//! - the page gets no permission to spawn anything;
//! - the shell holds the server's stdin, whose end is the server's signal to stop;
//! - on Windows no job object ties the server's life to the shell's (spec §10.3): the stdin contract does.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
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
}

/// A running server, stopped when dropped.
pub struct Server {
    pub port: u16,
    child: Child,
    stdin: Option<ChildStdin>,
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

/// Starts the server and waits for its READY line. Its notices (`LEXCRAFT_NOTIFY`) go to `on_notice`.
pub fn start(
    paths: &Paths,
    key: &str,
    launch: &str,
    on_notice: impl Fn(crate::notify::Notice) + Send + 'static,
) -> Result<Server, StartError> {
    std::fs::create_dir_all(&paths.data)?;
    if let Some(dir) = paths.log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut command = Command::new(&paths.node);
    command
        .arg(&paths.main)
        .env("LEXCRAFT_DATA_DIR", &paths.data)
        .env("LEXCRAFT_WEB_DIR", &paths.web)
        .env("LEXCRAFT_PORT", PREFERRED_PORT.to_string())
        .envs(paths.folder.iter().map(|folder| ("LEXCRAFT_FOLDER_DIR", folder.as_os_str())))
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
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    stdin.write_all(launch_line(key, launch).as_bytes())?;
    stdin.flush()?;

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
            Ok(port) => return Ok(Server { port, child, stdin: Some(stdin) }),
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
    /// Closes the server's stdin, its signal to stop, and waits up to 3 s; past that, kills it. Its exit code.
    pub fn stop(mut self) -> Option<i32> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Option<i32> {
        drop(self.stdin.take());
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
        if self.stdin.is_some() {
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

    #[test]
    fn the_launch_line_is_one_line() {
        assert_eq!(launch_line("ab", "cd"), "key=ab launch=cd\n");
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
        };
        let key = crate::key::new_key().unwrap();

        let first = start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| ()).expect("READY");
        assert!(first.port >= PREFERRED_PORT);
        // A second process on the same folder is refused, with the server's own words.
        match start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| ()) {
            Err(StartError::Exited { stderr, .. }) => assert!(stderr.contains("another LexCraft process"), "{stderr}"),
            Err(other) => panic!("unexpected: {other:?}"),
            Ok(_) => panic!("a second server started on the same folder"),
        }
        // Closing stdin stops it within the grace period, by itself (exit code 0, not a kill).
        let t0 = Instant::now();
        assert_eq!(first.stop(), Some(0));
        assert!(t0.elapsed() < STOP_GRACE);
        // The folder opens again, with the same key.
        let again = start(&paths, &key, &crate::key::launch_secret().unwrap(), |_| ()).expect("READY again");
        drop(again);
        let _ = std::fs::remove_dir_all(&work);
    }
}
