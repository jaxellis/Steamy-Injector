//! The snippets evaluated inside Steam's pages (ported from `Injector.InjectResourceAsync`
//! and `UpdateSystemAccentColorsInPage`).

/// CSS variable names exposed to skins (same as the original).
pub const ACCENT_NAMES: [&str; 7] = [
    "SystemAccentColor",
    "SystemAccentColorLight1",
    "SystemAccentColorLight2",
    "SystemAccentColorLight3",
    "SystemAccentColorDark1",
    "SystemAccentColorDark2",
    "SystemAccentColorDark3",
];

/// A JavaScript string literal for `s`.
fn lit(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

// Pass dynamic data as arguments so strings resembling placeholders cannot
// change the generated program. Recheck the page inside CEF, including after
// DOMContentLoaded, since it can navigate before CDP delivers the next event.
const INJECT: &str = include_str!("inject.js");

/// Adds a stylesheet or module, at most once per frame and URL.
pub fn inject_resource(
    frame_id: &str,
    is_css: bool,
    rel_path: &str,
    webkit: bool,
    page_url: &str,
) -> String {
    let id = lit(&format!("{frame_id}{}", if is_css { "css" } else { "js" }));
    let url = lit(&format!("https://steamloopback.host/{rel_path}"));
    let expected = lit(page_url);
    format!("{INJECT}({id},{is_css},{url},{webkit},{expected});")
}

/// Extra folders aren't served by Steam. Pass their UTF-8 contents as data
/// to the same guarded DOM installer, without exposing local paths.
pub fn inject_inline(
    frame_id: &str,
    css: bool,
    content: &str,
    web: bool,
    page_url: &str,
) -> String {
    let id = lit(&format!("{frame_id}{}", if css { "css" } else { "js" }));
    let expected = lit(page_url);
    let content = lit(content);
    format!("{INJECT}({id},{css},null,{web},{expected},{content});")
}

/// `:root { --SystemAccentColor: #rrggbb; ... }` for the seven colors, in `ACCENT_NAMES` order.
pub fn accent_css(colors: &[String; 7]) -> String {
    let mut css = String::from(":root { ");
    for (name, color) in ACCENT_NAMES.iter().zip(colors) {
        css.push_str(&format!("--{name}: {color}; "));
    }
    css.push('}');
    css
}

const ACCENT: &str = r#"(function () {
  function injectAcc() {
    if (!document.head) return;
    const css = __CSS__;
    let el = document.getElementById('SystemAccentColorInjection');
    if (el && el.tagName === 'STYLE') {
      if (el.textContent !== css) el.textContent = css;
      return;
    }
    el = document.createElement('style');
    el.id = 'SystemAccentColorInjection';
    el.textContent = css;
    document.head.append(el);
  }
  if (document.readyState === 'loading' && (__WEBKIT__ || !document.head)) addEventListener('DOMContentLoaded', injectAcc, {once: true});
  else injectAcc();
})();"#;

/// (Re)creates the `<style id="SystemAccentColorInjection">` element.
pub fn accent_style(css: &str, webkit: bool) -> String {
    ACCENT
        .replace("__WEBKIT__", if webkit { "true" } else { "false" })
        .replace("__CSS__", &lit(css))
}

/// One evaluation for all candidates. An invalid selector skips only its own rule.
pub fn query_selectors(selectors: &[&str]) -> String {
    let selectors = serde_json::to_string(selectors).expect("string array");
    format!(
        "{selectors}.findIndex(s => {{ try {{ return document.querySelector(s) !== null; }} catch {{ return false; }} }})"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_injection_snippet() {
        let js = inject_resource(
            "ABC123",
            true,
            "skins/Metro/libraryroot.custom.css",
            false,
            "about:blank",
        );
        assert!(js.contains(r#""ABC123css",true,"https://steamloopback.host/skins/Metro/libraryroot.custom.css",false,"about:blank""#));
        assert!(js.contains("el.rel = 'stylesheet'"));
        assert!(js.contains("location.href !== expected"));
    }

    #[test]
    fn js_injection_snippet_is_module_script() {
        let js = inject_resource(
            "ABC123",
            false,
            "friends.custom.js",
            true,
            "https://store.steampowered.com/",
        );
        assert!(js.contains("el.type = 'module'"));
        assert!(
            js.contains(r#""ABC123js",false,"https://steamloopback.host/friends.custom.js",true"#)
        );
        assert!(js.contains("DOMContentLoaded"));
        assert!(js.contains("type !== 'reload'"));
    }

    #[test]
    fn values_are_escaped() {
        let js = inject_resource("x\"y", true, "a\"b'c.css", false, "__ID__");
        assert!(js.ends_with(r#""__ID__");"#));
        assert!(js.contains(r#""x\"ycss""#));
        assert!(js.contains(r#"a\"b'c.css"#));
    }

    #[test]
    fn accent_variables() {
        let c: [String; 7] = std::array::from_fn(|i| format!("#00000{i}"));
        let css = accent_css(&c);
        assert!(css.starts_with(":root { --SystemAccentColor: #000000; "));
        assert!(css.contains("--SystemAccentColorDark3: #000006; }"));
        let js = accent_style(&css, false);
        assert!(js.contains("SystemAccentColorInjection"));
        assert!(!js.contains("__"));
    }

    #[test]
    fn selector_query_is_escaped() {
        let js = query_selectors(&[r#"[data-x="a"]"#]);
        assert!(js.contains(r#"["[data-x=\"a\"]"].findIndex"#));
    }
}
