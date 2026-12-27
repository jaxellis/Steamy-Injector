# Build the standalone Windows executable without embedding local source paths.
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$previous = $env:CARGO_ENCODED_RUSTFLAGS
Push-Location $repo
try {
    # Environment rustflags replace the target flags in .cargo/config.toml.
    $flags = @('-C', 'target-feature=+crt-static', '-C', 'link-arg=/DEBUG:NONE')
    $paths = @($HOME, $env:CARGO_HOME, $env:RUSTUP_HOME, $repo)
    foreach ($path in $paths) {
        if ($path) { $flags += "--remap-path-prefix=$path=/build" }
    }
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]31
    cargo build --release --locked --target-dir target
    if ($LASTEXITCODE) { throw 'Release build failed' }

    $bytes = [IO.File]::ReadAllBytes((Join-Path $repo 'target\release\steamy-injector.exe'))
    foreach ($encoding in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
        $text = $encoding.GetString($bytes)
        foreach ($path in $paths) {
            if ($path -and $text.IndexOf($path, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                throw 'Release executable contains a local path'
            }
        }
    }
} finally {
    $env:CARGO_ENCODED_RUSTFLAGS = $previous
    Pop-Location
}
