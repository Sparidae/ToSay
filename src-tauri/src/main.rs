#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--apply-update") {
        tosay_lib::updater::run_apply_update_cli(&args);
    } else if args.iter().any(|arg| arg == "--ui") {
        tosay_lib::ui_app::run_ui();
    } else {
        tosay_lib::win32::daemon::run_daemon();
    }
}
