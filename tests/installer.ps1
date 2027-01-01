# Run after cargo build --release --locked. Uses an isolated Inno Setup build.
param([string] $Compiler = "$env:ProgramFiles\Inno Setup 7\ISCC.exe")
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$binary = Join-Path $repo 'target\release\steamy-injector.exe'
$hash = (Get-FileHash -LiteralPath $binary).Hash
$id = 'SteamyInjector-test-' + [guid]::NewGuid().ToString('N')
$root = Join-Path $repo "target\$id"
$login = "HKCU:\Software\$id"
$registration = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\${id}_is1"
$setup = "$root\test.exe"
$uninstall = "$root\Setup\unins000.exe"
$shortcut = "$root\Steamy Injector.lnk"
$original = "$root\Standalone copy"
$custom = "$root\Custom folder"
$data = "$root\Roaming\Steamy Injector"
$config = "$data\config.json"
$log = "$data\steamy-injector.log"
$temp = "$data\config.json.1234.tmp"

function Assert-Condition($condition, $message) {
    if (-not $condition) { throw $message }
}

function Invoke-Setup([string] $file, [string] $options = '', [switch] $ExpectFailure) {
    $arguments = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=`"$root\last.log`" $options"
    $process = Start-Process -FilePath $file -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
    if (($process.ExitCode -ne 0) -ne $ExpectFailure.IsPresent) {
        throw "$file $options returned $($process.ExitCode). See $root\last.log"
    }
}

function Assert-Installed([string] $dir) {
    $exe = "$dir\steamy-injector.exe"
    Assert-Condition ((Get-FileHash -LiteralPath $exe).Hash -eq $hash) 'Wrong installed executable'
    $info = (Get-Item -LiteralPath $exe).VersionInfo
    Assert-Condition ($info.ProductName -eq 'Steamy Injector') 'Wrong product name'
    Assert-Condition ($info.FileDescription -eq 'Steamy Injector') 'Wrong application name'
    Assert-Condition ($info.OriginalFilename -eq 'steamy-injector.exe') 'Wrong executable name'
    Assert-Condition (Test-Path -LiteralPath $uninstall) 'Missing uninstaller'
    Assert-Condition (Test-Path -LiteralPath $shortcut) 'Missing shortcut'
    $entry = Get-ItemProperty -LiteralPath $registration
    Assert-Condition ($entry.DisplayName -like 'Steamy Injector*') 'Wrong name in Installed apps'
    Assert-Condition ($entry.InstallLocation.TrimEnd('\') -eq $dir) 'Wrong registered path'
    Assert-Condition ($entry.DisplayVersion -eq (Get-Item $binary).VersionInfo.FileVersion) 'Wrong version'
    Assert-Condition ((Get-ItemPropertyValue $login 'Steamy Injector') -eq "`"$exe`"") 'Wrong login path'
    Assert-Condition ((Get-FileHash -LiteralPath $config).Hash -eq $configHash) 'Settings changed'
    Assert-Condition (Test-Path -LiteralPath $log) 'Lost log'
}

function Assert-Uninstalled {
    foreach ($path in @("$root\Setup", $registration, $shortcut, "$custom\steamy-injector.exe")) {
        Assert-Condition (-not (Test-Path -LiteralPath $path)) "Left behind $path"
    }
}

New-Item -ItemType Directory -Path $root | Out-Null
& $Compiler -Q "-DTestId=$id" "-DTestRoot=$root" "-O$root" -Ftest "$repo\installer\steamy-injector.iss"
if ($LASTEXITCODE -ne 0) { throw 'ISCC failed' }
New-Item -ItemType Directory -Path $original, $data | Out-Null
Copy-Item -LiteralPath $binary -Destination "$original\steamy-injector.exe"
Set-Content -LiteralPath $config -Value '{"debug_log":true,"cef_port":9222}'
$configHash = (Get-FileHash -LiteralPath $config).Hash
Set-Content -LiteralPath $log, $temp -Value 'fixture'
New-Item -Path $login | Out-Null
try {
    Set-ItemProperty $login 'Steamy Injector' "`"$original\steamy-injector.exe`""
    Invoke-Setup $setup
    Assert-Installed $original

    # A different payload with the same version must still be replaced.
    Add-Content -LiteralPath "$original\steamy-injector.exe" -Value 'old build'
    Invoke-Setup $setup
    Assert-Installed $original
    Invoke-Setup $setup "/DIR=`"$custom`""
    Assert-Installed $custom
    Assert-Condition (-not (Test-Path "$original\steamy-injector.exe")) 'Move left a stale executable'
    New-Item -ItemType Directory -Path $original -Force | Out-Null
    Set-Content -LiteralPath "$original\steamy-injector.exe" -Value 'unrelated'
    Invoke-Setup $uninstall
    Assert-Uninstalled
    Assert-Condition ((Get-Content "$original\steamy-injector.exe") -eq 'unrelated') 'Uninstaller revisited old folder'
    Assert-Condition ($null -eq (Get-ItemProperty $login).'Steamy Injector') 'Login entry remained'
    Assert-Condition ((Get-FileHash $config).Hash -eq $configHash) 'Normal uninstall lost settings'
    Write-Host 'Standalone adoption, update, move and keep-data uninstall passed.'

    Invoke-Setup $setup "/DIR=`"$custom`""
    Assert-Condition ($null -eq (Get-ItemProperty $login).'Steamy Injector') 'Setup enabled login'
    Set-ItemProperty $login 'Steamy Injector' '"C:\Other\steamy-injector.exe"'
    Invoke-Setup $setup
    Invoke-Setup $uninstall '/PURGE=1'
    Assert-Uninstalled
    Assert-Condition ((Get-ItemPropertyValue $login 'Steamy Injector') -eq '"C:\Other\steamy-injector.exe"') 'Changed unrelated login'
    Assert-Condition (-not (Test-Path $data)) 'App data remained after purge'
    Assert-Condition (-not (Test-Path $custom)) 'Install folder remained after purge'
    $unexpected = Get-ChildItem -LiteralPath $root -File -Recurse -Force |
        Where-Object FullName -NotIn @($setup, "$root\last.log", "$original\steamy-injector.exe")
    Assert-Condition (-not $unexpected) "Unexpected files after purge: $unexpected"
    Write-Host 'Full removal and unrelated login preservation passed.'

    New-Item -ItemType Directory -Path $custom, $data | Out-Null
    Set-Content -LiteralPath "$custom\steamy-injector.exe" -Value 'unrelated'
    Invoke-Setup $setup "/DIR=`"$custom`"" -ExpectFailure
    Assert-Condition ((Get-Content "$custom\steamy-injector.exe") -eq 'unrelated') 'Overwrote foreign executable'
    Rename-Item -LiteralPath "$custom\steamy-injector.exe" -NewName 'notes.txt'
    $unrelated = @("$data\config.json.mine.tmp", "$data\skin.css", "$data\config.json.01.tmp",
                   "$data\config.json.0.tmp", "$data\config.json.4294967296.tmp")
    $owned = @($config, $log, $temp, "$data\config.json.4294967295.tmp")
    Set-Content -LiteralPath ($owned + $unrelated) -Value 'fixture'
    Invoke-Setup $setup "/DIR=`"$custom`""
    Invoke-Setup $uninstall '/PURGE=1'
    Assert-Uninstalled
    foreach ($path in $owned) {
        Assert-Condition (-not (Test-Path $path)) "Left behind $path"
    }
    foreach ($path in (@("$custom\notes.txt") + $unrelated)) {
        Assert-Condition (Test-Path $path) "Deleted unrelated file $path"
    }
    Write-Host 'Foreign executable refusal and selective cleanup passed.'
} finally {
    if (Test-Path -LiteralPath $uninstall) { Invoke-Setup $uninstall }
    Remove-Item -LiteralPath $login
}
if ((Resolve-Path -LiteralPath $root).Path -eq (Join-Path $repo "target\$id")) {
    Remove-Item -LiteralPath $root -Recurse -Force
}
