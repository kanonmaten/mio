<#
.SYNOPSIS
Prints one QR code that pairs Mio with this PC.

.DESCRIPTION
The code carries the Tailscale address and the AI gateway token. Nothing is written to disk and
nothing is stored: the values are read from the gateway's configuration, printed to the terminal
and dropped.

Run it in an elevated PowerShell, since the configuration is readable by the service account and
administrators only:

    ./server/mio-pair.ps1           show the QR code
    ./server/mio-pair.ps1 -Text     also show the values as text, for typing them in by hand

Pianissimo runs on Linux, so the code carries AI only; pair the phone again once transcription
runs on this PC too.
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

function Fail([string]$text) { Write-Host "FEL: $text" -ForegroundColor Red; exit 1 }

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Fail 'Kör i en PowerShell som administratör: bara tjänstekontot och administratörer får läsa gatewayens konfiguration. Högerklicka på PowerShell, välj "Kör som administratör" och kör skriptet igen.'
}

if (-not (Test-Path -LiteralPath $exe)) { Fail 'AI-gatewayen är inte installerad. Kör server/install.ps1 först.' }
$tailscale = Get-Command tailscale -ErrorAction SilentlyContinue
if (-not $tailscale) { Fail 'Hittar inte tailscale. Installera Tailscale från https://tailscale.com/download/windows och logga in.' }
& tailscale status > $null 2>&1
if ($LASTEXITCODE -ne 0) { Fail 'Tailscale är inte inloggat. Öppna Tailscale och logga in.' }

$tailnetHost = (& tailscale status --json | & $exe tailscale-host)
if ($tailnetHost -notmatch '^[a-z0-9-]+(\.[a-z0-9-]+)+$') {
    Fail 'Hittar inte datorns Tailscale-namn. Är MagicDNS och HTTPS på i Tailscale?'
}
if (-not (Test-Path -LiteralPath $config)) { Fail 'AI-gatewayen är inte installerad. Kör server/install.ps1 först.' }

# The secrets travel only through this pipe: never in argv, the environment or a file. The QR code
# below shows them as pixels, and -Text additionally prints them as readable text.
$payload = ((Get-Content -Raw -LiteralPath $config) | & $exe pairing-payload $tailnetHost)
if (-not $payload) { Fail 'Hittar ingen gatewaytoken. Kör server/install.ps1 först.' }

$payload | & $exe pairing-qr
Write-Host 'Skanna i Mio: Inställningar → Parning → Skanna QR-kod.'
Write-Host "Dator: $tailnetHost (AI på port 8443; Pianissimo finns ännu bara på Linux, så koden innehåller bara AI)"
if ($Text) {
    $payload | & $exe pairing-text
    Write-Host 'Stäng fönstret efteråt så att tokens inte ligger kvar på skärmen.'
}
