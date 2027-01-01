//! The injector worker: finds Steam, makes sure its debug port is open, runs a CDP session, and reacts to
//! commands from the tray UI. All waiting is blocking (channel timeouts / socket reads), no busy loops.

use crate::cdp::{self, Options, Theme};
use crate::config::Config;
use crate::skin::Skin;
use crate::{folders, js, sys};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the tray window when the status text changes.
pub const WM_STATUS: u32 = WM_APP + 2;

/// How often to look for `steam.exe` while Steam isn't running.
const IDLE_POLL: Duration = Duration::from_secs(4);
/// After `steamwebhelper.exe` shows up, how long the debug port may stay closed before Steam is restarted.
const ENDPOINT_GRACE: Duration = Duration::from_secs(12);
const MAX_FORCED_RESTARTS: u32 = 2;

pub enum Cmd {
    /// Drop the connection and inject everything again (also reloads skin.json).
    Reconnect,
    /// Reconnect, then reload Steam's UI.
    ReloadUi,
    RestartSteam,
    Quit,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// State shared between the tray UI thread and the injector thread.
pub struct Shared {
    cfg: Mutex<Option<Config>>,
    tx: Sender<Cmd>,
    /// Shared handle to the socket on which the injector is blocked.
    interrupt: Mutex<Option<Arc<TcpStream>>>,
    status: Mutex<String>,
    /// HWND of the tray window (as usize) that gets `WM_STATUS`.
    notify: AtomicUsize,
}

impl Shared {
    pub fn new(cfg: Option<Config>) -> (Arc<Self>, Receiver<Cmd>) {
        crate::dbg_log::set_enabled(cfg.as_ref().is_some_and(|c| c.debug_log));
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Self {
            cfg: Mutex::new(cfg),
            tx,
            interrupt: Mutex::new(None),
            status: Mutex::new("Starting".into()),
            notify: AtomicUsize::new(0),
        });
        (shared, rx)
    }

    pub fn config(&self) -> Option<Config> {
        lock(&self.cfg).clone()
    }

    pub fn update_config(&self, f: impl FnOnce(&mut Config)) {
        let mut cfg = lock(&self.cfg);
        let Some(mut next) = cfg.clone() else { return };
        f(&mut next);
        if next.save().is_err() {
            *cfg = None;
            crate::dbg_log::set_enabled(false);
            self.set_status("Could not save config.json. Check permissions and re-inject");
            drop(cfg);
            self.send(Cmd::Reconnect);
            return;
        }
        crate::dbg_log::set_enabled(next.debug_log);
        *cfg = Some(next);
    }

    /// Re-read config.json (picks up manual edits).
    pub fn reload_config(&self) {
        let cfg = Config::load();
        crate::dbg_log::set_enabled(cfg.as_ref().is_some_and(|c| c.debug_log));
        *lock(&self.cfg) = cfg;
    }

    pub fn status(&self) -> String {
        lock(&self.status).clone()
    }

    pub fn set_notify_window(&self, hwnd: usize) {
        self.notify.store(hwnd, Ordering::Release);
    }

    fn set_status(&self, text: impl Into<String>) {
        let text = text.into();
        {
            let mut s = lock(&self.status);
            if *s == text {
                return;
            }
            dlog!("status: {text}");
            *s = text;
        }
        let hwnd = self.notify.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: PostMessageW is safe to call from any thread with any window handle value.
            unsafe {
                PostMessageW(hwnd as _, WM_STATUS, 0, 0);
            }
        }
    }

    /// Queue a command and break the injector out of its blocking socket read.
    /// (The command is sent *before* the socket is touched; the worker checks the queue *after* publishing
    /// the socket, so a command can never be missed.)
    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
        let interrupt = lock(&self.interrupt).clone();
        if let Some(stream) = interrupt {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

// ---- Steam paths and launching ----------------------------------------------------------------

pub fn steam_dir(cfg: &Config) -> Option<PathBuf> {
    let configured = cfg.steam_dir.trim();
    if !configured.is_empty() {
        return Path::new(configured)
            .is_absolute()
            .then(|| PathBuf::from(configured.replace('/', "\\")));
    }
    sys::steam_path_from_registry()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Folders inside `Steam\steamui\skins`.
pub fn list_skins(cfg: &Config) -> Vec<String> {
    let Some(dir) = steam_dir(cfg) else {
        return Vec::new();
    };
    let mut skins: Vec<String> = std::fs::read_dir(dir.join("steamui").join("skins"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| crate::config::valid_component(name))
        .collect();
    skins.sort_by_cached_key(|s| s.to_lowercase());
    skins
}

fn is_flag(arg: &str, name: &str) -> bool {
    arg.starts_with('-')
        && arg
            .split_once('=')
            .map_or(arg, |(flag, _)| flag)
            .trim_start_matches('-')
            .eq_ignore_ascii_case(name)
}

fn launch_args(cfg: &Config) -> Option<Vec<String>> {
    if cfg.cef_port == 0 {
        return None;
    }
    let mut args = vec![
        "-cef-enable-debugging".into(),
        "-devtools-port".into(),
        cfg.cef_port.to_string(),
    ];
    let mut extra = sys::split_args(&cfg.steam_launch_args)?
        .into_iter()
        .peekable();
    while let Some(arg) = extra.next() {
        if is_flag(&arg, "cef-enable-debugging") {
            continue;
        }
        if is_flag(&arg, "devtools-port") {
            if !arg.contains('=') && extra.peek().is_some_and(|s| !s.starts_with('-')) {
                extra.next();
            }
            continue;
        }
        args.push(arg);
    }
    Some(args)
}

fn launch_steam(cfg: &Config, dir: &Path) -> bool {
    let mut cmd = Command::new(dir.join("steam.exe"));
    cmd.current_dir(dir);
    let Some(args) = launch_args(cfg) else {
        return false;
    };
    cmd.args(args);
    dlog!("launching Steam on port {}", cfg.cef_port);
    let ok = cmd.spawn();
    dlog!("launch result: {:?}", ok.as_ref().map(|c| c.id()));
    ok.is_ok()
}

// ---- Worker ------------------------------------------------------------------------------------

pub fn spawn(shared: Arc<Shared>, rx: Receiver<Cmd>) {
    let worker = Worker {
        sh: shared,
        rx,
        reload_ui: false,
        forced_restarts: 0,
        startup_done: false,
    };
    let _ = std::thread::Builder::new()
        .name("injector".into())
        .stack_size(1 << 20)
        .spawn(move || worker.run());
}

enum Flow {
    Continue,
    Quit,
}

enum Endpoint {
    Url(String),
    /// Steam exited, was replaced, or configuration changed while waiting.
    Gone,
    Restarted,
    Quit,
}

struct Worker {
    sh: Arc<Shared>,
    rx: Receiver<Cmd>,
    reload_ui: bool,
    forced_restarts: u32,
    startup_done: bool,
}

impl Worker {
    fn apply(&mut self, cmd: Cmd) -> Flow {
        match cmd {
            Cmd::Quit => return Flow::Quit,
            Cmd::ReloadUi => self.reload_ui = true,
            Cmd::RestartSteam => return self.restart_steam(None),
            Cmd::Reconnect => {}
        }
        Flow::Continue
    }

    fn drain(&mut self) -> Flow {
        while let Ok(cmd) = self.rx.try_recv() {
            if let Flow::Quit = self.apply(cmd) {
                return Flow::Quit;
            }
        }
        Flow::Continue
    }

    /// A command invalidates any config/port snapshot used before the wait.
    fn wait_or_command(&mut self, dur: Duration) -> Option<Flow> {
        match self.rx.recv_timeout(dur) {
            Ok(cmd) => Some(self.apply(cmd)),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Flow::Quit),
        }
    }

    fn sleep(&mut self, dur: Duration) -> Flow {
        self.wait_or_command(dur).unwrap_or(Flow::Continue)
    }

    fn session_ended(&mut self, reason: &str) -> Option<Flow> {
        *lock(&self.sh.interrupt) = None;
        // Shared::send queues the command before shutting down the socket.
        // Handle that command before publishing any transport error to the tray.
        if let Ok(cmd) = self.rx.try_recv() {
            return Some(self.apply(cmd));
        }
        dlog!("Disconnected: {reason}");
        self.sh.set_status("Disconnected from Steam. Retrying…");
        None
    }

    fn run(mut self) {
        loop {
            if let Flow::Quit = self.drain() {
                return;
            }
            let Some(cfg) = self.sh.config() else {
                self.sh
                    .set_status("Check config.json and choose Re-inject now");
                match self.rx.recv() {
                    Ok(cmd) => {
                        if let Flow::Quit = self.apply(cmd) {
                            return;
                        }
                    }
                    Err(_) => return,
                }
                continue;
            };
            let procs = sys::steam_procs();
            let Some(pid) = procs.steam else {
                if !self.startup_done {
                    self.startup_done = true;
                    if cfg.run_steam_on_start
                        && steam_dir(&cfg).is_some_and(|dir| launch_steam(&cfg, &dir))
                    {
                        self.sh.set_status("Starting Steam");
                    }
                }
                self.sh.set_status("Waiting for Steam");
                if let Flow::Quit = self.sleep(IDLE_POLL) {
                    return;
                }
                continue;
            };
            self.startup_done = true;
            dlog!(
                "steam.exe pid {pid}, webhelper running: {}",
                procs.webhelper
            );

            let Some(rel) = cfg.relative_skin_dir().filter(|_| cfg.cef_port != 0) else {
                self.sh
                    .set_status("Invalid selected_skin or cef_port in config.json");
                if let Flow::Quit = self.sleep(IDLE_POLL) {
                    return;
                }
                continue;
            };
            if !cfg.inject_css && !cfg.inject_js && !self.reload_ui {
                self.sh
                    .set_status("Injection disabled (CSS and JS are off)");
                match self.rx.recv() {
                    Ok(cmd) => {
                        if let Flow::Quit = self.apply(cmd) {
                            return;
                        }
                    }
                    Err(_) => return,
                }
                continue;
            }

            let Some(dir) = steam_dir(&cfg) else {
                self.sh
                    .set_status("Set steam_dir to your Steam installation in config.json");
                if let Flow::Quit = self.sleep(IDLE_POLL) {
                    return;
                }
                continue;
            };
            let url = match self.wait_for_endpoint(&cfg, pid, &dir) {
                Endpoint::Url(u) => u,
                Endpoint::Gone | Endpoint::Restarted => continue,
                Endpoint::Quit => return,
            };
            self.forced_restarts = 0;
            dlog!("debug endpoint verified");

            if cfg.initial_injection_delay_secs > 0 {
                self.sh.set_status("Waiting before injecting");
                match self
                    .wait_or_command(Duration::from_secs(cfg.initial_injection_delay_secs.into()))
                {
                    Some(Flow::Quit) => return,
                    Some(Flow::Continue) => continue,
                    None => {}
                }
            }

            let css_files = cfg
                .css_folders
                .selected()
                .filter(|_| cfg.inject_css)
                .map(|path| folders::load(path, true));
            let js_files = cfg
                .js_folders
                .selected()
                .filter(|_| cfg.inject_js)
                .map(|path| folders::load(path, false));
            let connected_status = match (
                css_files.as_ref().is_some_and(folders::Files::is_empty),
                js_files.as_ref().is_some_and(folders::Files::is_empty),
            ) {
                (true, true) => "Connected to Steam. No supported files in selected folders",
                (true, false) => "Connected to Steam. No supported CSS in selected folder",
                (false, true) => "Connected to Steam. No supported JS in selected folder",
                (false, false) => "Connected to Steam",
            };
            let skin = if (cfg.inject_css && css_files.is_none())
                || (cfg.inject_js && js_files.is_none())
            {
                Skin::load(&dir.join("steamui").join(&rel))
            } else {
                Skin::defaults()
            };
            let theme = cfg.use_app_theme.then(|| {
                let t = sys::system_theme();
                Theme {
                    dark: t.dark,
                    css: js::accent_css(&t.accents),
                }
            });
            let opts = Options {
                retry_interval_secs: cfg.injection_retry_interval_secs,
                css: cfg.inject_css,
                js: cfg.inject_js,
                css_files,
                js_files,
                theme,
                rel_skin_dir: rel,
                reload_ui: self.reload_ui,
            };

            let started = Instant::now();
            match cdp::connect_checked(&url, skin, opts, &|s| sys::steam_peer(s, pid, &dir)) {
                Ok((mut session, interrupt)) => {
                    *lock(&self.sh.interrupt) = Some(interrupt);
                    // A command may have arrived before the socket was published.
                    if let Ok(cmd) = self.rx.try_recv() {
                        *lock(&self.sh.interrupt) = None;
                        if let Flow::Quit = self.apply(cmd) {
                            return;
                        }
                        continue;
                    }
                    self.reload_ui = false;
                    self.sh.set_status(connected_status);
                    let reason = session.run();
                    drop(session);
                    match self.session_ended(&reason) {
                        Some(Flow::Continue) => continue,
                        Some(Flow::Quit) => return,
                        None => {}
                    }
                }
                Err(e) => self.sh.set_status(format!("Could not connect: {e}")),
            }
            // Don't spin if the connection keeps dropping right away.
            if started.elapsed() < Duration::from_secs(2)
                && let Flow::Quit = self.sleep(Duration::from_secs(2))
            {
                return;
            }
        }
    }

    /// Waits until Steam's debug port answers. Restarts Steam only if its command line really lacks
    /// `-cef-enable-debugging`.
    fn wait_for_endpoint(&mut self, cfg: &Config, pid: u32, dir: &Path) -> Endpoint {
        let mut webhelper_since: Option<Instant> = None;
        let began = Instant::now();
        // None = not checked yet, Some(None) = couldn't tell, Some(Some(b)) = has the flag or not
        let mut has_flag: Option<Option<bool>> = None;
        loop {
            let err = match cdp::probe_detail(cfg.cef_port, &|s| sys::steam_peer(s, pid, dir)) {
                Ok(Some(url)) => return Endpoint::Url(url),
                Ok(None) => "closed".to_string(),
                Err(e) => {
                    self.sh.set_status(format!("Port {}: {e}", cfg.cef_port));
                    return match self.sleep(Duration::from_secs(5)) {
                        Flow::Continue => Endpoint::Gone,
                        Flow::Quit => Endpoint::Quit,
                    };
                }
            };
            // A tray command can arrive during a blocking probe.
            if let Ok(cmd) = self.rx.try_recv() {
                return match self.apply(cmd) {
                    Flow::Continue => Endpoint::Gone,
                    Flow::Quit => Endpoint::Quit,
                };
            }
            let procs = sys::steam_procs();
            if procs.steam != Some(pid) {
                return Endpoint::Gone;
            }
            if procs.webhelper {
                webhelper_since.get_or_insert_with(Instant::now);
            } else {
                webhelper_since = None;
            }
            let waited_long = webhelper_since.is_some_and(|t| t.elapsed() > ENDPOINT_GRACE);
            let delay = if waited_long {
                let flag = *has_flag.get_or_insert_with(|| {
                    sys::process_command_line(pid)
                        .and_then(|line| sys::split_args(&line))
                        .map(|args| args.iter().any(|s| is_flag(s, "cef-enable-debugging")))
                });
                if flag == Some(false)
                    && cfg.force_steam_args
                    && self.forced_restarts < MAX_FORCED_RESTARTS
                {
                    // The command-line query can outlive a quit or reconnect.
                    if let Ok(cmd) = self.rx.try_recv() {
                        return match self.apply(cmd) {
                            Flow::Continue => Endpoint::Gone,
                            Flow::Quit => Endpoint::Quit,
                        };
                    }
                    return match self.restart_steam(Some((cfg, pid, dir))) {
                        Flow::Quit => Endpoint::Quit,
                        Flow::Continue => Endpoint::Restarted,
                    };
                }
                let what = match flag {
                    Some(false) => "Steam runs without -cef-enable-debugging",
                    Some(true) => "Steam has the debug flag but the port doesn't answer",
                    None => "Debug port doesn't answer",
                };
                self.sh
                    .set_status(format!("{what} (port {}: {err})", cfg.cef_port));
                Duration::from_secs(5)
            } else {
                self.sh
                    .set_status(format!("Waiting for debug port {} ({err})", cfg.cef_port));
                // Poll quickly while Steam is starting, then back off.
                if began.elapsed() < Duration::from_secs(30) {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(3)
                }
            };
            match self.wait_or_command(delay) {
                Some(Flow::Quit) => return Endpoint::Quit,
                Some(Flow::Continue) => return Endpoint::Gone,
                None => {}
            }
        }
    }

    /// Closes Steam (if running) and starts it again with the debug arguments.
    fn restart_steam(&mut self, automatic: Option<(&Config, u32, &Path)>) -> Flow {
        // Keep the checked settings stable through the shutdown request. A
        // process or installation change invalidates the earlier flag check.
        let settings = lock(&self.sh.cfg);
        let Some(cfg) = settings.as_ref() else {
            return Flow::Continue;
        };
        let Some(dir) = steam_dir(cfg) else {
            self.sh.set_status("Check steam_dir in config.json");
            return Flow::Continue;
        };
        if launch_args(cfg).is_none() {
            self.sh.set_status("Invalid Steam launch settings");
            return Flow::Continue;
        }
        let procs = sys::steam_procs();
        if let Some((snapshot, pid, root)) = automatic {
            if snapshot != cfg || root != dir || procs.steam != Some(pid) || !procs.webhelper {
                return Flow::Continue;
            }
            self.forced_restarts += 1;
        }
        if procs
            .steam
            .is_some_and(|pid| !sys::is_steam_process(pid, &dir))
        {
            self.sh
                .set_status("Cannot verify running Steam installation");
            return Flow::Continue;
        }
        self.sh.set_status(if procs.steam.is_some() {
            "Restarting Steam"
        } else {
            "Starting Steam"
        });
        if procs.steam.is_some() {
            // Never force-kill a PID picked by executable name, even during startup.
            if Command::new(dir.join("steam.exe"))
                .arg("-shutdown")
                .spawn()
                .is_err()
            {
                self.sh.set_status("Could not request Steam shutdown");
                return Flow::Continue;
            }
        }
        drop(settings);
        if procs.steam.is_some() {
            let deadline = Instant::now() + Duration::from_secs(30);
            while sys::steam_procs().steam.is_some() {
                if Instant::now() > deadline {
                    self.sh.set_status("Steam did not exit");
                    return Flow::Continue;
                }
                match self.rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return Flow::Quit,
                    Ok(Cmd::ReloadUi) => self.reload_ui = true,
                    Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                }
            }
        }
        if !self
            .sh
            .config()
            .is_some_and(|cfg| steam_dir(&cfg).as_deref() == Some(&dir) && launch_steam(&cfg, &dir))
        {
            self.sh
                .set_status("Could not start Steam (check steam_dir in config.json)");
        }
        Flow::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_and_restart_agree_on_debug_flag_spellings() {
        for flag in [
            "-cef-enable-debugging",
            "--CEF-ENABLE-DEBUGGING",
            "-cef-enable-debugging=1",
        ] {
            assert!(is_flag(flag, "cef-enable-debugging"));
            let cfg = Config {
                steam_launch_args: flag.into(),
                ..Config::default()
            };
            assert_eq!(launch_args(&cfg), launch_args(&Config::default()));
        }
        for value in [
            "cef-enable-debugging",
            "-cef-enable-debugging-extra",
            "-name=cef-enable-debugging",
        ] {
            assert!(!is_flag(value, "cef-enable-debugging"));
        }
    }

    #[test]
    fn launch_preserves_quoted_values_and_uses_configured_port() {
        let mut cfg = Config {
            steam_launch_args: r#"-silent -devtools-port 9999 -cef-enable-debugging -name "a b" --devtools-port=1234"#.into(),
            ..Config::default()
        };
        assert_eq!(
            launch_args(&cfg).unwrap(),
            [
                "-cef-enable-debugging",
                "-devtools-port",
                "8080",
                "-silent",
                "-name",
                "a b"
            ]
        );
        cfg.cef_port = 0;
        assert!(launch_args(&cfg).is_none());
    }

    #[test]
    fn only_unexpected_disconnects_change_the_tray_status() {
        let (sh, rx) = Shared::new(Some(Config::default()));
        let mut worker = Worker {
            sh,
            rx,
            reload_ui: false,
            forced_restarts: 0,
            startup_done: true,
        };
        let reason = "WebSocket protocol error: Connection reset without closing handshake";
        worker.sh.set_status("Connected to Steam");
        for cmd in [Cmd::Reconnect, Cmd::ReloadUi] {
            worker.sh.send(cmd);
            assert!(matches!(worker.session_ended(reason), Some(Flow::Continue)));
            assert_eq!(worker.sh.status(), "Connected to Steam");
        }
        assert!(worker.reload_ui);
        assert!(worker.session_ended(reason).is_none());
        assert_eq!(worker.sh.status(), "Disconnected from Steam. Retrying…");
    }

    #[test]
    fn commands_interrupt_waits_and_preserve_reload() {
        let (sh, rx) = Shared::new(Some(Config::default()));
        let mut worker = Worker {
            sh,
            rx,
            reload_ui: false,
            forced_restarts: 0,
            startup_done: true,
        };
        assert!(worker.wait_or_command(Duration::ZERO).is_none());
        worker.sh.send(Cmd::ReloadUi);
        assert!(matches!(
            worker.wait_or_command(IDLE_POLL),
            Some(Flow::Continue)
        ));
        assert!(worker.reload_ui);
        worker.sh.send(Cmd::Reconnect);
        assert!(matches!(
            worker.wait_or_command(IDLE_POLL),
            Some(Flow::Continue)
        ));
        assert!(worker.reload_ui);
        worker.sh.send(Cmd::Quit);
        assert!(matches!(
            worker.wait_or_command(IDLE_POLL),
            Some(Flow::Quit)
        ));
    }
}
