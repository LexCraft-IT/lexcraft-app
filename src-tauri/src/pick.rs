//! The file the lawyer chooses for the local server: the Excel export («Save as») and import («Open»), and the archive of
//! «Esporta tutto» and «Importa tutto» (`.zip`, lexcraft-core's `2026-12-17-desktop-export-all-design`). The page never
//! names a path (lexcraft-core's Excel spec §5.8, `apps/server/src/work/excel/pick.ts`): the server asks on stdout, the
//! shell opens the system's dialog and answers with one line on the server's stdin.
//!
//! - the request: `LEXCRAFT_PICK id=<uuid> mode=<save|open> name=<base64 of the proposed file name> ext=<xlsx|zip>`;
//! - the answer: `pick id=<uuid> path=<base64 of the UTF-8 absolute path>` or `pick id=<uuid> cancel`; for an archive
//!   opened for «Importa tutto», ` saved=<base64 of the password>` after the path when the keychain keeps one for a file
//!   of that name (`archive.rs`), so that the import can use it if the lawyer asks.
//!
//! The request is read strictly: any other line is ignored. A path is never logged.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::sidecar::ServerInput;

/// The most characters of a proposed file name, and the most base64 read for one.
const MAX_NAME: usize = 120;
const MAX_BASE64: usize = 644;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// «Save as»: the system's dialog asks before it lets an existing file be replaced.
    Save,
    /// «Open»: a file that exists.
    Open,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ext {
    /// A workbook.
    Xlsx,
    /// The archive of «Esporta tutto».
    Zip,
}

impl Ext {
    pub fn as_str(self) -> &'static str {
        match self {
            Ext::Xlsx => "xlsx",
            Ext::Zip => "zip",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub mode: Mode,
    /// The file name the dialog proposes: a plain name, never a path.
    pub name: String,
    /// The only extension the dialog offers.
    pub ext: Ext,
}

/// The server's request, or None for any other line.
pub fn parse_pick(line: &str) -> Option<Request> {
    let rest = line.strip_suffix('\r').unwrap_or(line).strip_prefix("LEXCRAFT_PICK id=")?;
    let (id, rest) = rest.split_once(" mode=")?;
    let (mode, rest) = rest.split_once(" name=")?;
    let (name, ext) = match (rest.strip_suffix(" ext=xlsx"), rest.strip_suffix(" ext=zip")) {
        (Some(name), _) => (name, Ext::Xlsx),
        (_, Some(name)) => (name, Ext::Zip),
        _ => return None,
    };
    let mode = match mode {
        "save" => Mode::Save,
        "open" => Mode::Open,
        _ => return None,
    };
    if !is_uuid(id) || name.len() > MAX_BASE64 {
        return None;
    }
    let name = String::from_utf8(crate::notify::decode_base64(name)?).ok()?;
    is_file_name(&name, ext).then(|| Request { id: id.to_owned(), mode, name, ext })
}

/// A lower-case UUID, as the server writes it.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// A plain file name with the extension asked, on both systems: no folder, no drive, no control character.
fn is_file_name(name: &str, ext: Ext) -> bool {
    let suffix = format!(".{}", ext.as_str());
    name.len() > suffix.len()
        && name.ends_with(&suffix)
        && name.chars().count() <= MAX_NAME
        && !name.starts_with('.')
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

/// The line that answers a request. No path, or one that is not absolute or not UTF-8 (the server could not read it),
/// is a cancel. The extension is the server's to check: adding it here would name a file the dialog did not ask about.
pub fn answer_line(id: &str, path: Option<&Path>, saved: Option<&str>) -> String {
    match path.filter(|path| path.is_absolute()).and_then(Path::to_str) {
        Some(path) => match saved {
            Some(saved) => format!("pick id={id} path={} saved={}", base64(path.as_bytes()), base64(saved.as_bytes())),
            None => format!("pick id={id} path={}", base64(path.as_bytes())),
        },
        None => format!("pick id={id} cancel"),
    }
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    let mut out = crate::key::base64url(bytes).replace('-', "+").replace('_', "/");
    while out.len() % 4 != 0 {
        out.push('=');
    }
    out
}

/// Asks the lawyer, one dialog at a time, and answers the server.
pub struct Picker {
    input: OnceLock<ServerInput>,
    asking: AtomicBool,
    /// Opens the system's dialog and waits for the choice; None when the lawyer closes it.
    ask: Box<dyn Fn(&Request) -> Option<PathBuf> + Send + Sync>,
    /// The password the keychain keeps for an archive of that file name, asked only for an archive opened (`archive.rs`).
    saved: Box<dyn Fn(&str) -> Option<String> + Send + Sync>,
}

impl Picker {
    pub fn new(ask: impl Fn(&Request) -> Option<PathBuf> + Send + Sync + 'static, saved: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Picker { input: OnceLock::new(), asking: AtomicBool::new(false), ask: Box::new(ask), saved: Box::new(saved) })
    }

    /// The server's stdin, once it is READY: it asks nothing before, since only the page makes it ask.
    pub fn attach(&self, input: ServerInput) {
        let _ = self.input.set(input);
    }

    /// Answers a request off the calling thread (the one that reads the server's stdout). While a dialog is open another
    /// request is cancelled at once: the server asks one at a time, so this happens only when it has stopped waiting
    /// (five minutes) for a dialog the lawyer left open.
    pub fn dispatch(self: &Arc<Self>, request: Request) {
        if self.asking.swap(true, Ordering::SeqCst) {
            return self.answer(&request.id, None, None);
        }
        let picker = Arc::clone(self);
        std::thread::spawn(move || {
            let path = (picker.ask)(&request);
            let saved = match (&path, request.mode, request.ext) {
                (Some(path), Mode::Open, Ext::Zip) => path.file_name().and_then(|name| name.to_str()).and_then(|name| (picker.saved)(name)),
                _ => None,
            };
            // Free before the answer: the server may ask again as soon as it reads it.
            picker.asking.store(false, Ordering::SeqCst);
            picker.answer(&request.id, path.as_deref(), saved.as_deref());
        });
    }

    /// An error means the server has stopped: nobody is waiting.
    fn answer(&self, id: &str, path: Option<&Path>, saved: Option<&str>) {
        if let Some(input) = self.input.get() {
            let _ = input.send_lines(&[&answer_line(id, path, saved)]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    const ID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const OTHER: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

    fn request(id: &str, mode: Mode) -> Request {
        Request { id: id.into(), mode, name: "LexCraft-registro.xlsx".into(), ext: Ext::Xlsx }
    }

    fn archive(id: &str, mode: Mode) -> Request {
        Request { id: id.into(), mode, name: "LexCraft-tutto-2026-12-18.zip".into(), ext: Ext::Zip }
    }

    /// An absolute path on the system the test runs on.
    fn absolute(name: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { format!("C:\\Documenti\\{name}") } else { format!("/Documenti/{name}") })
    }

    #[test]
    fn reads_the_two_requests_the_core_writes() {
        let name = base64(b"LexCraft-registro.xlsx");
        assert_eq!(name, "TGV4Q3JhZnQtcmVnaXN0cm8ueGxzeA==");
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=open name={name} ext=xlsx")), Some(request(ID, Mode::Open)));
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=save name={name} ext=xlsx\r")), Some(request(ID, Mode::Save)));
        let zip = base64(b"LexCraft-tutto-2026-12-18.zip");
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=save name={zip} ext=zip")), Some(archive(ID, Mode::Save)));
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=open name={zip} ext=zip")), Some(archive(ID, Mode::Open)));
        // The core's import, byte for byte (`import.ts`: the name it proposes for the «Open» dialog).
        let open = base64(b"LexCraft-tutto.zip");
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=open name={open} ext=zip")).map(|r| (r.mode, r.ext)), Some((Mode::Open, Ext::Zip)));
        // The name and the extension agree, or the line is not a request.
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=save name={zip} ext=xlsx")), None);
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=save name={name} ext=zip")), None);
        assert_eq!(parse_pick(&format!("LEXCRAFT_PICK id={ID} mode=save name={zip} ext=7z")), None);
    }

    #[test]
    fn ignores_anything_malformed() {
        let name = base64(b"LexCraft-registro.xlsx");
        for line in [
            format!("LEXCRAFT_PICK id={ID} mode=open name={name}"),
            format!("LEXCRAFT_PICK id={ID} mode=open name={name} ext=xlsm"),
            format!("LEXCRAFT_PICK id={ID} mode=open name={name} ext=xlsx extra"),
            format!("LEXCRAFT_PICK id={ID} mode=folder name={name} ext=xlsx"),
            format!("LEXCRAFT_PICK id={} mode=open name={name} ext=xlsx", ID.to_uppercase()),
            format!("LEXCRAFT_PICK id={} mode=open name={name} ext=xlsx", &ID[1..]),
            format!("LEXCRAFT_PICK mode=open id={ID} name={name} ext=xlsx"),
            format!("LEXCRAFT_PICK id={ID} mode=open name= ext=xlsx"),
            format!("LEXCRAFT_PICK id={ID} mode=open name=%% ext=xlsx"),
            format!(" LEXCRAFT_PICK id={ID} mode=open name={name} ext=xlsx"),
        ] {
            assert_eq!(parse_pick(&line), None, "{line}");
        }
        let long = format!("{}.xlsx", "a".repeat(MAX_NAME));
        for name in ["../a.xlsx", "a/b.xlsx", "a\\b.xlsx", "C:a.xlsx", "a\n.xlsx", ".xlsx", ".a.xlsx", "a.xls", long.as_str()] {
            let line = format!("LEXCRAFT_PICK id={ID} mode=save name={} ext=xlsx", base64(name.as_bytes()));
            assert_eq!(parse_pick(&line), None, "{name:?}");
        }
    }

    #[test]
    fn answers_with_the_path_or_a_cancel() {
        let path = absolute("Più pratiche è.xlsx");
        let line = answer_line(ID, Some(&path), None);
        let encoded = line.strip_prefix(&format!("pick id={ID} path=")).expect("a path");
        assert_eq!(crate::notify::decode_base64(encoded).unwrap(), path.to_str().unwrap().as_bytes());
        assert_eq!(answer_line(ID, None, None), format!("pick id={ID} cancel"));
        assert_eq!(answer_line(ID, Some(Path::new("a.xlsx")), None), format!("pick id={ID} cancel"));
        // A cancel never carries a saved password.
        assert_eq!(answer_line(ID, None, Some("frase")), format!("pick id={ID} cancel"));
        let zip = absolute("tutto.zip");
        assert_eq!(answer_line(ID, Some(&zip), Some("àè frase")), format!("pick id={ID} path={} saved={}", base64(zip.to_str().unwrap().as_bytes()), base64("àè frase".as_bytes())));
    }

    #[test]
    fn base64_is_the_standard_alphabet_with_padding() {
        for (bytes, text) in [(&b""[..], ""), (b"f", "Zg=="), (b"fo", "Zm8="), (b"foo", "Zm9v"), (&[0xfb, 0xff, 0xbf], "+/+/")] {
            assert_eq!(base64(bytes), text);
        }
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        /// The lines written, once there are this many.
        fn lines(&self, count: usize) -> Vec<String> {
            for _ in 0..500 {
                let lines: Vec<_> = String::from_utf8(self.0.lock().unwrap().clone()).unwrap().lines().map(str::to_owned).collect();
                if lines.len() >= count {
                    return lines;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("fewer than {count} lines");
        }
    }

    #[test]
    fn asks_one_at_a_time_and_is_free_again_after_the_answer() {
        let (choose, choice) = mpsc::channel::<Option<PathBuf>>();
        let (opened, dialogs) = mpsc::channel::<Mode>();
        let (choice, opened) = (Mutex::new(choice), Mutex::new(opened));
        let picker = Picker::new(
            move |request| {
                opened.lock().unwrap().send(request.mode).unwrap();
                choice.lock().unwrap().recv().unwrap()
            },
            |name| (name == "tutto.zip").then(|| "una frase di prova".to_owned()),
        );
        let sink = Sink::default();
        picker.attach(ServerInput::new(sink.clone()));
        let wait = Duration::from_secs(5);

        picker.dispatch(request(ID, Mode::Open));
        assert_eq!(dialogs.recv_timeout(wait), Ok(Mode::Open));
        // A second one while the dialog is open: cancelled at once, no second dialog.
        picker.dispatch(request(OTHER, Mode::Save));
        assert_eq!(sink.lines(1), [format!("pick id={OTHER} cancel")]);
        let path = absolute("a.xlsx");
        choose.send(Some(path.clone())).unwrap();
        assert_eq!(sink.lines(2)[1], answer_line(ID, Some(&path), None));

        picker.dispatch(request(OTHER, Mode::Save));
        assert_eq!(dialogs.recv_timeout(wait), Ok(Mode::Save));
        choose.send(None).unwrap();
        assert_eq!(sink.lines(3)[2], format!("pick id={OTHER} cancel"));
        assert!(dialogs.try_recv().is_err());

        // An archive opened: the saved password of a file of that name goes with the path; saved, or another, never.
        let zip = absolute("tutto.zip");
        picker.dispatch(archive(ID, Mode::Open));
        assert_eq!(dialogs.recv_timeout(wait), Ok(Mode::Open));
        choose.send(Some(zip.clone())).unwrap();
        assert_eq!(sink.lines(4)[3], answer_line(ID, Some(&zip), Some("una frase di prova")));
        picker.dispatch(archive(OTHER, Mode::Save));
        assert_eq!(dialogs.recv_timeout(wait), Ok(Mode::Save));
        choose.send(Some(zip.clone())).unwrap();
        assert_eq!(sink.lines(5)[4], answer_line(OTHER, Some(&zip), None));
        picker.dispatch(archive(ID, Mode::Open));
        assert_eq!(dialogs.recv_timeout(wait), Ok(Mode::Open));
        let other = absolute("altro.zip");
        choose.send(Some(other.clone())).unwrap();
        assert_eq!(sink.lines(6)[5], answer_line(ID, Some(&other), None));
    }
}
