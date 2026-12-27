//! Optional debug log (`%APPDATA%\Steamy Injector\steamy-injector.log`). Off unless `debug_log` is true in config.json
//! (or ticked in the tray menu). When off, `dlog!` costs one atomic load and writes nothing.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static ON: AtomicBool = AtomicBool::new(false);
const MAX_BYTES: u64 = 2 * 1024 * 1024;

pub fn path() -> Option<PathBuf> {
    Some(crate::config::Config::path()?.with_file_name("steamy-injector.log"))
}

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn set_enabled(on: bool) {
    let was = ON.swap(on, Ordering::Relaxed);
    if on && !was {
        write("---- logging enabled ----");
    }
}

pub fn write(msg: &str) {
    if !enabled() {
        return;
    }
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    else {
        return;
    };
    if f.metadata().is_ok_and(|m| m.len() >= MAX_BYTES) {
        drop(f);
        if std::fs::remove_file(&p).is_err() {
            return;
        }
        let Ok(new_file) = std::fs::File::create_new(&p) else {
            return;
        };
        f = new_file;
    }
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let s = d.as_secs() % 86_400;
    let _ = writeln!(
        f,
        "[{:02}:{:02}:{:02}.{:03} UTC] {msg}",
        s / 3600,
        s / 60 % 60,
        s % 60,
        d.subsec_millis()
    );
}

macro_rules! dlog {
    ($($arg:tt)*) => {
        if $crate::dbg_log::enabled() {
            $crate::dbg_log::write(&format!($($arg)*));
        }
    };
}
