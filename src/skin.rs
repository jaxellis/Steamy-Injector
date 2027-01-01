//! Patch list (which Steam window gets which CSS/JS file) and the matching rules.

use fancy_regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, LazyLock};

const MAX_SKIN_BYTES: u64 = 1024 * 1024;
const MAX_PATCHES: usize = 512;
const MAX_PATTERN_BYTES: usize = 4096;

/// One entry of `skin.json` / Millennium `config.json`.
#[derive(Clone, Debug)]
pub struct Patch {
    /// Regex for a window title or URL, or (if it starts with `.`, `#` or `[`) a CSS selector.
    pub pattern: String,
    pub css: String,
    pub js: String,
    regex: Option<Arc<Regex>>,
}

impl Patch {
    pub fn new(pattern: &str, css: &str, js: &str) -> Self {
        let regex = if is_selector(pattern) {
            None
        } else {
            RegexBuilder::new(pattern)
                .max_prog_size(16_384)
                .delegate_size_limit(1024 * 1024)
                .delegate_dfa_size_limit(512 * 1024)
                .delegate_dfa_skip_cache_capacity_check(false)
                .backtrack_limit(100_000)
                .build()
                .ok()
                .map(Arc::new)
        };
        Self {
            pattern: pattern.to_owned(),
            css: css.to_owned(),
            js: js.to_owned(),
            regex,
        }
    }

    pub fn is_selector(&self) -> bool {
        is_selector(&self.pattern)
    }

    fn is_match(&self, text: &str) -> bool {
        self.regex
            .as_ref()
            .is_some_and(|r| r.is_match(text).unwrap_or(false))
    }
}

fn is_selector(pattern: &str) -> bool {
    pattern.starts_with(['.', '#', '['])
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// CEF supplies normalized URLs. Only Steam's own origins and popup scheme
/// may use title/selector rules. Never treat an unknown scheme as a client.
pub fn is_client_url(url: &str) -> bool {
    if starts_with_ci(url, "devtools://") || starts_with_ci(url, "about:blank?createflags=") {
        return true;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        && authority.eq_ignore_ascii_case("steamloopback.host")
}

pub fn is_webkit_url(url: &str) -> bool {
    (starts_with_ci(url, "https://") || starts_with_ci(url, "http://")) && !is_client_url(url)
}

#[derive(Clone, Debug)]
pub struct Skin {
    pub patches: Vec<Patch>,
    /// Loaded from a Millennium `config.json`: title patterns are compared literally, not as regex.
    pub millennium: bool,
}

// ---- JSON formats ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SkinFile {
    #[serde(default)]
    use_default_patches: bool,
    patches: Option<Vec<SkinPatch>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SkinPatch {
    #[serde(default)]
    match_regex_string: Option<String>,
    #[serde(default)]
    target_css: Option<String>,
    #[serde(default)]
    target_js: Option<String>,
}

#[derive(Deserialize)]
struct MillenniumFile {
    #[serde(default)]
    patch: Vec<MillenniumPatch>,
}

#[derive(Deserialize)]
struct MillenniumPatch {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    css: Option<String>,
    #[serde(default)]
    js: Option<String>,
}

/// Parses a JSON *object* (serde would also accept a bare array for an all-default struct).
fn parse_object<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    if bytes.len() as u64 > MAX_SKIN_BYTES {
        return None;
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    if bytes.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

fn read_skin_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SKIN_BYTES + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn blank(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(|s| s.trim().is_empty())
}

impl Skin {
    pub fn defaults() -> Self {
        Self {
            patches: default_patches().to_vec(),
            millennium: false,
        }
    }

    /// Reads `skin.json`, else Millennium's `config.json`, else the built-in defaults.
    /// A file that can't be parsed also falls back to the defaults.
    pub fn load(skin_dir: &Path) -> Self {
        // Only absence permits the second manifest to supply script routes.
        match read_skin_file(&skin_dir.join("skin.json")) {
            Ok(bytes) => Self::from_skin_json(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                read_skin_file(&skin_dir.join("config.json"))
                    .ok()
                    .and_then(|bytes| Self::from_millennium_json(&bytes))
            }
            Err(_) => None,
        }
        .unwrap_or_else(Self::defaults)
    }

    pub fn from_skin_json(bytes: &[u8]) -> Option<Self> {
        let file: SkinFile = parse_object(bytes)?;
        let Some(list) = file.patches else {
            return Some(Self::defaults());
        };
        if list.len() > MAX_PATCHES {
            return None;
        }
        let mut patches: Vec<_> = list
            .into_iter()
            .filter(|p| {
                !blank(&p.match_regex_string)
                    && p.match_regex_string
                        .as_ref()
                        .is_some_and(|s| s.len() <= MAX_PATTERN_BYTES)
            })
            .map(|p| {
                Patch::new(
                    p.match_regex_string.as_deref().unwrap_or_default(),
                    p.target_css.as_deref().unwrap_or_default(),
                    p.target_js.as_deref().unwrap_or_default(),
                )
            })
            .collect();
        if file.use_default_patches {
            patches.extend_from_slice(default_patches());
            let mut seen = HashSet::new();
            patches.retain(|p| seen.insert((p.pattern.clone(), p.css.clone(), p.js.clone())));
        }
        Some(Self {
            patches,
            millennium: false,
        })
    }

    pub fn from_millennium_json(bytes: &[u8]) -> Option<Self> {
        let file: MillenniumFile = parse_object(bytes)?;
        if file.patch.len() > MAX_PATCHES {
            return None;
        }
        let patches = file
            .patch
            .into_iter()
            .filter(|p| {
                p.url.as_ref().is_some_and(|s| s.len() <= MAX_PATTERN_BYTES)
                    && !blank(&p.url)
                    && (!blank(&p.css) || !blank(&p.js))
            })
            .map(|p| {
                Patch::new(
                    p.url.as_deref().unwrap_or(""),
                    p.css.as_deref().unwrap_or(""),
                    p.js.as_deref().unwrap_or(""),
                )
            })
            .collect();
        Some(Self {
            patches,
            millennium: true,
        })
    }

    /// Picks the patch for one of Steam's own windows (steamloopback.host / devtools://).
    /// Batch all selectors that can beat the first title match into one CDP query.
    /// The callback returns the first matching selector's index.
    pub fn pick_client(
        &self,
        title: &str,
        url: &str,
        query: &mut dyn FnMut(&[&str]) -> Option<usize>,
    ) -> Option<&Patch> {
        let title = if starts_with_ci(url, "devtools://") {
            url
        } else {
            title
        };
        let is_shared_js = title.eq_ignore_ascii_case("SharedJSContext");
        let mut selectors = Vec::new();
        let mut fallback = None;
        for patch in &self.patches {
            // Only touch SharedJSContext when a patch explicitly names it.
            if is_shared_js && !patch.pattern.to_lowercase().contains("sharedjscontext") {
                continue;
            }
            if patch.is_selector() {
                selectors.push(patch);
            } else if (!self.millennium && patch.is_match(title))
                || (self.millennium && patch.pattern == title)
            {
                fallback = Some(patch);
                break;
            }
        }
        if selectors.is_empty() {
            return fallback;
        }
        let patterns: Vec<_> = selectors.iter().map(|p| p.pattern.as_str()).collect();
        query(&patterns)
            .and_then(|i| selectors.get(i).copied())
            .or(fallback)
    }

    /// Picks the patch for a regular web page (store, community, ...) by URL.
    pub fn pick_webkit(&self, url: &str) -> Option<&Patch> {
        self.patches.iter().find(|p| {
            let url_pattern =
                self.millennium || starts_with_ci(p.pattern.trim_start_matches('^'), "http");
            url_pattern && p.is_match(url)
        })
    }
}

/// Compile the built-in regexes once, including across tray reconnects.
pub fn default_patches() -> &'static [Patch] {
    static DEFAULTS: LazyLock<Vec<Patch>> = LazyLock::new(build_defaults);
    &DEFAULTS
}

fn build_defaults() -> Vec<Patch> {
    const LIB_CSS: &str = "libraryroot.custom.css";
    const LIB_JS: &str = "libraryroot.custom.js";
    const BP_CSS: &str = "bigpicture.custom.css";
    const BP_JS: &str = "bigpicture.custom.js";
    vec![
        Patch::new(
            r"^https://([A-Za-z0-9-]+\.)*steampowered\.com(?=/|$)",
            "webkit.css",
            "webkit.js",
        ),
        Patch::new(
            r"^https://steamcommunity\.com(?=/|$)",
            "webkit.css",
            "webkit.js",
        ),
        // This must precede the broader Steam title rule.
        Patch::new("^Steam Big Picture Mode$", BP_CSS, BP_JS),
        Patch::new(r"^Steam(?:\b|$)", LIB_CSS, LIB_JS),
        Patch::new("^OverlayBrowser_Browser$", LIB_CSS, LIB_JS),
        Patch::new("^SP Overlay:", LIB_CSS, LIB_JS),
        Patch::new(r"Supernav(?:\b|$)", LIB_CSS, LIB_JS),
        Patch::new(
            "^notificationtoasts_",
            "notifications.custom.css",
            "notifications.custom.js",
        ),
        Patch::new("^SteamBrowser_Find$", LIB_CSS, LIB_JS),
        Patch::new(r"^OverlayTab\d+_Find$", LIB_CSS, LIB_JS),
        Patch::new("^QuickAccess_", BP_CSS, BP_JS),
        Patch::new("^MainMenu_", BP_CSS, BP_JS),
        // Friends list and chat
        Patch::new(
            ".friendsui-container",
            "friends.custom.css",
            "friends.custom.js",
        ),
        Patch::new(r"Menu(?:\b|$)", LIB_CSS, LIB_JS),
        // CEF can report only the creation URL as the title while a transient
        // menu is open. Its body is available before the title change event.
        Patch::new(".ContextMenuPopupBody", LIB_CSS, LIB_JS),
        // Steam dialogs (settings, game properties, ...)
        Patch::new(".ModalDialogPopup", LIB_CSS, LIB_JS),
        // Sign-in page
        Patch::new(".FullModalOverlay", LIB_CSS, LIB_JS),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_query(_: &[&str]) -> Option<usize> {
        None
    }

    #[test]
    #[ignore]
    fn measure_title_matching() {
        let skin = Skin::defaults();
        let mut timings = Vec::new();
        for batch in 0..51 {
            let start = std::time::Instant::now();
            for _ in 0..100_000 {
                let patch = skin.pick_client(
                    std::hint::black_box("Steam"),
                    "about:blank?createflags=1",
                    &mut no_query,
                );
                assert_eq!(patch.unwrap().css, "libraryroot.custom.css");
            }
            if batch >= 30 {
                timings.push(start.elapsed());
            }
        }
        timings.sort_unstable();
        eprintln!(
            "Rust: median of 21 batches of 100,000 matches: {:?}",
            timings[10]
        );
    }

    #[test]
    fn default_patches_all_compile() {
        let d = default_patches();
        assert_eq!(d.len(), 17);
        for p in d {
            assert!(
                p.is_selector() || p.regex.is_some(),
                "bad regex: {}",
                p.pattern
            );
        }
    }

    #[test]
    fn title_matching_first_match_wins() {
        let s = Skin::defaults();
        let p = s
            .pick_client(
                "Steam",
                "https://steamloopback.host/index.html",
                &mut no_query,
            )
            .unwrap();
        assert_eq!(p.css, "libraryroot.custom.css");
        let p = s
            .pick_client(
                "notificationtoasts_1_desktop",
                "https://steamloopback.host/x",
                &mut no_query,
            )
            .unwrap();
        assert_eq!(p.css, "notifications.custom.css");
        let p = s
            .pick_client(
                "OverlayTab12_Find",
                "https://steamloopback.host/x",
                &mut no_query,
            )
            .unwrap();
        assert_eq!(p.css, "libraryroot.custom.css");
        assert!(
            s.pick_client(
                "Totally Unknown",
                "https://steamloopback.host/x",
                &mut no_query
            )
            .is_none()
        );
    }

    #[test]
    fn shared_js_context_needs_explicit_patch() {
        let s = Skin::defaults();
        // "Menu$" etc. must not hit SharedJSContext
        assert!(
            s.pick_client(
                "SharedJSContext",
                "https://steamloopback.host/x",
                &mut |_| Some(0)
            )
            .is_none()
        );
        let s = Skin {
            patches: vec![Patch::new("^SharedJSContext$", "a.css", "a.js")],
            millennium: false,
        };
        assert!(
            s.pick_client(
                "SharedJSContext",
                "https://steamloopback.host/x",
                &mut no_query
            )
            .is_some()
        );
    }

    #[test]
    fn selector_patches_use_the_query() {
        let s = Skin::defaults();
        let mut asked = Vec::new();
        let p = s
            .pick_client("Friends List", "https://steamloopback.host/x", &mut |sel| {
                asked.push(sel.join(","));
                Some(0)
            })
            .unwrap();
        assert_eq!(p.css, "friends.custom.css");
        assert_eq!(
            asked,
            vec![".friendsui-container,.ContextMenuPopupBody,.ModalDialogPopup,.FullModalOverlay"]
        );
    }

    #[test]
    fn transient_menu_matches_before_cef_reports_its_title() {
        let skin = Skin::defaults();
        let url = "about:blank?createflags=4538634&pid=0";
        let menu = skin
            .pick_client(url, url, &mut |selectors| {
                selectors.iter().position(|s| *s == ".ContextMenuPopupBody")
            })
            .unwrap();
        assert_eq!(menu.css, "libraryroot.custom.css");
        assert_eq!(menu.js, "libraryroot.custom.js");
        assert!(skin.pick_client(url, url, &mut no_query).is_none());
    }

    #[test]
    fn selector_batch_equals_first_match_for_every_six_rule_order() {
        // Each position is a title hit/miss or selector hit/miss. Compare
        // the identity of the returned patch, including duplicate patterns.
        let rules = ["^Steam$", "^Other$", ".present", ".absent"].map(|p| Patch::new(p, "", ""));
        for mut code in 0..4usize.pow(6) {
            let mut patches = Vec::new();
            let mut first = None;
            for i in 0..6 {
                let kind = code % 4;
                code /= 4;
                if kind == 0 || kind == 2 {
                    first.get_or_insert(i);
                }
                patches.push(rules[kind].clone());
            }
            let skin = Skin {
                patches,
                millennium: false,
            };
            let mut calls = 0;
            let picked =
                skin.pick_client("Steam", "https://steamloopback.host/", &mut |selectors| {
                    calls += 1;
                    selectors.iter().position(|&p| p == ".present")
                });
            assert!(calls <= 1);
            assert_eq!(
                picked.map(std::ptr::from_ref),
                first.map(|i| &skin.patches[i] as *const Patch)
            );
        }
    }

    #[test]
    fn batch_preserves_order_and_only_checks_before_title_match() {
        let skin = Skin::defaults();
        let p = skin
            .pick_client(
                "Account Menu",
                "about:blank?createflags=1",
                &mut |selectors| {
                    assert_eq!(selectors, [".friendsui-container"]);
                    None
                },
            )
            .unwrap();
        assert_eq!(p.css, "libraryroot.custom.css");
        let p = skin
            .pick_client(
                "Steam Big Picture Mode",
                "https://steamloopback.host/",
                &mut |_| panic!("unexpected query"),
            )
            .unwrap();
        assert_eq!(p.css, "bigpicture.custom.css");
    }

    #[test]
    fn clients_require_exact_authority_or_steam_popup() {
        for url in [
            "https://steamloopback.host.example/",
            "https://steamloopback.host@evil.test/",
            "data:text/html,Steam",
            "file:///a",
            "javascript:void(0)",
            "about:blank.example",
        ] {
            assert!(!is_client_url(url), "{url}");
        }
        assert!(is_client_url("https://STEAMLOOPBACK.host/index"));
        assert!(is_client_url("about:blank?createflags=123"));
    }

    #[test]
    fn missing_pattern_cannot_match_every_client() {
        let s =
            Skin::from_skin_json(br#"{"Patches":[{"TargetJs":"a.js"},{"MatchRegexString":" "}]}"#)
                .unwrap();
        assert!(s.patches.is_empty());
    }

    #[test]
    fn devtools_windows_match_on_url() {
        let s = Skin {
            patches: vec![Patch::new("^devtools://", "d.css", "")],
            millennium: false,
        };
        assert!(
            s.pick_client("whatever", "devtools://devtools/x", &mut no_query)
                .is_some()
        );
    }

    #[test]
    fn webkit_url_matching() {
        let s = Skin::defaults();
        assert_eq!(
            s.pick_webkit("https://store.steampowered.com/app/10")
                .unwrap()
                .css,
            "webkit.css"
        );
        assert!(s.pick_webkit("https://steamcommunity.com/id/x").is_some());
        assert!(
            s.pick_webkit("https://steamcommunity.com.evil.com/")
                .is_none()
        );
        assert!(s.pick_webkit("https://example.com/").is_none());
        assert!(!is_webkit_url("https://steamloopback.host/index.html"));
        assert!(!is_webkit_url("devtools://devtools/bundled/x"));
        assert!(is_webkit_url("https://store.steampowered.com/"));
        // Steam's popup windows are about:blank?createflags=... and must be handled as client windows
        assert!(!is_webkit_url(
            "about:blank?createflags=4538634&pid=0&browser=-1"
        ));
        assert!(!is_webkit_url("data:text/html,%3Cbody%3E%3C%2Fbody%3E"));
    }

    #[test]
    fn about_blank_popups_match_by_title() {
        let s = Skin::defaults();
        let url = "about:blank?createflags=4538634&pid=0&browser=-1&openerid=2";
        for (title, css) in [
            ("Steam", "libraryroot.custom.css"),
            ("Community Supernav", "libraryroot.custom.css"),
            ("Store Supernav", "libraryroot.custom.css"),
            ("Account Menu", "libraryroot.custom.css"),
            ("Games Root Menu", "libraryroot.custom.css"),
        ] {
            let p = s.pick_client(title, url, &mut no_query).unwrap();
            assert_eq!(p.css, css, "{title}");
        }
        assert!(
            s.pick_client(
                "data:text/html,<body></body>",
                "data:text/html,%3Cbody%3E",
                &mut no_query
            )
            .is_none()
        );
    }

    #[test]
    fn skin_json_without_defaults_uses_only_custom() {
        let s = Skin::from_skin_json(
            br#"{"Patches":[{"MatchRegexString":"^Steam$","TargetCss":"my.css"}]}"#,
        )
        .unwrap();
        assert_eq!(s.patches.len(), 1);
        assert_eq!(s.patches[0].css, "my.css");
        assert_eq!(s.patches[0].js, "");
    }

    #[test]
    fn skin_json_with_defaults_puts_custom_first_and_dedups() {
        let s = Skin::from_skin_json(
            br#"{"UseDefaultPatches":true,"Patches":[{"MatchRegexString":"^Steam$","TargetCss":"my.css"}]}"#,
        )
        .unwrap();
        assert_eq!(s.patches[0].css, "my.css");
        assert_eq!(s.patches.len(), 1 + default_patches().len());
        let only_flag = Skin::from_skin_json(br#"{"UseDefaultPatches":true}"#).unwrap();
        assert_eq!(only_flag.patches.len(), default_patches().len());
    }

    #[test]
    fn broken_json_is_none() {
        assert!(Skin::from_skin_json(b"{nope").is_none());
        assert!(Skin::from_skin_json(b"[]").is_none());
        assert!(Skin::from_skin_json(b"null").is_none());
        assert!(Skin::from_millennium_json(b"[]").is_none());
    }

    #[test]
    fn millennium_config() {
        let s = Skin::from_millennium_json(
            br#"{"patch":[
                {"url":"Steam","css":"a.css"},
                {"url":"","css":"b.css"},
                {"url":"^https://store\\.steampowered\\.com","js":"s.js","remote":false},
                {"url":"Nothing"}]}"#,
        )
        .unwrap();
        assert!(s.millennium);
        assert_eq!(s.patches.len(), 2);
        // Millennium title patterns are literal comparisons
        assert!(
            s.pick_client("Steam", "https://steamloopback.host/x", &mut no_query)
                .is_some()
        );
        assert!(
            s.pick_client("Steam 2", "https://steamloopback.host/x", &mut no_query)
                .is_none()
        );
        assert!(s.pick_webkit("https://store.steampowered.com/x").is_some());
    }

    #[test]
    fn load_prefers_skin_json_then_millennium_then_defaults() {
        let dir = std::env::temp_dir().join(format!("steamy-injector-skin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Skin::load(&dir).patches.len(), default_patches().len());
        std::fs::write(
            dir.join("config.json"),
            br#"{"patch":[{"url":"^X$","css":"x.css"}]}"#,
        )
        .unwrap();
        let s = Skin::load(&dir);
        assert!(s.millennium && s.patches.len() == 1);
        for size in [MAX_SKIN_BYTES, MAX_SKIN_BYTES + 1] {
            let mut bytes = br#"{"Patches":[]}"#.to_vec();
            bytes.resize(size as usize, b' ');
            std::fs::write(dir.join("skin.json"), bytes).unwrap();
            let skin = Skin::load(&dir);
            assert!(!skin.millennium);
            assert_eq!(skin.patches.is_empty(), size == MAX_SKIN_BYTES);
        }
        std::fs::write(dir.join("skin.json"), br#"{"Patches":[]}"#).unwrap();
        let s = Skin::load(&dir);
        assert!(!s.millennium && s.patches.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
