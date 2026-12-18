//! «Cancella i dati di questo computer» (T201; lexcraft-core's spec `2026-12-17-desktop-wipe-local-data-design`).
//!
//! The page asks the local server, which checks the request, writes `wipe-manifest.json` in the data folder when the
//! practices' folder goes too, and writes one line, `LEXCRAFT_WIPE folders=<0|1>`. The shell then reads the manifest,
//! stops the server and deletes, in this order, stopping at the first step that fails, so that a failure never leaves a
//! mixed state:
//!
//! 1. **data**: the data folder (the database, the practices' and Work's files, the backups, the sources, the MCP
//!    tokens), the config folder and the logs. Each is first renamed beside itself (`<name>.cancellazione-<time>`, one
//!    atomic step: from then on the app never reads it), then removed; a folder left by a deletion is removed again at
//!    the next start (`sweep_leftovers`). An entry the running window holds open (WebView2's `EBWebView` on Windows)
//!    stays where it is: the folder's other entries are moved aside instead;
//! 2. **keys**: the saved access to LexCraft online and the database key, from the keychain;
//! 3. **folder**, only when asked: in the practices' folder, only what the manifest lists, the files LexCraft wrote and
//!    the folders of its copies, never through a link; then the folders left empty, and the root if it is empty too.
//!
//! Then the window's storage is cleared and the app starts again, as at its first launch. The lawyer is told what was
//! deleted and what remained, when anything did.

use std::path::{Component, Path, PathBuf};

const PREFIX: &str = "LEXCRAFT_WIPE ";
/// The suffix of a folder renamed for deletion.
const LEFTOVER: &str = ".cancellazione-";
/// The manifest's name in the data folder (lexcraft-core's `WIPE_MANIFEST_FILE`).
pub const MANIFEST_FILE: &str = "wipe-manifest.json";
/// At most so many paths in a manifest, each at most so many bytes.
const MAX_PATHS: usize = 1_000_000;
const MAX_PATH: usize = 4096;

/// What the server asked: «Cancella anche le cartelle delle pratiche» or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub folders: bool,
}

/// The request of `LEXCRAFT_WIPE folders=<0|1>`, or None for any other line.
pub fn parse_line(line: &str) -> Option<Request> {
    match line.strip_suffix('\r').unwrap_or(line).strip_prefix(PREFIX)? {
        "folders=0" => Some(Request { folders: false }),
        "folders=1" => Some(Request { folders: true }),
        _ => None,
    }
}

/// What may be removed from the practices' folder: paths relative to its root, each made of plain names.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Files LexCraft wrote.
    pub files: Vec<PathBuf>,
    /// Folders of its own, removed whole.
    pub dirs: Vec<PathBuf>,
    /// Folders the layout makes (a practice's carries its title): removed when empty, with the empty folders inside.
    pub empty: Vec<PathBuf>,
}

/// The manifest the server wrote in the data folder. An error for anything that is not exactly its shape: a path with a
/// separator of its own, `.`, `..`, a drive, a control character, or more than `MAX_PATHS` of them.
pub fn read_manifest(data: &Path) -> Result<Manifest, String> {
    let text = std::fs::read_to_string(data.join(MANIFEST_FILE)).map_err(|e| format!("the manifest: {e}"))?;
    parse_manifest(&text)
}

fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("the manifest: {e}"))?;
    if value["version"] != 1 {
        return Err("the manifest: not version 1".into());
    }
    let list = |key: &str| -> Result<Vec<PathBuf>, String> {
        let items = value[key].as_array().ok_or_else(|| format!("the manifest: no {key}"))?;
        if items.len() > MAX_PATHS {
            return Err(format!("the manifest: too many {key}"));
        }
        items.iter().map(|item| item.as_str().and_then(plain_relative).ok_or_else(|| format!("the manifest: an odd path in {key}"))).collect()
    };
    Ok(Manifest { files: list("files")?, dirs: list("dirs")?, empty: list("empty")? })
}

/// A name of one file or folder: no separator, not `.` or `..`, no control character; on Windows also nothing a drive or
/// a device could read (`:` and the characters Windows refuses in a name, which are valid names on macOS).
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.chars().any(|c| c.is_control() || c == '/' || c == '\\' || (cfg!(windows) && matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')))
}

/// A relative path of plain names joined by `/`.
fn plain_relative(path: &str) -> Option<PathBuf> {
    if path.len() > MAX_PATH {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().all(|part| plain_name(part)).then(|| parts.iter().collect())
}

/// A development build that would reach the installed app's data or keys: a data folder of its own
/// (`LEXCRAFT_DATA_DIR`) with the real keychain service, or a keychain service of its own (`LEXCRAFT_KEY_SERVICE`) with the
/// real data folder. Such a run deletes nothing; a release build reads neither variable.
pub fn trial_reaches_real_things(debug: bool, dev_run: bool, service: &str) -> bool {
    debug && dev_run != (service != crate::key::SERVICE)
}

/// One folder deleted whole, with what it holds in the lawyer's words and the entries left in place.
#[derive(Clone)]
pub struct Place {
    pub what: &'static str,
    pub folder: PathBuf,
    /// Entries the running window holds open (WebView2's `EBWebView`): left where they are.
    pub spare: Vec<&'static str>,
}

/// Where this computer's data is, as the app that runs uses it.
pub struct Places {
    pub folders: Vec<Place>,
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

const FOLDERS: &str = "le cartelle delle pratiche scritte da LexCraft";

/// The three steps, in order, stopping at the first that fails. `manifest`: what goes from the practices' folder, read
/// before anything is deleted (it is in the data folder). `stamp` names the renamed folders.
pub fn run(places: &Places, request: Request, manifest: Option<&Manifest>, keys: &[Key], stamp: u64) -> Report {
    let mut report = Report::default();
    let folder_asked = request.folders && places.practices.is_some();
    // 1. The data.
    for (index, place) in places.folders.iter().enumerate() {
        if let Err(why) = remove_folder(&place.folder, &place.spare, stamp) {
            eprintln!("[lexcraft] wipe: {}: {why}", place.what);
            report.failed = true;
            report.remained.extend(places.folders[index..].iter().map(|place| place.what.to_owned()));
            report.remained.extend(keys.iter().map(|key| key.what.to_owned()));
            if folder_asked {
                report.remained.push(FOLDERS.to_owned());
            }
            return report;
        }
        report.deleted.push(place.what.to_owned());
    }
    // 2. The keys.
    for (index, key) in keys.iter().enumerate() {
        match key.entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => report.deleted.push(key.what.to_owned()),
            Err(why) => {
                eprintln!("[lexcraft] wipe: {}: {why}", key.what);
                report.failed = true;
                report.remained.extend(keys[index..].iter().map(|key| key.what.to_owned()));
                if folder_asked {
                    report.remained.push(FOLDERS.to_owned());
                }
                return report;
            }
        }
    }
    // 3. The practices' folders, only when asked, only what the manifest lists.
    if let (true, Some(root)) = (request.folders, &places.practices) {
        let Some(manifest) = manifest else {
            report.failed = true;
            report.remained.push(FOLDERS.to_owned());
            return report;
        };
        match remove_listed(root, manifest) {
            Ok(Left { entries, failed }) => {
                report.deleted.push(FOLDERS.to_owned());
                if failed > 0 {
                    report.failed = true;
                    report.remained.push(format!("{failed} file o cartelle di LexCraft in {} che non si sono potuti togliere (forse aperti in un altro programma)", root.display()));
                }
                if entries > 0 {
                    report.remained.push(format!(
                        "{entries} elementi nella cartella {}: i file che vi hai aggiunto tu, quelli che c'erano prima di LexCraft o che non si sono potuti togliere",
                        root.display()
                    ));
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

/// A folder renamed beside itself, then removed; with entries to spare, its other entries moved aside into a new folder
/// beside it, then that removed. A folder that is not there is already deleted.
pub(crate) fn remove_folder(folder: &Path, spare: &[&str], stamp: u64) -> Result<(), String> {
    if std::fs::symlink_metadata(folder).is_err() {
        return Ok(());
    }
    let name = folder.file_name().ok_or("no name")?.to_string_lossy();
    let aside = folder.with_file_name(format!("{name}{LEFTOVER}{stamp}"));
    if spare.is_empty() {
        std::fs::rename(folder, &aside).map_err(|e| format!("renaming: {e}"))?;
    } else {
        std::fs::create_dir(&aside).map_err(|e| format!("making the folder aside: {e}"))?;
        for entry in std::fs::read_dir(folder).map_err(|e| format!("listing: {e}"))? {
            let entry = entry.map_err(|e| format!("listing: {e}"))?;
            if spare.iter().any(|kept| entry.file_name() == *kept) {
                continue;
            }
            std::fs::rename(entry.path(), aside.join(entry.file_name())).map_err(|e| format!("moving aside: {e}"))?;
        }
    }
    std::fs::remove_dir_all(&aside).map_err(|e| format!("removing (again at the next start): {e}"))
}

/// Whether every folder on the way from `root` to `relative`'s last part is a real folder, never a link.
fn no_link_on_the_way(root: &Path, relative: &Path) -> bool {
    let mut at = root.to_path_buf();
    let parts: Vec<Component> = relative.components().collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    true
}

/// What stayed in the practices' folder.
#[derive(Debug, PartialEq, Eq)]
struct Left {
    /// Entries the root still holds.
    entries: usize,
    /// Listed files and folders that could not be removed (open elsewhere, refused).
    failed: usize,
}

/// Removes from `root` the files and folders the manifest lists, then its `empty` folders and the empty folders inside
/// them, deepest first, then the root if empty. A file that cannot be removed is counted, and the others still go.
fn remove_listed(root: &Path, manifest: &Manifest) -> Result<Left, String> {
    let mut failed = 0;
    let mut parents = std::collections::BTreeSet::new();
    for relative in manifest.files.iter().chain(&manifest.dirs).chain(&manifest.empty) {
        let mut parent = relative.parent();
        while let Some(dir) = parent.filter(|dir| dir.components().next().is_some()) {
            parents.insert(dir.to_path_buf());
            parent = dir.parent();
        }
    }
    for relative in &manifest.files {
        if !no_link_on_the_way(root, relative) {
            continue;
        }
        let path = root.join(relative);
        let removed = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => Ok(()), // not a file LexCraft wrote
            Ok(_) => remove_link_or_file(&path),
            Err(_) => Ok(()),
        };
        if let Err(why) = removed {
            eprintln!("[lexcraft] wipe: a file of the practices' folder: {why}");
            failed += 1;
        }
    }
    for relative in &manifest.dirs {
        if !no_link_on_the_way(root, relative) {
            continue;
        }
        let path = root.join(relative);
        let removed = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => remove_link_or_file(&path),
            Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
            _ => Ok(()),
        };
        if let Err(why) = removed {
            eprintln!("[lexcraft] wipe: a folder of the practices' folder: {why}");
            failed += 1;
        }
    }
    let mut empty: Vec<&PathBuf> = manifest.empty.iter().collect();
    empty.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for relative in empty {
        if no_link_on_the_way(root, relative) {
            prune_empty(&root.join(relative));
        }
    }
    let mut parents: Vec<PathBuf> = parents.into_iter().collect();
    parents.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for relative in parents {
        let path = root.join(&relative);
        let real_dir = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink());
        if real_dir && no_link_on_the_way(root, &relative) {
            let _ = std::fs::remove_dir(path); // only when empty
        }
    }
    let entries = match std::fs::read_dir(root) {
        Ok(listing) => listing.count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Left { entries: 0, failed }),
        Err(error) => return Err(error.to_string()),
    };
    if entries == 0 {
        std::fs::remove_dir(root).map_err(|e| e.to_string())?;
    }
    Ok(Left { entries, failed })
}

/// Removes `dir` if it is a real folder (never a link) holding only empty folders, deepest first. Whether it went.
fn prune_empty(dir: &Path) -> bool {
    if !std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink()) {
        return false;
    }
    let Ok(listing) = std::fs::read_dir(dir) else { return false };
    let mut all_gone = true;
    for entry in listing.flatten() {
        if !prune_empty(&entry.path()) {
            all_gone = false;
        }
    }
    all_gone && std::fs::remove_dir(dir).is_ok()
}

fn remove_link_or_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        // A link to a folder is a folder entry on Windows: removed as one, its target untouched.
        Err(error) if cfg!(windows) => std::fs::remove_dir(path).inspect_err(|_| eprintln!("[lexcraft] wipe: removing a file: {error}")),
        other => other,
    }
}

/// At start: the folders a wipe renamed or made aside and could not remove, beside each of `folders`, removed now.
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

/// What the lawyer reads after a deletion that did not complete, or that left something: None when all went.
pub fn message(report: &Report) -> Option<String> {
    if !report.failed && report.remained.is_empty() {
        return None;
    }
    let mut text = if report.failed {
        String::from("LexCraft non è riuscito a cancellare tutti i dati di questo computer.")
    } else {
        String::from("I dati di LexCraft su questo computer sono stati cancellati.")
    };
    if report.failed && !report.deleted.is_empty() {
        text.push_str(&format!("\n\nCancellati: {}.", report.deleted.join("; ")));
    }
    if !report.remained.is_empty() {
        text.push_str(&format!("\n\nRimasti: {}.", report.remained.join("; ")));
    }
    text.push_str(if report.failed {
        "\n\nLexCraft ora riparte. Puoi riprovare da Impostazioni → Dati e privacy."
    } else {
        "\n\nLexCraft ora riparte come al primo avvio."
    });
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::api::CredentialStoreApi;
    use std::fs;

    const FOLDERS_ON: Request = Request { folders: true };
    const FOLDERS_OFF: Request = Request { folders: false };

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lexcraft-wipe-{name}-{}", crate::key::launch_secret().unwrap()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn manifest(files: &[&str], dirs: &[&str]) -> Manifest {
        manifest_with(files, dirs, &[])
    }

    fn manifest_with(files: &[&str], dirs: &[&str], empty: &[&str]) -> Manifest {
        parse_manifest(&serde_json::json!({ "version": 1, "files": files, "dirs": dirs, "empty": empty }).to_string()).unwrap()
    }

    #[test]
    fn reads_the_servers_line_strictly() {
        assert_eq!(parse_line("LEXCRAFT_WIPE folders=1"), Some(FOLDERS_ON));
        assert_eq!(parse_line("LEXCRAFT_WIPE folders=0\r"), Some(FOLDERS_OFF));
        for odd in ["LEXCRAFT_WIPE folders=2", "LEXCRAFT_WIPE folders=1 more", "LEXCRAFT_WIPE  folders=1", "LEXCRAFT_WIPEX folders=1", "LEXCRAFT_OPEN_WEB path=/"] {
            assert_eq!(parse_line(odd), None, "{odd}");
        }
    }

    #[test]
    fn reads_the_manifest_strictly() {
        let read = manifest(&["Pratiche/P-001 [PROVA]/P-001.md", "README.md"], &["_lexcraft/fonti-modificate"]);
        assert_eq!(read.files, [PathBuf::from("Pratiche").join("P-001 [PROVA]").join("P-001.md"), PathBuf::from("README.md")]);
        // A name valid on macOS (a question mark, a colon) is read there; Windows never makes one.
        assert_eq!(parse_manifest(r#"{"version":1,"files":["Pratiche/Perché? Rossi: c. Bianchi/P-1.md"],"dirs":[],"empty":[]}"#).is_ok(), !cfg!(windows));
        assert_eq!(parse_manifest(r#"{"version":1,"files":["C:/x"],"dirs":[],"empty":[]}"#).is_ok(), !cfg!(windows));
        for odd in [
            r#"{"version":2,"files":[],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":[],"dirs":[]}"#,
            r#"{"version":1,"files":["../fuori"],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":["a/../../b"],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":["/etc/passwd"],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":["a//b"],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":["a\\b"],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":["."],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":[""],"dirs":[],"empty":[]}"#,
            r#"{"version":1,"files":[1],"dirs":[],"empty":[]}"#,
            "non json",
        ] {
            assert!(parse_manifest(odd).is_err(), "{odd}");
        }
    }

    #[test]
    fn a_trial_with_the_real_keychain_service_deletes_nothing() {
        // A data folder of its own with the real keys, or keys of its own with the real data: refused.
        assert!(trial_reaches_real_things(true, true, "it.lexcraft.app"));
        assert!(trial_reaches_real_things(true, false, "it.lexcraft.app.test-x"));
        // Both its own, or both the real ones (an ordinary development launch of the app): allowed.
        assert!(!trial_reaches_real_things(true, true, "it.lexcraft.app.test-x"));
        assert!(!trial_reaches_real_things(true, false, "it.lexcraft.app"));
        // A release build reads neither variable.
        assert!(!trial_reaches_real_things(false, true, "it.lexcraft.app"));
    }

    /// A [PROVA] profile: a data folder, a config folder, logs, and a practices' folder that already held the lawyer's
    /// own archive (a `Pratiche/` and a `README.md` of theirs) when LexCraft was given it.
    struct Profile {
        base: PathBuf,
        places: Places,
        manifest: Manifest,
    }

    fn profile(name: &str) -> Profile {
        let base = temp(name);
        let (data, config, logs, practices) = (base.join("data"), base.join("config"), base.join("logs"), base.join("Documenti"));
        write(&data.join("lexcraft.db"), "[PROVA]");
        write(&data.join("pratica-files").join("p1").join("atto.pdf"), "[PROVA]");
        write(&config.join("practice-folder.json"), "{}");
        write(&logs.join("server.log"), "[PROVA]");
        // LexCraft's.
        write(&practices.join("Pratiche").join("P-001 [PROVA]").join("P-001.md"), "[PROVA]");
        write(&practices.join("Pratiche").join("P-001 [PROVA]").join("Eventi").join("E-0001.md"), "[PROVA]");
        // The folders the layout makes, empty: a practice's carries its title.
        for sub in ["Compiti", "Note", "Fonti"] {
            fs::create_dir_all(practices.join("Pratiche").join("P-002 Rossi [PROVA]").join(sub)).unwrap();
        }
        fs::create_dir_all(practices.join("Note ancorate")).unwrap();
        fs::create_dir_all(practices.join("_lexcraft").join("schema")).unwrap();
        write(&practices.join("_lexcraft").join("conflitti.md"), "[PROVA]");
        write(&practices.join("_lexcraft").join("fonti-modificate").join("copia.md"), "[PROVA]");
        write(&practices.join("README.md"), "guida di LexCraft");
        // The lawyer's own: an archive that was there, a file added to a practice, their README set aside.
        write(&practices.join("Pratiche").join("Archivio 2019").join("Bianchi.docx"), "[PROVA] dell'avvocato");
        write(&practices.join("Pratiche").join("P-001 [PROVA]").join("mio appunto.txt"), "[PROVA] dell'avvocato");
        write(&practices.join("_lexcraft").join("preesistenti").join("README.md"), "il mio README di prima");
        let manifest = manifest_with(
            &["Pratiche/P-001 [PROVA]/P-001.md", "Pratiche/P-001 [PROVA]/Eventi/E-0001.md", "_lexcraft/conflitti.md", "README.md"],
            &["_lexcraft/rimossi", "_lexcraft/fonti-modificate", "_lexcraft/versioni-sostituite"],
            &["_lexcraft", "_lexcraft/schema", "Scadenzario", "Pratiche", "Note ancorate", "Pratiche/P-001 [PROVA]", "Pratiche/P-001 [PROVA]/Compiti", "Pratiche/P-002 Rossi [PROVA]", "Pratiche/P-002 Rossi [PROVA]/Compiti"],
        );
        let places = Places {
            folders: vec![
                Place { what: "l'archivio delle pratiche", folder: data, spare: vec![] },
                Place { what: "le impostazioni", folder: config, spare: vec![] },
                Place { what: "i registri", folder: logs, spare: vec![] },
            ],
            practices: Some(practices),
        };
        Profile { base, places, manifest }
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
        let Profile { base, places, manifest } = profile("no-folders");
        let keys = keys("test-wipe-a");
        let report = run(&places, FOLDERS_OFF, Some(&manifest), &keys, 7);
        assert!(!report.failed, "{report:?}");
        for place in &places.folders {
            assert!(!place.folder.exists(), "{}", place.folder.display());
        }
        for key in &keys {
            assert!(matches!(key.entry.get_password(), Err(keyring_core::Error::NoEntry)));
        }
        assert!(places.practices.as_ref().unwrap().join("Pratiche").join("P-001 [PROVA]").join("P-001.md").exists());
        assert_eq!(report.remained, Vec::<String>::new());
        assert_eq!(message(&report), None);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn with_the_box_removes_only_what_lexcraft_wrote_and_keeps_the_lawyers_own_archive() {
        let Profile { base, places, manifest } = profile("folders");
        let keys = keys("test-wipe-b");
        let report = run(&places, FOLDERS_ON, Some(&manifest), &keys, 7);
        assert!(!report.failed, "{report:?}");
        let root = places.practices.as_ref().unwrap();
        for gone in ["Pratiche/P-001 [PROVA]/P-001.md", "Pratiche/P-001 [PROVA]/Eventi", "Pratiche/P-002 Rossi [PROVA]", "Note ancorate", "_lexcraft/schema", "_lexcraft/conflitti.md", "_lexcraft/fonti-modificate", "README.md"] {
            assert!(fs::symlink_metadata(root.join(gone)).is_err(), "{gone}");
        }
        assert_eq!(fs::read_to_string(root.join("Pratiche").join("Archivio 2019").join("Bianchi.docx")).unwrap(), "[PROVA] dell'avvocato");
        assert!(root.join("Pratiche").join("P-001 [PROVA]").join("mio appunto.txt").exists());
        assert_eq!(fs::read_to_string(root.join("_lexcraft").join("preesistenti").join("README.md")).unwrap(), "il mio README di prima");
        assert_eq!(report.remained.len(), 1, "{report:?}");
        assert!(report.remained[0].starts_with("2 elementi"), "{report:?}");
        assert!(message(&report).unwrap().starts_with("I dati di LexCraft su questo computer sono stati cancellati."));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn removes_the_root_when_nothing_else_is_left() {
        let base = temp("root");
        let root = base.join("Pratiche LexCraft");
        write(&root.join("Pratiche").join("P-001").join("P-001.md"), "[PROVA]");
        write(&root.join("AGENTS.md"), "[PROVA]");
        let places = Places { folders: vec![], practices: Some(root.clone()) };
        let report = run(&places, FOLDERS_ON, Some(&manifest(&["Pratiche/P-001/P-001.md", "AGENTS.md"], &[])), &[], 7);
        assert!(!report.failed && report.remained.is_empty(), "{report:?}");
        assert!(!root.exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn without_the_manifest_the_folder_is_left_and_said() {
        let Profile { base, places, .. } = profile("no-manifest");
        let report = run(&places, FOLDERS_ON, None, &[], 7);
        assert!(report.failed);
        assert_eq!(report.remained, [FOLDERS]);
        assert!(places.practices.as_ref().unwrap().join("README.md").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn never_goes_through_a_link_and_removes_a_listed_link_as_a_link() {
        let base = temp("link");
        let root = base.join("root");
        let outside = base.join("fuori");
        write(&outside.join("P-001.md"), "[PROVA] da non toccare");
        write(&outside.join("copia.md"), "[PROVA] da non toccare");
        fs::create_dir_all(root.join("_lexcraft")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Pratiche")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("_lexcraft").join("fonti-modificate")).unwrap();
        std::os::unix::fs::symlink(outside.join("P-001.md"), root.join("README.md")).unwrap();
        let places = Places { folders: vec![], practices: Some(root.clone()) };
        let listed = manifest(&["Pratiche/P-001.md", "README.md"], &["_lexcraft/fonti-modificate"]);
        let report = run(&places, FOLDERS_ON, Some(&listed), &[], 7);
        assert!(!report.failed, "{report:?}");
        assert!(outside.join("P-001.md").exists() && outside.join("copia.md").exists());
        assert!(fs::symlink_metadata(root.join("README.md")).is_err(), "a listed link goes, as a link");
        assert!(fs::symlink_metadata(root.join("_lexcraft").join("fonti-modificate")).is_err(), "a listed folder that is a link goes, as a link");
        assert!(fs::symlink_metadata(root.join("Pratiche")).is_ok(), "a link on the way is never followed nor removed");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn spares_an_entry_the_window_holds_and_moves_the_rest_aside() {
        let base = temp("spare");
        let data = base.join("it.lexcraft.app");
        write(&data.join("lexcraft.db"), "[PROVA]");
        write(&data.join("work-files").join("v1"), "[PROVA]");
        write(&data.join("EBWebView").join("Local Storage").join("x"), "finestra");
        let places = Places { folders: vec![Place { what: "l'archivio", folder: data.clone(), spare: vec!["EBWebView"] }], practices: None };
        let report = run(&places, FOLDERS_OFF, None, &[], 9);
        assert!(!report.failed, "{report:?}");
        assert!(!data.join("lexcraft.db").exists() && !data.join("work-files").exists());
        assert!(data.join("EBWebView").join("Local Storage").join("x").exists());
        assert!(!base.join("it.lexcraft.app.cancellazione-9").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_renamed_stops_everything_after_it_and_says_what_remained() {
        use std::os::unix::fs::PermissionsExt;
        let Profile { base, mut places, manifest } = profile("fail-rename");
        // The config folder moved into a folder that cannot be written: the rename fails.
        let holder = base.join("bloccata");
        fs::create_dir_all(&holder).unwrap();
        let config = holder.join("config");
        fs::rename(&places.folders[1].folder, &config).unwrap();
        places.folders[1].folder = config.clone();
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o555)).unwrap();
        let keys = keys("test-wipe-d");
        let report = run(&places, FOLDERS_ON, Some(&manifest), &keys, 7);
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(report.failed);
        assert_eq!(report.deleted, ["l'archivio delle pratiche"]);
        assert_eq!(report.remained, ["le impostazioni", "i registri", "l'accesso a LexCraft online salvato", "la chiave nel portachiavi", FOLDERS]);
        for key in &keys {
            assert_eq!(key.entry.get_password().unwrap(), "[PROVA]");
        }
        assert!(places.practices.as_ref().unwrap().join("README.md").exists());
        assert!(config.join("practice-folder.json").exists());
        assert!(message(&report).unwrap().contains("Rimasti: le impostazioni; i registri;"));
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_is_counted_and_the_others_still_go() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp("stuck");
        let root = base.join("root");
        write(&root.join("Pratiche").join("P-001").join("P-001.md"), "[PROVA]");
        write(&root.join("Pratiche").join("P-002").join("P-002.md"), "[PROVA]");
        let stuck = root.join("Pratiche").join("P-001");
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        let places = Places { folders: vec![], practices: Some(root.clone()) };
        let report = run(&places, FOLDERS_ON, Some(&manifest(&["Pratiche/P-001/P-001.md", "Pratiche/P-002/P-002.md"], &[])), &[], 7);
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(report.failed);
        assert!(report.remained[0].starts_with("1 file o cartelle di LexCraft"), "{report:?}");
        assert!(stuck.join("P-001.md").exists());
        assert!(!root.join("Pratiche").join("P-002").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_key_that_cannot_be_deleted_stops_before_the_folder() {
        let Profile { base, places, manifest } = profile("fail-key");
        let store = keyring_core::mock::Store::new().unwrap();
        let entry = store.build("test-wipe-e", "database-key", None).unwrap();
        entry.set_password("[PROVA]").unwrap();
        let mock = entry.as_any().downcast_ref::<keyring_core::mock::Cred>().unwrap();
        mock.set_error(keyring_core::Error::PlatformFailure("[PROVA] portachiavi bloccato".into()));
        let keys = vec![Key { what: "la chiave nel portachiavi", entry }];
        let report = run(&places, FOLDERS_ON, Some(&manifest), &keys, 7);
        assert!(report.failed);
        assert_eq!(report.remained, ["la chiave nel portachiavi", FOLDERS]);
        assert!(places.practices.as_ref().unwrap().join("README.md").exists());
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
        let Profile { base, places, manifest } = profile("system");
        let report = run(&places, FOLDERS_OFF, Some(&manifest), &keys, 7);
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
