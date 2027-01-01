//! App settings. Stored as JSON in `%APPDATA%\Steamy Injector\config.json`.

use crate::folders::FolderList;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_CONFIG_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Steam install folder. Empty = read it from the registry.
    pub steam_dir: String,
    /// "" or "steamui" = files directly in `Steam\steamui`; otherwise a folder name inside `Steam\steamui\skins`.
    pub selected_skin: String,
    #[serde(deserialize_with = "FolderList::from_object")]
    pub css_folders: FolderList,
    #[serde(deserialize_with = "FolderList::from_object")]
    pub js_folders: FolderList,
    pub inject_css: bool,
    pub inject_js: bool,
    /// Pass Windows accent colors + light/dark scheme into Steam windows.
    pub use_app_theme: bool,
    /// Steam CEF debugging port.
    pub cef_port: u16,
    /// Seconds to wait after the debug port answers before injecting.
    pub initial_injection_delay_secs: u32,
    /// None uses the automatic schedule. Zero disables startup retries.
    pub injection_retry_interval_secs: Option<u32>,
    /// Extra Steam launch arguments. `-cef-enable-debugging -devtools-port <port>` are always added.
    pub steam_launch_args: String,
    /// Restart Steam with the debug arguments when its debug port is closed.
    pub force_steam_args: bool,
    /// Launch Steam when Steamy Injector starts and Steam isn't running.
    pub run_steam_on_start: bool,
    /// Write `%APPDATA%\Steamy Injector\steamy-injector.log` (for troubleshooting). Off by default.
    pub debug_log: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            steam_dir: String::new(),
            selected_skin: "steamui".into(),
            css_folders: FolderList::default(),
            js_folders: FolderList::default(),
            inject_css: true,
            inject_js: false,
            use_app_theme: true,
            cef_port: 8080,
            initial_injection_delay_secs: 0,
            injection_retry_interval_secs: None,
            steam_launch_args: String::new(),
            force_steam_args: true,
            run_steam_on_start: false,
            debug_log: false,
        }
    }
}

impl Config {
    pub fn path() -> Option<PathBuf> {
        let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
        appdata
            .is_absolute()
            .then(|| appdata.join("Steamy Injector").join("config.json"))
    }

    /// Only a missing file gets defaults. Malformed or unreadable settings
    /// must never silently turn injection or automatic restarts back on.
    pub fn load() -> Option<Self> {
        let path = Self::path()?;
        if path.try_exists().ok()? {
            Self::load_from(&path)
        } else {
            let cfg = Self::default();
            cfg.save_to(&path).ok()?;
            Some(cfg)
        }
    }

    fn load_from(path: &Path) -> Option<Self> {
        use std::io::Read;
        let mut b = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_CONFIG_BYTES as u64 + 1)
            .read_to_end(&mut b)
            .ok()?;
        let bytes = b.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&b);
        if b.len() > MAX_CONFIG_BYTES
            || bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
        {
            return None;
        }
        let cfg: Self = serde_json::from_slice(bytes).ok()?;
        cfg.valid().then_some(cfg)
    }

    fn valid(&self) -> bool {
        self.cef_port != 0
            && self.relative_skin_dir().is_some()
            && self.css_folders.valid()
            && self.js_folders.valid()
            && !self.steam_launch_args.contains('\0')
            && !self.steam_dir.contains('\0')
            && (self.steam_dir.trim().is_empty() || Path::new(self.steam_dir.trim()).is_absolute())
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path().ok_or_else(|| std::io::Error::other("APPDATA unavailable"))?)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if !self.valid() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid settings",
            ));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        if json.len() > MAX_CONFIG_BYTES {
            return Err(std::io::Error::other("config.json exceeds 1 MiB"));
        }
        // Keep a complete old file if writing the replacement fails.
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut file = std::fs::File::create_new(&tmp)?;
        let result = file
            .write_all(json.as_bytes())
            .and_then(|_| file.sync_all());
        drop(file);
        let result = result.and_then(|_| std::fs::rename(&tmp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Skin folder relative to `Steam\steamui`, with forward slashes ("" for the root).
    pub fn relative_skin_dir(&self) -> Option<String> {
        match self.selected_skin.as_str() {
            "" | "steamui" => Some(String::new()),
            "skins\\steamui" | "skins/steamui" => Some("skins/steamui".into()),
            name if valid_component(name) => Some(format!("skins/{name}")),
            _ => None,
        }
    }
}

/// A literal file name, never a drive, path separator, or a Windows dot alias.
pub fn valid_component(name: &str) -> bool {
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.contains(['/', '\\', ':', '?', '*', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && !device_name(name)
}

// Win32 recognizes device names even with an extension or spaces before it.
fn device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|n| stem.eq_ignore_ascii_case(n))
    {
        return true;
    }
    stem.split_at_checked(3).is_some_and(|(kind, number)| {
        (kind.eq_ignore_ascii_case("COM") || kind.eq_ignore_ascii_case("LPT"))
            && (matches!(number.as_bytes(), [b'1'..=b'9']) || matches!(number, "¹" | "²" | "³"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_original() {
        let c = Config::default();
        assert!(c.inject_css && !c.inject_js && c.use_app_theme && c.force_steam_args);
        assert_eq!(c.cef_port, 8080);
        assert_eq!(c.relative_skin_dir().unwrap(), "");
    }

    #[test]
    fn skin_dir_mapping() {
        let mut c = Config {
            selected_skin: "Metro".into(),
            ..Config::default()
        };
        assert_eq!(c.relative_skin_dir().unwrap(), "skins/Metro");
        c.selected_skin = "skins\\steamui".into();
        assert_eq!(c.relative_skin_dir().unwrap(), "skins/steamui");
        c.selected_skin = "".into();
        assert_eq!(c.relative_skin_dir().unwrap(), "");
    }

    #[test]
    fn skin_dir_rejects_traversal_and_drive_names() {
        for name in [
            "..",
            ".. ",
            ".",
            "../evil",
            "sub\\..\\other",
            "C:evil",
            "/root",
            "\\\\server\\share",
        ] {
            let c = Config {
                selected_skin: name.into(),
                ..Config::default()
            };
            assert_eq!(c.relative_skin_dir(), None, "{name}");
        }
    }

    #[test]
    fn partial_file_uses_defaults_for_missing_keys() {
        let c: Config = serde_json::from_str(r#"{"inject_js": true, "cef_port": 9222}"#).unwrap();
        assert!(c.inject_js && c.inject_css);
        assert_eq!(c.cef_port, 9222);
        assert_eq!(c.injection_retry_interval_secs, None);
    }

    #[test]
    fn literal_skin_names_do_not_alias_other_selections() {
        let mut cfg = Config {
            selected_skin: " steamui".into(),
            ..Config::default()
        };
        assert_eq!(cfg.relative_skin_dir().as_deref(), Some("skins/ steamui"));
        for name in [
            "steamui ",
            " ",
            "NUL",
            "aux.css",
            "COM1",
            "lpt².foo",
            "con .css",
        ] {
            cfg.selected_skin = name.into();
            assert_eq!(cfg.relative_skin_dir(), None, "{name}");
        }
        for name in ["console", "auxiliary", "com10", "COM", "lpt9x", "é"] {
            assert!(valid_component(name), "{name}");
        }
    }

    #[test]
    fn invalid_save_preserves_the_previous_settings() {
        let path = std::env::temp_dir().join(format!("steamy-save-{}.json", std::process::id()));
        let mut cfg = Config::default();
        cfg.save_to(&path).unwrap();
        cfg.js_folders.active = Some(0);
        let saved = cfg.save_to(&path);
        let loaded = Config::load_from(&path);
        std::fs::remove_file(path).unwrap();
        assert!(saved.is_err());
        assert_eq!(loaded, Some(Config::default()));
    }

    #[test]
    fn invalid_settings_never_enable_defaults() {
        let path = std::env::temp_dir().join(format!(
            "steamy-injector-broken-{}.json",
            std::process::id()
        ));
        for bad in [
            "{",
            "[]",
            r#"{"cef_port":0}"#,
            r#"{"selected_skin":".."}"#,
            r#"{"steam_dir":"."}"#,
            r#"{"css_folders":{"paths":["relative"],"active":0}}"#,
            r#"{"js_folders":{"paths":[],"active":1}}"#,
            r#"{"steam_launch_args":"-silent\u0000bad"}"#,
            r#"{"force_steam_arg":false}"#,
            r#"{"js_folders":[[],null]}"#,
            r#"{"css_folders":{"paths":[],"actve":0}}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(Config::load_from(&path).is_none());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        std::fs::write(&path, "\u{feff}{}").unwrap();
        assert_eq!(Config::load_from(&path), Some(Config::default()));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn roundtrip_on_disk() {
        let dir = std::env::temp_dir().join(format!("steamy-injector-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let mut c = Config {
            selected_skin: "X".into(),
            initial_injection_delay_secs: 7,
            injection_retry_interval_secs: Some(12),
            ..Config::default()
        };
        c.css_folders.select_or_add(dir.join("My skin"));
        c.js_folders.select_or_add(dir.join("My JS"));
        assert!(!c.inject_js);
        Config::default().save_to(&path).unwrap();
        c.save_to(&path).unwrap();
        assert_eq!(Config::load_from(&path), Some(c));
        let _ = std::fs::remove_dir_all(dir);
    }
}
