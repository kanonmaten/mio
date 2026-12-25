<#
.SYNOPSIS
Prints one QR code that pairs Mio with this PC.

.DESCRIPTION
The code carries the Tailscale address, the AI gateway token and, when Pianissimo is installed on
this PC, its token too. Nothing is written to disk and nothing is stored: the values are read from
the two configurations, printed to the terminal and dropped.

Run it in an elevated PowerShell, since the configuration is readable by the service account and
administrators only:

    ./server/mio-pair.ps1           show the QR code
    ./server/mio-pair.ps1 -Text     also show the values as text, for typing them in by hand

Without Pianissimo the code carries AI only; run transcription-server/install.ps1 and pair the
phone again to add transcription.
#>
# Windows PowerShell 5.1 is what ships with Windows 11, so this file stays within its syntax.
#Requires -Version 5.1
[CmdletBinding()]
param(
    [switch]$Text
)

$ErrorActionPreference = 'Stop'

$exe = Join-Path $env:ProgramFiles 'Mio\mio-gateway\mio-gateway.exe'
$config = Join-Path $env:ProgramData 'mio-gateway\gateway.env'
$transcriptionConfig = Join-Path $env:ProgramData 'Mio\transcription.conf'

function Fail([string]$text) { Write-Host "FEL: $text" -ForegroundColor Red; exit 1 }

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Fail 'Kör i en PowerShell som administratör: bara tjänstekontot och administratörer får läsa gatewayens konfiguration. Högerklicka på PowerShell, välj "Kör som administratör" och kör skriptet igen.'
}

if (-not (Test-Path -LiteralPath $exe)) { Fail 'AI-gatewayen är inte installerad. Kör server/install.ps1 först.' }
$tailscale = Get-Command tailscale -ErrorAction SilentlyContinue
if (-not $tailscale) { Fail 'Hittar inte tailscale. Installera Tailscale från https://tailscale.com/download/windows och logga in.' }
# Redirected stderr becomes a terminating error in Windows PowerShell 5.1 while the preference is
# Stop, and Tailscale writes its reason there.
& { $ErrorActionPreference = 'Continue'; & tailscale status 2>&1 | Out-Null }
if ($LASTEXITCODE -ne 0) { Fail 'Tailscale är inte inloggat. Öppna Tailscale och logga in.' }

$tailnetHost = (& tailscale status --json | & $exe tailscale-host)
if ($tailnetHost -notmatch '^[a-z0-9-]+(\.[a-z0-9-]+)+$') {
    Fail 'Hittar inte datorns Tailscale-namn. Är MagicDNS och HTTPS på i Tailscale?'
}
if (-not (Test-Path -LiteralPath $config)) { Fail 'AI-gatewayen är inte installerad. Kör server/install.ps1 först.' }

# The secrets travel only through this pipe: never in argv, the environment or a file. The QR code
# below shows them as pixels, and -Text additionally prints them as readable text.
$settings = Get-Content -Raw -LiteralPath $config
$hasTranscription = $false
$transcriptionPort = '8765'
$transcriptionDenied = $false
# Only the account that installed Pianissimo may read its settings, and the elevated window can
# belong to another one; then even Test-Path can fail. AI can be paired all the same.
try {
    if (Test-Path -LiteralPath $transcriptionConfig) {
        $transcription = Get-Content -Raw -LiteralPath $transcriptionConfig -Encoding UTF8
        $hasTranscription = $true
    }
} catch { $transcriptionDenied = $true }
if ($hasTranscription) {
    if ($transcription -match '(?m)^MIO_TRANSCRIPTION_PORT=(\d+)') { $transcriptionPort = $matches[1] }
    $settings += "`n" + $transcription
}
$payload = ($settings | & $exe pairing-payload $tailnetHost)
if (-not $payload) { Fail 'Hittar ingen gatewaytoken. Kör server/install.ps1 först.' }

$payload | & $exe pairing-qr
Write-Host 'Skanna i Mio: Inställningar → Parning → Skanna QR-kod.'
if ($hasTranscription) {
    Write-Host "Dator: $tailnetHost (AI på port 8443, Pianissimo på port 443)"
    # The code is right either way, but the phone gets no transcription until 443 leads there.
    $serve = & { $ErrorActionPreference = 'Continue'; & tailscale serve status 2>$null } | Out-String
    if ($serve -notmatch "127\.0\.0\.1:$transcriptionPort(?!\d)") {
        Write-Host "VARNING: Tailscale skickar inte port 443 till Pianissimo än. Kör: tailscale serve --bg http://127.0.0.1:$transcriptionPort" -ForegroundColor Yellow
    }
} elseif ($transcriptionDenied) {
    Write-Host "Dator: $tailnetHost (AI på port 8443)"
    Write-Host 'VARNING: Koden innehåller bara AI, eftersom det här kontot inte får läsa Pianissimos inställningar. Visa koden i Mio Kontroll i stället, inloggad som den som installerade Pianissimo.' -ForegroundColor Yellow
} else {
    Write-Host "Dator: $tailnetHost (AI på port 8443; Pianissimo är inte installerat, så koden innehåller bara AI)"
}
if ($Text) {
    $payload | & $exe pairing-text
    Write-Host 'Stäng fönstret efteråt så att tokens inte ligger kvar på skärmen.'
}
