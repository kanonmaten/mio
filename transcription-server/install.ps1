# Installs or updates Mio's private Pianissimo service on Windows with an NVIDIA GPU.
# Run as your normal user from any directory:  .\install.ps1
# Re-running is the update path: code, Python environment and the scheduled task are refreshed;
# the token in %ProgramData%\Mio\transcription.conf is kept. The model is pinned to a commit the
# first time, and a PowerShell equivalent of the nightly Linux timer is not written yet (MIO-83).
#
# This is the Windows twin of install.sh. The Linux script stays the reference for that platform:
# it has a dedicated service account, a systemd sandbox and 0700 state directories, none of which
# have a direct equivalent here. On Windows the service runs as the user who installed it, at
# logon, with ACLs instead of a sandbox. That is weaker isolation, and it is what the platform
# offers without admin rights.
[CmdletBinding()]
param(
    [string]$Root = (Join-Path $env:ProgramData 'Mio'),
    [string]$PythonVersion = '3.12.14',
    # The CUDA index the locked torch version is fetched from. It must match the driver.
    [string]$CudaIndex = 'cu132',
    [int]$Port = 8765,
    [switch]$SkipModel
)

$ErrorActionPreference = 'Stop'

$sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$appDir = Join-Path $Root 'transcription'
$stateDir = Join-Path $Root 'state'
$config = Join-Path $Root 'transcription.conf'
$vocabulary = Join-Path $Root 'vocabulary.txt'
$taskName = 'Mio Pianissimo'
$defaultModel = 'KlangAI/pianissimo-sv'
$diarizationModel = 'nvidia/diar_streaming_sortformer_4spk-v2'

function Step([string]$Text) { Write-Host ''; Write-Host "==> $Text" -ForegroundColor Cyan }
function Fail([string]$Text) { Write-Host "FEL: $Text" -ForegroundColor Red; exit 1 }
# Kör ett program vars felutskrift inte ska synas. Windows PowerShell 5.1 gör omdirigerad stderr till
# ett fel som avslutar skriptet när ErrorActionPreference är Stop, så här gäller Continue.
function Quiet([scriptblock]$Command) { $ErrorActionPreference = 'Continue'; & $Command 2>$null }

# --- 1. Kontroller ---------------------------------------------------------------------------
Step 'Kontrollerar GPU och verktyg'
$nvidia = Get-Command nvidia-smi -ErrorAction SilentlyContinue
if (-not $nvidia) { Fail 'nvidia-smi saknas. Installera NVIDIA-drivrutinen och starta om.' }
& nvidia-smi --query-gpu=name,driver_version,memory.total --format=csv,noheader
if ($LASTEXITCODE -ne 0) { Fail 'nvidia-smi når inte drivrutinen. Starta om efter en drivrutinsuppdatering.' }

$uv = (Get-Command uv -ErrorAction SilentlyContinue).Source
if (-not $uv) { Fail 'uv saknas. Installera det med: winget install --id astral-sh.uv' }
$tailscale = (Get-Command tailscale -ErrorAction SilentlyContinue).Source

foreach ($file in @('pyproject.toml', 'uv.lock', 'run-service.ps1', 'mio_transcription\app.py')) {
    if (-not (Test-Path (Join-Path $sourceDir $file))) { Fail "Hittar inte $file bredvid install.ps1." }
}

# --- 2. Koden på plats -----------------------------------------------------------------------
Step "Kod och tillstånd i $Root"
if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
    Stop-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
}
# En kvarlämnad process låser filerna som byts ut nedan och håller porten.
Get-Process | Where-Object {
    $_.Path -and ($_.Path.StartsWith("$appDir\", 'OrdinalIgnoreCase') -or $_.Path.StartsWith("$Root\python\", 'OrdinalIgnoreCase'))
} | Stop-Process -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $appDir, $stateDir | Out-Null

foreach ($item in @('pyproject.toml', 'uv.lock', 'run-service.ps1')) {
    Copy-Item (Join-Path $sourceDir $item) (Join-Path $appDir $item) -Force
}
$target = Join-Path $appDir 'mio_transcription'
if (Test-Path $target) { Remove-Item $target -Recurse -Force }
New-Item -ItemType Directory -Force -Path $target | Out-Null
# Rötter, pycache och tester följer inte med: samma urval som rsync-raden i install.sh.
Get-ChildItem (Join-Path $sourceDir 'mio_transcription') -Filter *.py -File |
    Copy-Item -Destination $target -Force
New-Item -ItemType Directory -Force -Path (Join-Path $appDir 'scripts') | Out-Null
Copy-Item (Join-Path $sourceDir 'scripts\measure_wer.py') (Join-Path $appDir 'scripts') -Force

# --- 3. Python och de låsta beroenden --------------------------------------------------------
Step "Python $PythonVersion och låsta beroenden (första gången tar det en stund)"
$pythonDir = Join-Path $Root 'python'
$env:UV_PYTHON_INSTALL_DIR = $pythonDir
& $uv python install $PythonVersion
if ($LASTEXITCODE -ne 0) { Fail "uv kunde inte installera Python $PythonVersion." }

Push-Location $appDir
try {
    & $uv sync --python $PythonVersion --managed-python --no-python-downloads --locked --extra inference
    if ($LASTEXITCODE -ne 0) { Fail 'uv sync misslyckades.' }
}
finally { Pop-Location }

$venvPython = Join-Path $appDir '.venv\Scripts\python.exe'
if (-not (Test-Path $venvPython)) { Fail "Hittar inte $venvPython efter uv sync." }

# --- 4. CUDA-bygget av torch -----------------------------------------------------------------
# Låsfilen har win_amd64-hjulet för torch, och det är CPU-only: CUDA-hjulen ligger bara på
# download.pytorch.org. Versionen läses ur den låsta miljön i stället för att skrivas in här, så
# låsfilen förblir sanningen om vilken version som gäller.
Step "CUDA-bygget av torch från $CudaIndex"
$torchVersion = (& $venvPython -c "import importlib.metadata as m; print(m.version('torch'))" | Out-String).Trim()
if (-not $torchVersion) { Fail 'Kunde inte läsa torch-versionen ur miljön.' }
Write-Host "Låst torch: $torchVersion"
& $uv pip install --python $venvPython --reinstall "torch==$torchVersion+$CudaIndex" `
    --index-url "https://download.pytorch.org/whl/$CudaIndex"
if ($LASTEXITCODE -ne 0) { Fail "Kunde inte hämta torch==$torchVersion+$CudaIndex." }

& $venvPython -c @'
import sys, torch
ok = torch.cuda.is_available()
print(torch.__version__, 'CUDA:', ok, torch.cuda.get_device_name(0) if ok else '')
sys.exit(0 if ok else 1)
'@
if ($LASTEXITCODE -ne 0) {
    Fail 'PyTorch ser ingen CUDA-GPU. Kontrollera drivrutinen och att CUDA-hjulet matchar den.'
}

# --- 5. Konfigurationen ----------------------------------------------------------------------
Step "Konfiguration $config"
if (Test-Path $config) {
    Write-Host 'Finns redan; token behålls.'
}
else {
    $latest = (& $venvPython -c @"
import sys
from huggingface_hub import HfApi
print(HfApi().model_info(sys.argv[1], revision='main').sha)
"@ $defaultModel | Out-String).Trim()
    if ($latest -notmatch '^[a-f0-9]{40}$') { Fail "Kunde inte läsa senaste versionen av $defaultModel från Hugging Face." }

    # Token skapas utan att skrivas ut eller hamna i argv, som i install.sh. Telefonen vägrar
    # tokens som börjar som en leverantörsnyckel (cirka 1 på 32 000), så dra om tills det passar.
    # Bara enkla citattecken i Python-raderna: Windows PowerShell 5.1 tappar de dubbla på vägen.
    $token = (& $venvPython -c @'
import secrets
bad = ('sk-', 'sk_', 'gsk_', 'aiza')
token = secrets.token_urlsafe(32)
while token.lower().startswith(bad):
    token = secrets.token_urlsafe(32)
print(token)
'@ | Out-String).Trim()
    if ($token.Length -lt 32) { Fail 'Kunde inte skapa en token.' }

    $lines = @(
        "MIO_TRANSCRIPTION_TOKEN=$token"
        "MIO_MODEL_ID=$defaultModel"
        "MIO_MODEL_REVISION=$latest"
        "MIO_TRANSCRIPTION_PORT=$Port"
    )
    Set-Content -Path $config -Value $lines -Encoding UTF8
    Write-Host 'Skapad med ny token och senaste modellversion.'
}

# NTFS har ingen 0600-bit. Filen får bara läsas och skrivas av dig och SYSTEM, och ingen annan ärver
# rättigheter till den. Det görs vid varje körning och inte bara när filen skapas: en nekad eller
# avbruten grant lämnar filen med rättigheterna den ärvt från %ProgramData%, och en omkörning rättar
# det i stället för att säga att filen redan finns.
& icacls $config /inheritance:r /grant:r "$($env:USERNAME):(R,W)" 'SYSTEM:(F)' | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på $config." }

$conf = @{}
Get-Content $config -Encoding UTF8 | ForEach-Object {
    if ($_ -match '^\s*([A-Za-z_][A-Za-z0-9_]*)=(.*)$') { $conf[$matches[1]] = $matches[2] }
}
$modelId = $conf['MIO_MODEL_ID']
$modelRevision = $conf['MIO_MODEL_REVISION']
if ($modelRevision -notmatch '^[a-f0-9]{40}$') {
    Fail "MIO_MODEL_REVISION i $config måste vara en full commit (40 tecken)."
}

# Egna ord (README "Egna ord"): skapas en gång och skrivs aldrig över.
if (-not (Test-Path $vocabulary)) {
    Set-Content -Path $vocabulary -Encoding UTF8 -Value @(
        '# Egna ord för Mios transkription: namn, platser och facktermer som ofta blir fel.'
        '# Ett ord eller en fras per rad, exakt som det ska stavas (stor och liten bokstav räknas).'
        '# Rader som börjar med # hoppas över. Högst 500 rader används.'
        '# Starta om efter ändring:  Stop-ScheduledTask "Mio Pianissimo"; Start-ScheduledTask "Mio Pianissimo"'
    )
    Write-Host "Skapade $vocabulary (tom ordlista)."
}

# Ordlistor från före MIO-113 nämner ett kommando som inte finns. Bara den raden byts.
$words = @(Get-Content $vocabulary -Encoding UTF8)
$oldHint = '# Starta om efter ändring:  Restart-ScheduledTask -TaskName "Mio Pianissimo"'
if ($words -ccontains $oldHint) {
    $newHint = '# Starta om efter ändring:  Stop-ScheduledTask "Mio Pianissimo"; Start-ScheduledTask "Mio Pianissimo"'
    Set-Content -Path $vocabulary -Encoding UTF8 -Value @($words | ForEach-Object { if ($_ -ceq $oldHint) { $newHint } else { $_ } })
}

# Samma lista på ordlistan, av samma skäl: den skrivs bara en gång, men rättigheterna sätts varje gång.
& icacls $vocabulary /inheritance:r /grant:r "$($env:USERNAME):(R,W)" 'SYSTEM:(F)' | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på $vocabulary." }

# Tillståndsmappen rymmer orden som lagts till från telefonen (vocabulary-phone.txt), och
# %ProgramData% låter annars alla konton på datorn läsa den. Det som redan ligger där ärver listan.
$me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
& icacls $stateDir /inheritance:r /grant:r "*${me}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på $stateDir." }
if (Get-ChildItem -LiteralPath $stateDir -Force) {
    & icacls "$stateDir\*" /reset /T /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på allt i $stateDir." }
}

# --- 6. Modellerna ---------------------------------------------------------------------------
# Talarmodellen låses till en version även med -SkipModel: utan den stängs talarmärkningen av.
$speakerLabels = $conf['MIO_SPEAKER_LABELS'] -ne '0'
$diarizationRevision = $conf['MIO_DIARIZATION_REVISION']
if ($speakerLabels -and -not $diarizationRevision) {
    $diarizationRevision = (Quiet { & $venvPython -c @"
import sys
from huggingface_hub import HfApi
print(HfApi().model_info(sys.argv[1], revision='main').sha)
"@ $diarizationModel } | Out-String).Trim()
    if ($diarizationRevision -match '^[a-f0-9]{40}$') {
        Add-Content -Path $config -Value "MIO_DIARIZATION_REVISION=$diarizationRevision" -Encoding UTF8
        Write-Host "Talarmodellen låst till $($diarizationRevision.Substring(0,12))."
    }
    else {
        $diarizationRevision = ''
        Write-Host 'VARNING: kunde inte läsa talarmodellens version; tjänsten kör utan talarmärkning.'
    }
}

if ($SkipModel) {
    Step 'Hoppar över modellhämtningen (-SkipModel)'
}
else {
    Step "Hämtar modellen $modelId @ $($modelRevision.Substring(0,12)) (ca 2,5 GB första gången)"
    $env:HF_HOME = Join-Path $stateDir 'models'
    $env:HF_HUB_DISABLE_TELEMETRY = '1'
    # Förhämtningen hindrar en långsam första nedladdning från att slå i tjänstens 300 s-gräns.
    & $venvPython -c @"
import sys
from huggingface_hub import snapshot_download
snapshot_download(repo_id=sys.argv[1], revision=sys.argv[2], allow_patterns=['*.nemo'])
"@ $modelId $modelRevision
    if ($LASTEXITCODE -ne 0) { Fail 'Kunde inte hämta modellen.' }

    if ($speakerLabels -and $diarizationRevision) {
        # Talarmärkningen är frivillig: går den inte att hämta fortsätter tjänsten utan etiketter.
        Step "Hämtar talarmodellen $diarizationModel @ $($diarizationRevision.Substring(0,12)) (ca 0,5 GB första gången)"
        # Förloppet skrivs till stderr och ska synas, så här omdirigeras inget.
        & {
            $ErrorActionPreference = 'Continue'
            & $venvPython -c @"
import sys
from huggingface_hub import snapshot_download
snapshot_download(repo_id=sys.argv[1], revision=sys.argv[2], allow_patterns=['*.nemo'])
"@ $diarizationModel $diarizationRevision
        }
        if ($LASTEXITCODE -ne 0) { Write-Host 'VARNING: talarmodellen kunde inte hämtas; tjänsten kör utan talarmärkning.' }
    }
}

# --- 7. Schemalagd aktivitet -----------------------------------------------------------------
# En riktig Windows-tjänst kräver en SCM-medveten värd (WinSW eller NSSM) och administratörs-
# rättigheter. Här registreras i stället en aktivitet som startar vid inloggning. run-service.ps1
# startar själv om tjänsten tio sekunder efter ett fel, som Restart=on-failure; aktivitetens egen
# omstart gäller bara om skriptet inte gick att starta, och Windows tillåter minst en minut.
Step "Schemalagd aktivitet `"$taskName`""
$runService = Join-Path $appDir 'run-service.ps1'
$action = New-ScheduledTaskAction -Execute 'powershell.exe' `
    -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$runService`"" `
    -WorkingDirectory $appDir
$trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -StartWhenAvailable -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit (New-TimeSpan -Seconds 0) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings `
    -Description 'Mio privat Pianissimo-transkription (MIO-83)' -Force | Out-Null
Start-ScheduledTask -TaskName $taskName

# --- 8. Tailscale ----------------------------------------------------------------------------
Step 'Tailscale'
if (-not $tailscale) {
    Write-Host "Tailscale saknas. Installera det och kör sedan:  tailscale serve --bg http://127.0.0.1:$Port"
}
else {
    Quiet { & $tailscale status } | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host 'Tailscale är inte inloggat. Kör:  tailscale up'
        Write-Host "Kör sedan om install.ps1, eller:  tailscale serve --bg http://127.0.0.1:$Port"
    }
    else {
        $serve = (Quiet { & $tailscale serve status }) -join "`n"
        if ($serve -match "127\.0\.0\.1:$Port") {
            Write-Host 'Tailscale Serve pekar redan på tjänsten.'
        }
        # Port 443 skrivs utan port i listan. Gatewayen ligger på 8443 och är inte i vägen.
        elseif ($serve -match '(?m)^https://[^\s:/]+(?::443)?(?=[\s/]|$)') {
            Write-Host 'Tailscale Serve använder redan port 443 för något annat; ändrar inget. Se README, steg 3.'
        }
        else {
            & $tailscale serve --bg "http://127.0.0.1:$Port"
        }
        & $tailscale serve status
    }
}

# --- 9. Vänta på att modellen laddas ---------------------------------------------------------
Step 'Väntar på att modellen laddas (högst 5 min)'
$deadline = (Get-Date).AddMinutes(5)
$healthy = $false
while ((Get-Date) -lt $deadline) {
    try {
        $response = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health" `
            -Headers @{ Authorization = "Bearer $($conf['MIO_TRANSCRIPTION_TOKEN'])" } -TimeoutSec 10
        if ($response.status -eq 'ready') { $healthy = $true; break }
    }
    catch { }
    Start-Sleep -Seconds 5
}
if ($healthy) { Write-Host 'Tjänsten svarar och modellen är redo.' }
else { Write-Host "Tjänsten svarar inte än. Se loggen:  $stateDir\service.log" -ForegroundColor Yellow }

Write-Host ''
Write-Host 'Klart. Installera AI-gatewayen (server\install.ps1) om du inte redan gjort det,'
Write-Host 'och para sedan telefonen med mio-pair.'
