//! «Cancella i dati di questo computer» (T201; lexcraft-core's spec `2026-12-17-desktop-wipe-local-data-design`).
//!
//! The page asks the local server, which checks the request and writes one line,
//! `LEXCRAFT_WIPE folders=<0|1> entries=<names> keep=<paths>`. The shell then stops the server and deletes, in this order,
//! stopping at the first step that fails, so that a failure never leaves a mixed state:
//!
//! 1. **data**: the data folder (the database, the practices' and Work's files, the backups, the sources, the MCP tokens),
//!    the config folder and the logs. Each is first renamed beside itself (`<name>.cancellazione-<time>`, one atomic
//!    step: from then on the app never reads it), then removed; a renamed folder that could not be removed is removed
//!    again at the next start (`sweep_leftovers`);
//! 2. **keys**: the saved access to LexCraft online and the database key, from the keychain;
//! 3. **folder**, only when asked: at the practices' folder's root, only the entries the server named, except the `keep`
//!    paths (the lawyer's own files the writer set aside). The root itself only if it is then empty.
//!
//! Then the window's storage is cleared and the app starts again, as at its first launch. On a failure the lawyer is told
//! what was deleted and what remained.

use std::path::{Component, Path, PathBuf};

const PREFIX: &str = "LEXCRAFT_WIPE ";
/// The suffix of a folder renamed for deletion.
const LEFTOVER: &str = ".cancellazione-";
/// At most so many names in a list, each at most so many bytes.
const MAX_ITEMS: usize = 32;
const MAX_ITEM: usize = 255;

/// What the server asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// «Cancella anche le cartelle delle pratiche».
    pub folders: bool,
    /// Names at the practices' folder's root.
    pub entries: Vec<String>,
    /// Paths below the entries that stay, relative to the root.
    pub keep: Vec<PathBuf>,
}

/// The request of `LEXCRAFT_WIPE folders=<0|1> entries=<names> keep=<paths>`, or None for any other line, or one that
/// names anything but plain names (`entries`) and plain relative paths (`keep`).
pub fn parse_line(line: &str) -> Option<Request> {
    let rest = line.strip_suffix('\r').unwrap_or(line).strip_prefix(PREFIX)?;
    let mut fields = rest.split(' ');
    let folders = match fields.next()? {
        "folders=0" => false,
        "folders=1" => true,
        _ => return None,
    };
    let entries = decode_list(fields.next()?.strip_prefix("entries=")?)?;
    let keep = decode_list(fields.next()?.strip_prefix("keep=")?)?;
    if fields.next().is_some() || !entries.iter().all(|name| plain_name(name)) {
        return None;
    }
    let keep = keep.iter().map(|path| plain_relative(path)).collect::<Option<Vec<_>>>()?;
    Some(Request { folders, entries, keep })
}

fn decode_list(text: &str) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let items = text.split(',').map(percent_decode).collect::<Option<Vec<_>>>()?;
    (items.len() <= MAX_ITEMS && items.iter().all(|item| !item.is_empty() && item.len() <= MAX_ITEM)).then_some(items)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            byte if byte.is_ascii_graphic() && byte != b',' => {
                out.push(byte);
                i += 1;
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

/// A name of one file or folder: no separator, not `.` or `..`, no control character, nothing a drive could read.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
}

/// A relative path of plain names joined by `/`.
fn plain_relative(path: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().all(|part| plain_name(part)).then(|| parts.iter().collect())
}

/// Where this computer's data is, as the app that runs uses it.
pub struct Places {
    /// The folders deleted whole, with what they hold in the lawyer's words.
    pub folders: Vec<(&'static str, PathBuf)>,
    /// The practices' folder, if one is configured.
    pub practices: Option<PathBuf>,
}

/// One item of the keychain, with what it holds in the lawyer's words.
pub struct Key {
    pub what: &'static str,
    pub entry: keyring_core::Entry,
}

/// What happened, in the lawyer's words.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub deleted: Vec<String>,
    pub remained: Vec<String>,
    /// A step failed: the steps after it did not run.
    pub failed: bool,
}

/// The three steps, in order, stopping at the first that fails. `stamp` names the renamed folders.
pub fn run(places: &Places, request: &Request, keys: &[Key], stamp: u64) -> Report {
    let mut report = Report::default();
    // 1. The data.
    for (index, (what, folder)) in places.folders.iter().enumerate() {
        if let Err(why) = remove_folder(folder, stamp) {
            eprintln!("[lexcraft] wipe: {what}: {why}");
            report.failed = true;
            report.remained.extend(places.folders[index..].iter().map(|(what, _)| (*what).to_owned()));
            report.remained.extend(keys.iter().map(|key| key.what.to_owned()));
            if request.folders && places.practices.is_some() {
                report.remained.push("le cartelle delle pratiche".to_owned());
            }
            return report;
        }
        report.deleted.push((*what).to_owned());
    }
    // 2. The keys.
    for (index, key) in keys.iter().enumerate() {
        match key.entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => report.deleted.push(key.what.to_owned()),
            Err(why) => {
                eprintln!("[lexcraft] wipe: {}: {why}", key.what);
                report.failed = true;
                report.remained.extend(keys[index..].iter().map(|key| key.what.to_owned()));
                if request.folders && places.practices.is_some() {
                    report.remained.push("le cartelle delle pratiche".to_owned());
                }
                return report;
            }
        }
    }
    // 3. The practices' folders, only when asked.
    if let (true, Some(root)) = (request.folders, &places.practices) {
        match remove_entries(root, &request.entries, &request.keep) {
            Ok(Left { kept, others }) => {
                report.deleted.push("le cartelle delle pratiche".to_owned());
                if kept {
                    report.remained.push(format!("i tuoi file che erano nella cartella prima di LexCraft ({})", root.join("_lexcraft").join("preesistenti").display()));
                }
                if others > 0 {
                    report.remained.push(format!("{others} altri elementi nella cartella {}, che non erano di LexCraft", root.display()));
                }
            }
            Err(why) => {
                eprintln!("[lexcraft] wipe: the practices' folder: {why}");
                report.failed = true;
                report.remained.push(format!("una parte delle cartelle delle pratiche, in {}", root.display()));
            }
        }
    }
    report
}

/// A folder renamed beside itself, then removed. A folder that is not there is already deleted.
fn remove_folder(folder: &Path, stamp: u64) -> Result<(), String> {
    if std::fs::symlink_metadata(folder).is_err() {
        return Ok(());
    }
    let name = folder.file_name().ok_or("no name")?.to_string_lossy();
    let aside = folder.with_file_name(format!("{name}{LEFTOVER}{stamp}"));
    std::fs::rename(folder, &aside).map_err(|e| format!("renaming: {e}"))?;
    std::fs::remove_dir_all(&aside).map_err(|e| format!("removing (again at the next start): {e}"))
}

/// What stayed in the practices' folder.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    /// A `keep` path was there and stayed.
    kept: bool,
    /// Entries at the root that were not LexCraft's.
    others: usize,
}

fn remove_entries(root: &Path, entries: &[String], keep: &[PathBuf]) -> Result<Left, String> {
    let mut kept = false;
    for name in entries {
        let path = root.join(name);
        let kept_inside: Vec<&Path> = keep.iter().filter_map(|k| k.strip_prefix(name).ok()).filter(|rest| rest.components().next().is_some()).collect();
        kept |= remove_except(&path, &kept_inside).map_err(|e| format!("{name}: {e}"))?;
    }
    let others = match std::fs::read_dir(root) {
        Ok(listing) => listing.count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Left { kept, others: 0 }),
        Err(error) => return Err(error.to_string()),
    };
    if others == 0 {
        std::fs::remove_dir(root).map_err(|e| e.to_string())?;
    }
    let others = if kept { others.saturating_sub(1) } else { others };
    Ok(Left { kept, others })
}

/// Removes `path`, except the paths below it in `keep` (relative to it) and the folders that lead to them. A link is
/// removed as a link, never followed. Whether anything was kept.
fn remove_except(path: &Path, keep: &[&Path]) -> std::io::Result<bool> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if keep.iter().any(|k| k.as_os_str().is_empty()) {
        return Ok(true);
    }
    if !meta.is_dir() {
        remove_link_or_file(path)?;
        return Ok(false);
    }
    if keep.is_empty() {
        std::fs::remove_dir_all(path)?;
        return Ok(false);
    }
    let mut kept = false;
    for child in std::fs::read_dir(path)? {
        let child = child?;
        let name = child.file_name();
        let below: Vec<&Path> = keep
            .iter()
            .filter_map(|k| {
                let mut parts = k.components();
                match parts.next() {
                    Some(Component::Normal(first)) if first == name.as_os_str() => Some(parts.as_path()),
                    _ => None,
                }
            })
            .collect();
        kept |= remove_except(&child.path(), &below)?;
    }
    if !kept {
        std::fs::remove_dir(path)?;
    }
    Ok(kept)
}

fn remove_link_or_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        // A link to a folder is a folder entry on Windows: removed as one, its target untouched.
        Err(_) if cfg!(windows) => std::fs::remove_dir(path),
        other => other,
    }
}

/// At start: the folders a wipe renamed and could not remove, beside each of `folders`, removed now.
pub fn sweep_leftovers(folders: &[PathBuf]) {
    for folder in folders {
        let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else { continue };
        let prefix = format!("{}{LEFTOVER}", name.to_string_lossy());
        let Ok(listing) = std::fs::read_dir(parent) else { continue };
        for entry in listing.flatten() {
            let found = entry.file_name().to_string_lossy().into_owned();
            let stamped = found.strip_prefix(&prefix).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()));
            if stamped && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if let Err(why) = std::fs::remove_dir_all(entry.path()) {
                    eprintln!("[lexcraft] wipe: a folder left by a deletion is still there: {why}");
                }
            }
        }
    }
}

/// What the lawyer reads after a deletion that did not complete.
pub fn message(report: &Report) -> String {
    let mut text = String::from("LexCraft non è riuscito a cancellare tutti i dati di questo computer.");
    if !report.deleted.is_empty() {
        text.push_str(&format!("\n\nCancellati: {}.", report.deleted.join("; ")));
    }
    if !report.remained.is_empty() {
        text.push_str(&format!("\n\nRimasti: {}.", report.remained.join("; ")));
    }
    text.push_str("\n\nLexCraft ora riparte. Puoi riprovare da Impostazioni → Dati e privacy.");
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::api::CredentialStoreApi;
    use std::fs;

    const LINE: &str = "LEXCRAFT_WIPE folders=1 entries=_lexcraft,Pratiche,Note%20ancorate,Scadenzario,AGENTS.md,CLAUDE.md,README.md keep=_lexcraft%2Fpreesistenti";

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lexcraft-wipe-{name}-{}", crate::key::launch_secret().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn reads_the_servers_line_strictly() {
        let request = parse_line(LINE).unwrap();
        assert!(request.folders);
        assert_eq!(request.entries, ["_lexcraft", "Pratiche", "Note ancorate", "Scadenzario", "AGENTS.md", "CLAUDE.md", "README.md"]);
        assert_eq!(request.keep, [PathBuf::from("_lexcraft").join("preesistenti")]);
        assert_eq!(parse_line(&format!("{LINE}\r")), Some(request));
        assert!(!parse_line(&LINE.replace("folders=1", "folders=0")).unwrap().folders);
        assert_eq!(parse_line("LEXCRAFT_WIPE folders=0 entries= keep=").unwrap().entries, Vec::<String>::new());
        for odd in [
            "LEXCRAFT_WIPE folders=2 entries=a keep=",
            "LEXCRAFT_WIPE folders=1 entries=a",
            "LEXCRAFT_WIPE folders=1 entries=a keep= more",
            "LEXCRAFT_WIPE  folders=1 entries=a keep=",
            "LEXCRAFT_WIPE folders=1 entries=.. keep=",
            "LEXCRAFT_WIPE folders=1 entries=. keep=",
            "LEXCRAFT_WIPE folders=1 entries=a%2Fb keep=",
            "LEXCRAFT_WIPE folders=1 entries=a%5Cb keep=",
            "LEXCRAFT_WIPE folders=1 entries=C%3A keep=",
            "LEXCRAFT_WIPE folders=1 entries=a,,b keep=",
            "LEXCRAFT_WIPE folders=1 entries=a%2 keep=",
            "LEXCRAFT_WIPE folders=1 entries=a%00 keep=",
            "LEXCRAFT_WIPE folders=1 entries=a keep=%2Fetc",
            "LEXCRAFT_WIPE folders=1 entries=a keep=a%2F..%2Fb",
            "LEXCRAFT_WIPE folders=1 entries=a keep=a%2F%2Fb",
            "LEXCRAFT_WIPEX folders=1 entries=a keep=",
            "LEXCRAFT_OPEN_WEB path=/",
        ] {
            assert_eq!(parse_line(odd), None, "{odd}");
        }
        let many = (0..=MAX_ITEMS).map(|i| format!("e{i}")).collect::<Vec<_>>().join(",");
        assert_eq!(parse_line(&format!("LEXCRAFT_WIPE folders=1 entries={many} keep=")), None);
    }

    /// A [PROVA] profile: a data folder, a config folder, logs, a practices' folder with the lawyer's own things in it.
    struct Profile {
        base: PathBuf,
        places: Places,
    }

    fn profile(name: &str) -> Profile {
        let base = temp(name);
        let (data, config, logs, practices) = (base.join("data"), base.join("config"), base.join("logs"), base.join("Documenti"));
        write(&data.join("lexcraft.db"), "[PROVA]");
        write(&data.join("pratica-files").join("p1").join("atto.pdf"), "[PROVA]");
        write(&config.join("practice-folder.json"), "{}");
        write(&logs.join("server.log"), "[PROVA]");
        write(&practices.join("Pratiche").join("P-001 [PROVA]").join("P-001.md"), "[PROVA]");
        write(&practices.join("_lexcraft").join("conflitti.md"), "[PROVA]");
        write(&practices.join("_lexcraft").join("preesistenti").join("README.md"), "il mio README di prima");
        write(&practices.join("README.md"), "guida di LexCraft");
        write(&practices.join("Contratti miei").join("bozza.docx"), "[PROVA] non di LexCraft");
        let places = Places {
            folders: vec![("l'archivio delle pratiche e i documenti", data), ("le impostazioni", config), ("i registri", logs)],
            practices: Some(practices),
        };
        Profile { base, places }
    }

    fn keys(service: &str) -> Vec<Key> {
        let store = keyring_core::mock::Store::new().unwrap();
        let make = |account: &str| {
            let entry = store.build(service, account, None).unwrap();
            entry.set_password("[PROVA]").unwrap();
            entry
        };
        vec![
            Key { what: "l'accesso a LexCraft online salvato", entry: make("online-refresh") },
            Key { what: "la chiave nel portachiavi", entry: make("database-key") },
        ]
    }

    #[test]
    fn deletes_the_data_and_the_keys_and_leaves_the_folders_unless_asked() {
        let Profile { base, places } = profile("no-folders");
        let keys = keys("test-wipe-a");
        let request = Request { folders: false, ..parse_line(LINE).unwrap() };
        let report = run(&places, &request, &keys, 7);
        assert!(!report.failed, "{report:?}");
        for (_, folder) in &places.folders {
            assert!(!folder.exists(), "{}", folder.display());
        }
        for key in &keys {
            assert!(matches!(key.entry.get_password(), Err(keyring_core::Error::NoEntry)));
        }
        assert!(places.practices.as_ref().unwrap().join("Pratiche").join("P-001 [PROVA]").join("P-001.md").exists());
        assert_eq!(report.remained, Vec::<String>::new());
        assert_eq!(report.deleted.len(), 5);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn with_the_box_removes_only_lexcrafts_entries_and_keeps_the_lawyers_own_files() {
        let Profile { base, places } = profile("folders");
        let keys = keys("test-wipe-b");
        let report = run(&places, &parse_line(LINE).unwrap(), &keys, 7);
        assert!(!report.failed, "{report:?}");
        let root = places.practices.as_ref().unwrap();
        assert!(!root.join("Pratiche").exists());
        assert!(!root.join("README.md").exists());
        assert!(!root.join("_lexcraft").join("conflitti.md").exists());
        assert_eq!(fs::read_to_string(root.join("_lexcraft").join("preesistenti").join("README.md")).unwrap(), "il mio README di prima");
        assert!(root.join("Contratti miei").join("bozza.docx").exists());
        assert_eq!(report.remained.len(), 2, "{report:?}");
        assert!(report.remained[1].starts_with("1 altri elementi"));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn removes_the_root_when_nothing_else_is_left() {
        let base = temp("root");
        let root = base.join("Pratiche LexCraft");
        write(&root.join("Pratiche").join("P-001").join("P-001.md"), "[PROVA]");
        write(&root.join("AGENTS.md"), "[PROVA]");
        let places = Places { folders: vec![], practices: Some(root.clone()) };
        let report = run(&places, &parse_line(LINE).unwrap(), &[], 7);
        assert!(!report.failed && report.remained.is_empty(), "{report:?}");
        assert!(!root.exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn removes_a_link_as_a_link_and_never_what_it_points_to() {
        let base = temp("link");
        let root = base.join("root");
        let outside = base.join("fuori");
        write(&outside.join("importante.txt"), "[PROVA] da non toccare");
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Pratiche")).unwrap();
        let places = Places { folders: vec![], practices: Some(root.clone()) };
        let report = run(&places, &parse_line(LINE).unwrap(), &[], 7);
        assert!(!report.failed, "{report:?}");
        assert!(fs::symlink_metadata(root.join("Pratiche")).is_err());
        assert!(outside.join("importante.txt").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_renamed_stops_everything_after_it_and_says_what_remained() {
        use std::os::unix::fs::PermissionsExt;
        let Profile { base, places } = profile("fail-rename");
        let config = &places.folders[1].1;
        // The parent of the config folder cannot be written: the rename fails.
        let holder = base.join("bloccata");
        fs::create_dir_all(&holder).unwrap();
        let config_moved = holder.join("config");
        fs::rename(config, &config_moved).unwrap();
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o555)).unwrap();
        let places = Places { folders: vec![places.folders[0].clone(), ("le impostazioni", config_moved.clone()), places.folders[2].clone()], practices: places.practices.clone() };
        let keys = keys("test-wipe-d");
        let report = run(&places, &parse_line(LINE).unwrap(), &keys, 7);
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(report.failed);
        assert_eq!(report.deleted, ["l'archivio delle pratiche e i documenti"]);
        assert_eq!(
            report.remained,
            ["le impostazioni", "i registri", "l'accesso a LexCraft online salvato", "la chiave nel portachiavi", "le cartelle delle pratiche"]
        );
        // Nothing after the data was touched: the keys and the practices' folder are as they were.
        for key in &keys {
            assert_eq!(key.entry.get_password().unwrap(), "[PROVA]");
        }
        assert!(places.practices.as_ref().unwrap().join("Pratiche").exists());
        assert!(config_moved.join("practice-folder.json").exists());
        assert!(message(&report).contains("Rimasti: le impostazioni; i registri;"));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_key_that_cannot_be_deleted_stops_before_the_folder() {
        let Profile { base, places } = profile("fail-key");
        let store = keyring_core::mock::Store::new().unwrap();
        let entry = store.build("test-wipe-e", "database-key", None).unwrap();
        entry.set_password("[PROVA]").unwrap();
        let mock = entry.as_any().downcast_ref::<keyring_core::mock::Cred>().unwrap();
        mock.set_error(keyring_core::Error::PlatformFailure("[PROVA] portachiavi bloccato".into()));
        let keys = vec![Key { what: "la chiave nel portachiavi", entry }];
        let report = run(&places, &parse_line(LINE).unwrap(), &keys, 7);
        assert!(report.failed);
        assert_eq!(report.remained, ["la chiave nel portachiavi", "le cartelle delle pratiche"]);
        assert!(places.practices.as_ref().unwrap().join("Pratiche").exists());
        fs::remove_dir_all(base).unwrap();
    }

    /// The system's own keychain, on a [PROVA] service of its own (never `it.lexcraft.app`), deleted by the wipe.
    /// Run by CI with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_system_keychain_items_of_a_test_service_are_deleted() {
        crate::key::use_system_store().unwrap();
        let service = format!("{}.test-{}", crate::key::SERVICE, crate::key::launch_secret().unwrap());
        let keys: Vec<Key> = [("l'accesso a LexCraft online salvato", crate::online::ACCOUNT), ("la chiave nel portachiavi", crate::key::ACCOUNT)]
            .into_iter()
            .map(|(what, account)| {
                let entry = crate::key::entry(&service, account).unwrap();
                entry.set_password("[PROVA]").unwrap();
                Key { what, entry }
            })
            .collect();
        let Profile { base, places } = profile("system");
        let report = run(&places, &Request { folders: false, ..parse_line(LINE).unwrap() }, &keys, 7);
        assert!(!report.failed, "{report:?}");
        for account in [crate::online::ACCOUNT, crate::key::ACCOUNT] {
            assert!(matches!(crate::key::entry(&service, account).unwrap().get_password(), Err(keyring_core::Error::NoEntry)));
        }
        fs::remove_dir_all(base).unwrap();
        keyring_core::unset_default_store();
    }

    #[test]
    fn sweeps_only_the_folders_a_wipe_renamed() {
        let base = temp("sweep");
        let data = base.join("it.lexcraft.app");
        for name in ["it.lexcraft.app.cancellazione-123", "it.lexcraft.app.cancellazione-", "it.lexcraft.app.cancellazione-12a", "altro.cancellazione-123", "it.lexcraft.app"] {
            fs::create_dir_all(base.join(name)).unwrap();
        }
        sweep_leftovers(std::slice::from_ref(&data));
        assert!(!base.join("it.lexcraft.app.cancellazione-123").exists());
        for name in ["it.lexcraft.app.cancellazione-", "it.lexcraft.app.cancellazione-12a", "altro.cancellazione-123", "it.lexcraft.app"] {
            assert!(base.join(name).exists(), "{name}");
        }
        fs::remove_dir_all(base).unwrap();
    }

}
