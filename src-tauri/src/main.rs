// LexCraft for the desktop (G-612, G-615): the shell. It starts lexcraft-core's local server on the lawyer's
// encrypted file and shows lexcraft-web in its window (docs/plans/m2-shell.md).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod folders;
mod key;
mod mcp;
mod mcp_file;
mod notify;
mod oauth;
mod online;
mod pick;
mod scrapers;
mod sidecar;
mod account;
mod archive;
mod updater;
mod wipe;
mod window;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindowBuilder, Wry, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};
use tauri_plugin_dialog::{DialogExt, FilePath, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

/// The argument the login item starts the app with: the server runs for the alerts, the window stays hidden.
const AUTOSTART_ARG: &str = "--autostart";
const AUTOSTART_MENU_ID: &str = "autostart";
const QUIT_MENU_ID: &str = "quit";
const SHOW_MENU_ID: &str = "show";
const FOLDER_MENU_ID: &str = "practice-folder";
const SIGN_IN_MENU_ID: &str = "online-sign-in";
const SIGN_OUT_MENU_ID: &str = "online-sign-out";
const SOURCES_MENU_ID: &str = "sources-mode";

/// The running server.
#[derive(Default)]
struct Running(Mutex<Option<sidecar::Server>>);

/// The online sign-in (G-659), once the shell has started it: only in a build that has an online origin.
#[derive(Default)]
struct OnlineSlot(OnceLock<online::Online>);
/// The scrapers' process and the lawyer's choice of where the sources are read (lexcraft-core's spec 2026-12-12).
#[derive(Default)]
struct SourcesSlot(OnceLock<Arc<scrapers::Sources<TauriSources>>>);

/// The tray's menu (Windows), kept so that the updater can add its item there too.
#[derive(Default)]
struct TrayMenu(Mutex<Option<Menu<Wry>>>);

/// The tray's menu, if there is one.
pub(crate) fn tray_menu(handle: &AppHandle) -> Option<Menu<Wry>> {
    handle.state::<TrayMenu>().0.lock().unwrap().clone()
}

/// The server's port once READY: the only origin, beside the starting page, the window may show.
type ServerPort = Arc<Mutex<Option<u16>>>;

fn main() {
    let app = tauri::Builder::default()
        // First, as the plugin asks: a second launch focuses this window instead of starting another server.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| show_window(app)))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![AUTOSTART_ARG])));
    // G-673: only a release made by the release workflow updates itself (updater::enabled).
    let app = if updater::enabled() { app.plugin(tauri_plugin_updater::Builder::new().build()) } else { app };
    let app = app
        // G-658: closing the window only hides it; the app keeps running for the alerts. «Esci» quits.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .manage(Running::default())
        .manage(OnlineSlot::default())
        .manage(SourcesSlot::default())
        .manage(updater::Pending::default())
        .manage(TrayMenu::default())
        .setup(|app| {
            let port: ServerPort = Arc::default();
            let (on_nav, on_new) = (app.handle().clone(), app.handle().clone());
            let (nav_port, new_port) = (Arc::clone(&port), Arc::clone(&port));
            setup_menu(app.handle());
            // Never from a disk image or a translocated copy: the install could not replace it.
            let settled = std::env::current_exe().map(|exe| !unsettled(&exe)).unwrap_or(false);
            if updater::enabled() && dev_run().is_none() && settled {
                updater::start(app.handle());
            }
            // After an update the lawyer asked for, the window opens even in a session started at login (G-673).
            let after_update = updater::take_show_marker(app.handle());
            let at_login = std::env::args().any(|arg| arg == AUTOSTART_ARG) && !after_update;
            // Built here, not from tauri.conf.json, for its two guards on every navigation and every new window.
            let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()));
            let builder = match driver_browser_args() {
                Some(args) => builder.additional_browser_args(&args),
                None => builder,
            };
            builder
                .visible(!at_login)
                .title("LexCraft")
                .inner_size(1280.0, 820.0)
                .min_inner_size(900.0, 600.0)
                .on_navigation(move |url| route(&on_nav, url, *nav_port.lock().unwrap()))
                .on_new_window(move |url, _| {
                    route(&on_new, &url, *new_port.lock().unwrap());
                    NewWindowResponse::Deny
                })
                .build()?;
            let handle = app.handle().clone();
            // Off the main thread: the keychain may ask, and the server takes a moment to be READY.
            std::thread::spawn(move || match start(&handle, &port) {
                Ok(server) => *handle.state::<Running>().0.lock().unwrap() = Some(server),
                Err(message) => show_on_start_page(&handle, &message),
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("LexCraft could not start");
    app.run(|handle, event| match event {
        RunEvent::Exit => stop_server(handle),
        // The Dock icon of an app started at login, with its window hidden.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show_window(handle),
        _ => {}
    });
}

/// Stops the local server and waits for it (stdin closed, then a grace period): at exit, and before an update
/// replaces the app (updater.rs). Idempotent.
pub(crate) fn stop_server(handle: &AppHandle) {
    if let Some(sources) = handle.state::<SourcesSlot>().0.get() {
        sources.shutdown();
    }
    if let Some(server) = handle.state::<Running>().0.lock().unwrap().take() {
        server.stop();
    }
}

/// The scrapers' host: a new secret each start, the question in the shell's own dialog, a line in the server's log.
struct TauriSources {
    handle: AppHandle,
    online: bool,
}

impl scrapers::Host for TauriSources {
    fn secret(&self) -> Option<String> {
        key::random_urlsafe().ok()
    }

    fn online(&self) -> bool {
        self.online
    }

    fn ask(&self, shown: &scrapers::Dialog) -> Option<String> {
        let buttons = match shown.buttons.as_slice() {
            [first, second, third] => MessageDialogButtons::YesNoCancelCustom((*first).into(), (*second).into(), (*third).into()),
            // Two: a dismissed dialog answers the second, «Più tardi».
            [first, second] => MessageDialogButtons::OkCancelCustom((*first).into(), (*second).into()),
            _ => return None,
        };
        let mut dialog = self.handle.dialog().message(shown.text.clone()).title(shown.title).kind(MessageDialogKind::Info).buttons(buttons);
        // On the window, as the AI applications' consent (mcp.rs): an NSAlert, whose Return is the first button. Without a
        // parent the plugin shows a notification, which answered by itself.
        match self.handle.get_webview_window("main") {
            Some(window) => dialog = dialog.parent(&window),
            None => return None,
        }
        let result = dialog.blocking_show_with_result();
        match result {
            tauri_plugin_dialog::MessageDialogResult::Custom(label) => Some(label),
            _ => None,
        }
    }

    fn log(&self, line: &str) {
        eprintln!("[lexcraft] {line}");
    }

    /// The first start's «Leggile online» (T201): with no account connected, the offer to connect one.
    fn glosse_turned_on(&self) {
        if let Some(online) = self.handle.state::<OnlineSlot>().0.get() {
            online.offer_sign_in();
        }
    }
}

/// «Esci da LexCraft online», from the app's menu or the page's (T201): the account only, never the local profile. The
/// sources read online go back to the computer when this build carries them; either way the lawyer is told.
fn sign_out_online(handle: &AppHandle) {
    let online_slot = handle.state::<OnlineSlot>();
    let Some(online) = online_slot.0.get() else { return };
    online.sign_out();
    let sources_slot = handle.state::<SourcesSlot>();
    let back = sources_slot.0.get().map(|sources| sources.back_to_computer());
    let said = match back {
        Some(scrapers::Back::Computer) => "Le fonti si leggono di nuovo su questo computer.",
        Some(scrapers::Back::NoLocal) => "Questa copia di LexCraft non ha le fonti sul computer: le ricerche chiederanno di collegare di nuovo l'account.",
        _ => return,
    };
    let _ = handle.notification().builder().title("LexCraft").body(said).show();
}

pub(crate) fn show_window(handle: &AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// G-635: alerts reach the lawyer with the window closed, so the app opens at login by default, without a window.
/// The default is set once (a marker in the app's config folder); afterwards the menu item is the lawyer's choice.
/// The login item names the app's path: it is written again at each start, so it follows the app when it moves (out
/// of a disk image into Applications, or after an update). An app run from where it cannot stay (`unsettled`) never
/// writes one, nor sets the default: that waits for the app's own place. Returns whether the app is settled, and
/// whether the login item is on.
fn setup_autostart(handle: &AppHandle) -> (bool, bool) {
    let launcher = handle.autolaunch();
    let settled = std::env::current_exe().map(|exe| !unsettled(&exe)).unwrap_or(false);
    if settled {
        if let Ok(dir) = handle.path().app_config_dir() {
            let marker = dir.join("autostart-default-set");
            if !marker.exists() && std::fs::create_dir_all(&dir).is_ok() {
                let _ = launcher.enable();
                let _ = std::fs::write(&marker, b"");
            }
        }
        // Enabled: written again with this start's path (an item left pointing at an ejected disk image included).
        if launcher.is_enabled().unwrap_or(false) {
            let _ = launcher.enable();
        }
    }
    (settled, launcher.is_enabled().unwrap_or(false))
}

/// The «Impostazioni» menu and the handler of the app menu and the tray's. A development run on a folder of its own
/// (`dev_run`) leaves the computer's login items and practices' folder alone, so it has neither of those two items.
/// The sign-in items exist only in a build with an online origin.
fn setup_menu(handle: &AppHandle) {
    let dev = dev_run().is_some();
    let autostart = if dev { None } else { Some(setup_autostart(handle)) };
    let online = online::build_origin().is_some();
    let menu = Menu::default(handle).and_then(|menu| {
        // From a disk image the item stays as it is and cannot be changed: it would name a path that goes with the image.
        let autostart_item = autostart
            .map(|(settled, enabled)| CheckMenuItem::with_id(handle, AUTOSTART_MENU_ID, "Apri LexCraft all'accesso", settled, enabled, None::<&str>))
            .transpose()?;
        let folder = (!dev).then(|| MenuItem::with_id(handle, FOLDER_MENU_ID, "Cartella delle pratiche…", true, None::<&str>)).transpose()?;
        let sign_in = online.then(|| MenuItem::with_id(handle, SIGN_IN_MENU_ID, "Accedi a LexCraft online…", true, None::<&str>)).transpose()?;
        let sign_out = online.then(|| MenuItem::with_id(handle, SIGN_OUT_MENU_ID, "Esci da LexCraft online", true, None::<&str>)).transpose()?;
        let sources = MenuItem::with_id(handle, SOURCES_MENU_ID, "Fonti e dati…", true, None::<&str>)?;
        let quit = MenuItem::with_id(handle, QUIT_MENU_ID, "Esci da LexCraft", true, Some("CmdOrCtrl+Q"))?;
        let check = check_updates_item(handle)?;
        let separator = PredefinedMenuItem::separator(handle)?;
        let mut entries: Vec<&dyn IsMenuItem<Wry>> = Vec::new();
        if let Some(item) = &autostart_item {
            entries.push(item);
        }
        if let Some(item) = &folder {
            entries.push(item);
        }
        entries.push(&sources);
        for item in [&sign_in, &sign_out].into_iter().flatten() {
            entries.push(item);
        }
        if let Some(item) = &check {
            entries.push(item);
        }
        entries.push(&separator);
        entries.push(&quit);
        let settings = Submenu::with_id_and_items(handle, updater::SETTINGS_MENU_ID, "Impostazioni", true, &entries)?;
        menu.append(&settings)?;
        Ok(menu)
    });
    if let Ok(menu) = menu {
        let _ = handle.set_menu(menu);
    }
    // One handler for the app menu and the tray's menu.
    handle.on_menu_event(|app, event| match event.id().as_ref() {
        AUTOSTART_MENU_ID => {
            let launcher = app.autolaunch();
            let _ = if launcher.is_enabled().unwrap_or(false) { launcher.disable() } else { launcher.enable() };
        }
        SHOW_MENU_ID => show_window(app),
        FOLDER_MENU_ID => {
            // The dialogs block: off the main thread.
            let app = app.clone();
            std::thread::spawn(move || {
                if choose_folder(&app, false).is_some() {
                    app.dialog()
                        .message("La nuova cartella delle pratiche vale dal prossimo avvio di LexCraft.")
                        .title("LexCraft")
                        .blocking_show();
                }
            });
        }
        // The sign-in's work, its dialogs included, is the online worker's: this only hands it the request.
        SIGN_IN_MENU_ID => {
            if let Some(online) = app.state::<OnlineSlot>().0.get() {
                online.sign_in();
            }
        }
        SIGN_OUT_MENU_ID => sign_out_online(app),
        // The question blocks: off the main thread. The server keeps the answer and says it back; only then does the
        // scrapers' process start or stop.
        SOURCES_MENU_ID => {
            if let Some(sources) = app.state::<SourcesSlot>().0.get() {
                let sources = Arc::clone(sources);
                std::thread::spawn(move || sources.choose(true));
            }
        }
        // The server stops at RunEvent::Exit.
        QUIT_MENU_ID => app.exit(0),
        updater::RESTART_MENU_ID => updater::install(app),
        updater::CHECK_MENU_ID => updater::check_now(app),
        _ => {}
    });
    #[cfg(windows)]
    setup_tray(handle);
}

/// «Cerca aggiornamenti…», only in a build that updates itself.
fn check_updates_item(handle: &AppHandle) -> tauri::Result<Option<MenuItem<Wry>>> {
    updater::enabled().then(|| MenuItem::with_id(handle, updater::CHECK_MENU_ID, "Cerca aggiornamenti…", true, None::<&str>)).transpose()
}

/// On Windows the hidden app is found, opened and quit from its icon in the notification area (G-658).
#[cfg(windows)]
fn setup_tray(handle: &AppHandle) {
    use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
    let menu = (|| {
        let show = MenuItem::with_id(handle, SHOW_MENU_ID, "Apri LexCraft", true, None::<&str>)?;
        let quit = MenuItem::with_id(handle, QUIT_MENU_ID, "Esci da LexCraft", true, None::<&str>)?;
        match check_updates_item(handle)? {
            Some(check) => Menu::with_items(handle, &[&show, &check, &quit]),
            None => Menu::with_items(handle, &[&show, &quit]),
        }
    })();
    let (Ok(menu), Some(icon)) = (menu, handle.default_window_icon().cloned()) else { return };
    *handle.state::<TrayMenu>().0.lock().unwrap() = Some(menu.clone());
    let _ = TrayIconBuilder::with_id("lexcraft")
        .icon(icon)
        .tooltip("LexCraft")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, .. } = event {
                show_window(tray.app_handle());
            }
        })
        .build(handle);
}

/// Asks where the practices' folder goes (default Documents/LexCraft), shows the warning with the disk's encryption,
/// and keeps the choice. None when the lawyer does not choose (then folders stay off, and the next start asks again).
fn choose_folder(handle: &AppHandle, first_start: bool) -> Option<PathBuf> {
    let config = handle.path().app_config_dir().ok()?;
    let documents = handle.path().document_dir().ok()?;
    let default = documents.join("LexCraft");
    let use_default = first_start
        && handle
            .dialog()
            .message(format!(
                "LexCraft può tenere i file di ogni pratica in cartelle sul computer.\n\nDove vuoi tenerle?\n{}",
                default.display()
            ))
            .title("Cartella delle pratiche")
            .buttons(MessageDialogButtons::OkCancelCustom("Usa Documenti/LexCraft".into(), "Scegli un'altra cartella".into()))
            .blocking_show();
    let folder = if use_default {
        default
    } else {
        match handle.dialog().file().set_directory(&documents).set_title("Cartella delle pratiche").blocking_pick_folder()? {
            FilePath::Path(path) => path,
            FilePath::Url(url) => url.to_file_path().ok()?,
        }
    };
    std::fs::create_dir_all(&folder).ok()?;
    handle
        .dialog()
        .message(folders::warning(&folder, folders::disk_encryption(&folder)))
        .title("La cartella delle pratiche non è cifrata")
        .kind(MessageDialogKind::Warning)
        .blocking_show();
    folders::save(&config, &folder).ok()?;
    Some(folder)
}

/// The system's dialog for the Excel export («Save as») or import («Open»), `.xlsx` only, or for the archive of «Esporta
/// tutto» and «Importa tutto», `.zip` only; on the window that asked. It blocks: off the main thread (`pick::Picker`).
/// None when the lawyer closes it.
fn choose_file(handle: &AppHandle, request: &pick::Request) -> Option<PathBuf> {
    let mut dialog = match request.ext {
        pick::Ext::Xlsx => handle.dialog().file().add_filter("File Excel", &["xlsx"]),
        pick::Ext::Zip => handle.dialog().file().add_filter("Archivio di LexCraft", &["zip"]),
    };
    if let Ok(documents) = handle.path().document_dir() {
        dialog = dialog.set_directory(documents);
    }
    if let Some(window) = handle.get_webview_window("main") {
        dialog = dialog.set_parent(&window);
    }
    let chosen = match (request.mode, request.ext) {
        (pick::Mode::Save, pick::Ext::Xlsx) => dialog.set_title("Salva il file Excel").set_file_name(&request.name).blocking_save_file(),
        (pick::Mode::Open, pick::Ext::Xlsx) => dialog.set_title("Scegli il file Excel da importare").blocking_pick_file(),
        (pick::Mode::Save, pick::Ext::Zip) => dialog.set_title("Salva l’archivio di tutto il lavoro").set_file_name(&request.name).blocking_save_file(),
        (pick::Mode::Open, pick::Ext::Zip) => dialog.set_title("Scegli l’archivio da importare").blocking_pick_file(),
    };
    match chosen? {
        FilePath::Path(path) => Some(path),
        FilePath::Url(url) => url.to_file_path().ok(),
    }
}

/// Allowed in the window, opened in the system browser, or refused (src/window.rs).
fn route(handle: &AppHandle, url: &Url, port: Option<u16>) -> bool {
    let decision = window::decide(url, port);
    if cfg!(debug_assertions) {
        eprintln!("[lexcraft] navigation {} {decision:?}", url.origin().ascii_serialization());
    }
    match decision {
        window::Decision::Allow => true,
        window::Decision::External => {
            let _ = handle.opener().open_url(url.as_str(), None::<&str>);
            false
        }
        window::Decision::Deny => false,
    }
}

/// The key, a launch secret, the server READY on the app's local data folder, then the window on its page.
fn start(handle: &AppHandle, port: &ServerPort) -> Result<sidecar::Server, String> {
    let log_dir = handle.path().app_log_dir().map_err(|e| e.to_string())?;
    let log = log_dir.join("server.log");
    let fail = |detail: String| {
        eprintln!("[lexcraft] {detail}");
        format!("LexCraft non è riuscito ad avviarsi. Il registro è in {}.", log.display())
    };
    // The local folder, never the roaming one on Windows: a SQLite file must not roam with a profile.
    let mut data = handle.path().app_local_data_dir().map_err(|e| fail(e.to_string()))?;
    // A development build may run on a data folder and a keychain item of its own; a release build never reads these.
    let service = key::service_name();
    if let Some(dir) = dev_run() {
        data = dir;
    }
    // What a deletion of this computer's data renamed and could not remove (T201), removed before anything reads.
    wipe::sweep_leftovers(&wiped_folders(handle, &data));
    key::use_system_store().map_err(|e| fail(e.to_string()))?;
    let entry = key::key_entry(&service).map_err(|e| fail(e.to_string()))?;
    let key = match key::database_key(&entry, data.join("lexcraft.db").exists()) {
        Ok(key) => key,
        Err(key::KeyError::MissingForExistingData) => {
            return Err("La chiave che apre i dati di LexCraft non è nel portachiavi: i dati restano dove sono, ma senza la chiave non si possono aprire.".into())
        }
        Err(error) => return Err(fail(error.to_string())),
    };
    let launch = key::launch_secret().map_err(|e| fail(e.to_string()))?;
    // G-629: the practices' folder, asked at first start; without it, folders stay off.
    let folder = match dev_run() {
        // A development run asks nothing: its practices' folder, if any, comes from LEXCRAFT_FOLDER_DIR.
        Some(_) => std::env::var_os("LEXCRAFT_FOLDER_DIR").map(PathBuf::from),
        None => handle.path().app_config_dir().ok().and_then(|dir| folders::load(&dir)).or_else(|| choose_folder(handle, true)),
    };
    // G-659: the account for the sources, in a build that has LexCraft online's origin; without it, or if it cannot start,
    // the server is given no origin and never forwards.
    let online = start_online(handle, &service);
    let online_origin = online.as_ref().map(|(origin, _)| origin.as_str().to_owned());
    // The page's «Vedi tutta la discussione» and «Apri nel browser» (spec 2026-12-13-search-two-views §3.3): a page of
    // LexCraft online, its path checked again, joined to the build's origin and opened in the system browser.
    let opening = handle.clone();
    let open_origin = online_origin.clone();
    let on_open_web = move |path: String| {
        let Some(url) = open_origin.as_deref().and_then(|origin| sidecar::web_page_url(origin, &path)) else { return };
        use tauri_plugin_opener::OpenerExt;
        if let Err(error) = opening.opener().open_url(url, None::<&str>) {
            eprintln!("[lexcraft] could not open the web page: {error}");
        }
    };
    let online = online.map(|(_, online)| online);
    // The AI applications' connections (spec 2026-12-08-desktop-local-mcp-design, sections 5 and 7): the consent and the
    // configuration are the shell's. The MCP process is launched by the AI application, with the node the app ships.
    let launcher = resource(handle, mcp::SCRIPT_RESOURCE).ok().map(|script| mcp::Launcher { node: node_path(), script });
    let mcp = mcp::Mcp::start(mcp::TauriHost::new(handle.clone()), launcher, data.clone());
    let paths = sidecar::Paths {
        node: node_path(),
        main: resource(handle, "server/main.cjs")?,
        web: resource(handle, "web")?,
        data,
        log: log.clone(),
        folder,
        online_origin,
    };
    // The scrapers' process (spec 2026-12-12 §2, §3): its data in a folder of its own inside the app's, its logs beside
    // the server's. Started when the server says the computer is the lawyer's choice.
    let sources = scrapers::Sources::new(
        TauriSources { handle: handle.clone(), online: paths.online_origin.is_some() },
        scrapers::Paths {
            python: resource(handle, scrapers::PYTHON_RESOURCE)?,
            script: resource(handle, scrapers::SCRIPT_RESOURCE)?,
            data: paths.data.join("sources"),
            logs: log_dir.clone(),
        },
    );
    std::fs::create_dir_all(paths.data.join("sources")).map_err(|e| fail(e.to_string()))?;
    let _ = handle.state::<SourcesSlot>().0.set(Arc::clone(&sources));
    let telling = Arc::clone(&sources);
    let on_settings = move |settings: scrapers::Settings| telling.settings_changed(settings);
    let notices = handle.clone();
    let on_notice = move |notice: notify::Notice| {
        let _ = notices.notification().builder().title("LexCraft").body(notice.text).show();
    };
    let asking = online.clone();
    let on_needed = move |reason: sidecar::AccessReason| {
        if let Some(online) = &asking {
            online.needed(reason);
        }
    };
    let routing = Arc::clone(&mcp);
    let on_mcp = move |event: mcp::Event| routing.dispatch(event);
    let dialogs = handle.clone();
    let picker = pick::Picker::new(move |request| choose_file(&dialogs, request), |name| archive::entry(name).and_then(|entry| archive::saved(&entry)));
    // The password of an archive the lawyer asked to keep (lexcraft-core's «Esporta tutto»): an item of its own, off the
    // thread that reads the server.
    let on_archive = move |request: archive::Request| {
        std::thread::spawn(move || {
            if !archive::entry(&request.name).is_some_and(|entry| archive::save(&entry, &request)) {
                eprintln!("[lexcraft] the archive's password was not kept in the keychain");
            }
        });
    };
    let asked = Arc::clone(&picker);
    let on_pick = move |request: pick::Request| asked.dispatch(request);
    // «Cancella i dati di questo computer» (T201): what to delete is read now, as this launch uses it.
    let wiping = handle.clone();
    let places = wipe::Places { folders: wiped_places(handle, &paths.data), practices: paths.folder.clone() };
    let places = Arc::new(Mutex::new(Some((places, service.clone(), online.clone()))));
    let on_wipe = move |request: wipe::Request| {
        // Once: the first line takes what to delete. Off the thread that reads the server, which the stop waits for.
        let Some((places, service, online)) = places.lock().unwrap().take() else { return };
        let handle = wiping.clone();
        std::thread::spawn(move || wipe_computer(&handle, request, &places, &service, online.as_ref()));
    };
    // The page's part in connecting an account (T201): each line is the lawyer's click, handled off the reading thread.
    let accounting = handle.clone();
    let calculators = paths.data.join(account::CALCULATORS_FOLDER);
    let on_account = move |line: account::Line| {
        let handle = accounting.clone();
        let calculators = calculators.clone();
        std::thread::spawn(move || match line {
            account::Line::SignOut => sign_out_online(&handle),
            account::Line::OpenCalculators => {
                // A folder, never a link to one.
                if !std::fs::symlink_metadata(&calculators).is_ok_and(|found| found.is_dir()) {
                    return;
                }
                if let Err(error) = handle.opener().open_path(calculators.to_string_lossy(), None::<&str>) {
                    eprintln!("[lexcraft] could not show the calculators' folder: {error}");
                }
            }
            account::Line::CheckUpdates => {
                // The server offers it only where the build updates itself (`LEXCRAFT_APP_UPDATES`): checked again.
                if updater::enabled() {
                    updater::check_now(&handle);
                }
            }
            account::Line::ChooseSources => {
                let slot = handle.state::<SourcesSlot>();
                if let Some(sources) = slot.0.get() {
                    sources.choose(true);
                }
            }
            account::Line::ClearSources => {
                let slot = handle.state::<SourcesSlot>();
                let Some(sources) = slot.0.get() else { return };
                let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                match sources.clear_data(stamp) {
                    Ok(()) => {}
                    Err(scrapers::Cleared::NotOnline) => eprintln!("[lexcraft] the local sources' data: kept, the sources are read on the computer"),
                    Err(scrapers::Cleared::Partly(why)) => {
                        eprintln!("[lexcraft] the local sources' data: {why}");
                        let _ = handle.notification().builder().title("LexCraft").body("Una parte dei dati delle fonti locali è rimasta: sarà tolta al prossimo avvio di LexCraft.").show();
                    }
                }
            }
        });
    };
    let server = match sidecar::start(&paths, &key, &launch, on_notice, on_needed, on_pick, on_mcp, on_open_web, on_settings, on_wipe, on_account, on_archive) {
        Ok(server) => server,
        Err(sidecar::StartError::Exited { stderr, .. }) if stderr.contains("another LexCraft process") => {
            return Err("LexCraft è già aperto su questo computer.".into())
        }
        Err(sidecar::StartError::Exited { code, stderr }) => return Err(fail(format!("the server exited ({code:?}) before READY: {stderr}"))),
        Err(error) => return Err(fail(format!("{error:?}"))),
    };
    if let Some(online) = &online {
        online.attach(server.input());
    }
    mcp.attach(server.input());
    picker.attach(server.input());
    sources.attach(server.input());
    let window = handle.get_webview_window("main").ok_or_else(|| fail("no main window".into()))?;
    for (name, value) in window::exchange(server.port, &launch).map_err(fail)? {
        window.set_cookie(window::window_cookie(name, value)).map_err(|e| fail(e.to_string()))?;
    }
    *port.lock().unwrap() = Some(server.port);
    // The practices first (G-789), on the server's exact origin.
    let page = window::first_page(server.port).map_err(|e| fail(e))?;
    window.navigate(page).map_err(|e| fail(e.to_string()))?;
    sources.window_ready();
    Ok(server)
}

/// The folders «Cancella i dati di questo computer» removes whole, in the lawyer's words (T201): the data folder; in a
/// release build also the config folder and the logs. A development run on a folder of its own (`dev_run`) removes
/// that folder alone. On Windows the window's own data (WebView2's `EBWebView`) sits in the data folder and stays open
/// while the window lives: it is spared, and cleared with the window's storage.
fn wiped_places(handle: &AppHandle, data: &std::path::Path) -> Vec<wipe::Place> {
    let spare = if cfg!(windows) { vec!["EBWebView"] } else { vec![] };
    let mut places = vec![wipe::Place { what: "l'archivio delle pratiche, i documenti e le copie", folder: data.to_path_buf(), spare }];
    if dev_run().is_none() {
        if let Ok(folder) = handle.path().app_config_dir() {
            places.push(wipe::Place { what: "le impostazioni di questo computer", folder, spare: vec![] });
        }
        if let Ok(folder) = handle.path().app_log_dir() {
            places.push(wipe::Place { what: "i registri", folder, spare: vec![] });
        }
    }
    places
}

fn wiped_folders(handle: &AppHandle, data: &std::path::Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = wiped_places(handle, data).into_iter().map(|place| place.folder).collect();
    // The local sources' data cleared from the page (T201): what stayed of it sits beside the scrapers' own folder.
    folders.push(data.join("sources"));
    folders
}

/// The deletion itself (T201, `wipe.rs`): the manifest of the practices' folder read, the online access revoked at
/// LexCraft when the network allows, the server stopped, the steps in order, the window's storage cleared, then the app
/// starts again as at its first launch. What failed or remained is said in a dialog first.
fn wipe_computer(handle: &AppHandle, request: wipe::Request, places: &wipe::Places, service: &str, online: Option<&online::Online>) {
    let tell = |text: &str| {
        handle.dialog().message(text).title("LexCraft").kind(MessageDialogKind::Warning).blocking_show();
    };
    // A trial must never reach the installed app's data or keys: LEXCRAFT_DATA_DIR and LEXCRAFT_KEY_SERVICE go together.
    if wipe::trial_reaches_real_things(cfg!(debug_assertions), dev_run().is_some(), service) {
        eprintln!("[lexcraft] wipe: refused in a development run without both LEXCRAFT_DATA_DIR and LEXCRAFT_KEY_SERVICE");
        tell("Prova di sviluppo: servono insieme LEXCRAFT_DATA_DIR e LEXCRAFT_KEY_SERVICE. Nessun dato è stato cancellato.");
        // The server already stopped the folder's writer for the manifest: a restart starts it again.
        handle.restart();
    }
    // The manifest is in the data folder: read before anything is deleted. Without it nothing is.
    let manifest = match (request.folders, &places.practices, places.folders.first()) {
        (true, Some(_), Some(data)) => match wipe::read_manifest(&data.folder) {
            Ok(manifest) => Some(manifest),
            Err(why) => {
                eprintln!("[lexcraft] wipe: {why}");
                tell("LexCraft non ha trovato l'elenco dei file delle cartelle delle pratiche: nessun dato è stato cancellato. Riprova da Impostazioni → Dati e privacy, oppure togli la casella «Cancella anche le cartelle delle pratiche».");
                handle.restart();
            }
        },
        _ => None,
    };
    if let Some(online) = online {
        online.revoke(std::time::Duration::from_secs(10));
    }
    stop_server(handle);
    let mut keys = Vec::new();
    for (account, what) in [(online::ACCOUNT, "l'accesso a LexCraft online salvato"), (key::ACCOUNT, "la chiave nel portachiavi")] {
        match key::entry(service, account) {
            Ok(entry) => keys.push(wipe::Key { what, entry }),
            Err(why) => eprintln!("[lexcraft] wipe: the keychain item {account}: {why}"),
        }
    }
    let report = if keys.len() == 2 {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        wipe::run(places, request, manifest.as_ref(), &keys, stamp)
    } else {
        // The keychain cannot be reached: nothing is deleted, so nothing is left half done.
        wipe::Report { deleted: vec![], remained: vec!["tutti i dati: il portachiavi non risponde".to_owned()], failed: true }
    };
    // The window's storage goes with the data and the keys, even when a file of the practices' folder stayed.
    if report.deleted.iter().any(|what| what == "la chiave nel portachiavi") {
        if let Some(window) = handle.get_webview_window("main") {
            match window.clear_all_browsing_data() {
                // Queued, not awaited, by the web view: a moment for it before the process ends.
                Ok(()) => std::thread::sleep(std::time::Duration::from_millis(1500)),
                Err(why) => eprintln!("[lexcraft] wipe: the window's storage: {why}"),
            }
        }
    }
    if let Some(text) = wipe::message(&report) {
        tell(&text);
    }
    handle.restart();
}

/// The online sign-in, if this build has an origin and the keychain and config folder are there. Also placed in the
/// slot the menu reads. A development run keeps its registration in its own data folder, not the computer's.
fn start_online(handle: &AppHandle, service: &str) -> Option<(oauth::Origin, online::Online)> {
    let origin = online::build_origin()?;
    let config = dev_run().or_else(|| handle.path().app_config_dir().ok())?;
    match online::Online::start(handle, origin.clone(), service, config) {
        Ok(online) => {
            let _ = handle.state::<OnlineSlot>().0.set(online.clone());
            Some((origin, online))
        }
        Err(why) => {
            eprintln!("[lexcraft] online: {why}");
            None
        }
    }
}

/// The WebDriver's browser arguments, in a development run only (the UI smoke test, `scripts/ui-smoke.mjs`).
/// msedgedriver turns on the WebView's remote debugging through WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS, but wry always
/// sets the WebView2 arguments itself, so the variable is not applied and the driver never attaches. In a development
/// run they are added to wry's own defaults, which a window given arguments of its own no longer gets. A release build
/// never reads the variable: its window is never opened to a debugger this way.
fn driver_browser_args() -> Option<String> {
    if !cfg!(windows) || dev_run().is_none() {
        return None;
    }
    let extra = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").ok().filter(|args| !args.trim().is_empty())?;
    Some(format!("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"))
}

/// A development run on a data folder of its own (LEXCRAFT_DATA_DIR, debug builds only): it touches nothing of the
/// computer's own LexCraft (no login item, no question about the practices' folder). A release build never reads it.
fn dev_run() -> Option<PathBuf> {
    if cfg!(debug_assertions) {
        std::env::var_os("LEXCRAFT_DATA_DIR").map(PathBuf::from)
    } else {
        None
    }
}

/// Node, beside the shell's own executable, where Tauri puts an external binary. A development build may point
/// elsewhere with LEXCRAFT_NODE; a release build never reads it.
fn node_path() -> PathBuf {
    if cfg!(debug_assertions) {
        if let Some(path) = std::env::var_os("LEXCRAFT_NODE") {
            return PathBuf::from(path);
        }
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name(if cfg!(windows) { "node.exe" } else { "node" })
}

/// A resource the app ships (src-tauri/resources, task 6). A development build may point elsewhere with
/// LEXCRAFT_RESOURCES; a release build never reads it.
fn resource(handle: &AppHandle, relative: &str) -> Result<PathBuf, String> {
    if cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os("LEXCRAFT_RESOURCES") {
            return Ok(PathBuf::from(dir).join(relative));
        }
    }
    handle.path().resource_dir().map(|dir| dir.join(relative)).map_err(|e| e.to_string())
}

/// Shows a message on the shell's own starting page (a local page, never the server's).
fn show_on_start_page(handle: &AppHandle, message: &str) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.eval(&format!("document.querySelector('p').textContent = {};", js_string(message)));
    }
}

/// A JavaScript string literal for any text.
fn js_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '<' => out.push_str("\\u003c"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether the app runs from a place it cannot stay (macOS): a mounted disk image (/Volumes/…), or the random,
/// read-only copy Gatekeeper runs a quarantined app from (App Translocation). A login item there would point at a
/// path that goes away.
fn unsettled(exe: &std::path::Path) -> bool {
    cfg!(target_os = "macos") && (exe.starts_with("/Volumes") || exe.components().any(|part| part.as_os_str() == "AppTranslocation"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_disk_image_or_a_translocated_copy_is_no_place_for_a_login_item() {
        use std::path::Path;
        let on_mac = cfg!(target_os = "macos");
        assert_eq!(super::unsettled(Path::new("/Volumes/LexCraft/LexCraft.app/Contents/MacOS/lexcraft")), on_mac);
        assert_eq!(
            super::unsettled(Path::new("/private/var/folders/x/T/AppTranslocation/0A1B/d/LexCraft.app/Contents/MacOS/lexcraft")),
            on_mac
        );
        assert!(!super::unsettled(Path::new("/Applications/LexCraft.app/Contents/MacOS/lexcraft")));
        assert!(!super::unsettled(Path::new("/Users/a/Applications/LexCraft.app/Contents/MacOS/lexcraft")));
    }

    #[test]
    fn js_string_escapes_what_would_break_out() {
        assert_eq!(super::js_string("a\"b\\c\nd</p>"), "\"a\\\"b\\\\c\\nd\\u003c/p>\"");
        assert_eq!(super::js_string("è già aperto"), "\"è già aperto\"");
    }
}
