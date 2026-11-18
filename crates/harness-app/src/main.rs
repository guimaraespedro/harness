// No console window on other platforms; on macOS this is a normal app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    harness_app::run();
}
