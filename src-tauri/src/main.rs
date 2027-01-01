#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    diskpaw::startup::run(tauri::generate_context!());
}
