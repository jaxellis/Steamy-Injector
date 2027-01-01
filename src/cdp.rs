//! Chrome DevTools Protocol session against Steam's CEF browser endpoint.
//!
//! One websocket on the *browser* target is enough:
//! - `Target.setDiscoverTargets` streams every window's title + URL (no attach needed to match titles),
//! - `Target.attachToTarget {flatten: true}` gives a session id; commands for that window carry it,
//! - `Runtime.evaluate` runs the injection snippets.
//!
//! The session is single-threaded and fully event driven: when nothing is happening the thread sits in a
//! blocking socket read after the bounded startup checks and delayed scripts finish.
//! Another thread can request cancellation by calling `shutdown()` on the shared stream.

use crate::config::valid_component;
use crate::folders::Files;
use crate::js;
use crate::skin::{self, Patch, Skin};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::{Error as WsError, Message, WebSocket};

/// The original waits 500 ms before injecting JS into Steam's own windows.
const JS_DELAY: Duration = Duration::from_millis(500);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
// Steam starts its debug endpoint before the final UI, DOM and resource server.
// Refresh current target metadata instead of replaying old URLs after navigation.
fn startup_checks(interval_secs: Option<u32>) -> Vec<Duration> {
    match interval_secs {
        None => [2, 8, 20, 45].map(Duration::from_secs).to_vec(),
        Some(0) => Vec::new(),
        Some(seconds) => (1..=4)
            .map(|n| Duration::from_secs(n * u64::from(seconds)))
            .collect(),
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    /// `prefers-color-scheme: dark`
    pub dark: bool,
    /// `:root { --SystemAccentColor: ...; }`
    pub css: String,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub retry_interval_secs: Option<u32>,
    pub css: bool,
    pub js: bool,
    pub css_files: Option<Files>,
    pub js_files: Option<Files>,
    pub theme: Option<Theme>,
    /// Skin folder relative to `steamui`, forward slashes, no trailing slash ("" = root).
    pub rel_skin_dir: String,
    /// Reload Steam's UI (the SharedJSContext page) once it has been discovered.
    pub reload_ui: bool,
}

// ---- Probing + connecting -------------------------------------------------------------------

/// `GET /json/version` on `127.0.0.1` and `::1` (Windows resolves "localhost" to either) and return the
/// `webSocketDebuggerUrl` rewritten to the address that answered (None if nothing answers).
#[cfg(test)]
pub fn probe(port: u16) -> Option<String> {
    probe_detail(port, &|_| true).ok().flatten()
}

/// None means the port is closed. An answering but unusable service is an
/// error, so the worker won't restart Steam to try to free an occupied port.
pub fn probe_detail(
    port: u16,
    verify: &dyn Fn(&TcpStream) -> bool,
) -> Result<Option<String>, String> {
    // Windows can take over a second to report a loopback refusal.
    probe_loopback(port, verify, |addr| {
        TcpStream::connect_timeout(addr, Duration::from_secs(3))
    })
}

fn probe_loopback(
    port: u16,
    verify: &dyn Fn(&TcpStream) -> bool,
    connect: impl Fn(&SocketAddr) -> std::io::Result<TcpStream>,
) -> Result<Option<String>, String> {
    let mut failure = None;
    for addr in [
        SocketAddr::from(([127, 0, 0, 1], port)),
        SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], port)),
    ] {
        let stream = match connect(&addr) {
            Ok(stream) => stream,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => continue,
            Err(e) => {
                failure.get_or_insert_with(|| format!("port check failed ({})", e.kind()));
                continue;
            }
        };
        if !verify(&stream) {
            failure = Some("debug port owner is not verified as Steam".into());
            continue;
        }
        match probe_addr(stream, addr) {
            Ok(url) => return Ok(Some(url)),
            Err(e) => failure = Some(e),
        }
    }
    failure.map_or(Ok(None), Err)
}

fn probe_addr(mut s: TcpStream, addr: SocketAddr) -> Result<String, String> {
    s.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    s.write_all(
        format!(
            "GET /json/version HTTP/1.1\r\nHost: {addr}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .map_err(|e| format!("send failed ({})", e.kind()))?;

    const LIMIT: usize = 64 * 1024;
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut body_start = None;
    let mut end = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("probe timed out".into());
        }
        s.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        let n = s.read(&mut chunk).map_err(|_| "probe read failed")?;
        if n == 0 {
            if end.is_some() {
                return Err("incomplete response".into());
            }
            break;
        }
        let start = buf.len().saturating_sub(3);
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > LIMIT {
            return Err("oversized response".into());
        }
        if body_start.is_none()
            && let Some(i) = buf[start..].windows(4).position(|w| w == b"\r\n\r\n")
        {
            let offset = start + i + 4;
            body_start = Some(offset);
            let head = std::str::from_utf8(&buf[..offset]).map_err(|_| "bad headers")?;
            let mut lines = head.lines();
            let mut status = lines.next().unwrap_or_default().split_ascii_whitespace();
            if !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1"))
                || status.next() != Some("200")
            {
                return Err("debug endpoint did not return HTTP 200".into());
            }
            for (key, value) in lines.filter_map(|l| l.split_once(':')) {
                if key.eq_ignore_ascii_case("content-length") {
                    let len = value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| "bad content length")?;
                    if len > LIMIT - offset || end.is_some() {
                        return Err("invalid response size".into());
                    }
                    end = Some(offset + len);
                }
            }
        }
        if let Some(end) = end
            && buf.len() >= end
        {
            buf.truncate(end);
            break;
        }
    }
    let body = &buf[body_start.ok_or("bad HTTP response")?..];
    let v: Value = serde_json::from_slice(body).map_err(|_| "invalid debug response")?;
    let path = v["webSocketDebuggerUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix("ws://"))
        .and_then(|r| r.split_once('/'))
        .map(|(_, p)| p)
        .filter(|p| {
            p.strip_prefix("devtools/browser/").is_some_and(|id| {
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        })
        .ok_or("missing browser websocket endpoint")?;
    Ok(format!("ws://{addr}/{path}"))
}

#[cfg(test)]
fn connect(ws_url: &str, skin: Skin, opts: Options) -> Result<(Session, Arc<TcpStream>), String> {
    connect_checked(ws_url, skin, opts, &|_| true)
}

// Use the same OS socket handle for the blocking read and its shutdown.
// A mutex here would prevent the tray from interrupting a blocked reader.
struct SessionStream(Arc<TcpStream>);

impl Read for SessionStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.as_ref().read(buf)
    }
}

impl Write for SessionStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.as_ref().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.as_ref().flush()
    }
}

/// Open the websocket and return the stream used to interrupt the session.
pub fn connect_checked(
    ws_url: &str,
    skin: Skin,
    opts: Options,
    verify: &dyn Fn(&TcpStream) -> bool,
) -> Result<(Session, Arc<TcpStream>), String> {
    let authority = ws_url
        .strip_prefix("ws://")
        .and_then(|r| r.split('/').next())
        .ok_or("unexpected websocket url")?;
    let addr = authority
        .parse::<SocketAddr>()
        .ok()
        .filter(|addr| addr.ip().is_loopback())
        .ok_or("expected loopback websocket")?;
    let stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    if !verify(&stream) {
        return Err("websocket owner is not verified as Steam".into());
    }
    let _ = stream.set_nodelay(true);
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let interrupt = Arc::new(stream);
    let stream = SessionStream(Arc::clone(&interrupt));
    let config = tungstenite::protocol::WebSocketConfig::default()
        .read_buffer_size(8192)
        .write_buffer_size(8192)
        .max_message_size(Some(2 << 20))
        .max_frame_size(Some(2 << 20));
    let (socket, _) = tungstenite::client::client_with_config(ws_url, stream, Some(config))
        .map_err(|_| "websocket handshake failed")?;
    Ok((Session::new(socket, skin, opts), interrupt))
}

// ---- Session --------------------------------------------------------------------------------

/// CDP error code for "Session with given id not found": the window was replaced, navigated to another
/// process or closed since we attached to it.
const ERR_NO_SESSION: i64 = -32001;

fn is_stale(response: &Value) -> bool {
    response["error"]["code"].as_i64() == Some(ERR_NO_SESSION)
}

#[derive(Default)]
struct Target {
    session: Option<String>,
    bypass_csp: bool,
}

struct Job {
    due: Instant,
    /// Window the script is for. The session is looked up when the job runs (it may have changed).
    target: String,
    url: String,
    file: String,
}

pub struct Session {
    socket: WebSocket<SessionStream>,
    next_id: u64,
    /// Messages received while waiting for a command response.
    queue: VecDeque<Value>,
    targets: HashMap<String, Target>,
    pending: VecDeque<Job>,
    css_rules: Rc<Skin>,
    js_rules: Rc<Skin>,
    opts: Options,
    reload_pending: bool,
}

impl Session {
    fn new(socket: WebSocket<SessionStream>, skin: Skin, opts: Options) -> Self {
        let reload_pending = opts.reload_ui;
        let skin = Rc::new(skin);
        let defaults = std::cell::LazyCell::new(|| Rc::new(Skin::defaults()));
        let rules = |external| {
            if external {
                Rc::clone(&defaults)
            } else {
                Rc::clone(&skin)
            }
        };
        Self {
            socket,
            next_id: 0,
            queue: VecDeque::new(),
            targets: HashMap::new(),
            pending: VecDeque::new(),
            css_rules: rules(opts.css_files.is_some()),
            js_rules: rules(opts.js_files.is_some()),
            opts,
            reload_pending,
        }
    }

    /// Runs until the connection ends (Steam closed, or `shutdown()` on the interrupt stream).
    /// Returns a short reason for the status line.
    pub fn run(&mut self) -> String {
        match self.run_inner() {
            Ok(()) => "connection closed".into(),
            Err(e) => e,
        }
    }

    fn run_inner(&mut self) -> Result<(), String> {
        self.discover(&startup_checks(self.opts.retry_interval_secs))
    }

    fn discover(&mut self, checks: &[Duration]) -> Result<(), String> {
        let response = self.call(
            "Target.setDiscoverTargets",
            &json!({ "discover": true }),
            None,
        )?;
        if response.get("error").is_some() {
            return Err("Steam rejected target discovery".into());
        }
        let began = Instant::now();
        let mut checks = checks.iter().map(|delay| began + *delay).peekable();
        loop {
            while let Some(ev) = self.queue.pop_front() {
                self.handle_event(&ev)?;
            }
            self.run_due_jobs()?;
            if !self.queue.is_empty() {
                continue;
            }
            if checks.next_if(|due| *due <= Instant::now()).is_some() {
                let snapshot = self.call("Target.getTargets", &json!({}), None)?;
                if let Some(infos) = snapshot["result"]["targetInfos"].as_array() {
                    dlog!("startup check: {} targets", infos.len());
                    self.apply_snapshot(infos)?;
                }
                continue;
            }
            // After the last check this goes back to an unlimited blocking read.
            let timeout = self
                .pending
                .front()
                .map(|j| j.due)
                .into_iter()
                .chain(checks.peek().copied())
                .min()
                .map(|d| d.saturating_duration_since(Instant::now()));
            if let Some(v) = self.read_msg(timeout)? {
                self.queue.push_back(v);
            }
        }
    }

    // -- transport --

    /// `Ok(None)` = timed out (or an unparsable message).
    fn read_msg(&mut self, timeout: Option<Duration>) -> Result<Option<Value>, String> {
        // Long user intervals exceed the Windows socket timeout range. Wake
        // early and recompute from the original deadline in discover().
        let timeout = timeout.map(|d| {
            d.clamp(
                Duration::from_millis(1),
                Duration::from_millis(u32::MAX as u64 - 1),
            )
        });
        self.socket
            .get_ref()
            .0
            .set_read_timeout(timeout)
            .map_err(|e| e.to_string())?;
        match self.socket.read() {
            Ok(Message::Text(t)) => Ok(serde_json::from_str(t.as_str()).ok()),
            Ok(Message::Close(_)) => Err("closed by Steam".into()),
            Ok(_) => Ok(None), // recalculate the remaining timeout
            Err(WsError::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Sends a command and waits for its response. Events that arrive in between are queued.
    /// CDP-level errors come back as `Ok` (the response contains an `error` object); only socket
    /// problems are `Err`.
    fn call(
        &mut self,
        method: &str,
        params: &Value,
        session: Option<&str>,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        #[derive(serde::Serialize)]
        struct Request<'a> {
            id: u64,
            method: &'a str,
            params: &'a Value,
            #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
            session: Option<&'a str>,
        }
        let msg = serde_json::to_string(&Request {
            id,
            method,
            params,
            session,
        })
        .map_err(|e| e.to_string())?;
        self.socket
            .send(Message::text(msg))
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("timed out waiting for {method}"));
            }
            if let Some(v) = self.read_msg(Some(left))? {
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(err) = v.get("error") {
                        dlog!("CDP error in {method}: {}", err["code"]);
                    }
                    return Ok(v);
                }
                if matches!(
                    v["method"].as_str(),
                    Some(
                        "Target.targetCreated"
                            | "Target.targetInfoChanged"
                            | "Target.targetDestroyed"
                            | "Target.detachedFromTarget"
                    )
                ) {
                    if self.queue.len() >= 1024 {
                        return Err("too many queued target changes".into());
                    }
                    self.queue.push_back(v);
                }
            }
        }
    }

    // -- per-window sessions --

    /// Forgets the session of a window (it is gone or was replaced) and drops its delayed scripts; the
    /// next call attaches again.
    fn forget_session(&mut self, id: &str) {
        if let Some(t) = self.targets.get_mut(id) {
            t.session = None;
            t.bypass_csp = false;
        }
        self.pending.retain(|j| j.target != id);
    }

    /// Session id for a window, attaching first when needed. `Ok(None)` = the window no longer exists.
    /// A fresh session starts without `prefers-color-scheme` emulation, so it is applied right here.
    fn session_for(&mut self, id: &str) -> Result<Option<String>, String> {
        if let Some(s) = self.targets.get(id).and_then(|t| t.session.clone()) {
            return Ok(Some(s));
        }
        let r = self.call(
            "Target.attachToTarget",
            &json!({ "targetId": id, "flatten": true }),
            None,
        )?;
        let Some(sid) = r["result"]["sessionId"].as_str().map(str::to_owned) else {
            return Ok(None); // the window is already gone
        };
        self.targets.entry(id.to_owned()).or_default().session = Some(sid.clone());
        if let Some(theme) = &self.opts.theme {
            let scheme = if theme.dark { "dark" } else { "light" };
            // Best effort: if this session is already dead, the caller's own call notices and retries.
            self.call(
                "Emulation.setEmulatedMedia",
                &json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] }),
                Some(&sid),
            )?;
        }
        Ok(Some(sid))
    }

    /// Sends `method` to window `id`. If the cached session turns out to be dead (-32001) it is dropped and
    /// the command is repeated once on a fresh session. `Ok(None)` = the window is gone (or won't attach).
    fn call_on(&mut self, id: &str, method: &str, params: Value) -> Result<Option<Value>, String> {
        for attempt in 1..=2 {
            let Some(sess) = self.session_for(id)? else {
                return Ok(None);
            };
            let r = self.call(method, &params, Some(&sess))?;
            if !is_stale(&r) {
                return Ok(Some(r));
            }
            dlog!("stale session for {id} in {method} (attempt {attempt}), re-attaching");
            self.forget_session(id);
        }
        Ok(None)
    }

    fn eval_on(&mut self, id: &str, expression: &str) -> Result<Option<Value>, String> {
        let r = self.call_on(
            id,
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )?;
        if r.as_ref()
            .is_some_and(|r| r["result"]["exceptionDetails"].is_object())
        {
            dlog!("JavaScript exception in {id}");
        }
        Ok(r)
    }

    // -- targets --

    fn apply_snapshot(&mut self, infos: &[Value]) -> Result<(), String> {
        // Events queued by getTargets precede its reply. Keep detach/destroy
        // events, but the reply supersedes older metadata for the same id.
        // Calls below may enqueue newer events. Leave those for the main loop.
        let ids: std::collections::HashSet<_> = infos
            .iter()
            .filter_map(|i| i["targetId"].as_str())
            .collect();
        for event in std::mem::take(&mut self.queue) {
            if matches!(
                event["method"].as_str(),
                Some("Target.targetCreated" | "Target.targetInfoChanged")
            ) && event["params"]["targetInfo"]["targetId"]
                .as_str()
                .is_some_and(|id| ids.contains(id))
            {
                continue;
            }
            self.handle_event(&event)?;
        }
        for info in infos {
            self.process(info)?;
        }
        Ok(())
    }

    fn handle_event(&mut self, ev: &Value) -> Result<(), String> {
        match ev["method"].as_str() {
            Some("Target.targetCreated" | "Target.targetInfoChanged") => {
                self.process(&ev["params"]["targetInfo"])
            }
            Some("Target.targetDestroyed") => {
                if let Some(id) = ev["params"]["targetId"].as_str() {
                    self.targets.remove(id);
                    self.pending.retain(|j| j.target != id);
                }
                Ok(())
            }
            Some("Target.detachedFromTarget") => {
                if let Some(sid) = ev["params"]["sessionId"].as_str() {
                    let ids: Vec<String> = self
                        .targets
                        .iter()
                        .filter(|(_, t)| t.session.as_deref() == Some(sid))
                        .map(|(id, _)| id.clone())
                        .collect();
                    for id in ids {
                        self.forget_session(&id);
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn query(&mut self, id: &str, selectors: &[&str]) -> Result<Option<usize>, String> {
        let r = self.eval_on(id, &js::query_selectors(selectors))?;
        Ok(r.and_then(|r| r["result"]["result"]["value"].as_u64())
            .map(|i| i as usize))
    }

    /// Handle one target (window): theme, optional UI reload, then the matching CSS/JS patch.
    fn process(&mut self, info: &Value) -> Result<(), String> {
        let Some(id) = info["targetId"].as_str() else {
            return Ok(());
        };
        if info["type"].as_str() != Some("page") {
            self.pending.retain(|j| j.target != id);
            self.set_bypass(id, false)?;
            return Ok(());
        }
        let title = info["title"].as_str().unwrap_or_default();
        let url = info["url"].as_str().unwrap_or_default();
        let webkit = skin::is_webkit_url(url);
        let client = skin::is_client_url(url);

        // A target id survives navigation. Don't let a queued client script or
        // a previous page's CSP setting carry over to an unrelated document.
        if !client {
            self.pending.retain(|j| j.target != id);
        }
        if !webkit {
            self.set_bypass(id, false)?;
            if !client {
                return Ok(());
            }
        }

        if self.reload_pending && client && title.eq_ignore_ascii_case("SharedJSContext") {
            self.pending.retain(|j| j.target != id);
            if self
                .call_on(id, "Page.reload", json!({}))?
                .is_some_and(|v| v.get("error").is_none())
            {
                self.reload_pending = false;
            }
            return Ok(());
        }

        // A folder always uses the built-in matches. A custom Steam skin
        // can still supply the other resource, but cannot redirect a local file.
        let css_rules = Rc::clone(&self.css_rules);
        let js_rules = Rc::clone(&self.js_rules);
        let css = if self.opts.css {
            self.pick(&css_rules, id, title, url, webkit)?
        } else {
            None
        };
        let js = if !self.opts.js {
            None
        } else if self.opts.css && Rc::ptr_eq(&css_rules, &js_rules) {
            css
        } else {
            self.pick(&js_rules, id, title, url, webkit)?
        };
        let matched = css.is_some() || js.is_some();
        dlog!("target {id}: matched={matched}");
        if (client || matched)
            && let Some(theme) = &self.opts.theme
        {
            self.eval_on(id, &js::accent_style(&theme.css, webkit, url))?;
        }
        self.inject(id, url, webkit, css, js)
    }

    fn pick<'a>(
        &mut self,
        skin: &'a Skin,
        id: &str,
        title: &str,
        url: &str,
        webkit: bool,
    ) -> Result<Option<&'a Patch>, String> {
        if webkit {
            return Ok(skin.pick_webkit(url));
        }
        let mut fatal = None;
        let picked = skin.pick_client(title, url, &mut |selectors| {
            self.query(id, selectors).unwrap_or_else(|e| {
                fatal = Some(e);
                None
            })
        });
        if let Some(e) = fatal {
            return Err(e);
        }
        Ok(picked)
    }

    fn set_bypass(&mut self, id: &str, enabled: bool) -> Result<bool, String> {
        if self.targets.get(id).is_some_and(|t| t.bypass_csp) == enabled {
            return Ok(true);
        }
        let Some(reply) = self.call_on(id, "Page.setBypassCSP", json!({ "enabled": enabled }))?
        else {
            return Ok(false);
        };
        if reply.get("error").is_some() {
            if !enabled {
                return Err("could not restore page CSP".into());
            }
            return Ok(false);
        }
        if let Some(target) = self.targets.get_mut(id) {
            target.bypass_csp = enabled;
        }
        Ok(true)
    }

    /// Interpret names as literal filesystem components, never URL syntax.
    fn rel_path(&self, file: &str) -> Option<String> {
        use std::fmt::Write;
        let mut path = String::new();
        let dir = self.opts.rel_skin_dir.as_str();
        let parts = dir
            .split('/')
            .filter(|_| !dir.is_empty())
            .chain(file.split(['/', '\\']));
        for part in parts {
            if part == "." {
                continue;
            }
            if !valid_component(part) {
                return None;
            }
            if !path.is_empty() {
                path.push('/');
            }
            for b in part.bytes() {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    path.push(b as char);
                } else {
                    write!(path, "%{b:02X}").ok()?;
                }
            }
        }
        Some(path)
    }

    fn resource(&self, name: &str, files: Option<&Files>, suffix: &str) -> Option<String> {
        if !name.ends_with(suffix) {
            return None;
        }
        match files {
            Some(files) => files.contains_key(name).then(|| name.to_owned()),
            None => self.rel_path(name),
        }
    }

    fn install(
        &mut self,
        id: &str,
        css: bool,
        file: &str,
        webkit: bool,
        url: &str,
    ) -> Result<(), String> {
        let files = if css {
            &self.opts.css_files
        } else {
            &self.opts.js_files
        };
        let expr = if let Some(files) = files {
            let Some(content) = files.get(file) else {
                return Ok(());
            };
            js::inject_inline(id, css, content, webkit, url)
        } else {
            js::inject_resource(id, css, file, webkit, url)
        };
        self.eval_on(id, &expr)?;
        Ok(())
    }

    fn inject(
        &mut self,
        id: &str,
        url: &str,
        webkit: bool,
        css: Option<&Patch>,
        js: Option<&Patch>,
    ) -> Result<(), String> {
        let css = css.and_then(|p| self.resource(&p.css, self.opts.css_files.as_ref(), ".css"));
        let js = js.and_then(|p| self.resource(&p.js, self.opts.js_files.as_ref(), ".js"));
        if js.is_none() {
            self.pending.retain(|j| j.target != id);
        }
        let active = css.is_some() || js.is_some();
        if !self.set_bypass(id, webkit && active)? || !active {
            return Ok(());
        }
        if let Some(path) = css {
            self.install(id, true, &path, webkit, url)?;
        }
        if let Some(path) = js {
            if webkit {
                self.install(id, false, &path, true, url)?;
            } else {
                // Repeated title updates must not keep postponing the same script.
                if self
                    .pending
                    .iter()
                    .any(|j| j.target == id && j.file == path && j.url == url)
                {
                    return Ok(());
                }
                self.pending.retain(|j| j.target != id);
                self.pending.push_back(Job {
                    due: Instant::now() + JS_DELAY,
                    target: id.to_owned(),
                    url: url.to_owned(),
                    file: path,
                });
            }
        }
        Ok(())
    }

    fn run_due_jobs(&mut self) -> Result<(), String> {
        while self
            .pending
            .front()
            .is_some_and(|j| j.due <= Instant::now())
        {
            let job = self.pending.pop_front().unwrap();
            self.install(&job.target, false, &job.file, false, &job.url)?;
            if !self.queue.is_empty() {
                break;
            }
        }
        Ok(())
    }
}

// ---- Tests (against a mock Steam) -----------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    type Log = Arc<Mutex<Vec<(Instant, String, Option<String>, Value)>>>;

    struct Mock {
        port: u16,
        log: Log,
    }

    impl Mock {
        fn calls(&self, method: &str) -> Vec<(Instant, Option<String>, Value)> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, m, _, _)| m == method)
                .map(|(t, _, s, p)| (*t, s.clone(), p.clone()))
                .collect()
        }

        /// Runtime.evaluate expressions sent to a given session.
        fn evals(&self, session: &str) -> Vec<(Instant, String)> {
            self.calls("Runtime.evaluate")
                .into_iter()
                .filter(|(_, s, _)| s.as_deref() == Some(session))
                .map(|(t, _, p)| (t, p["expression"].as_str().unwrap().to_owned()))
                .collect()
        }
    }

    fn target(id: &str, ty: &str, title: &str, url: &str) -> Value {
        json!({ "targetId": id, "type": ty, "title": title, "url": url, "attached": false })
    }

    fn steam_targets() -> Vec<Value> {
        vec![
            target(
                "T1",
                "page",
                "Steam",
                "https://steamloopback.host/index.html?x",
            ),
            target(
                "T2",
                "page",
                "SharedJSContext",
                "https://steamloopback.host/sharedjscontext.html",
            ),
            target(
                "T3",
                "page",
                "Friends List",
                "https://steamloopback.host/friends.html",
            ),
            target(
                "T4",
                "page",
                "Steam Store",
                "https://store.steampowered.com/",
            ),
            target(
                "T5",
                "service_worker",
                "sw",
                "https://steamloopback.host/sw.js",
            ),
        ]
    }

    /// Fake Steam: `/json/version` over HTTP plus a CDP websocket that closes after `run_for`.
    fn start_mock(targets: Vec<Value>, run_for: Duration) -> Mock {
        start_mock_with(targets, run_for, &[])
    }

    /// Like `start_mock`; the first session handed out for each id in `stale` is already dead: every command
    /// on it fails with -32001, like a window that Steam replaced behind our back.
    fn start_mock_with(targets: Vec<Value>, run_for: Duration, stale: &[&str]) -> Mock {
        let stale: Vec<String> = stale.iter().map(|s| s.to_string()).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let mut peek = [0u8; 64];
                let n = stream.peek(&mut peek).unwrap_or(0);
                if String::from_utf8_lossy(&peek[..n]).contains("/json/version") {
                    serve_http(stream, port);
                    continue;
                }
                serve_ws(stream, &targets, run_for, &log2, &stale);
                return;
            }
        });
        Mock { port, log }
    }

    fn serve_http(mut stream: TcpStream, port: u16) {
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let body = format!(
            r#"{{"Browser":"Mock","webSocketDebuggerUrl":"ws://localhost:{port}/devtools/browser/abc"}}"#
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        // keep the connection open (like a keep-alive server): the client must not wait for EOF
        thread::sleep(Duration::from_millis(300));
    }

    fn serve_ws(
        stream: TcpStream,
        targets: &[Value],
        run_for: Duration,
        log: &Log,
        stale: &[String],
    ) {
        let mut ws = tungstenite::accept(stream).unwrap();
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(25)))
            .unwrap();
        let deadline = Instant::now() + run_for;
        let mut attached_once: Vec<String> = Vec::new();
        let mut refreshed = false;
        loop {
            if Instant::now() > deadline {
                let _ = ws.close(None);
                let _ = ws.flush();
                return;
            }
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap();
                    let id = v["id"].clone();
                    let method = v["method"].as_str().unwrap().to_owned();
                    let sess = v["sessionId"].as_str().map(str::to_owned);
                    log.lock().unwrap().push((
                        Instant::now(),
                        method.clone(),
                        sess.clone(),
                        v["params"].clone(),
                    ));
                    if sess.as_deref().is_some_and(|s| s.ends_with("-dead")) {
                        let err = json!({ "code": -32001, "message": "Session with given id not found." });
                        ws.send(Message::text(json!({ "id": id, "error": err }).to_string()))
                            .unwrap();
                        continue;
                    }
                    let result = match method.as_str() {
                        "Target.getTargets" => {
                            refreshed = true;
                            json!({ "targetInfos": targets })
                        }
                        "Target.attachToTarget" => {
                            let tid = v["params"]["targetId"].as_str().unwrap().to_owned();
                            let first = !attached_once.contains(&tid);
                            attached_once.push(tid.clone());
                            if first && stale.contains(&tid) {
                                json!({ "sessionId": format!("S-{tid}-dead") })
                            } else {
                                json!({ "sessionId": format!("S-{tid}") })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = v["params"]["expression"].as_str().unwrap();
                            let ready = sess.as_deref() != Some("S-late") || refreshed;
                            json!({ "result": { "type": "number", "value": if ready && expr.contains(".friendsui-container") { 0 } else { -1 } } })
                        }
                        _ => json!({}),
                    };
                    ws.send(Message::text(
                        json!({ "id": id, "result": result }).to_string(),
                    ))
                    .unwrap();
                    if method == "Target.setDiscoverTargets" {
                        for t in targets {
                            let ev = json!({ "method": "Target.targetCreated", "params": { "targetInfo": t } });
                            ws.send(Message::text(ev.to_string())).unwrap();
                        }
                    }
                }
                Ok(_) => {}
                Err(WsError::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => return,
            }
        }
    }

    fn opts() -> Options {
        Options {
            retry_interval_secs: None,
            css: true,
            js: true,
            css_files: None,
            js_files: None,
            theme: Some(Theme {
                dark: true,
                css: ":root { --SystemAccentColor: #0078d4; }".into(),
            }),
            rel_skin_dir: "skins/test".into(),
            reload_ui: false,
        }
    }

    fn run_session(mock: &Mock, opts: Options) -> String {
        let url = probe(mock.port).expect("probe");
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), opts).expect("connect");
        session.run()
    }

    // The external benchmark driver owns the isolated page and verifies each stylesheet.
    #[test]
    #[ignore = "driven by scripts/benchmark.ps1"]
    fn benchmark_css_worker() {
        let url = std::env::var("BENCH_ENDPOINT").unwrap();
        let id = std::env::var("BENCH_TARGET").unwrap();
        let options = Options {
            js: false,
            theme: None,
            ..opts()
        };
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), options).unwrap();
        let info = session
            .call("Target.getTargetInfo", &json!({"targetId": id}), None)
            .unwrap();
        let target = &info["result"]["targetInfo"];
        assert_eq!(target["url"], "https://steamloopback.host/index.html");
        assert_eq!(target["title"], "Steam");
        println!("ready");
        for line in std::io::stdin().lines() {
            assert_eq!(line.unwrap(), "inject");
            session.process(target).unwrap();
            println!("done");
        }
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires a running Steam debug client with the Library open"]
    fn live_steam_library() {
        use crate::{config::Config, steam, sys};
        let cfg = Config::load().expect("valid Steamy Injector settings");
        let dir = steam::steam_dir(&cfg).expect("Steam installation");
        let pid = sys::steam_procs().steam.expect("Steam is running");
        let verify = |stream: &TcpStream| sys::steam_peer(stream, pid, &dir);
        let endpoint = probe_detail(cfg.cef_port, &verify)
            .unwrap()
            .expect("Steam debug port");
        let options = Options {
            theme: None,
            ..opts()
        };
        let (mut session, _interrupt) =
            connect_checked(&endpoint, Skin::defaults(), options, &verify).unwrap();
        let snapshot = session.call("Target.getTargets", &json!({}), None).unwrap();
        let info = snapshot["result"]["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| {
                let url = t["url"].as_str().unwrap_or_default();
                t["type"] == "page"
                    && t["title"] == "Steam"
                    && (url.starts_with("https://steamloopback.host/index.html")
                        || url.starts_with("about:blank?createflags="))
            })
            .expect("open the Steam Library");
        let id = info["targetId"].as_str().unwrap();
        let url = info["url"].as_str().unwrap();
        // Use separate DOM IDs so a running Steamy Injector instance keeps its own elements.
        let tag = format!("steamyInjectorSmoke{}", std::process::id());
        let style = js::inject_inline(
            &tag,
            true,
            &format!(":root {{ --{tag}: applied }}"),
            false,
            url,
        );
        let script = js::inject_inline(
            &tag,
            false,
            &format!("document.getElementById('{tag}js').dataset.ran='yes'"),
            false,
            url,
        );
        let expr = format!(
            r#"(async () => {{
            if (!document.head || document.readyState === 'loading') return 'not ready';
            try {{
                {style}
                {script}
                const module = document.getElementById('{tag}js');
                for (let i = 0; i < 40 && module?.dataset.ran !== 'yes'; ++i)
                    await new Promise(resolve => setTimeout(resolve, 50));
                return [getComputedStyle(document.documentElement).getPropertyValue('--{tag}').trim(),
                        module?.dataset.ran];
            }} finally {{
                document.getElementById('{tag}css')?.remove();
                document.getElementById('{tag}js')?.remove();
            }}
        }})()"#
        );
        let result = session
            .call_on(
                id,
                "Runtime.evaluate",
                json!({"expression":expr,"awaitPromise":true,"returnByValue":true}),
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            result["result"]["result"]["value"],
            json!(["applied", "yes"])
        );
    }

    #[test]
    fn retry_schedule_is_bounded_and_preserves_automatic_timing() {
        assert_eq!(
            startup_checks(None),
            [2, 8, 20, 45].map(Duration::from_secs)
        );
        assert_eq!(
            startup_checks(Some(7)),
            [7, 14, 21, 28].map(Duration::from_secs)
        );
        assert!(startup_checks(Some(0)).is_empty());
        assert_eq!(
            startup_checks(Some(u32::MAX))[3].as_secs(),
            4 * u64::from(u32::MAX)
        );
    }

    #[test]
    fn startup_rechecks_late_dom_without_new_events_then_stops() {
        let mock = start_mock(
            vec![target(
                "late",
                "page",
                "Friends",
                "https://steamloopback.host/friends.html",
            )],
            Duration::from_millis(1100),
        );
        let url = probe(mock.port).unwrap();
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), opts()).unwrap();
        session
            .discover(&[Duration::from_millis(90), Duration::from_millis(220)])
            .unwrap_err();
        let checks = mock.calls("Target.getTargets");
        assert_eq!(checks.len(), 2);
        let evals = mock.evals("S-late");
        assert!(
            evals
                .iter()
                .any(|(time, expr)| *time < checks[0].0 && expr.contains(".friendsui-container"))
        );
        let css: Vec<_> = evals
            .iter()
            .filter(|(_, e)| e.contains("friends.custom.css"))
            .collect();
        assert_eq!(css.len(), 2);
        assert!(css[0].0 >= checks[0].0);
        assert_eq!(
            evals
                .iter()
                .filter(|(_, e)| e.contains("friends.custom.js"))
                .count(),
            1
        );
        assert!(session.pending.is_empty());
    }

    #[test]
    fn external_css_and_js_use_only_builtin_routes_and_skip_missing_files() {
        let mock = start_mock(steam_targets(), Duration::from_millis(1100));
        let url = probe(mock.port).unwrap();
        let skin = Skin::from_skin_json(br#"{"Patches":[{"MatchRegexString":"SharedJSContext","TargetJs":"libraryroot.custom.js"}]}"#).unwrap();
        let opts = Options {
            css_files: Some(Files::from([(
                "libraryroot.custom.css".into(),
                "/*local css*/".into(),
            )])),
            js_files: Some(Files::from([(
                "libraryroot.custom.js".into(),
                "/*local js*/".into(),
            )])),
            theme: None,
            ..opts()
        };
        let (mut session, _interrupt) = connect(&url, skin, opts).unwrap();
        session.run();
        let main = mock.evals("S-T1");
        assert_eq!(main.len(), 2);
        assert!(main[0].1.contains("/*local css*/"));
        assert!(main[1].1.contains("/*local js*/"));
        assert!(mock.evals("S-T2").is_empty());
        assert_eq!(mock.evals("S-T3").len(), 1); // selector query only
        assert!(mock.evals("S-T4").is_empty());
        assert!(mock.calls("Page.setBypassCSP").is_empty());
    }

    #[test]
    fn custom_steam_css_can_coexist_with_folder_js_and_js_can_be_disabled() {
        let mock = start_mock(vec![], Duration::from_secs(3));
        let url = probe(mock.port).unwrap();
        let skin = Skin::from_skin_json(br#"{"Patches":[{"MatchRegexString":"^https://","TargetCss":"special.css","TargetJs":"special.js"}]}"#).unwrap();
        let opts = Options {
            js_files: Some(Files::from([("webkit.js".into(), "/*local web*/".into())])),
            theme: None,
            ..opts()
        };
        let (mut session, _interrupt) = connect(&url, skin, opts).unwrap();
        let store = &steam_targets()[3];
        session.process(store).unwrap();
        session.opts.js = false;
        session.process(store).unwrap();
        let evals = mock.evals("S-T4");
        assert_eq!(evals.len(), 3);
        assert!(evals[0].1.contains("skins/test/special.css"));
        assert!(evals[1].1.contains("/*local web*/"));
        assert!(evals[2].1.contains("skins/test/special.css"));
    }

    #[test]
    fn probe_reads_ws_url_without_waiting_for_eof() {
        let mock = start_mock(vec![], Duration::from_millis(10));
        let started = Instant::now();
        let url = probe(mock.port).unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "probe waited for EOF"
        );
        assert!(url.starts_with("ws://127.0.0.1:"));
        assert!(url.ends_with("/devtools/browser/abc"));
    }

    #[test]
    fn rejected_owner_receives_no_http_or_websocket_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(probe_detail(addr.port(), &|_| false).is_err());
        assert!(
            connect_checked(
                &format!("ws://{addr}/devtools/browser/id"),
                Skin::defaults(),
                opts(),
                &|_| false
            )
            .is_err()
        );
        for _ in 0..2 {
            let (mut peer, _) = listener.accept().unwrap();
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn probe_rejects_errors_truncation_and_non_browser_paths() {
        for (status, path, extra) in [
            (404, "browser/id", 0),
            (200, "page/id", 0),
            (200, "browser/id", 5),
            (200, "browser/../id", 0),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (mut peer, _) = listener.accept().unwrap();
                let _ = peer.read(&mut [0; 1024]).unwrap();
                let body =
                    format!(r#"{{"webSocketDebuggerUrl":"ws://localhost/devtools/{path}"}}"#);
                write!(
                    peer,
                    "HTTP/1.1 {status} status\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len() + extra
                )
                .unwrap();
            });
            assert!(probe_addr(TcpStream::connect(addr).unwrap(), addr).is_err());
            server.join().unwrap();
        }
    }

    #[test]
    fn only_two_refusals_prove_the_port_closed() {
        use std::io::ErrorKind::{ConnectionRefused, PermissionDenied, TimedOut};
        let kinds = [ConnectionRefused, TimedOut, PermissionDenied];
        for v4 in kinds {
            for v6 in kinds {
                let result = probe_loopback(8080, &|_| unreachable!(), |addr| {
                    Err(if addr.is_ipv4() { v4 } else { v6 }.into())
                });
                assert_eq!(
                    result == Ok(None),
                    v4 == ConnectionRefused && v6 == ConnectionRefused
                );
            }
        }
    }

    #[test]
    fn probe_closed_port_is_none() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert_eq!(probe_detail(port, &|_| true), Ok(None));
    }

    #[test]
    fn injects_into_the_right_windows() {
        let mock = start_mock(steam_targets(), Duration::from_millis(1500));
        let reason = run_session(&mock, opts());
        assert!(!reason.is_empty());

        // only "page" targets are attached
        let attached: Vec<String> = mock
            .calls("Target.attachToTarget")
            .iter()
            .map(|(_, _, p)| p["targetId"].as_str().unwrap().to_owned())
            .collect();
        assert!(!attached.contains(&"T5".to_owned()));
        assert_eq!(
            attached.iter().filter(|a| *a == "T1").count(),
            1,
            "attach once per window"
        );

        // Steam main window: css immediately, js after ~500 ms
        let t1 = mock.evals("S-T1");
        let css = t1
            .iter()
            .find(|(_, e)| e.contains("skins/test/libraryroot.custom.css"))
            .expect("css");
        let jsx = t1
            .iter()
            .find(|(_, e)| e.contains("skins/test/libraryroot.custom.js"))
            .expect("js");
        assert!(
            jsx.0.duration_since(css.0) >= Duration::from_millis(400),
            "js should be delayed"
        );

        // Friends window found through the selector query
        let t3 = mock.evals("S-T3");
        assert!(t3.iter().any(|(_, e)| e.contains("friends.custom.css")));

        // Store page: CSP bypass + immediate css/js
        assert!(
            mock.calls("Page.setBypassCSP")
                .iter()
                .any(|(_, s, _)| s.as_deref() == Some("S-T4"))
        );
        let t4 = mock.evals("S-T4");
        assert!(t4.iter().any(|(_, e)| e.contains("skins/test/webkit.css")));
        assert!(t4.iter().any(|(_, e)| e.contains("skins/test/webkit.js")));

        // SharedJSContext is never patched (only the accent style may be evaluated there)
        assert!(
            !mock
                .evals("S-T2")
                .iter()
                .any(|(_, e)| e.contains("steamloopback.host/skins"))
        );

        // color scheme emulated on every page
        let media = mock.calls("Emulation.setEmulatedMedia");
        assert_eq!(media.len(), 4);
        assert!(
            media
                .iter()
                .all(|(_, _, p)| p["features"][0]["value"] == "dark")
        );
        // accent variables injected
        assert!(
            t1.iter()
                .any(|(_, e)| e.contains("SystemAccentColorInjection")
                    && e.contains("--SystemAccentColor"))
        );
    }

    /// Regression: Steam's popups are reported as `about:blank?createflags=...` and must be matched by title.
    #[test]
    fn about_blank_popups_are_patched_by_title() {
        let blank =
            "about:blank?createflags=4538634&pid=0&browser=-1&screenavailwidth=2560&openerid=2";
        let targets = vec![
            target("P1", "page", "Community Supernav", blank),
            target(
                "P2",
                "page",
                "Steam",
                "about:blank?createflags=274&minwidth=1010",
            ),
            target("P3", "page", "Totally Unknown", blank),
        ];
        let mock = start_mock(targets, Duration::from_millis(900));
        run_session(&mock, opts());

        for s in ["S-P1", "S-P2"] {
            assert!(
                mock.evals(s)
                    .iter()
                    .any(|(_, e)| e.contains("skins/test/libraryroot.custom.css")),
                "{s} should get the client css"
            );
        }
        // (the mock answers every `.friendsui-container` query with index 0, so only the title-based
        // patches are checked here)
        assert!(
            !mock
                .evals("S-P3")
                .iter()
                .any(|(_, e)| e.contains("libraryroot.custom")),
            "unknown windows get no title-based patch"
        );
        // these are client windows, not web pages: no CSP bypass
        assert!(mock.calls("Page.setBypassCSP").is_empty());
    }

    /// Regression: "Session with given id not found" must not turn into "no patch matched".
    #[test]
    fn stale_sessions_are_replaced_and_the_call_is_retried() {
        let blank = "about:blank?createflags=4538634&pid=0&browser=-1&openerid=2";
        let targets = vec![
            target("P1", "page", "Library Supernav", blank),
            // matched through a selector query, which used to fail silently on a dead session
            target("P2", "page", "Friends List", blank),
        ];
        let mock = start_mock_with(targets, Duration::from_millis(900), &["P1", "P2"]);
        run_session(&mock, opts());

        // the dead session is dropped and a second one is opened
        for id in ["P1", "P2"] {
            let attaches = mock
                .calls("Target.attachToTarget")
                .iter()
                .filter(|(_, _, p)| p["targetId"] == id)
                .count();
            assert_eq!(attaches, 2, "{id}: re-attach after -32001");
        }
        assert!(
            mock.evals("S-P1")
                .iter()
                .any(|(_, e)| e.contains("skins/test/libraryroot.custom.css"))
        );
        assert!(
            mock.evals("S-P2")
                .iter()
                .any(|(_, e)| e.contains("friends.custom.css")),
            "selector match survives a stale session"
        );
        // color scheme emulation is re-applied on the new session
        let media = mock.calls("Emulation.setEmulatedMedia");
        assert!(media.iter().any(|(_, s, _)| s.as_deref() == Some("S-P1")));
        // and the dead session is not used again after the retry
        let after = mock.evals("S-P1-dead");
        assert!(
            after.len() <= 2,
            "dead session reused {} times",
            after.len()
        );
    }

    #[test]
    fn toggles_and_theme_off_are_respected() {
        let mock = start_mock(steam_targets(), Duration::from_millis(900));
        let mut o = opts();
        o.js = false;
        o.theme = None;
        run_session(&mock, o);
        assert!(mock.calls("Emulation.setEmulatedMedia").is_empty());
        let all: Vec<String> = ["S-T1", "S-T3", "S-T4"]
            .iter()
            .flat_map(|s| mock.evals(s))
            .map(|(_, e)| e)
            .collect();
        assert!(all.iter().any(|e| e.contains(".css")));
        assert!(
            !all.iter().any(|e| e.contains(".js\"")),
            "js injection must be off"
        );
        // without theme, windows that need no patch/selector are never attached
        let attached: Vec<String> = mock
            .calls("Target.attachToTarget")
            .iter()
            .map(|(_, _, p)| p["targetId"].as_str().unwrap().to_owned())
            .collect();
        assert!(!attached.contains(&"T2".to_owned()));
    }

    #[test]
    fn reload_ui_reloads_only_shared_js_context() {
        let mock = start_mock(steam_targets(), Duration::from_millis(500));
        let mut o = opts();
        o.reload_ui = true;
        run_session(&mock, o);
        let reloads = mock.calls("Page.reload");
        assert_eq!(reloads.len(), 1);
        assert_eq!(reloads[0].1.as_deref(), Some("S-T2"));
    }

    #[test]
    fn shutdown_from_another_thread_ends_a_blocked_session() {
        let mock = start_mock(vec![], Duration::from_secs(30));
        let url = probe(mock.port).unwrap();
        let (mut session, interrupt) = connect(&url, Skin::defaults(), opts()).unwrap();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            interrupt.shutdown(std::net::Shutdown::Both).unwrap();
        });
        let started = Instant::now();
        let reason = session.run();
        t.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "run() did not return: {reason}"
        );
    }

    #[test]
    fn navigation_cancels_delayed_script_and_restores_csp() {
        let mock = start_mock(vec![], Duration::from_secs(3));
        let url = probe(mock.port).unwrap();
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), opts()).unwrap();
        let page = |url| target("T", "page", "Steam", url);
        session
            .process(&page("https://steamloopback.host/index.html"))
            .unwrap();
        assert_eq!(session.pending.len(), 1);
        let due = session.pending[0].due;
        session
            .process(&page("https://steamloopback.host/index.html"))
            .unwrap();
        assert_eq!(session.pending[0].due, due);
        session
            .process(&page("https://store.steampowered.com/"))
            .unwrap();
        assert!(session.pending.is_empty());
        session
            .process(&page("https://store.steampowered.com/"))
            .unwrap();
        let before = mock.evals("S-T").len();
        for url in [
            "https://steamloopback.host.evil.test/",
            "https://example.org/",
            "data:text/html,x",
        ] {
            session.process(&page(url)).unwrap();
        }
        assert_eq!(mock.evals("S-T").len(), before);
        let bypass = mock.calls("Page.setBypassCSP");
        assert_eq!(bypass.len(), 2);
        assert_eq!(bypass[0].2["enabled"], true);
        assert_eq!(bypass[1].2["enabled"], false);
    }

    #[test]
    fn all_two_target_job_transitions_preserve_order_and_deadlines() {
        let mock = start_mock(vec![], Duration::from_secs(5));
        let url = probe(mock.port).unwrap();
        let options = Options {
            theme: None,
            css: false,
            ..opts()
        };
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), options).unwrap();
        // Represent the queue by ordered (target, route) pairs. The two
        // alternate routes change only the file or only the URL.
        let routes = [
            (
                "Steam",
                "https://steamloopback.host/",
                "libraryroot.custom.js",
            ),
            (
                "Steam Big Picture Mode",
                "https://steamloopback.host/",
                "bigpicture.custom.js",
            ),
            (
                "Steam",
                "https://steamloopback.host/x",
                "libraryroot.custom.js",
            ),
        ];
        let mut states: Vec<Vec<(&str, usize)>> = vec![vec![]];
        let mut index = 0;
        while index < states.len() {
            let state = states[index].clone();
            index += 1;
            for id in ["A", "B"] {
                for action in 0..6 {
                    let now = Instant::now();
                    session.pending = state
                        .iter()
                        .enumerate()
                        .map(|(i, &(target, route))| Job {
                            target: target.into(),
                            file: format!("skins/test/{}", routes[route].2),
                            url: routes[route].1.into(),
                            due: now + Duration::from_millis(i as u64),
                        })
                        .collect();
                    let mut next = state.clone();
                    if !next.contains(&(id, action)) {
                        next.retain(|&(t, _)| t != id);
                        if action < routes.len() {
                            next.push((id, action));
                        }
                    }
                    match action {
                        3 => session.process(&target(id, "page", "SharedJSContext", routes[0].1)).unwrap(),
                        4 => session.handle_event(&json!({"method":"Target.targetDestroyed","params":{"targetId":id}})).unwrap(),
                        5 => session.forget_session(id),
                        i => session.process(&target(id, "page", routes[i].0, routes[i].1)).unwrap(),
                    }
                    assert_eq!(session.pending.len(), next.len());
                    for (job, &(t, r)) in session.pending.iter().zip(&next) {
                        assert_eq!(job.target, t);
                        assert_eq!(job.url, routes[r].1);
                        assert_eq!(job.file, format!("skins/test/{}", routes[r].2));
                        if let Some(i) = state.iter().position(|&entry| entry == (t, r)) {
                            assert_eq!(job.due, now + Duration::from_millis(i as u64));
                        } else {
                            assert!(job.due >= now + JS_DELAY);
                        }
                    }
                    if !states.contains(&next) {
                        states.push(next);
                    }
                }
            }
        }
        assert_eq!(states.len(), 1 + 2 * 3 + 2 * 3 * 3);
        assert!(mock.calls("Runtime.evaluate").is_empty());
    }

    #[test]
    fn snapshot_supersedes_earlier_events_without_losing_destruction() {
        let mock = start_mock(vec![], Duration::from_secs(3));
        let url = probe(mock.port).unwrap();
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), opts()).unwrap();
        let old = target("T", "page", "Steam", "https://steamloopback.host/");
        session
            .process(&target(
                "gone",
                "page",
                "Steam",
                "https://steamloopback.host/",
            ))
            .unwrap();
        session
            .queue
            .push_back(json!({"method":"Target.targetInfoChanged","params":{"targetInfo":old}}));
        session
            .queue
            .push_back(json!({"method":"Target.targetDestroyed","params":{"targetId":"gone"}}));
        session
            .apply_snapshot(&[target("T", "page", "", "https://example.org/")])
            .unwrap();
        assert!(session.queue.is_empty());
        assert!(session.pending.is_empty());
        assert!(session.targets.is_empty());
        assert!(mock.evals("S-T").is_empty());
    }

    #[test]
    fn a_target_that_stops_being_a_page_loses_its_job_and_bypass() {
        let mock = start_mock(vec![], Duration::from_secs(3));
        let url = probe(mock.port).unwrap();
        let (mut session, _interrupt) = connect(&url, Skin::defaults(), opts()).unwrap();
        let other = target("T", "worker", "", "");
        session
            .process(&target("T", "page", "Steam", "https://steamloopback.host/"))
            .unwrap();
        session.process(&other).unwrap();
        assert!(session.pending.is_empty());
        session
            .process(&target("T", "page", "", "https://steamcommunity.com/"))
            .unwrap();
        session.process(&other).unwrap();
        assert!(!session.targets["T"].bypass_csp);
    }

    #[test]
    fn no_csp_bypass_for_disabled_or_invalid_resources() {
        let mock = start_mock(vec![], Duration::from_secs(3));
        let url = probe(mock.port).unwrap();
        let o = Options {
            js: false,
            theme: None,
            ..opts()
        };
        let skin = Skin::from_skin_json(br#"{"Patches":[{"MatchRegexString":"^https://","TargetCss":"../escape.css","TargetJs":"a.js"}]}"#).unwrap();
        let (mut session, _interrupt) = connect(&url, skin, o).unwrap();
        session
            .process(&target(
                "T",
                "page",
                "Steam",
                "https://store.steampowered.com/",
            ))
            .unwrap();
        assert!(mock.calls("Page.setBypassCSP").is_empty());
        assert!(mock.calls("Target.attachToTarget").is_empty());
    }

    #[test]
    fn rel_path_handles_root_and_nested_dirs() {
        let mock = start_mock(vec![], Duration::from_millis(10));
        let url = probe(mock.port).unwrap();
        let mut o = opts();
        o.rel_skin_dir = String::new();
        let (s, _i) = connect(&url, Skin::defaults(), o.clone()).unwrap();
        assert_eq!(s.rel_path("a.css").unwrap(), "a.css");
        for bad in [
            "../a.css",
            "sub/../a.css",
            "sub\\..\\a.css",
            "/a.css",
            "C:\\a.css",
            "file?name.css",
            "//host/a.css",
        ] {
            assert!(s.rel_path(bad).is_none(), "{bad}");
        }
        assert_eq!(s.rel_path("./%2e%2e/#.css").unwrap(), "%252e%252e/%23.css");
        let mut s = s;
        s.opts.rel_skin_dir = "skins/My Skin".into();
        assert_eq!(
            s.rel_path("sub\\a.css").unwrap(),
            "skins/My%20Skin/sub/a.css"
        );
    }
}
