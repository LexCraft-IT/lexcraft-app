// LexCraft for the desktop (G-612, G-615): the shell. It starts lexcraft-core's local server on the lawyer's
// encrypted file and shows lexcraft-web in its window (docs/plans/m2-shell.md).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod key;
mod sidecar;

use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, RunEvent};

/// The running server and the launch secret the window's exchange will use (task 5).
#[derive(Default)]
#[allow(dead_code)] // the launch secret is read by the window's exchange, task 5
struct Running(Mutex<Option<(sidecar::Server, String)>>);

fn main() {
    let app = tauri::Builder::default()
        // First, as the plugin asks: a second launch focuses this window instead of starting another server.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .manage(Running::default())
        .setup(|app| {
            let handle = app.handle().clone();
            // Off the main thread: the keychain may ask, and the server takes a moment to be READY.
            std::thread::spawn(move || match start(&handle) {
                Ok(running) => *handle.state::<Running>().0.lock().unwrap() = Some(running),
                Err(message) => show_on_start_page(&handle, &message),
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("LexCraft could not start");
    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some((server, _)) = handle.state::<Running>().0.lock().unwrap().take() {
                server.stop();
            }
        }
    });
}

/// The key, a launch secret, and the server READY on the app's local data folder.
fn start(handle: &AppHandle) -> Result<(sidecar::Server, String), String> {
    let log_dir = handle.path().app_log_dir().map_err(|e| e.to_string())?;
    let log = log_dir.join("server.log");
    let fail = |detail: String| {
        eprintln!("[lexcraft] {detail}");
        format!("LexCraft non è riuscito ad avviarsi. Il registro è in {}.", log.display())
    };
    // The local folder, never the roaming one on Windows: a SQLite file must not roam with a profile.
    let data = handle.path().app_local_data_dir().map_err(|e| fail(e.to_string()))?;
    key::use_system_store().map_err(|e| fail(e.to_string()))?;
    let entry = key::key_entry(key::SERVICE).map_err(|e| fail(e.to_string()))?;
    let key = match key::database_key(&entry, data.join("lexcraft.db").exists()) {
        Ok(key) => key,
        Err(key::KeyError::MissingForExistingData) => {
            return Err("La chiave che apre i dati di LexCraft non è nel portachiavi: i dati restano dove sono, ma senza la chiave non si possono aprire.".into())
        }
        Err(error) => return Err(fail(error.to_string())),
    };
    let launch = key::launch_secret().map_err(|e| fail(e.to_string()))?;
    let paths = sidecar::Paths { node: node_path(), main: resource(handle, "server/main.cjs")?, web: resource(handle, "web")?, data, log: log.clone() };
    match sidecar::start(&paths, &key, &launch) {
        Ok(server) => Ok((server, launch)),
        Err(sidecar::StartError::Exited { stderr, .. }) if stderr.contains("another LexCraft process") => {
            Err("LexCraft è già aperto su questo computer.".into())
        }
        Err(sidecar::StartError::Exited { code, stderr }) => Err(fail(format!("the server exited ({code:?}) before READY: {stderr}"))),
        Err(error) => Err(fail(format!("{error:?}"))),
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

#[cfg(test)]
mod tests {
    #[test]
    fn js_string_escapes_what_would_break_out() {
        assert_eq!(super::js_string("a\"b\\c\nd</p>"), "\"a\\\"b\\\\c\\nd\\u003c/p>\"");
        assert_eq!(super::js_string("è già aperto"), "\"è già aperto\"");
    }
}
