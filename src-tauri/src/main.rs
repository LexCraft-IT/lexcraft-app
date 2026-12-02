// LexCraft for the desktop (G-612, G-615): the shell. It starts lexcraft-core's local server on the lawyer's
// encrypted file and shows lexcraft-web in its window (docs/plans/m2-shell.md).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod key;
mod sidecar;
mod window;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, RunEvent, Url, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;

/// The running server.
#[derive(Default)]
struct Running(Mutex<Option<sidecar::Server>>);

/// The server's port once READY: the only origin, beside the starting page, the window may show.
type ServerPort = Arc<Mutex<Option<u16>>>;

fn main() {
    let app = tauri::Builder::default()
        // First, as the plugin asks: a second launch focuses this window instead of starting another server.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .manage(Running::default())
        .setup(|app| {
            let port: ServerPort = Arc::default();
            let (on_nav, on_new) = (app.handle().clone(), app.handle().clone());
            let (nav_port, new_port) = (Arc::clone(&port), Arc::clone(&port));
            // Built here, not from tauri.conf.json, for its two guards on every navigation and every new window.
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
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
    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(server) = handle.state::<Running>().0.lock().unwrap().take() {
                server.stop();
            }
        }
    });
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
    let mut service = key::SERVICE.to_owned();
    // A development build may run on a data folder and a keychain item of its own; a release build never reads these.
    if cfg!(debug_assertions) {
        if let Some(dir) = std::env::var_os("LEXCRAFT_DATA_DIR") {
            data = PathBuf::from(dir);
        }
        if let Ok(name) = std::env::var("LEXCRAFT_KEY_SERVICE") {
            service = name;
        }
    }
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
    let paths = sidecar::Paths { node: node_path(), main: resource(handle, "server/main.cjs")?, web: resource(handle, "web")?, data, log: log.clone() };
    let server = match sidecar::start(&paths, &key, &launch) {
        Ok(server) => server,
        Err(sidecar::StartError::Exited { stderr, .. }) if stderr.contains("another LexCraft process") => {
            return Err("LexCraft è già aperto su questo computer.".into())
        }
        Err(sidecar::StartError::Exited { code, stderr }) => return Err(fail(format!("the server exited ({code:?}) before READY: {stderr}"))),
        Err(error) => return Err(fail(format!("{error:?}"))),
    };
    let window = handle.get_webview_window("main").ok_or_else(|| fail("no main window".into()))?;
    for (name, value) in window::exchange(server.port, &launch).map_err(fail)? {
        window.set_cookie(window::window_cookie(name, value)).map_err(|e| fail(e.to_string()))?;
    }
    *port.lock().unwrap() = Some(server.port);
    let page = Url::parse(&format!("http://127.0.0.1:{}/", server.port)).map_err(|e| fail(e.to_string()))?;
    window.navigate(page).map_err(|e| fail(e.to_string()))?;
    Ok(server)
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

#[cfg(test)]
mod tests {
    #[test]
    fn js_string_escapes_what_would_break_out() {
        assert_eq!(super::js_string("a\"b\\c\nd</p>"), "\"a\\\"b\\\\c\\nd\\u003c/p>\"");
        assert_eq!(super::js_string("è già aperto"), "\"è già aperto\"");
    }
}
