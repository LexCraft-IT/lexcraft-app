// LexCraft for the desktop (G-612, G-615): the shell. It starts lexcraft-core's local server on the lawyer's
// encrypted file and shows lexcraft-web in its window (docs/plans/m2-shell.md). Task 1: the window and nothing else.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod key;

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("LexCraft could not start");
}
