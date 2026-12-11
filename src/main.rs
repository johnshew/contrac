#![cfg_attr(not(test), windows_subsystem = "windows")]

use anyhow::Result;
use chrono::Local;

mod chart_d2d;
mod chart_model;
mod engine;
mod settings;
mod startup;
mod stats;
mod tray;
mod ui_layout;
mod ui_locale;
mod ui_theme;
mod ui_win32;
mod utils;

fn main() -> Result<()> {
    utils::install_panic_hook();
    let _single_instance = match ui_win32::acquire_single_instance() {
        Some(guard) => guard,
        None => return Ok(()),
    };
    // Until the saved settings are read, the logs go to Documents.
    utils::set_crash_folder(engine::documents_dir().ok());
    let hostname = utils::host_name().to_string_lossy().into_owned();
    ui_win32::run(engine::Engine::new(&hostname, Local::now()))
}
