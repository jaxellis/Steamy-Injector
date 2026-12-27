#![cfg_attr(windows, windows_subsystem = "windows")]
// The Windows-only modules are what use parts of config/cdp; keep Linux test builds quiet.
#![cfg_attr(not(windows), allow(dead_code))]

#[macro_use]
mod dbg_log;

mod cdp;
mod config;
mod folders;
mod js;
mod skin;
mod theme;

#[cfg(windows)]
mod steam;
#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    ui::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Steamy Injector only runs on Windows");
}
