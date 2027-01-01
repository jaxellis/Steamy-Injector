//! Tray icon + native popup menu on a hidden window. No UI toolkit: `GetMessageW` blocks until something
//! happens, so the UI thread uses no CPU while idle.

use crate::config::Config;
use crate::folders::{self, FolderList};
use crate::steam::{self, Cmd, Shared, WM_STATUS};
use crate::sys::{self, wide};
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics, HICON,
    HMENU, IMAGE_ICON, KillTimer, LR_SHARED, LoadImageW, MB_ICONWARNING, MF_CHECKED, MF_GRAYED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SM_CXSMICON, SM_CYSMICON, SetForegroundWindow,
    SetTimer, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_CREATE, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
};

const WM_TRAY: u32 = WM_APP + 1;
const TIMER_THEME: usize = 1;

const ID_REINJECT: usize = 1001;
const ID_RELOAD_UI: usize = 1002;
const ID_RESTART_STEAM: usize = 1003;
const ID_CSS: usize = 1010;
const ID_JS: usize = 1011;
const ID_THEME: usize = 1012;
const ID_FORCE_ARGS: usize = 1013;
const ID_RUN_STEAM: usize = 1014;
const ID_LOGIN: usize = 1015;
const ID_DEBUG_LOG: usize = 1016;
const ID_OPEN_SKINS: usize = 1020;
const ID_OPEN_CONFIG: usize = 1021;
const ID_OPEN_LOG: usize = 1022;
const ID_QUIT: usize = 1099;
const ID_ADD_SKIN: usize = 1100;
const ID_ADD_JS: usize = 1101;
const ID_REMOVE_SKIN: usize = 1102;
const ID_REMOVE_JS: usize = 1103;
const ID_FOLLOW_SKIN: usize = 1104;
const ID_CHOICE: usize = 3000;

enum Choice {
    InitialDelay(u32),
    RetryInterval(Option<u32>),
    Skin(String),
    Css(usize),
    Js(usize),
}

struct App {
    shared: Arc<Shared>,
    /// HICON as usize so the static is Send + Sync.
    icon: usize,
}

static APP: OnceLock<App> = OnceLock::new();
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub fn run() {
    if sys::already_running() {
        return;
    }
    let (shared, rx) = Shared::new(Config::load());
    let small_icon = tray_icon();
    let icon = small_icon as usize;
    let _ = APP.set(App {
        shared: shared.clone(),
        icon,
    });
    steam::spawn(shared.clone(), rx);

    // SAFETY: plain Win32 window setup; all pointers outlive the calls, and the message loop runs on this thread.
    unsafe {
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );

        let hinstance = GetModuleHandleW(null());
        let class_name = wide("SteamyInjectorTrayWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: small_icon,
        };
        if RegisterClassExW(&wc) == 0 {
            return;
        }
        // A hidden top-level window (never shown) so we receive broadcasts such as WM_SETTINGCHANGE
        // and TaskbarCreated.
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        shared.set_notify_window(hwnd as usize);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(app) = APP.get() else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_CREATE => {
            tray(hwnd, NIM_ADD, app);
            0
        }
        WM_TRAY => {
            let event = lparam as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                show_menu(hwnd, app);
            }
            0
        }
        WM_STATUS => {
            tray(hwnd, NIM_MODIFY, app);
            0
        }
        WM_SETTINGCHANGE => {
            // Windows broadcasts "ImmersiveColorSet" when the accent color or light/dark mode changes.
            if lparam != 0
                && unsafe { wide_ptr_to_string(lparam as *const u16) } == "ImmersiveColorSet"
            {
                // Debounce: the broadcast usually arrives several times.
                unsafe { SetTimer(hwnd, TIMER_THEME, 700, None) };
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam == TIMER_THEME => {
            unsafe { KillTimer(hwnd, TIMER_THEME) };
            if app.shared.config().is_some_and(|c| c.use_app_theme) {
                app.shared.send(Cmd::Reconnect);
            }
            0
        }
        WM_DESTROY => {
            tray(hwnd, NIM_DELETE, app);
            unsafe { PostQuitMessage(0) };
            0
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            // Explorer restarted: the tray icon is gone, add it again.
            tray(hwnd, NIM_ADD, app);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Reads a NUL-terminated UTF-16 string (at most 64 units) from a message parameter.
unsafe fn wide_ptr_to_string(p: *const u16) -> String {
    let mut units = Vec::new();
    for i in 0..64 {
        // SAFETY: WM_SETTINGCHANGE passes a NUL-terminated string (or null, checked by the caller).
        let c = unsafe { *p.add(i) };
        if c == 0 {
            break;
        }
        units.push(c);
    }
    String::from_utf16_lossy(&units)
}

fn tray(hwnd: HWND, action: u32, app: &App) {
    // SAFETY: NOTIFYICONDATAW is plain data; zeroed + the fields we need is the documented way to fill it.
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = app.icon as HICON;
        let tip: Vec<u16> = format!("Steamy Injector: {}", app.shared.status())
            .encode_utf16()
            .take(127)
            .collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        Shell_NotifyIconW(action, &nid);
    }
}

fn add(menu: HMENU, flags: u32, id: usize, text: &str) {
    let text = wide(text);
    // SAFETY: valid menu handle and NUL-terminated text (copied by the menu).
    unsafe {
        AppendMenuW(menu, flags, id, text.as_ptr());
    }
}

fn check(on: bool) -> u32 {
    MF_STRING | if on { MF_CHECKED } else { 0 }
}

fn show_menu(hwnd: HWND, app: &App) {
    // Ask for the command directly so a toggle can refresh all checkmarks at
    // the original anchor. A cancelled popup returns zero, including click-away.
    unsafe {
        let mut pt: POINT = zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let foreground = GetForegroundWindow();
        loop {
            let mut choices = Vec::new();
            let menu = build_menu(app, &mut choices);
            let id = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                0,
                hwnd,
                null(),
            ) as usize;
            DestroyMenu(menu);
            if id == 0 {
                break;
            }
            on_command(hwnd, app, id, &choices);
            if !keep_open(id) || GetForegroundWindow() != foreground {
                break;
            }
        }
        PostMessageW(hwnd, WM_NULL, 0, 0);
    }
}

fn keep_open(id: usize) -> bool {
    matches!(
        id,
        ID_CSS
            | ID_JS
            | ID_THEME
            | ID_FORCE_ARGS
            | ID_RUN_STEAM
            | ID_LOGIN
            | ID_DEBUG_LOG
            | ID_ADD_SKIN
            | ID_ADD_JS
            | ID_REMOVE_SKIN
            | ID_REMOVE_JS
            | ID_FOLLOW_SKIN
            | ID_CHOICE..
    )
}

fn folder_items(menu: HMENU, choices: &mut Vec<Choice>, list: &FolderList, css: bool) {
    add(menu, MF_SEPARATOR, 0, "");
    for (i, path) in list.paths.iter().enumerate() {
        add(
            menu,
            check(list.active == Some(i)),
            ID_CHOICE + choices.len(),
            &path.to_string_lossy().replace('&', "&&"),
        );
        choices.push(if css { Choice::Css(i) } else { Choice::Js(i) });
    }
    if css {
        add(menu, MF_STRING, ID_ADD_SKIN, "Add Skin Folder…");
    } else {
        add(menu, MF_STRING, ID_ADD_JS, "Add JS Folder…");
    }
    if list.active.is_some() {
        add(
            menu,
            MF_STRING,
            if css { ID_REMOVE_SKIN } else { ID_REMOVE_JS },
            "Forget selected folder",
        );
    }
}

fn timing_items(menu: HMENU, choices: &mut Vec<Choice>, current: Option<u32>, retry: bool) {
    if retry {
        add(
            menu,
            check(current.is_none()),
            ID_CHOICE + choices.len(),
            "Automatic (2, 8, 20, 45 s)",
        );
        choices.push(Choice::RetryInterval(None));
    }
    let mut values = vec![0, 1, 2, 3, 5, 10, 15, 20, 30, 45, 60];
    // Preserve any custom value set in config.json.
    if let Some(seconds) = current
        && let Err(i) = values.binary_search(&seconds)
    {
        values.insert(i, seconds);
    }
    for seconds in values {
        let label = match seconds {
            0 if retry => "Off".into(),
            0 => "Immediately".into(),
            1 => "1 second".into(),
            _ => format!("{seconds} seconds"),
        };
        add(
            menu,
            check(current == Some(seconds)),
            ID_CHOICE + choices.len(),
            &label,
        );
        choices.push(if retry {
            Choice::RetryInterval(Some(seconds))
        } else {
            Choice::InitialDelay(seconds)
        });
    }
}

fn build_menu(app: &App, choices: &mut Vec<Choice>) -> HMENU {
    let config = app.shared.config();
    let skins = config.as_ref().map(steam::list_skins).unwrap_or_default();
    // SAFETY: standard popup-menu sequence on the UI thread; the menu (and its submenu) is destroyed afterwards.
    unsafe {
        let menu = CreatePopupMenu();
        add(menu, MF_STRING | MF_GRAYED, 0, &app.shared.status());
        add(menu, MF_SEPARATOR, 0, "");
        add(menu, MF_STRING, ID_REINJECT, "Re-inject now");
        if let Some(cfg) = config {
            add(menu, MF_STRING, ID_RELOAD_UI, "Reload Steam UI");
            let steam_running = sys::steam_procs().steam.is_some();
            add(
                menu,
                MF_STRING,
                ID_RESTART_STEAM,
                if steam_running {
                    "Restart Steam (debug mode)"
                } else {
                    "Start Steam (debug mode)"
                },
            );
            add(menu, MF_SEPARATOR, 0, "");

            let skin_menu = CreatePopupMenu();
            let selected = cfg
                .relative_skin_dir()
                .filter(|_| cfg.css_folders.active.is_none());
            let default_selected = selected.as_deref() == Some("");
            add(
                skin_menu,
                check(default_selected),
                ID_CHOICE,
                "Default (steamui folder)",
            );
            choices.push(Choice::Skin("steamui".into()));
            for name in skins {
                add(
                    skin_menu,
                    check(
                        selected.as_deref().and_then(|s| s.strip_prefix("skins/"))
                            == Some(name.as_str()),
                    ),
                    ID_CHOICE + choices.len(),
                    &name.replace('&', "&&"),
                );
                choices.push(Choice::Skin(if name == "steamui" {
                    "skins/steamui".into()
                } else {
                    name
                }));
            }
            folder_items(skin_menu, choices, &cfg.css_folders, true);
            AppendMenuW(
                menu,
                MF_POPUP | MF_STRING,
                skin_menu as usize,
                wide("Skins").as_ptr(),
            );
            let js_menu = CreatePopupMenu();
            add(
                js_menu,
                check(cfg.js_folders.active.is_none()),
                ID_FOLLOW_SKIN,
                &format!("Use Steam skin ({})", cfg.selected_skin.replace('&', "&&")),
            );
            folder_items(js_menu, choices, &cfg.js_folders, false);
            AppendMenuW(
                menu,
                MF_POPUP | MF_STRING,
                js_menu as usize,
                wide("JS").as_ptr(),
            );

            add(menu, check(cfg.inject_css), ID_CSS, "Inject CSS");
            add(menu, check(cfg.inject_js), ID_JS, "Inject JS");
            for (label, current, retry) in [
                (
                    "Initial injection delay",
                    Some(cfg.initial_injection_delay_secs),
                    false,
                ),
                (
                    "Injection retry interval",
                    cfg.injection_retry_interval_secs,
                    true,
                ),
            ] {
                let submenu = CreatePopupMenu();
                timing_items(submenu, choices, current, retry);
                AppendMenuW(
                    menu,
                    MF_POPUP | MF_STRING,
                    submenu as usize,
                    wide(label).as_ptr(),
                );
            }
            add(
                menu,
                check(cfg.use_app_theme),
                ID_THEME,
                "Pass Windows accent color + theme",
            );
            add(
                menu,
                check(cfg.force_steam_args),
                ID_FORCE_ARGS,
                "Restart Steam if debug port is closed",
            );
            add(
                menu,
                check(cfg.run_steam_on_start),
                ID_RUN_STEAM,
                "Start Steam when Steamy Injector starts",
            );
            add(
                menu,
                check(sys::run_at_login()),
                ID_LOGIN,
                "Run Steamy Injector at login",
            );
            add(
                menu,
                check(cfg.debug_log),
                ID_DEBUG_LOG,
                "Write debug log (steamy-injector.log)",
            );
            add(menu, MF_SEPARATOR, 0, "");
            add(menu, MF_STRING, ID_OPEN_SKINS, "Open skins folder");
        }
        add(menu, MF_STRING, ID_OPEN_CONFIG, "Open config file");
        add(menu, MF_STRING, ID_OPEN_LOG, "Open debug log");
        add(menu, MF_SEPARATOR, 0, "");
        add(menu, MF_STRING, ID_QUIT, "Quit");

        menu
    }
}

fn on_command(hwnd: HWND, app: &App, id: usize, choices: &[Choice]) {
    let sh = &app.shared;
    match id {
        ID_REINJECT => {
            sh.reload_config();
            sh.send(Cmd::Reconnect);
        }
        ID_RELOAD_UI => sh.send(Cmd::ReloadUi),
        ID_RESTART_STEAM => sh.send(Cmd::RestartSteam),
        ID_CSS => {
            sh.update_config(|c| c.inject_css = !c.inject_css);
            sh.send(Cmd::Reconnect);
        }
        ID_JS => {
            sh.update_config(|c| c.inject_js = !c.inject_js);
            sh.send(Cmd::Reconnect);
        }
        ID_THEME => {
            sh.update_config(|c| c.use_app_theme = !c.use_app_theme);
            sh.send(Cmd::Reconnect);
        }
        ID_FORCE_ARGS => {
            sh.update_config(|c| c.force_steam_args = !c.force_steam_args);
            sh.send(Cmd::Reconnect);
        }
        ID_RUN_STEAM => sh.update_config(|c| c.run_steam_on_start = !c.run_steam_on_start),
        ID_LOGIN => sys::set_run_at_login(!sys::run_at_login()),
        // update_config switches the logger immediately on the live session.
        ID_DEBUG_LOG => sh.update_config(|c| c.debug_log = !c.debug_log),
        ID_OPEN_SKINS => {
            if let Some(dir) = sh.config().as_ref().and_then(steam::steam_dir) {
                let skins = dir.join("steamui").join("skins");
                let target = if skins.is_dir() {
                    skins
                } else {
                    dir.join("steamui")
                };
                sys::open(&target.to_string_lossy());
            }
        }
        ID_OPEN_CONFIG => {
            if let Some(path) = Config::path() {
                sys::open(&path.to_string_lossy());
            }
        }
        ID_OPEN_LOG => {
            if let Some(path) = crate::dbg_log::path().filter(|p| p.exists()) {
                sys::open(&path.to_string_lossy());
            }
        }
        ID_QUIT => {
            sh.send(Cmd::Quit);
            // SAFETY: hwnd is our own window; WM_DESTROY removes the tray icon and ends the message loop.
            unsafe {
                DestroyWindow(hwnd);
            }
        }
        ID_ADD_SKIN | ID_ADD_JS => {
            let css = id == ID_ADD_SKIN;
            let Some(path) = sys::choose_folder(
                hwnd,
                if css {
                    "Choose a folder containing Steam CSS files"
                } else {
                    "Choose a trusted folder containing Steam JavaScript modules"
                },
            ) else {
                return;
            };
            if !folders::usable_folder(&path) {
                unsafe {
                    MessageBoxW(
                        hwnd,
                        wide("Choose a local folder without shortcuts or junctions.").as_ptr(),
                        wide("Steamy Injector").as_ptr(),
                        MB_ICONWARNING,
                    );
                }
                return;
            }
            sh.update_config(|cfg| {
                let list = if css {
                    &mut cfg.css_folders
                } else {
                    &mut cfg.js_folders
                };
                list.select_or_add(path);
            });
            sh.send(Cmd::Reconnect);
        }
        ID_REMOVE_SKIN | ID_REMOVE_JS | ID_FOLLOW_SKIN => {
            sh.update_config(|cfg| match id {
                ID_REMOVE_SKIN => cfg.css_folders.remove_active(),
                ID_REMOVE_JS => cfg.js_folders.remove_active(),
                _ => cfg.js_folders.active = None,
            });
            sh.send(Cmd::Reconnect);
        }
        ID_CHOICE.. => {
            let Some(choice) = choices.get(id - ID_CHOICE) else {
                return;
            };
            sh.update_config(|cfg| match choice {
                Choice::InitialDelay(seconds) => cfg.initial_injection_delay_secs = *seconds,
                Choice::RetryInterval(seconds) => cfg.injection_retry_interval_secs = *seconds,
                Choice::Skin(name) => {
                    cfg.selected_skin.clone_from(name);
                    cfg.css_folders.active = None;
                }
                Choice::Css(i) => cfg.css_folders.active = Some(*i),
                Choice::Js(i) => cfg.js_folders.active = Some(*i),
            });
            sh.send(Cmd::Reconnect);
        }
        _ => {}
    }
}

fn tray_icon() -> HICON {
    // SAFETY: winres assigns ID 1 to the executable icon. Windows owns the shared handle.
    unsafe {
        LoadImageW(
            GetModuleHandleW(null()),
            std::ptr::without_provenance(1), // MAKEINTRESOURCEW(1)
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_log_toggle_keeps_session() {
        // Exercise the actual tray command with isolated settings and logger.
        // APPDATA and the logging flag are process-wide.
        const CHILD: &str = "STEAMY_TEST_DEBUG_LOG_TOGGLE";
        if std::env::var_os(CHILD).is_none() {
            let dir = std::env::temp_dir().join(format!("steamy-log-test-{}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "ui::tests::debug_log_toggle_keeps_session"])
                .env(CHILD, &dir)
                .env("APPDATA", &dir)
                .output()
                .unwrap();
            let logged = dir.join("Steamy Injector/steamy-injector.log").is_file();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            assert!(logged);
            return;
        }
        assert_eq!(std::env::var_os(CHILD), std::env::var_os("APPDATA"));
        let (shared, rx) = Shared::new(Some(Config::default()));
        let app = App { shared, icon: 0 };
        for enabled in [true, false] {
            on_command(null_mut(), &app, ID_DEBUG_LOG, &[]);
            assert_eq!(crate::dbg_log::enabled(), enabled);
            assert_eq!(Config::load().unwrap().debug_log, enabled);
            assert!(matches!(
                rx.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn timing_menus_show_custom_delay_and_automatic_retries() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetMenuState, MF_BYCOMMAND};
        let mut choices = Vec::new();
        // SAFETY: each temporary menu is queried and destroyed on this thread.
        unsafe {
            let delay = CreatePopupMenu();
            timing_items(delay, &mut choices, Some(7), false);
            let index = choices
                .iter()
                .position(|item| matches!(item, Choice::InitialDelay(7)))
                .unwrap();
            assert_eq!(
                GetMenuState(delay, (ID_CHOICE + index) as u32, MF_BYCOMMAND),
                MF_CHECKED
            );
            DestroyMenu(delay);
            let retries = CreatePopupMenu();
            let base = choices.len();
            timing_items(retries, &mut choices, None, true);
            assert!(matches!(choices[base], Choice::RetryInterval(None)));
            assert!(matches!(choices[base + 1], Choice::RetryInterval(Some(0))));
            assert_eq!(
                GetMenuState(retries, (ID_CHOICE + base) as u32, MF_BYCOMMAND),
                MF_CHECKED
            );
            DestroyMenu(retries);
        }
    }

    #[test]
    fn native_folder_menu_checks_active_entry_and_keeps_commands_distinct() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetMenuState, MF_BYCOMMAND};
        let mut list = FolderList::default();
        list.select_or_add(std::env::temp_dir().join("A & B"));
        list.select_or_add(std::env::temp_dir().join("C"));
        let mut choices = vec![Choice::Skin("steamui".into())];
        // Create real popup handles without showing a menu or writing settings.
        unsafe {
            for css in [true, false] {
                let menu = CreatePopupMenu();
                assert!(!menu.is_null());
                let base = ID_CHOICE + choices.len();
                folder_items(menu, &mut choices, &list, css);
                let flags = |id: usize| {
                    let state = GetMenuState(menu, id as u32, MF_BYCOMMAND);
                    assert_ne!(state, u32::MAX);
                    state
                };
                assert_eq!(flags(base) & MF_CHECKED, 0);
                assert_eq!(flags(base + 1) & MF_CHECKED, MF_CHECKED);
                flags(if css { ID_ADD_SKIN } else { ID_ADD_JS });
                flags(if css { ID_REMOVE_SKIN } else { ID_REMOVE_JS });
                DestroyMenu(menu);
            }
        }
        assert!(matches!(
            choices.as_slice(),
            [
                Choice::Skin(_),
                Choice::Css(0),
                Choice::Css(1),
                Choice::Js(0),
                Choice::Js(1)
            ]
        ));
    }

    #[test]
    fn menu_stays_for_settings_and_closes_for_actions_or_dismissal() {
        for id in [
            ID_CSS,
            ID_JS,
            ID_THEME,
            ID_LOGIN,
            ID_FORCE_ARGS,
            ID_RUN_STEAM,
            ID_DEBUG_LOG,
            ID_ADD_SKIN,
            ID_ADD_JS,
            ID_CHOICE,
            ID_CHOICE + 4,
            ID_FOLLOW_SKIN,
            ID_REMOVE_SKIN,
            ID_REMOVE_JS,
        ] {
            assert!(keep_open(id), "{id}");
        }
        for id in [
            0,
            ID_QUIT,
            ID_REINJECT,
            ID_RELOAD_UI,
            ID_RESTART_STEAM,
            ID_OPEN_CONFIG,
            ID_OPEN_SKINS,
            ID_OPEN_LOG,
        ] {
            assert!(!keep_open(id), "{id}");
        }
    }
}
