#requires -Version 7.4
param([string]$Browser)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

function Get-BenchmarkSource($File, $Hash) {
    $path = Join-Path $dir (Split-Path $File -Leaf)
    if (!(Test-Path $path) -or (Get-FileHash $path).Hash -ne $Hash) {
        Invoke-WebRequest "https://raw.githubusercontent.com/PhantomGamers/SFP/0.0.72/SFP/Models/Injection/$File" -OutFile $path
    }
    if ((Get-FileHash $path).Hash -ne $Hash) { throw "Unexpected SFP checksum for $File" }
    Get-Content -Raw -LiteralPath $path
}

function Get-Section($Text, $Start, $End) {
    $a = $Text.IndexOf($Start)
    $b = $Text.IndexOf($End, $a)
    $Text.Substring($a, $b - $a)
}

function Get-Median($Values, $Digits = 2) {
    if ($Values.Count -ne 3) { throw 'Expected three benchmark results' }
    ([double]($Values | Sort-Object)[1]).ToString("F$Digits", [cultureinfo]::InvariantCulture)
}

Push-Location (Split-Path $PSScriptRoot -Parent)
$oldHome = $env:DOTNET_CLI_HOME
$oldPackages = $env:NUGET_PACKAGES
$oldCache = $env:NUGET_HTTP_CACHE_PATH
try {
    if (!$Browser) {
        $Browser = foreach ($root in @($env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:LOCALAPPDATA)) {
            foreach ($name in 'Google\Chrome\Application\chrome.exe','Google\Chrome Dev\Application\chrome.exe','Microsoft\Edge\Application\msedge.exe') {
                $file = Join-Path $root $name
                if (Test-Path $file) { $file }
            }
        }
        $Browser = $Browser | Select-Object -First 1
    }
    if (!$Browser) { throw 'Install Chrome or Edge, or pass -Browser with the executable path.' }
    $dir = (New-Item -ItemType Directory -Force target/comparison).FullName
    $runner = (New-Item -ItemType Directory -Force "$dir/Runner").FullName
    $env:DOTNET_CLI_HOME = $dir
    $env:NUGET_PACKAGES = "$dir/packages"
    $env:NUGET_HTTP_CACHE_PATH = "$dir/http-cache"
    Copy-Item "$PSScriptRoot/benchmark/*" $runner -Force -Exclude bin,obj

    # Compile the original default rules and client-frame CSS path without SFP's UI.
    $config = Get-BenchmarkSource Config/SfpConfig.cs D2619E54D8FD32B687C963D5D8B20DA7EAC94AE16C0D7AC6EA9DB6FFF2AD0B1F
    $rules = $config.Substring(0, $config.IndexOf('public static SfpConfig GetConfig('))
    $rules.Replace('[JsonIgnore] private static SfpConfig? s_sfpConfig;', '') + '}' | Set-Content "$runner/Rules.cs"
    $source = Get-BenchmarkSource Injector.cs F7A171CDF3F92EFF1636ECB62CE67485DAF7BFCD11EC764B8E03AF71A75823E0
    $frame = Get-Section $source 'private static async Task ProcessFrame(' 'await DumpFrame(frame, url);'
    $frame = $frame.Substring(0, $frame.LastIndexOf('else'))
    $inject = Get-Section $source 'private static async Task InjectAsync(IFrame' 'private static async Task UpdateColorInPage'
    $code = $frame.Replace('await DumpFrame(frame, title);','').Replace('SfpConfig.GetConfig()', 'SfpConfig.DefaultConfig') + "}" + $inject
    $code = $code.Replace('Settings.Default.InjectCSS','true').Replace('Settings.Default.InjectJS','false').Replace('Steam.GetRelativeSkinDir()', '"skins/test"')
    $code = $code -replace 'Log\.Logger\.(Error|Debug|Info)\([^;]+;', ''
    $code = $code.Replace('catch (PuppeteerException e)', 'catch (PuppeteerException)')
    "using PuppeteerSharp; using SFP.Models.Injection.Config; static partial class Program { $code }" | Set-Content "$runner/Injection.cs"
    dotnet build "$runner/Runner.csproj" -c Release
    $exe = "$runner/bin/Release/net10.0/Runner.exe"
    cargo build --release --locked
    $artifacts = cargo test --release --locked --no-run --message-format=json | ConvertFrom-Json
    $worker = ($artifacts | Where-Object { $_.executable -and $_.profile.test }).executable
    if (!$worker) { throw 'Missing Rust worker' }
    $zip = "$dir/SFP.zip"
    if (!(Test-Path $zip)) {
        Invoke-WebRequest https://github.com/PhantomGamers/SFP/releases/download/0.0.72/SFP_UI-win-x64-SelfContained.zip -OutFile $zip
    }
    if ((Get-FileHash $zip).Hash -ne 'C78410829643424AE6D2BC44C75181F9F111C054C41EDF6519F750ACF6E66815') {
        throw 'Unexpected SFP release checksum'
    }
    $archive = [IO.Compression.ZipFile]::OpenRead($zip)
    try { $sfpBytes = $archive.GetEntry('SFP_UI.exe').Length } finally { $archive.Dispose() }
    $rustBytes = (Get-Item target/release/steamy-injector.exe).Length
    $saved = [math]::Round(100 * (1 - $rustBytes / $sfpBytes))
    $sfpSize = ($sfpBytes / 1MB).ToString('F2', [cultureinfo]::InvariantCulture)
    $rustSize = ($rustBytes / 1MB).ToString('F2', [cultureinfo]::InvariantCulture)
    $sfpTimes = @()
    $rustTimes = @()
    foreach ($run in 1..3) {
        $sfpTimes += [double](& $exe match)
        $output = (cargo test --release --locked measure_title_matching -- --ignored --nocapture 2>&1) -join "`n"
        if ($output -notmatch 'Rust: median of 21 batches of 100,000 matches: ([\d.]+)ms') {
            throw "Missing Rust title measurement: $output"
        }
        $rustTimes += [double]$Matches[1]
    }
    $results = & $exe $Browser $worker | ConvertFrom-Json
    $sfp = $results.sfp
    $rust = $results.rust
    if ($sfp.Count -ne 3 -or $rust.Count -ne 3 -or (($sfp + $rust) | Where-Object Count -ne 500)) {
        throw 'Incomplete injection benchmark'
    }
    $version = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages[0].version
    $section = @"
## Benchmarks

The standalone Rust executable is **$saved% smaller** than the self-contained
[SFP 0.0.72 Windows x64 build](https://github.com/PhantomGamers/SFP/releases/tag/0.0.72).

| Windows x64 | SFP 0.0.72 | Steamy Injector $version |
|---|---:|---:|
| Self-contained executable | $sfpSize MiB | **$rustSize MiB** |
| 100,000 matches of the window title ``Steam`` | $(Get-Median $sfpTimes) ms | **$(Get-Median $rustTimes) ms** |
| Idle RAM | $(Get-Median $sfp.IdleRam) MiB | $(Get-Median $rust.IdleRam) MiB |
| RAM during CSS injection | $(Get-Median $sfp.ActiveRam) MiB | $(Get-Median $rust.ActiveRam) MiB |
| Idle CPU | $(Get-Median $sfp.IdleCpu 3)% | $(Get-Median $rust.IdleCpu 3)% |
| CPU during CSS injection | $(Get-Median $sfp.ActiveCpu 3)% | $(Get-Median $rust.ActiveCpu 3)% |

Sizes compare the extracted ``SFP_UI.exe`` and the release ``steamy-injector.exe``.
Performance figures are medians of three runs. The title test uses
[SFP's default rules](https://github.com/PhantomGamers/SFP/blob/0.0.72/SFP/Models/Injection/Config/SfpConfig.cs)
and Rust's ``Skin::pick_client``. Each run discards 30 warm-up batches and
takes the median of 21 timed batches.

RAM and CPU cover the injection workers, excluding Steam, tray UIs and the browser.
The benchmark runs [SFP's client-frame code](https://github.com/PhantomGamers/SFP/blob/0.0.72/SFP/Models/Injection/Injector.cs)
and Rust's ``Session::process`` against a local Steam Library fixture in headless Chromium.
After 30 warm-ups, each worker waits five seconds, then injects CSS 500 times
over five seconds. The driver checks the computed style and removes the stylesheet
after every injection. The test uses a [steamui-watch](https://github.com/beallio/steamui-watch)
selector. RAM is mean working set sampled every 100 ms. CPU is a percentage of
total logical CPU capacity. Zero means no measurable CPU time in the sample.

Run ``.\scripts\benchmark.ps1`` with PowerShell 7.4+, Rust, .NET 10 SDK and
Chrome or Edge to rebuild, measure and refresh this section automatically.

"@
    $path = (Resolve-Path README.md).Path
    $readme = [IO.File]::ReadAllText($path)
    $old = Get-Section $readme '## Benchmarks' '## Install or update'
    $newline = if ($readme.Contains("`r`n")) { "`r`n" } else { "`n" }
    $updated = $readme.Replace($old, $section.ReplaceLineEndings($newline) + $newline)
    [IO.File]::WriteAllText("$dir/README.tmp", $updated)
    [IO.File]::Move("$dir/README.tmp", $path, $true)
    Write-Host $section
} finally {
    $env:DOTNET_CLI_HOME = $oldHome
    $env:NUGET_PACKAGES = $oldPackages
    $env:NUGET_HTTP_CACHE_PATH = $oldCache
    Pop-Location
}
