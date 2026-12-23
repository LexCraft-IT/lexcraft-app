// Automatic updates (G-673, docs/plans/updater.md). A release build made by the release workflow looks for a new
// version at start and every few hours, downloads it in the background, checks its signature, keeps it in a file and
// tells the lawyer once. Nothing is installed until the lawyer presses «Riavvia ora» or the menu item: an update never
// interrupts work («A», Guglielmo). «Cerca aggiornamenti…» (menu, tray, the page's button) asks for a look now, and every
// click is answered; clicks and the timer share one look at a time (`Desk`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tauri::menu::{MenuItem, MenuItemKind};
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Error, Update, Updater, UpdaterExt};

/// The Impostazioni submenu's id (main.rs), where the restart item goes.
pub const SETTINGS_MENU_ID: &str = "settings";
/// The restart item's id.
pub const RESTART_MENU_ID: &str = "update-restart";
/// «Cerca aggiornamenti…», in the app menu and, on Windows, the tray's.
pub const CHECK_MENU_ID: &str = "update-check";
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
struct Kept {
    update: Update,
    file: PathBuf,
}

/// Where the one look, or the one install, stands.
enum Phase<K> {
    Idle,
    /// Reading `latest.json`.
    Looking,
    Downloading(String),
    Ready { version: String, kept: K },
    /// From «Riavvia ora» to the restart, or to the refusal of the kept file.
    Installing,
}

struct State<K> {
    phase: Phase<K>,
    /// The lawyer clicked «Cerca aggiornamenti…» and the running look owes the answer.
    asked: bool,
    /// The last version announced (or whose install failed): the timer does not say it again.
    announced: Option<String>,
}

/// One look at a time, whoever asks: every step is taken under one lock, so a click and the timer never download the
/// same file twice, and no look starts while an update waits or is being installed.
struct Desk<K>(Mutex<State<K>>);

impl<K> Default for Desk<K> {
    fn default() -> Self {
        Self(Mutex::new(State { phase: Phase::Idle, asked: false, announced: None }))
    }
}

/// What whoever asks for a look finds.
enum Begin<'a, K> {
    /// Nobody is looking: the look is the caller's.
    Look(Turn<'a, K>),
    /// Someone is: that look gives the answer.
    Looking,
    Downloading(String),
    Ready(String),
    Installing,
}

/// What «Riavvia ora» finds.
enum Take<K> {
    Kept(K),
    Installing,
    Nothing,
}

impl<K> Desk<K> {
    fn begin(&self, asked: bool) -> Begin<'_, K> {
        let mut state = self.0.lock().unwrap();
        match &state.phase {
            Phase::Idle => {
                state.phase = Phase::Looking;
                state.asked = asked;
                Begin::Look(Turn { desk: self, over: false })
            }
            Phase::Looking => {
                state.asked |= asked;
                Begin::Looking
            }
            Phase::Downloading(version) => {
                let version = version.clone();
                state.asked |= asked;
                Begin::Downloading(version)
            }
            Phase::Ready { version, .. } => Begin::Ready(version.clone()),
            Phase::Installing => Begin::Installing,
        }
    }

    fn take(&self) -> Take<K> {
        let mut state = self.0.lock().unwrap();
        match std::mem::replace(&mut state.phase, Phase::Installing) {
            Phase::Ready { kept, .. } => Take::Kept(kept),
            Phase::Installing => Take::Installing,
            other => {
                state.phase = other;
                Take::Nothing
            }
        }
    }

    /// The kept file was refused before anything was installed: looks may start again.
    fn refused(&self) {
        self.0.lock().unwrap().phase = Phase::Idle;
    }

    fn already_announced(&self, version: String) {
        self.0.lock().unwrap().announced = Some(version);
    }
}

/// The running look. However it ends, a panic included, the next one can start.
struct Turn<'a, K> {
    desk: &'a Desk<K>,
    over: bool,
}

impl<K> Turn<'_, K> {
    /// A new version is there and its download starts: whether the lawyer waits for an answer.
    fn downloading(&self, version: &str) -> bool {
        let mut state = self.desk.0.lock().unwrap();
        state.phase = Phase::Downloading(version.to_owned());
        state.asked
    }

    /// The look ends with nothing to install: whether the lawyer waits for an answer.
    fn end(mut self) -> bool {
        self.over = true;
        let mut state = self.desk.0.lock().unwrap();
        state.phase = Phase::Idle;
        std::mem::take(&mut state.asked)
    }

    /// The update is kept: whether to announce it. Once per version, unless the lawyer asked.
    fn keep(mut self, version: &str, kept: K) -> bool {
        self.over = true;
        let mut state = self.desk.0.lock().unwrap();
        state.phase = Phase::Ready { version: version.to_owned(), kept };
        let first = state.announced.as_deref() != Some(version);
        state.announced = Some(version.to_owned());
        std::mem::take(&mut state.asked) || first
    }
}

impl<K> Drop for Turn<'_, K> {
    fn drop(&mut self) {
        if !self.over {
            if let Ok(mut state) = self.desk.0.lock() {
                state.phase = Phase::Idle;
                state.asked = false;
            }
        }
    }
}

/// The updater's state, managed by the app.
#[derive(Default)]
pub struct Pending {
    desk: Desk<Kept>,
    /// Where updates are kept, set by `start`; None inside when the system gives no cache folder. Not set: the app runs
    /// from where it cannot be replaced, and never looks.
    folder: OnceLock<Option<PathBuf>>,
    /// The prompt is on the screen: another click brings the window forward, never a second prompt.
    offering: AtomicBool,
    /// Held while a dialog of a look is open: the next waits, so its answer is timed from when it is seen.
    screen: Mutex<()>,
    /// The «Riavvia per aggiornare» items already shown (the app menu's; on Windows the tray's too): their text is
    /// changed for a newer version, never a second item added.
    items: Mutex<Vec<MenuItem<Wry>>>,
}

/// What the lawyer sees of a look. The tests' keeps the words instead of opening windows.
trait Voice {
    fn say(&self, words: String);
    /// The version is kept: the menu items, and, when `announce`, the prompt.
    fn ready(&self, version: &str, announce: bool);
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

/// Starts the looks.
pub fn start(handle: &AppHandle) {
    let pending = handle.state::<Pending>();
    if let Some(version) = take_failed_marker(handle) {
        pending.desk.already_announced(version.clone());
        let app = handle.clone();
        std::thread::spawn(move || {
            tell(&app, &format!("L'aggiornamento a LexCraft {version} non è riuscito: LexCraft continua con la versione di prima. Puoi riprovare dal menu Impostazioni quando la nuova versione sarà di nuovo pronta."));
        });
    }
    let folder = match handle.path().app_cache_dir() {
        Ok(dir) => dir.join(FOLDER),
        Err(why) => {
            let _ = pending.folder.set(None);
            return log(&format!("no cache folder: {why}"));
        }
    };
    clear_folder(&folder);
    let _ = pending.folder.set(Some(folder.clone()));
    let handle = handle.clone();
    // A thread of its own, which sleeps between looks; each look runs on the async runtime.
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_LOOK);
        loop {
            // Anything but a look of its own is someone else's: the timer has nothing to say about it.
            if let Begin::Look(turn) = handle.state::<Pending>().desk.begin(false) {
                tauri::async_runtime::block_on(look(turn, updater(&handle), &folder, installed(), &Shown(&handle)));
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// «Cerca aggiornamenti…»: a look now, off the caller's thread, and an answer in every case. It installs nothing.
pub fn check_now(handle: &AppHandle) {
    let handle = handle.clone();
    std::thread::spawn(move || {
        // The answer opens on the window, which a click in the tray's menu may find hidden.
        crate::show_window(&handle);
        let pending = handle.state::<Pending>();
        let voice = Shown(&handle);
        match pending.folder.get() {
            None => voice.say(NOT_INSTALLED.into()),
            Some(None) => voice.say(cannot_check(installed())),
            Some(Some(folder)) => match pending.desk.begin(true) {
                Begin::Look(turn) => tauri::async_runtime::block_on(look(turn, updater(&handle), folder, installed(), &voice)),
                Begin::Looking => {}
                Begin::Downloading(version) => voice.say(downloading(&version)),
                Begin::Ready(version) => voice.offer(&version),
                Begin::Installing => voice.say("LexCraft sta installando l'aggiornamento e si riavvia da sola.".into()),
            },
        }
    });
}

/// This app's version.
fn installed() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

const NOT_INSTALLED: &str = "LexCraft si aggiorna solo quando è installata: sposta l'app nella cartella Applicazioni e aprila da lì.";

fn up_to_date(installed: &str) -> String {
    format!("LexCraft è aggiornata: hai la versione {installed}.")
}

fn cannot_check(installed: &str) -> String {
    format!("LexCraft non riesce a controllare se c'è una nuova versione. Verifica la connessione e riprova.\n\nHai la versione {installed}.")
}

fn downloading(version: &str) -> String {
    format!("LexCraft sta scaricando la versione {version}. Quando è pronta te lo dice, e scegli tu quando riavviare.")
}

fn download_failed(version: &str, installed: &str) -> String {
    format!("LexCraft non è riuscita a scaricare la versione {version}. Continua con la {installed} e riproverà da sola; puoi riprovare anche tu.")
}

fn updater(handle: &AppHandle) -> Result<Updater, Error> {
    // The plugin's own hook before the Windows installer exits the process skips RunEvent::Exit, so the server would
    // still hold node.exe: this one stops it first.
    let exit_handle = handle.clone();
    handle
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .on_before_exit(move || {
            crate::stop_server(&exit_handle);
            exit_handle.cleanup_before_exit();
        })
        .build()
}

/// One look: a new version is downloaded, checked, kept, announced. A failure is a log line, and words only for a
/// lawyer who asked, whether before the look started or while it ran.
async fn look(turn: Turn<'_, Kept>, updater: Result<Updater, Error>, folder: &Path, installed: &str, voice: &impl Voice) {
    let found = match updater {
        Ok(updater) => updater.check().await.map_err(|why| format!("the check failed: {}", short(&why.to_string()))),
        Err(why) => Err(format!("not configured: {}", short(&why.to_string()))),
    };
    let found = found.and_then(|update| match update {
        Some(update) if !clean_version(&update.version) => Err("refused a version that is not of the form X.Y.Z".into()),
        other => Ok(other),
    });
    let mut update = match found {
        Ok(Some(update)) => update,
        Ok(None) => {
            if turn.end() {
                voice.say(up_to_date(installed));
            }
            return;
        }
        Err(why) => {
            log(&why);
            if turn.end() {
                voice.say(cannot_check(installed));
            }
            return;
        }
    };
    let version = update.version.clone();
    if turn.downloading(&version) {
        voice.say(downloading(&version));
    }
    // A stalled download must not hold the only look for ever.
    update.timeout = Some(DOWNLOAD_TIMEOUT);
    match download(&update, folder).await {
        Ok(file) => {
            log(&format!("{version} is ready"));
            let announce = turn.keep(&version, Kept { update, file });
            voice.ready(&version, announce);
        }
        Err(why) => {
            log(&why);
            if turn.end() {
                voice.say(download_failed(&version, installed));
            }
        }
    }
}

/// The archive, checked and written to the folder; the error is the log's line.
async fn download(update: &Update, folder: &Path) -> Result<PathBuf, String> {
    let version = &update.version;
    // `download` checks the signature, and the version signed for, before it returns the bytes.
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|why| format!("refused {version}: {}", short(&why.to_string())))?;
    let file = file_for(folder, version);
    std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, &bytes)).map_err(|why| format!("could not keep {version}: {why}"))?;
    Ok(file)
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

/// The words of a look, in the shell's own dialogs. None blocks the look.
struct Shown<'a>(&'a AppHandle);

impl Shown<'_> {
    /// The window, when it can carry a dialog: a sheet on a hidden one would not be seen.
    fn window(&self) -> Option<tauri::WebviewWindow> {
        self.0.get_webview_window("main").filter(|window| window.is_visible().unwrap_or(false))
    }

    fn dialog(&self, words: String) -> tauri_plugin_dialog::MessageDialogBuilder<Wry> {
        let dialog = self.0.dialog().message(words).title("LexCraft");
        match self.window() {
            Some(window) => dialog.parent(&window),
            None => dialog,
        }
    }

    /// «Più tardi / Riavvia ora», on a thread of its own, one at a time, always on the window: without one macOS draws the prompt
    /// itself, and what Escape answers there is not documented; on Windows the window, once opened, could cover it. With
    /// the window hidden, a notification says it instead.
    fn offer(&self, version: &str) {
        if self.window().is_none() {
            let words = format!("È pronta LexCraft {version}. Per aggiornare: menu Impostazioni, «Riavvia per aggiornare».");
            let _ = self.0.notification().builder().title("LexCraft").body(words).show();
            return;
        }
        if self.0.state::<Pending>().offering.swap(true, Ordering::SeqCst) {
            return;
        }
        let (app, version) = (self.0.clone(), version.to_owned());
        std::thread::spawn(move || {
            let answer = {
                let pending = app.state::<Pending>();
                let _one = pending.screen.lock().unwrap_or_else(|broken| broken.into_inner());
                read_answer(RETRY_PAUSE, offer_counts, || ask_restart(&app, &version))
            };
            app.state::<Pending>().offering.store(false, Ordering::SeqCst);
            if answer.is_some_and(|answer| restarts(&answer)) {
                install(&app);
            }
        });
    }
}

/// The prompt's buttons. Return presses the first, so it is the one that does nothing: the lawyer may be writing when
/// the prompt comes.
const OFFER_BUTTONS: [&str; 2] = ["Più tardi", "Riavvia ora"];

/// Only a click on «Riavvia ora»: a dismissed prompt is `Cancel`.
fn restarts(answer: &rfd::MessageDialogResult) -> bool {
    matches!(answer, rfd::MessageDialogResult::Custom(label) if label == OFFER_BUTTONS[1])
}

/// The prompt, straight from rfd, the library under the dialog plugin: the plugin turns a dismissed two-button dialog
/// into its second label, which here restarts (`mcp::CONSENT_BUTTONS` needs a third button for that). Opened on the main
/// thread, as the plugin does; blocks the caller's until the answer.
fn ask_restart(handle: &AppHandle, version: &str) -> rfd::MessageDialogResult {
    let [later, restart] = OFFER_BUTTONS;
    let words = format!(
        "È pronta una nuova versione di LexCraft ({version}). Riavvia per aggiornare: il lavoro salvato resta.\n\nPuoi farlo anche più tardi dal menu Impostazioni."
    );
    let (answered, answer) = std::sync::mpsc::channel();
    let app = handle.clone();
    let _ = handle.run_on_main_thread(move || {
        // Hidden meanwhile: no answer (see `offer`).
        let Some(window) = Shown(&app).window() else { return };
        let shown = rfd::AsyncMessageDialog::new()
            .set_title("LexCraft")
            .set_description(words)
            .set_level(rfd::MessageLevel::Info)
            .set_buttons(rfd::MessageButtons::OkCancelCustom(later.into(), restart.into()))
            .set_parent(&window)
            .show();
        std::thread::spawn(move || answered.send(tauri::async_runtime::block_on(shown)));
    });
    answer.recv().unwrap_or(rfd::MessageDialogResult::Cancel)
}

/// Sooner than a hand can answer: the dialog answered by itself.
const AT_ONCE: Duration = Duration::from_millis(300);
/// The longest double click of either system, by default: its second click may land on «Riavvia ora».
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// The page may be loading: a moment before a dialog is shown again.
const RETRY_PAUSE: Duration = Duration::from_millis(1000);

/// Whether an answer to the prompt is the lawyer's: a quick «Più tardi» is, and is never asked again.
fn offer_counts(answer: &rfd::MessageDialogResult, after: Duration) -> bool {
    after >= if restarts(answer) { DOUBLE_CLICK } else { AT_ONCE }
}

/// The answer to a dialog the lawyer saw. A sheet shown while the page loads was answered by itself with its first
/// button (measured, 13 December 2026, scrapers.rs): an answer that does not count shows the dialog again, three times
/// in all. None when no answer counts.
fn read_answer<T>(pause: Duration, counts: impl Fn(&T, Duration) -> bool, mut show: impl FnMut() -> T) -> Option<T> {
    for turn in 0..3 {
        if turn > 0 {
            std::thread::sleep(pause);
        }
        let shown_at = std::time::Instant::now();
        let answer = show();
        if counts(&answer, shown_at.elapsed()) {
            return Some(answer);
        }
    }
    None
}

impl Voice for Shown<'_> {
    fn say(&self, words: String) {
        let app = self.0.clone();
        std::thread::spawn(move || {
            let pending = app.state::<Pending>();
            let _one = pending.screen.lock().unwrap_or_else(|broken| broken.into_inner());
            read_answer(RETRY_PAUSE, |_, after| after >= AT_ONCE, || Shown(&app).dialog(words.clone()).blocking_show());
        });
    }

    fn ready(&self, version: &str, announce: bool) {
        show_menu_items(self.0, &self.0.state::<Pending>(), version);
        if announce {
            self.offer(version);
        }
    }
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
/// successful install ends the process itself, after the hook in `updater`). The next start opens the window.
pub fn install(handle: &AppHandle) {
    let handle = handle.clone();
    std::thread::spawn(move || {
        let ready = match handle.state::<Pending>().desk.take() {
            Take::Kept(ready) => ready,
            // A second «Riavvia ora», from another prompt or the menu: the first one is at work.
            Take::Installing => return,
            Take::Nothing => return tell(&handle, "Nessun aggiornamento è pronto in questo momento: LexCraft lo cercherà di nuovo da sola."),
        };
        let version = ready.update.version.clone();
        let bytes = std::fs::read(&ready.file);
        let _ = std::fs::remove_file(&ready.file);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(why) => {
                log(&format!("the kept {version} is gone: {why}"));
                handle.state::<Pending>().desk.refused();
                return tell(&handle, "L'aggiornamento scaricato non c'è più: LexCraft lo scaricherà di nuovo da sola.");
            }
        };
        // Checked before the server stops: a file changed on disk since the download is refused here, and the app
        // goes on as it was. `install` checks the same bytes again.
        if let Err(why) = ready.update.verify(&bytes) {
            log(&format!("refused {version}: {}", short(&why.to_string())));
            handle.state::<Pending>().desk.refused();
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

    fn turn<K>(begin: Begin<'_, K>) -> Turn<'_, K> {
        match begin {
            Begin::Look(turn) => turn,
            _ => panic!("no look could start"),
        }
    }

    #[test]
    fn each_version_is_announced_once_by_itself_and_always_to_who_asks() {
        let desk = Desk::<()>::default();
        assert!(turn(desk.begin(false)).keep("0.2.1", ()));
        // The kept file was refused: the same version again.
        assert!(matches!(desk.take(), Take::Kept(())));
        desk.refused();
        assert!(!turn(desk.begin(false)).keep("0.2.1", ()));
        assert!(matches!(desk.take(), Take::Kept(())));
        desk.refused();
        assert!(turn(desk.begin(true)).keep("0.2.1", ()));
    }

    #[test]
    fn a_version_whose_install_failed_is_offered_only_to_who_asks() {
        let desk = Desk::<()>::default();
        desk.already_announced("0.2.1".into());
        assert!(!turn(desk.begin(false)).keep("0.2.1", ()));
        assert!(matches!(desk.begin(true), Begin::Ready(version) if version == "0.2.1"));
    }

    #[test]
    fn a_click_during_the_timers_look_is_answered_by_it() {
        let desk = Desk::<()>::default();
        let look = turn(desk.begin(false));
        assert!(matches!(desk.begin(true), Begin::Looking));
        assert!(matches!(desk.begin(false), Begin::Looking), "the timer does not take the question back");
        assert!(look.downloading("0.2.1"));
        assert!(matches!(desk.begin(true), Begin::Downloading(version) if version == "0.2.1"));
        assert!(look.end());
        assert!(!turn(desk.begin(false)).end(), "answered once");
    }

    #[test]
    fn no_look_starts_while_an_update_waits_or_is_installed_and_it_is_installed_once() {
        let desk = Desk::<()>::default();
        assert!(matches!(desk.take(), Take::Nothing));
        let look = turn(desk.begin(false));
        assert!(matches!(desk.take(), Take::Nothing));
        assert!(matches!(desk.begin(false), Begin::Looking), "«Riavvia» with nothing ready leaves the look alone");
        look.keep("0.2.1", ());
        assert!(matches!(desk.begin(false), Begin::Ready(_)));
        assert!(matches!(desk.take(), Take::Kept(())));
        assert!(matches!(desk.take(), Take::Installing));
        assert!(matches!(desk.begin(true), Begin::Installing));
    }

    #[test]
    fn a_look_that_breaks_leaves_room_for_the_next() {
        let desk = Desk::<()>::default();
        let broken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let look = turn(desk.begin(true));
            look.downloading("0.2.1");
            panic!("a look that breaks");
        }));
        assert!(broken.is_err());
        assert!(!turn(desk.begin(false)).end());
    }

    #[test]
    fn only_a_click_on_restart_installs_and_a_quick_later_is_not_asked_again() {
        use rfd::MessageDialogResult as R;
        assert_eq!(OFFER_BUTTONS, ["Più tardi", "Riavvia ora"]);
        let (later, restart) = (R::Custom("Più tardi".into()), R::Custom("Riavvia ora".into()));
        assert!(restarts(&restart));
        for other in [&later, &R::Cancel, &R::Ok, &R::Yes, &R::No] {
            assert!(!restarts(other), "{other:?}");
        }
        let ms = Duration::from_millis;
        for (answer, after, counts) in [(&later, 20, false), (&later, 350, true), (&R::Cancel, 350, true), (&restart, 350, false), (&restart, 600, true)] {
            assert_eq!(offer_counts(answer, ms(after)), counts, "{answer:?} after {after} ms");
        }
    }

    #[test]
    fn a_dialog_that_answers_by_itself_is_shown_three_times_at_most() {
        let mut shown = 0;
        assert_eq!(read_answer(Duration::ZERO, |_, _| false, || shown += 1), None);
        assert_eq!(shown, 3);
        let mut shown = 0;
        let answer = read_answer(Duration::ZERO, |turn, _| *turn == 2, || {
            shown += 1;
            shown
        });
        assert_eq!(answer, Some(2));
    }

    // The looks against a local server that plays the releases, with the real plugin and an archive signed with the
    // verifier's throwaway key (scripts/tests/fixtures/updater, signed for 0.2.1). No window: the mock runtime.

    const ARCHIVE: &[u8] = include_bytes!("../../scripts/tests/fixtures/updater/archive.bin");
    const SIGNATURE: &str = include_str!("../../scripts/tests/fixtures/updater/archive.bin.sig");
    const PUBKEY: &str = include_str!("../../scripts/tests/fixtures/updater/test-key.pub");

    /// The requests served, by path, and the port.
    struct Releases {
        port: u16,
        asked: std::sync::Arc<Mutex<Vec<String>>>,
    }

    impl Releases {
        /// `latest` is the version announced, None for a server that answers 500; `archive` is what it gives to download.
        /// Each answer waits `pause`.
        fn start(latest: Option<&'static str>, archive: &'static [u8], pause: Duration) -> Self {
            use std::io::{BufRead, BufReader, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let asked = std::sync::Arc::new(Mutex::new(Vec::new()));
            let seen = std::sync::Arc::clone(&asked);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let seen = std::sync::Arc::clone(&seen);
                    std::thread::spawn(move || {
                        let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok);
                        let path = lines.next().and_then(|line| line.split(' ').nth(1).map(str::to_owned)).unwrap_or_default();
                        for line in lines {
                            if line.is_empty() {
                                break;
                            }
                        }
                        seen.lock().unwrap().push(path.clone());
                        std::thread::sleep(pause);
                        let (status, body) = match (path.as_str(), latest) {
                            ("/latest.json", Some(version)) => {
                                let platform = serde_json::json!({ "url": format!("http://127.0.0.1:{port}/archive"), "signature": SIGNATURE.trim() });
                                let platforms = serde_json::json!({ "darwin-aarch64": platform, "darwin-x86_64": platform, "windows-x86_64": platform, "linux-x86_64": platform });
                                ("200 OK", serde_json::json!({ "version": version, "platforms": platforms }).to_string().into_bytes())
                            }
                            ("/archive", _) => ("200 OK", archive.to_vec()),
                            _ => ("500 Internal Server Error", Vec::new()),
                        };
                        let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
                    });
                }
            });
            Self { port, asked }
        }

        fn count(&self, path: &str) -> usize {
            self.asked.lock().unwrap().iter().filter(|asked| *asked == path).count()
        }
    }

    /// An app at 0.2.0 that trusts the throwaway key, looking at `port`.
    fn app_at(port: u16) -> tauri::App<tauri::test::MockRuntime> {
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.package_info_mut().version = "0.2.0".parse().unwrap();
        context.config_mut().plugins.0.insert(
            "updater".into(),
            serde_json::json!({ "pubkey": PUBKEY.trim(), "endpoints": [format!("http://127.0.0.1:{port}/latest.json")], "requireSignedVersion": true }),
        );
        tauri::test::mock_builder().plugin(tauri_plugin_updater::Builder::new().build()).build(context).unwrap()
    }

    fn updater_of(app: &tauri::App<tauri::test::MockRuntime>) -> Result<Updater, Error> {
        app.handle().updater_builder().executable_path("/Applications/Prova.app/Contents/MacOS/prova").timeout(Duration::from_secs(5)).build()
    }

    /// What the lawyer would have seen, in order.
    #[derive(Default)]
    struct Heard(Mutex<Vec<String>>);

    impl Voice for Heard {
        fn say(&self, words: String) {
            self.0.lock().unwrap().push(words);
        }
        fn ready(&self, version: &str, announce: bool) {
            self.0.lock().unwrap().push(format!("ready {version} announce={announce}"));
        }
    }

    fn updates_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lexcraft-looks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// One look against `releases`: what was heard, and the desk after it.
    fn one_look(name: &str, releases: &Releases, asked: bool) -> (Vec<String>, Desk<Kept>, PathBuf) {
        let (app, desk, heard, folder) = (app_at(releases.port), Desk::<Kept>::default(), Heard::default(), updates_folder(name));
        tauri::async_runtime::block_on(look(turn(desk.begin(asked)), updater_of(&app), &folder, "0.2.0", &heard));
        (heard.0.into_inner().unwrap(), desk, folder)
    }

    #[test]
    fn with_no_new_version_only_who_asked_is_told() {
        let releases = Releases::start(Some("0.2.0"), ARCHIVE, Duration::ZERO);
        assert_eq!(one_look("same", &releases, true).0, [up_to_date("0.2.0")]);
        assert!(one_look("same", &releases, false).0.is_empty());
        assert_eq!(releases.count("/archive"), 0);
    }

    #[test]
    fn when_it_cannot_check_only_who_asked_is_told() {
        let failing = Releases::start(None, ARCHIVE, Duration::ZERO);
        assert_eq!(one_look("failing", &failing, true).0, [cannot_check("0.2.0")]);
        assert!(one_look("failing", &failing, false).0.is_empty());
        // Nobody listens: the port was free a moment ago.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let absent = Releases { port, asked: Default::default() };
        let (heard, desk, _) = one_look("absent", &absent, true);
        assert_eq!(heard, [cannot_check("0.2.0")]);
        assert!(matches!(desk.begin(true), Begin::Look(_)), "the next click looks again");
    }

    #[test]
    fn a_new_version_is_downloaded_checked_and_kept_not_installed() {
        let releases = Releases::start(Some("0.2.1"), ARCHIVE, Duration::ZERO);
        let (heard, desk, folder) = one_look("new", &releases, true);
        assert_eq!(heard, [downloading("0.2.1"), "ready 0.2.1 announce=true".to_owned()]);
        assert_eq!(std::fs::read(file_for(&folder, "0.2.1")).unwrap(), ARCHIVE);
        assert!(matches!(desk.begin(true), Begin::Ready(version) if version == "0.2.1"));
        let (heard, _, _) = one_look("new", &releases, false);
        assert_eq!(heard, ["ready 0.2.1 announce=true"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_archive_with_a_bad_signature_or_signed_for_another_version_is_refused() {
        let changed = Releases::start(Some("0.2.1"), b"another archive", Duration::ZERO);
        let renamed = Releases::start(Some("0.2.2"), ARCHIVE, Duration::ZERO);
        for (name, releases, version) in [("changed", &changed, "0.2.1"), ("renamed", &renamed, "0.2.2")] {
            let (heard, desk, folder) = one_look(name, releases, true);
            assert_eq!(heard, [downloading(version), download_failed(version, "0.2.0")]);
            assert!(!folder.exists(), "nothing is written");
            assert!(matches!(desk.take(), Take::Nothing), "nothing can be installed");
            assert!(one_look(name, releases, false).0.is_empty(), "the timer says nothing");
        }
    }

    #[test]
    fn a_version_that_is_not_one_never_reaches_the_disk() {
        let releases = Releases::start(Some("0.2.1+../../x"), ARCHIVE, Duration::ZERO);
        let (heard, _, folder) = one_look("odd", &releases, true);
        assert_eq!(heard, [cannot_check("0.2.0")]);
        assert_eq!(releases.count("/archive"), 0);
        assert!(!folder.exists());
    }

    #[test]
    fn clicks_and_the_timer_together_make_one_check_and_one_download() {
        let releases = Releases::start(Some("0.2.1"), ARCHIVE, Duration::from_millis(300));
        let (app, desk, heard, folder) = (app_at(releases.port), Desk::<Kept>::default(), Heard::default(), updates_folder("together"));
        let updaters: Vec<_> = (0..8).map(|_| updater_of(&app)).collect();
        let together = std::sync::Barrier::new(updaters.len());
        std::thread::scope(|scope| {
            for (index, updater) in updaters.into_iter().enumerate() {
                let (desk, heard, folder, together) = (&desk, &heard, &folder, &together);
                // The first is the timer, the others are clicks.
                scope.spawn(move || {
                    together.wait();
                    if let Begin::Look(turn) = desk.begin(index > 0) {
                        tauri::async_runtime::block_on(look(turn, updater, folder, "0.2.0", heard));
                    }
                });
            }
        });
        assert_eq!((releases.count("/latest.json"), releases.count("/archive")), (1, 1));
        assert_eq!(*heard.0.lock().unwrap(), [downloading("0.2.1"), "ready 0.2.1 announce=true".to_owned()]);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
