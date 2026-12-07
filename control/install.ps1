# Installs or updates Mio Kontroll on Windows.
# Run as your normal user from any directory:  .\control\install.ps1
#   -UtanAutostart   leaves out the login entry; the panel then starts only from the Start menu.
#
# Windows has no root helper yet: everything here installs under your own profile, so it needs no
# administrator rights. See avsnittet om rättigheter i control/README.md.
[CmdletBinding()]
param(
    [switch]$UtanAutostart
)

$ErrorActionPreference = 'Stop'

$sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$installDir = Join-Path $env:LOCALAPPDATA 'Mio Kontroll'
$program = Join-Path $installDir 'mio-control.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = 'Mio Kontroll'

function Step($text) { Write-Host ''; Write-Host "==> $text" }
function Fail($text) { Write-Host "FEL: $text" -ForegroundColor Red; exit 1 }

Step 'Kontrollerar verktyg'
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { Fail 'Hittar inte cargo. Installera Rust från https://rustup.rs och kör om.' }
# gpui-kit 0.10 needs Rust 1.92; the same floor as on Linux.
$version = (& cargo --version) -replace '^cargo ([0-9]+)\.([0-9]+).*', '$1.$2'
if ([version]$version -lt [version]'1.92') { Fail "$((& cargo --version)) är för gammal. Mio Kontroll kräver Rust 1.92 eller senare." }
foreach ($file in 'Cargo.toml', 'Cargo.lock') {
    if (-not (Test-Path (Join-Path $sourceDir $file))) { Fail "Hittar inte $file bredvid install.ps1." }
}

Step 'Bygger Mio Kontroll (första gången cirka tio minuter)'
& cargo build --release --locked --manifest-path (Join-Path $sourceDir 'Cargo.toml') --workspace
if ($LASTEXITCODE -ne 0) { Fail 'Bygget misslyckades.' }
$built = Join-Path $sourceDir 'target\release\mio-control.exe'

Step 'Installerar programmet'
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
# A running panel keeps its old file open, so updating means closing it first.
if (Get-Process -Name 'mio-control' -ErrorAction SilentlyContinue) {
    Fail 'Mio Kontroll kör. Välj Avsluta i ikonens meny och kör om.'
}
Copy-Item -LiteralPath $built -Destination $program -Force

# The commit this was installed from; the panel compares it with the repo to show updates.
$commit = (& git -C $sourceDir rev-parse HEAD 2>$null)
if ($LASTEXITCODE -eq 0 -and $commit) { Set-Content -LiteralPath (Join-Path $installDir 'commit') -Value $commit -Encoding utf8 }

Step 'Startar vid inloggning'
if ($UtanAutostart) {
    Remove-ItemProperty -Path $runKey -Name $runValue -ErrorAction SilentlyContinue
} else {
    # The same value the panel's own switch writes (see core/src/platform/windows.rs).
    New-ItemProperty -Path $runKey -Name $runValue -PropertyType String -Value "`"$program`"" -Force | Out-Null
}

Step 'Klart'
Write-Host "Starta nu: `"$program`" --visa   (eller Mio Kontroll i Startmenyn)."
Write-Host 'Om panelen redan kör: välj Avsluta i ikonens meny och starta den igen.'
