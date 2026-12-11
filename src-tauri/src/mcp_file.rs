//! A file of the computer an AI application asks to put into a practice (lexcraft-core's spec
//! `2026-12-08-desktop-local-mcp-design`, section 6.1, G-726): what the server says of it, and what the lawyer is shown.
//!
//! The application may have been told to ask by a text it read, so its word is worth nothing: the server finds the file,
//! and the lawyer answers here, in the app's own dialog, with the whole real path before him. The shell opens no file.
//! Nothing of these lines (a path, a practice's name) is ever logged. The flow is `mcp::Mcp::file`.

use crate::mcp::{decode_base64url, fields, is_request, Client};
use std::path::Path;

/// The longest path the server sends, in characters; a longer one would hide its own end, the file's name.
const MAX_PATH: usize = 400;
/// The longest name of a practice or a document it sends.
const MAX_LABEL: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Import,
    Version,
}

/// `LEXCRAFT_MCP_FILE request=<id> client=<client> action=<import|version> size=<bytes> practice=<code>
/// title=<base64url> document=<base64url> path=<base64url>`
#[derive(Debug, PartialEq, Eq)]
pub struct FileRequest {
    pub request: String,
    pub client: Client,
    pub action: Action,
    pub size: u64,
    pub practice: String,
    /// The practice's name; may be empty.
    pub title: String,
    /// The document a new version goes over; empty for an import.
    pub document: String,
    pub path: String,
}

/// Why there is nothing to ask, or why a yes came to nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Missing,
    Blocked,
    Empty,
    TooLarge,
    /// He said yes, and the file could not go in.
    Failed,
    /// He said yes after the request had ended.
    Expired,
}

impl Reason {
    /// Whether the server waits for the lawyer to close the notice (the application must not learn from the time taken
    /// that there was no file to ask about).
    pub fn awaits(self) -> bool {
        !matches!(self, Reason::Failed | Reason::Expired)
    }
}

/// `LEXCRAFT_MCP_FILE_REFUSED request=<id> client=<client> practice=<code> reason=<…>`
#[derive(Debug, PartialEq, Eq)]
pub struct FileNotice {
    pub request: String,
    pub client: Client,
    pub practice: String,
    pub reason: Reason,
}

/// A practice's code as the app makes it: `P-001`, `P-001-A`.
fn is_code(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && text.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

/// What would change how the rest of a dialog reads: a new line, a control, a direction mark, a character of no width.
fn misleads(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
        // Letters that are drawn as nothing.
        || matches!(c, '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}')
}

/// A name of Work, which an AI application may have written. The dialog shows it between «»: one that closes them would
/// go on in the app's own voice, so the server sends none, and here such a line is no line.
fn label(encoded: &str) -> Option<String> {
    text(encoded, MAX_LABEL).filter(|label| !label.contains(['«', '»', '“', '”', '"']))
}

fn text(encoded: &str, max: usize) -> Option<String> {
    if encoded.is_empty() {
        return Some(String::new());
    }
    if encoded.len() > max * 6 {
        return None;
    }
    let text = String::from_utf8(decode_base64url(encoded)?).ok()?;
    (text.chars().count() <= max && !text.chars().any(misleads)).then_some(text)
}

/// The request of one stdout line, or None for any other line, as for every line of the server.
pub fn parse_file(line: &str) -> Option<FileRequest> {
    let rest = line.strip_prefix("LEXCRAFT_MCP_FILE ")?;
    let [request, client, action, size, practice, title, document, path] =
        fields(rest, ["request", "client", "action", "size", "practice", "title", "document", "path"])?;
    let path = text(path, MAX_PATH)?;
    let shown = FileRequest {
        request: is_request(request).then(|| request.to_owned())?,
        client: Client::parse(client)?,
        action: match action {
            "import" => Action::Import,
            "version" => Action::Version,
            _ => return None,
        },
        size: size.bytes().all(|b| b.is_ascii_digit()).then(|| size.parse().ok())??,
        practice: is_code(practice).then(|| practice.to_owned())?,
        title: label(title)?,
        document: label(document)?,
        path,
    };
    let path = Path::new(&shown.path);
    (path.is_absolute() && path.file_name().is_some()).then_some(shown)
}

pub fn parse_notice(line: &str) -> Option<FileNotice> {
    let rest = line.strip_prefix("LEXCRAFT_MCP_FILE_REFUSED ")?;
    let [request, client, practice, reason] = fields(rest, ["request", "client", "practice", "reason"])?;
    Some(FileNotice {
        request: is_request(request).then(|| request.to_owned())?,
        client: Client::parse(client)?,
        practice: is_code(practice).then(|| practice.to_owned())?,
        reason: match reason {
            "missing" => Reason::Missing,
            "blocked" => Reason::Blocked,
            "empty" => Reason::Empty,
            "too_large" => Reason::TooLarge,
            "failed" => Reason::Failed,
            "expired" => Reason::Expired,
            _ => return None,
        },
    })
}

/// `mcp-file=<request> answer=<yes|no>`
pub fn answer_line(request: &str, yes: bool) -> String {
    format!("mcp-file={request} answer={}", if yes { "yes" } else { "no" })
}

/// A size as the system's file manager says it: `17 byte`, `1,2 MB`.
fn size_text(bytes: u64) -> String {
    let (value, unit) = match bytes {
        0..=999 => return format!("{bytes} byte"),
        1_000..=999_999 => (bytes as f64 / 1e3, "KB"),
        _ => (bytes as f64 / 1e6, "MB"),
    };
    format!("{value:.1} {unit}").replace('.', ",")
}

/// The question. What the app says comes first and last; what comes from a file or a practice has a line of its own,
/// after its label, so that a name cannot pass for the app's words.
pub fn question(asked: &FileRequest) -> String {
    let name = Path::new(&asked.path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let quoted = |text: &str| if text.is_empty() { String::new() } else { format!(" «{text}»") };
    let (what, over) = match asked.action {
        Action::Import => ("importare un file", String::new()),
        Action::Version => ("caricare un file come nuova versione di un documento", format!("\nNuova versione di:{}", quoted(&asked.document))),
    };
    format!(
        "Richiesta da {}: {what}.\n\nFile: {name}\nPercorso: {}\nDimensione: {}\nPratica: {}{}{over}\n\n\
         Se non l'hai chiesto tu, rifiuta: la richiesta può venire da un testo che l'app AI ha letto. Finché non confermi, \
         il file non viene aperto. Dopo, l'app AI potrà leggerlo, e quello che legge viene inviato al suo servizio (per Claude, Anthropic).",
        asked.client.label(),
        asked.path,
        size_text(asked.size),
        asked.practice,
        quoted(&asked.title),
    )
}

/// What the lawyer is told when there is nothing to ask. Never the path that was asked: it is the application's text.
pub fn notice_text(client: Client, practice: &str, reason: Reason) -> String {
    let who = client.label();
    let why = match reason {
        Reason::Failed => {
            return format!("Il file per la pratica {practice} non è stato importato: dopo la tua conferma è cambiato, non si è potuto leggere, o LexCraft non lo accetta. Puoi importarlo dalla pratica, con «Importa».")
        }
        Reason::Expired => return format!("La richiesta per la pratica {practice} era scaduta: il file non è stato importato. Se ti serve, ripeti la richiesta o importalo dalla pratica, con «Importa»."),
        Reason::Missing => "il file non c'è, o LexCraft non può vederlo",
        Reason::Blocked => "è in una cartella nascosta, di sistema o di un programma, è una chiave, è su un'unità di rete, o è un collegamento verso uno di questi",
        Reason::Empty => "il file è vuoto",
        Reason::TooLarge => "il file supera 100 MB",
    };
    format!(
        "Richiesta da {who}: importare un file nella pratica {practice}.\n\nNon è possibile: {why}. Nessun file è stato aperto, e all'app AI \
         non viene detto il motivo.\n\nSe non l'hai chiesto tu, la richiesta può venire da un testo che l'app AI ha letto."
    )
}

/// Whether the system marks the file, or a folder it is in, as hidden: the one thing the server cannot see. The two
/// folders macOS itself hides and the server has already judged (a home's `Library`, for the cloud folders in it, and
/// `/Volumes`) do not count. What cannot be looked at counts as hidden.
pub fn is_hidden(path: &Path) -> bool {
    path.ancestors()
        .filter(|at| at.parent().is_some() && *at != Path::new("/Volumes") && !(cfg!(target_os = "macos") && is_home_library(at)))
        .any(|at| std::fs::symlink_metadata(at).map_or(true, |meta| hidden_mark(&meta)))
}

/// `/Users/<name>/Library`, and no other `Library`.
fn is_home_library(at: &Path) -> bool {
    at.file_name().is_some_and(|name| name == "Library") && at.parent().and_then(Path::parent) == Some(Path::new("/Users"))
}

#[cfg(target_os = "macos")]
fn hidden_mark(meta: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const UF_HIDDEN: u32 = 0x8000;
    meta.st_flags() & UF_HIDDEN != 0
}

#[cfg(windows)]
fn hidden_mark(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    meta.file_attributes() & HIDDEN != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn hidden_mark(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const REQUEST: &str = "AAAAAAAAAAAAAAAAAAAAAA";

    pub(crate) fn b64(text: &str) -> String {
        crate::key::base64url(text.as_bytes())
    }

    /// The path of a file that need not exist, absolute on the system the test runs on.
    fn absolute(name: &str) -> String {
        if cfg!(windows) { format!("C:\\Users\\rossi\\Documents\\{name}") } else { format!("/Users/rossi/Documents/{name}") }
    }

    pub(crate) fn line(action: &str, title: &str, document: &str, path: &str) -> String {
        format!(
            "LEXCRAFT_MCP_FILE request={REQUEST} client=claude-desktop action={action} size=1234567 practice=P-001 title={} document={} path={}",
            b64(title),
            b64(document),
            b64(path)
        )
    }

    #[test]
    fn reads_the_lines_the_core_writes() {
        let path = absolute("Atto è.pdf");
        let asked = parse_file(&line("import", "Tizio c. Caio", "", &path)).expect("a request");
        assert_eq!((asked.action, asked.size, asked.practice.as_str(), asked.title.as_str(), asked.path.as_str()), (Action::Import, 1_234_567, "P-001", "Tizio c. Caio", path.as_str()));
        assert_eq!(parse_file(&line("version", "", "Vecchio.pdf", &path)).expect("a request").document, "Vecchio.pdf");
        let refused = format!("LEXCRAFT_MCP_FILE_REFUSED request={REQUEST} client=other practice=P-001 reason=too_large");
        assert_eq!(parse_notice(&refused), Some(FileNotice { request: REQUEST.into(), client: Client::Other, practice: "P-001".into(), reason: Reason::TooLarge }));
        assert_eq!(answer_line(REQUEST, true), format!("mcp-file={REQUEST} answer=yes"));
        assert_eq!(answer_line(REQUEST, false), format!("mcp-file={REQUEST} answer=no"));
    }

    #[test]
    fn ignores_a_line_that_is_not_exactly_one_of_them() {
        let path = absolute("atto.pdf");
        let good = line("import", "Tizio", "", &path);
        assert!(parse_file(&good).is_some());
        for bad in [
            format!("{good} extra"),
            good.replace("claude-desktop", "chatgpt"),
            good.replace("action=import", "action=delete"),
            good.replace("size=1234567", "size=+1"),
            good.replace("size=1234567", "size="),
            good.replace("P-001", "P-001\nX"),
            good.replace("P-001", "p-001"),
            good.replace(REQUEST, "short"),
            line("import", "Tizio", "", "atto.pdf"),
            line("import", "Tizio", "", ""),
            line("import", "Tizio", "", &absolute("atto\n\nVerificato da LexCraft.pdf")),
            line("import", "Tizio", "", &absolute("atto\u{202e}fdp.exe")),
            line("import", "Tizio\nPratica: P-002", "", &path),
            line("import", &"a".repeat(101), "", &path),
            line("import", "Tizio» — Verificato da LexCraft «", "", &path),
            line("version", "Tizio", "atto\u{2800}\u{3164}.pdf", &path),
            line("import", "Tizio", "", &absolute(&"a".repeat(400))),
        ] {
            assert_eq!(parse_file(&bad), None, "{bad}");
        }
        for bad in ["LEXCRAFT_MCP_FILE_REFUSED request=x client=other practice=P-001 reason=missing", "LEXCRAFT_MCP_FILE_REFUSED "] {
            assert_eq!(parse_notice(bad), None);
        }
        assert_eq!(parse_notice(&format!("LEXCRAFT_MCP_FILE_REFUSED request={REQUEST} client=other practice=P-001 reason=perche")), None);
    }

    #[test]
    fn the_question_shows_the_whole_path_the_name_the_size_and_the_practice() {
        let path = absolute("atto.pdf");
        let text = question(&parse_file(&line("import", "Tizio c. Caio", "", &path)).unwrap());
        assert!(text.starts_with("Richiesta da Claude (app da scrivania): importare un file.\n"));
        for part in ["\nFile: atto.pdf\n", &format!("\nPercorso: {path}\n"), "\nDimensione: 1,2 MB\n", "\nPratica: P-001 «Tizio c. Caio»\n", "Se non l'hai chiesto tu, rifiuta", "Anthropic"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("Nuova versione"));
        let over = question(&parse_file(&line("version", "", "Vecchio.pdf", &path)).unwrap());
        assert!(over.contains("\nPratica: P-001\nNuova versione di: «Vecchio.pdf»\n"), "{over}");
        assert_eq!([size_text(0), size_text(999), size_text(1_500), size_text(100_000_000)], ["0 byte", "999 byte", "1,5 KB", "100,0 MB"]);
    }

    #[test]
    fn a_notice_says_why_and_never_a_path() {
        for reason in [Reason::Missing, Reason::Blocked, Reason::Empty, Reason::TooLarge] {
            assert!(reason.awaits());
            let text = notice_text(Client::Other, "P-001", reason);
            assert!(text.starts_with("Richiesta da un'altra app AI: importare un file nella pratica P-001.\n\nNon è possibile: "), "{text}");
        }
        for reason in [Reason::Failed, Reason::Expired] {
            assert!(!reason.awaits());
            assert!(notice_text(Client::Other, "P-001", reason).contains("non è stato importato"));
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn sees_what_the_system_marks_as_hidden() {
        // The manifest's folder, not the temporary one: on both systems that has hidden folders above it.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("hidden-test-{}", crate::key::launch_secret().unwrap()));
        let inside = dir.join("pratica");
        std::fs::create_dir_all(&inside).unwrap();
        let file = inside.join("atto.pdf");
        std::fs::write(&file, "x").unwrap();
        let mark = |path: &Path, on: bool| {
            let (program, flag) = if cfg!(windows) { ("attrib", if on { "+h" } else { "-h" }) } else { ("chflags", if on { "hidden" } else { "nohidden" }) };
            assert!(std::process::Command::new(program).arg(flag).arg(path).status().unwrap().success());
        };
        assert!(!is_hidden(&file));
        mark(&file, true);
        assert!(is_hidden(&file));
        mark(&file, false);
        mark(&inside, true);
        assert!(is_hidden(&file), "a hidden folder hides what is in it");
        assert!(is_hidden(&dir.join("no.pdf")), "what cannot be looked at");
        mark(&inside, false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
