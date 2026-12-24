# Startar Pianissimo-tjänsten på Windows: läser konfigurationen, sätter miljön och kör uvicorn.
# Skriptet startar om uvicorn tio sekunder efter ett fel, vilket är samma avtal som
# Restart=on-failure i systemd-enheten: appen avslutar sig själv med kod 1 när den vill bli
# omstartad (se mio_transcription/app.py). Schemaläggaren kan inte göra det: den väntar minst en
# minut och startar bara om en aktivitet som den själv ser som misslyckad.
$ErrorActionPreference = 'Stop'

# install.ps1 lägger skriptet i <rot>\transcription och konfigurationen i <rot>.
$appDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$root = Split-Path -Parent $appDir
$config = Join-Path $root 'transcription.conf'

if (-not (Test-Path $config)) {
    Write-Error "Hittar inte $config. Kör install.ps1 först."
    exit 2
}

# Konfigurationsfilen har formen KEY=VALUE, som /etc/mio-transcription.conf på Linux.
Get-Content $config -Encoding UTF8 | ForEach-Object {
    if ($_ -match '^\s*([A-Za-z_][A-Za-z0-9_]*)=(.*)$') {
        [Environment]::SetEnvironmentVariable($matches[1], $matches[2], 'Process')
    }
}

# Samma miljö som enheten sätter, och samma skäl: cachen får ligga i tillståndskatalogen, ingen
# telemetri lämnar datorn och tokenizers ska inte starta trådar i onödan.
$env:HF_HOME = Join-Path $root 'state\models'
$env:HF_HUB_DISABLE_TELEMETRY = '1'
$env:TOKENIZERS_PARALLELISM = 'false'
$env:PYTHONDONTWRITEBYTECODE = '1'

$uvicorn = Join-Path $appDir '.venv\Scripts\uvicorn.exe'
if (-not (Test-Path $uvicorn)) {
    Write-Error "Hittar inte $uvicorn. Kör install.ps1 först."
    exit 2
}

$port = if ($env:MIO_TRANSCRIPTION_PORT) { $env:MIO_TRANSCRIPTION_PORT } else { '8765' }

# Loggen gäller den pågående körningen och service.log.1 den förra, så att skälet till en omstart
# finns kvar utan att filen växer. Den innehåller tjänstens egna meddelanden, aldrig tal eller text.
$log = Join-Path $root 'state\service.log'
Set-Location -LiteralPath $appDir

# Flaggan --limit-concurrency 8 och --workers 1 speglar enheten: en GPU, alltså en process.
$arguments = "mio_transcription.app:create_app --factory --host 127.0.0.1 --port $port " +
    '--workers 1 --no-access-log --log-level critical --limit-concurrency 8'
while ($true) {
    if (Test-Path -LiteralPath $log) { Move-Item -LiteralPath $log -Destination "$log.1" -Force }
    # Omdirigeringen görs av cmd: Windows PowerShell 5.1 gör annars första raden på stderr till ett
    # fel som avslutar skriptet.
    & $env:ComSpec /d /c "`"$uvicorn`" $arguments > `"$log`" 2>&1"
    if ($LASTEXITCODE -eq 0) { exit 0 }
    Start-Sleep -Seconds 10
}
