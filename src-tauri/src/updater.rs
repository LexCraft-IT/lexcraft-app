// Automatic updates (G-673, docs/plans/updater.md). A release build made by the release workflow looks for a new
// version at start and every few hours, downloads it in the background, checks its signature, keeps it in a file and
// tells the lawyer once. Nothing is installed until the lawyer presses «Riavvia ora» or the menu item: an update never
// interrupts work («A», Guglielmo).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{MenuItem, MenuItemKind};
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_updater::{Update, UpdaterExt};

/// The Impostazioni submenu's id (main.rs), where the restart item goes.
pub const SETTINGS_MENU_ID: &str = "settings";
/// The restart item's id.
pub const RESTART_MENU_ID: &str = "update-restart";
/// The first look, once the app has settled.
const FIRST_LOOK: Duration = Duration::from_secs(60);
/// The next looks.
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The folder, in the app's cache, that holds a downloaded update until it is installed.
const FOLDER: &str = "updates";
/// The marker, in the app's config folder (outside FOLDER, which is emptied at start), that tells the next start it
/// follows an update the lawyer asked for: the window opens even if the session was started at login.
const SHOW_MARKER: &str = "show-after-update";
/// The marker of an install that failed, holding its version: the next start says so once, and does not offer the
/// same version again in that session (a failure that repeats would otherwise loop: prompt, click, restart, prompt).
const FAILED_MARKER: &str = "update-failed";
/// The longest wait for latest.json, and for the archive.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Whether this build updates itself: only a release made by the release workflow, which sets `LEXCRAFT_UPDATES=1`.
/// Local builds, pull requests' CI and development runs never look for updates.
pub fn enabled() -> bool {
    matches!(option_env!("LEXCRAFT_UPDATES"), Some("1"))
}

/// An update downloaded, checked and kept on disk, waiting for the lawyer's click.
struct Ready {
    update: Update,
    file: PathBuf,
}

/// The update waiting for the lawyer's click, if any; and the versions already announced, so that each is said once.
#[derive(Default)]
pub struct Pending {
    ready: Mutex<Option<Ready>>,
    announced: Mutex<Option<String>>,
    /// The «Riavvia per aggiornare» items already shown (the app menu's; on Windows the tray's too): their text is
    /// changed for a newer version, never a second item added.
    items: Mutex<Vec<MenuItem<Wry>>>,
}

/// A version as `latest.json` may name it, safe in a file name: digits, dots, and a pre-release of letters, digits,
/// dots and dashes. Anything else is refused before it reaches the disk.
pub fn clean_version(version: &str) -> bool {
    let (core, pre) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|pre| {
            !pre.is_empty() && pre.len() <= 32 && pre.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// The file an update is kept in.
pub fn file_for(folder: &Path, version: &str) -> PathBuf {
    folder.join(format!("update-{version}.bin"))
}

/// What is left in the folder from an earlier run is deleted at start: a download that was installed, or one that was
/// never clicked (the next look downloads it again, and checks it again).
pub fn clear_folder(folder: &Path) {
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether to announce `version`: once per version for the life of the process.
fn first_announcement(announced: &Mutex<Option<String>>, version: &str) -> bool {
    let mut last = announced.lock().unwrap();
    if last.as_deref() == Some(version) {
        return false;
    }
    *last = Some(version.to_string());
    true
}

/// One log line. Never a URL, a signature or a key: the version and the reason only.
fn log(line: &str) {
    eprintln!("[lexcraft] updater: {line}");
}

/// Whether this start follows an update the lawyer asked for; the marker is removed.
pub fn take_show_marker(handle: &AppHandle) -> bool {
    let Ok(dir) = handle.path().app_config_dir() else { return false };
    std::fs::remove_file(dir.join(SHOW_MARKER)).is_ok()
}

fn write_show_marker(handle: &AppHandle) {
    if let Ok(dir) = handle.path().app_config_dir() {
        let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(SHOW_MARKER), b""));
    }
}

/// The version of an install that failed before this start, if any; the marker is removed.
fn take_failed_marker(handle: &AppHandle) -> Option<String> {
    let file = handle.path().app_config_dir().ok()?.join(FAILED_MARKER);
    let version = std::fs::read_to_string(&file).ok();
    let _ = std::fs::remove_file(&file);
    version.map(|v| v.trim().to_string()).filter(|v| clean_version(v))
}

fn write_failed_marker(handle: &AppHandle, version: &str) {
    if let Ok(dir) = handle.path().app_config_dir() {
        let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(FAILED_MARKER), version));
    }
}

/// Starts the looks. `stop_server` stops the local server before the app goes (main.rs).
pub fn start(handle: &AppHandle, stop_server: fn(&AppHandle)) {
    if let Some(version) = take_failed_marker(handle) {
        *handle.state::<Pending>().announced.lock().unwrap() = Some(version.clone());
        let app = handle.clone();
        std::thread::spawn(move || {
            tell(&app, &format!("L'aggiornamento a LexCraft {version} non è riuscito: LexCraft continua con la versione di prima. Puoi riprovare dal menu Impostazioni quando la nuova versione sarà di nuovo pronta."));
        });
    }
    let folder = match handle.path().app_cache_dir() {
        Ok(dir) => dir.join(FOLDER),
        Err(why) => return log(&format!("no cache folder: {why}")),
    };
    clear_folder(&folder);
    let handle = handle.clone();
    // A thread of its own, which sleeps between looks; each look runs on the async runtime.
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_LOOK);
        loop {
            tauri::async_runtime::block_on(look(&handle, &folder, stop_server));
            std::thread::sleep(EVERY);
        }
    });
}

/// One look: a new version is downloaded, checked, kept, announced. A failure is a log line and nothing else.
async fn look(handle: &AppHandle, folder: &Path, stop_server: fn(&AppHandle)) {
    let pending = handle.state::<Pending>();
    if pending.ready.lock().unwrap().is_some() {
        return;
    }
    // The plugin's own hook before the Windows installer exits the process skips RunEvent::Exit, so the server would
    // still hold node.exe: this one stops it first.
    let exit_handle = handle.clone();
    let updater = handle
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .on_before_exit(move || {
            stop_server(&exit_handle);
            exit_handle.cleanup_before_exit();
        })
        .build();
    let mut update = match updater {
        Ok(updater) => match updater.check().await {
            Ok(Some(update)) => update,
            Ok(None) => return,
            Err(why) => return log(&format!("the check failed: {}", short(&why.to_string()))),
        },
        Err(why) => return log(&format!("not configured: {}", short(&why.to_string()))),
    };
    let version = update.version.clone();
    if !clean_version(&version) {
        return log("refused a version that is not of the form X.Y.Z");
    }
    // A stalled download must not hold the only look for ever.
    update.timeout = Some(DOWNLOAD_TIMEOUT);
    // `download` checks the signature, and the version signed for, before it returns the bytes.
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(bytes) => bytes,
        Err(why) => return log(&format!("refused {version}: {}", short(&why.to_string()))),
    };
    let file = file_for(folder, &version);
    if let Err(why) = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, &bytes)) {
        return log(&format!("could not keep {version}: {why}"));
    }
    drop(bytes);
    *pending.ready.lock().unwrap() = Some(Ready { update, file });
    log(&format!("{version} is ready"));
    show_menu_items(handle, &pending, &version);
    if first_announcement(&pending.announced, &version) {
        announce(handle, &version);
    }
}

/// Errors from the network can be long and name the address: the first line, cut.
fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let cut: String = line.chars().take(160).collect();
    // A URL is never written: the reason without it.
    match cut.find("http") {
        Some(at) => format!("{}…", &cut[..at]),
        None => cut,
    }
}

fn announce(handle: &AppHandle, version: &str) {
    let app = handle.clone();
    handle
        .dialog()
        .message(format!(
            "È pronta una nuova versione di LexCraft ({version}). Riavvia per aggiornare: il lavoro salvato resta.\n\nPuoi farlo anche più tardi dal menu Impostazioni."
        ))
        .title("LexCraft")
        .buttons(MessageDialogButtons::OkCancelCustom("Riavvia ora".into(), "Più tardi".into()))
        .show(move |restart| {
            if restart {
                install(&app);
            }
        });
}

/// The menu items: added once (the app menu's Impostazioni; on Windows the tray's menu too), then only renamed.
fn show_menu_items(handle: &AppHandle, pending: &Pending, version: &str) {
    let text = format!("Riavvia per aggiornare a {version}…");
    let mut items = pending.items.lock().unwrap();
    if !items.is_empty() {
        for item in items.iter() {
            let _ = item.set_text(&text);
        }
        return;
    }
    let mut menus: Vec<Box<dyn Fn(&MenuItem<Wry>) -> bool>> = Vec::new();
    if let Some(menu) = handle.menu() {
        if let Some(MenuItemKind::Submenu(settings)) = menu.get(SETTINGS_MENU_ID) {
            menus.push(Box::new(move |item| settings.insert(item, 0).is_ok()));
        }
    }
    if let Some(tray) = crate::tray_menu(handle) {
        menus.push(Box::new(move |item| tray.insert(item, 0).is_ok()));
    }
    for add in menus {
        if let Ok(item) = MenuItem::<Wry>::with_id(handle, RESTART_MENU_ID, &text, true, None::<&str>) {
            if add(&item) {
                items.push(item);
            }
        }
    }
}

fn tell(handle: &AppHandle, message: &str) {
    handle.dialog().message(message).title("LexCraft").blocking_show();
}

/// The lawyer's click, off the main thread. The kept file is read and checked; the server stops; the plugin installs;
/// the app restarts whatever happened, so that a failed install never leaves the app without its server (on Windows a
/// successful install ends the process itself, after the hook in `look`). The next start opens the window.
pub fn install(handle: &AppHandle) {
    let handle = handle.clone();
    std::thread::spawn(move || {
        let Some(ready) = handle.state::<Pending>().ready.lock().unwrap().take() else {
            return tell(&handle, "Nessun aggiornamento è pronto in questo momento: LexCraft lo cercherà di nuovo da sola.");
        };
        let version = ready.update.version.clone();
        let bytes = std::fs::read(&ready.file);
        let _ = std::fs::remove_file(&ready.file);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(why) => {
                log(&format!("the kept {version} is gone: {why}"));
                return tell(&handle, "L'aggiornamento scaricato non c'è più: LexCraft lo scaricherà di nuovo da sola.");
            }
        };
        // Checked before the server stops: a file changed on disk since the download is refused here, and the app
        // goes on as it was. `install` checks the same bytes again.
        if let Err(why) = ready.update.verify(&bytes) {
            log(&format!("refused {version}: {}", short(&why.to_string())));
            return tell(&handle, "L'aggiornamento non è valido e non è stato installato. LexCraft continua con la versione di prima.");
        }
        write_show_marker(&handle);
        crate::stop_server(&handle);
        if let Err(why) = ready.update.install(&bytes) {
            log(&format!("could not install {version}: {}", short(&why.to_string())));
            write_failed_marker(&handle, &version);
        }
        handle.restart();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_three_numbers_with_an_optional_plain_pre_release() {
        for good in ["0.2.0", "1.10.3", "0.2.1-rc.1", "2.0.0-alpha-2"] {
            assert!(clean_version(good), "{good}");
        }
        for bad in ["", "0.2", "0.2.0.1", "v0.2.0", "0.2.0/../../x", "0.2.0-", "0.2.0-a/b", "0.2.0 ", "1234567890.0.0", "0.-1.0", "0.2.0-é"] {
            assert!(!clean_version(bad), "{bad}");
        }
    }

    #[test]
    fn the_kept_file_is_named_by_version_inside_the_folder() {
        let folder = Path::new("/cache/updates");
        assert_eq!(file_for(folder, "0.2.1"), PathBuf::from("/cache/updates/update-0.2.1.bin"));
    }

    #[test]
    fn the_folder_is_emptied_at_start() {
        let dir = std::env::temp_dir().join(format!("lexcraft-updates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(file_for(&dir, "0.2.1"), b"old").unwrap();
        std::fs::write(dir.join("stray"), b"x").unwrap();
        clear_folder(&dir);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        clear_folder(&dir.join("absent"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_version_is_announced_once() {
        let announced = Mutex::new(None);
        assert!(first_announcement(&announced, "0.2.1"));
        assert!(!first_announcement(&announced, "0.2.1"));
        assert!(first_announcement(&announced, "0.2.2"));
    }

    #[test]
    fn the_log_never_holds_an_address() {
        let line = short("error sending request for url (https://github.com/LexCraft-IT/lexcraft-app/releases/latest/download/latest.json)\nmore");
        assert!(!line.contains("http") && !line.contains("github"), "{line}");
        assert!(line.starts_with("error sending request for url ("), "{line}");
    }

    #[test]
    fn a_build_without_the_flag_does_not_update() {
        // The test build is made without LEXCRAFT_UPDATES, as every build but the release workflow's.
        assert!(!enabled());
    }
}
