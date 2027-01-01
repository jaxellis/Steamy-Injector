# Steamy Injector

[Download for Windows x64](https://github.com/jaxellis/Steamy-Injector/releases/latest) · [Benchmarks](#benchmarks) · [Build from source](#build-and-run)

Steamy Injector is a Rust tray app for Windows 11 x64 that applies CSS and JavaScript
skins to Steam. Launch the app and choose **Skins → Add Skin Folder** from the tray.
CSS is on by default. JavaScript is opt-in.

Steamy Injector may request a Steam restart to enable the local debug port.
Read [Connection and skin safety](#connection-and-skin-safety) before enabling scripts.

## Benchmarks

The standalone Rust executable is **98% smaller** than the self-contained
[SFP 0.0.72 Windows x64 build](https://github.com/PhantomGamers/SFP/releases/tag/0.0.72).

| Windows x64 | SFP 0.0.72 | Steamy Injector 0.1.0 |
|---|---:|---:|
| Self-contained executable | 93.27 MiB | **1.88 MiB** |
| 100,000 matches of the window title `Steam` | 17.99 ms | **7.02 ms** |
| Idle RAM | 52.36 MiB | **8.41 MiB** |
| RAM during CSS injection | 67.11 MiB | **8.41 MiB** |
| Idle CPU | **0.000%** | **0.000%** |
| CPU during CSS injection | 1.852% | **0.058%** |

Sizes compare the extracted `SFP_UI.exe` and the release `steamy-injector.exe`.
Performance figures are medians of three runs. The title test uses
[SFP's default rules](https://github.com/PhantomGamers/SFP/blob/0.0.72/SFP/Models/Injection/Config/SfpConfig.cs)
and Rust's `Skin::pick_client`. Each run discards 30 warm-up batches and
takes the median of 21 timed batches.

RAM and CPU cover the injection workers, excluding Steam, tray UIs and the browser.
The benchmark runs [SFP's client-frame code](https://github.com/PhantomGamers/SFP/blob/0.0.72/SFP/Models/Injection/Injector.cs)
and Rust's `Session::process` against a local Steam Library fixture in headless Chromium.
After 30 warm-ups, each worker waits five seconds, then injects CSS 500 times
over five seconds. The driver checks the computed style and removes the stylesheet
after every injection. The test uses a [steamui-watch](https://github.com/beallio/steamui-watch)
selector. RAM is mean working set sampled every 100 ms. CPU is a percentage of
total logical CPU capacity. Zero means no measurable CPU time in the sample.

Run `.\scripts\benchmark.ps1` with PowerShell 7.4+, Rust, .NET 10 SDK and
Chrome or Edge to rebuild, measure and refresh this section automatically.

## Install or update

From the [latest release](https://github.com/jaxellis/Steamy-Injector/releases/latest),
run `steamy-injector-<version>-x64-setup.exe` and choose a writable folder.
The default is `%LOCALAPPDATA%\Programs\Steamy Injector`. You can launch
**Steamy Injector** from the Start menu or run `steamy-injector.exe` directly.

For a standalone copy, download only `steamy-injector.exe`. To check a download,
run `Get-FileHash .\steamy-injector.exe -Algorithm SHA256` in PowerShell, substituting
the installer filename if needed. Compare the result with its entry in `SHA256SUMS`.

If you used a build with a different name, quit it and disable its login entry
before starting Steamy Injector. To keep your settings, copy the old build's
`config.json` into `%APPDATA%\Steamy Injector` before the first launch.
The installer leaves other apps and their settings alone.

For updates, choose **Quit** in the tray menu before running setup. Setup suggests
the previous installation folder or a standalone copy registered to run at login.
Choose the folder containing `steamy-injector.exe` to update it in place. Selecting
a different folder moves an installer-managed copy and leaves a standalone copy
in place. Setup keeps your settings and updates the login entry if needed.

To uninstall, quit the app and remove **Steamy Injector** from **Settings → Apps →
Installed apps**. Choose **Yes** to delete the settings, debug log and temporary
settings files, or **No** to keep them. Both options remove the app, Start menu
shortcut, uninstaller in `%LOCALAPPDATA%\Steamy Injector Setup` and matching login
entry. Skin and script folders stay in place. Silent uninstall keeps app data
unless you pass `/PURGE=1` to the uninstaller.

## Build and run

Use the x64 MSVC Rust toolchain, Windows SDK and Visual Studio C++ Build Tools.
The release script remaps local build paths and checks the executable before packaging.

```powershell
.\scripts\release.ps1
.\target\release\steamy-injector.exe
```

The executable links the C runtime statically. Click the tray icon to open the menu.
Enable **Run Steamy Injector at login** to start the app automatically.

The menu reopens at the same position after changing a setting. Escape, clicking elsewhere, opening
a file or folder, re-injecting, reloading the UI, starting or restarting Steam, and quitting dismiss it.

### Build and test the installer

After the release build, use Inno Setup 7 and PowerShell from the repository root.

```powershell
& "$env:ProgramFiles\Inno Setup 7\ISCC.exe" installer\steamy-injector.iss
.\tests\installer.ps1
```

The installer in `target\installer` takes its version from the release executable. The test
builds a separate installer with isolated paths and HKCU keys. It checks standalone adoption,
same-version replacement, moving, both uninstall choices and preservation of unrelated files.

## Adding a folder

Choose **Skins → Add Skin Folder** for CSS or **JS → Add JS Folder** for scripts. Each menu remembers
multiple folders and uses one at a time. **Inject JS** stays off until you explicitly enable it.
Selecting an added CSS folder leaves the JS source unchanged. To return to Steam's files, select a
regular skin or **JS → Use Steam skin**. **Forget selected folder** only removes the saved reference.

Steamy Injector reads only these top-level files from an added folder, using the built-in window matches.

| Window | CSS | JavaScript |
|---|---|---|
| Library, overlay, menus and dialogs | `libraryroot.custom.css` | `libraryroot.custom.js` |
| Big Picture | `bigpicture.custom.css` | `bigpicture.custom.js` |
| Friends and chat | `friends.custom.css` | `friends.custom.js` |
| Notifications | `notifications.custom.css` | `notifications.custom.js` |
| Steam store and community pages | `webkit.css` | `webkit.js` |

Use self-contained UTF-8 files up to 2 MiB each in a local folder without symlinks or junctions.
Steamy Injector places their text directly in style or module elements. It does not serve adjacent assets or
read manifests from added folders. Relative URLs resolve in the page. Only choose trusted files.
Missing files are skipped. Choose **Re-inject now** after editing files. Reload Steam UI to clear
styles or script effects left over from a previous selection.

## Startup

Use **Initial injection delay** in the tray menu to choose how long Steamy Injector waits after Steam's debug
port answers. **Injection retry interval** controls the four follow-up checks after discovery starts.
**Automatic** checks at 2, 8, 20 and 45 seconds. Choosing **5 seconds** checks at 5, 10, 15 and
20 seconds. **Off** disables follow-up checks while keeping window events active.

Changing either setting reconnects Steamy Injector. For other whole-second values, edit the settings below
and choose **Re-inject now**. Failed resource elements are removed so a later pass can retry.
After these checks and any delayed scripts finish, the connected worker blocks until an event arrives.

## Files it touches

- Steamy Injector creates `%APPDATA%\Steamy Injector\config.json` on first run. Settings are saved via a temporary file in the same folder.
- The tray option "Run Steamy Injector at login" controls the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Steamy Injector` registry entry.
- Debug logging switches on or off immediately without reconnecting. The log at `%APPDATA%\Steamy Injector\steamy-injector.log` includes disconnect details and starts over at approximately 2 MiB. To capture a fresh injection pass, enable logging and choose **Re-inject now**.

After editing the settings, use "Re-inject now". If Steamy Injector cannot read or validate the file, it pauses
injection and automatic restarts. Fix the file and choose "Re-inject now" to resume.
Omitted keys use their defaults. Unknown keys, repeated folder paths in one list, invalid selections and
positional arrays in place of folder objects are rejected. Skin names are literal, including leading spaces.

## config.json

| key | default | meaning |
|---|---|---|
| `steam_dir` | `""` | Absolute Steam folder, or leave empty to use the registry |
| `selected_skin` | `"steamui"` | `steamui` = files directly in `Steam\steamui`, else a folder in `steamui\skins` |
| `css_folders` / `js_folders` | `{"paths":[],"active":null}` | Saved folder paths and zero-based selection. Null uses the Steam skin |
| `inject_css` / `inject_js` | `true` / `false` | what to inject |
| `use_app_theme` | `true` | pass Windows accent colors and light/dark to Steam windows |
| `cef_port` | `8080` | Steam debug port |
| `initial_injection_delay_secs` | `0` | wait after the port opens |
| `injection_retry_interval_secs` | `null` | Automatic when null, off at zero, otherwise seconds between four retries |
| `steam_launch_args` | `""` | extra Windows arguments with quoting supported. The configured `cef_port` takes precedence |
| `force_steam_args` | `true` | request a graceful restart if the port stays closed and Steam lacks the debug flag |
| `run_steam_on_start` | `false` | launch Steam when Steamy Injector starts |
| `debug_log` | `false` | write troubleshooting messages to steamy-injector.log |

## Connection and skin safety

Steam needs `-cef-enable-debugging -devtools-port <port>`. Steamy Injector connects only over loopback and checks the
owner of each connection against the Steam installation. If the port belongs to another program or
Windows denies the ownership check, Steamy Injector waits. Check the installation path and port in that case.
Keep the debug port private. Other local programs can also connect to it.

Only install skins you trust. JavaScript is off by default. Enabling it lets skin scripts run inside
matching Steam pages. A matched web page with an enabled resource can have its content security policy
bypassed for skin loading. Steamy Injector requests that the browser restore enforcement when the target stops matching.

For regular Steam skins, rules come from `skin.json`. Only when it is absent does Steamy Injector try
`config.json` (Millennium). Unreadable, malformed or oversized manifests use the built-in defaults.
Use literal relative paths such as `css/main.css` in the skin. Parent paths and absolute paths are rejected.
The special value `skins/steamui` selects a subfolder named `steamui`. Settings and rule files are limited
to 1 MiB each. A skin can supply up to 512 rules with patterns up to 4096 bytes each.

## Checks

Use Rust with Clippy and rustfmt, plus Node.js for the JavaScript tests.

```
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --test tests/inject.test.mjs
```

Tests use mock Steam endpoints. The Windows loopback test requires permission to read the TCP ownership
table.

For a live smoke test, open the Library in a running Steam client with the configured debug port enabled.
The command below verifies the connection owner, applies a temporary CSS variable and a test module
even if skin JS is disabled, checks the computed style and module execution, then removes the test elements.

```
cargo test --locked live_steam_library -- --ignored
```

## License and credits

Steamy Injector is available under the [MIT License](LICENSE).
Thanks to [PhantomGamers/SFP](https://github.com/PhantomGamers/SFP) for the
original patcher and skin format. The [third-party notices](THIRD_PARTY_NOTICES.md)
include the original copyright and license.
