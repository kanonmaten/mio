<#
.SYNOPSIS
Installs or updates Mio's private AI gateway on Windows 11 as a Windows service.

.DESCRIPTION
Run from an elevated PowerShell (the service and %ProgramData% need it):

    ./server/install.ps1

The gateway is the same binary as on Linux, where systemd starts it. Windows starts it through the
service control manager instead, and the configuration lives in one environment file, so the same
gateway.env describes both platforms.

A new installation uses Mistral (user decision 2026-11-20): Small 4 for questions and everyday text,
Large 4 with medium reasoning for lessons. The script asks for the Mistral key and then runs one
synthetic trial per pair (real, paid Mistral traffic, started by you running this script); the pairs
are approved only if the trial passes, otherwise the script stops.

Re-running is the update path: code and the service registration are refreshed; keys, provider
choice, gateway token and counters are kept, so an existing installation stays where it is.

  -NyMistralNyckel   sets the Mistral key (and runs the trial when Mistral is the provider)
  -NyGroqNyckel      sets the Groq key; on a computer without a configuration it makes a Groq one
  -ProvaMistral      runs the Mistral trial again, e.g. after a failed one
  -NyckelPaStdin     reads the key from standard input instead of asking
  -UtanNyckel        a new configuration gets no key and no trial; provider, key and models are
                     then chosen in Mio Kontroll (Kom igång or AI)

Nothing here needs Node or another runtime, and the script installs nothing itself: it checks Rust,
the MSVC linker and Tailscale and says what is missing.
#>
# Windows PowerShell 5.1 is what ships with Windows 11, so this file stays within its syntax.
#Requires -Version 5.1
[CmdletBinding()]
param(
    [switch]$NyMistralNyckel,
    [switch]$NyGroqNyckel,
    [switch]$ProvaMistral,
    [switch]$NyckelPaStdin,
    [switch]$UtanNyckel
)

$ErrorActionPreference = 'Stop'

$sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$appDir = Join-Path $env:ProgramFiles 'Mio\mio-gateway'
$stateDir = Join-Path $env:ProgramData 'mio-gateway'
$config = Join-Path $stateDir 'gateway.env'
$service = 'mio-gateway'
$serviceName = 'Mio privat AI-gateway'
# The per-service account the service control manager makes for this service alone, the Windows
# counterpart of the mio-gateway user install.sh creates. It has no password and no rights beyond
# what the state directory's access control list grants it.
$serviceAccount = "NT SERVICE\$service"
$groqModel = 'qwen/qwen3.8-27b'
$mistralPairs = @('mistral-small-2603', 'mistral-large-4-0')
$port = 8787
$httpsPort = 8443

function Step([string]$text) { Write-Host ''; Write-Host "==> $text" }
function Fail([string]$text) { Write-Host "FEL: $text" -ForegroundColor Red; exit 1 }

# --- What this shell may do ---------------------------------------------------------------

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Fail 'Kör i en PowerShell som administratör: tjänsten och mappen i ProgramData kräver det. Högerklicka på PowerShell och välj "Kör som administratör", och kör skriptet igen.'
}

foreach ($file in @('Cargo.toml', 'Cargo.lock', 'src\main.rs', 'README.md')) {
    if (-not (Test-Path (Join-Path $sourceDir $file))) { Fail "Hittar inte $file bredvid install.ps1." }
}

# --- Tools -------------------------------------------------------------------------------

Step 'Kontrollerar verktyg'

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { Fail 'Hittar inte cargo. Installera Rust med rustup från https://rustup.rs, öppna en ny PowerShell och kör skriptet igen.' }
$cargoVersion = (& cargo --version) -join ' '
if ($cargoVersion -notmatch '^cargo 1\.(\d+)') { Fail "$cargoVersion är inte ett cargo-skriptet känner igen." }
if ([int]$Matches[1] -lt 88) { Fail "$cargoVersion är för gammal. Gatewayen kräver Rust 1.88 eller senare: kör rustup update." }

# aws-lc-rs (MIO-54) builds its C code with the MSVC build tools. It needs no CMake (MIO-125).
if (-not (Test-Path (Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'))) {
    Write-Host 'OBS: hittar inte Visual Studio-installationen. Bygget behöver MSVC-länkaren; kontrollera att "Desktop development with C++" är installerat.'
}

$tailscale = Get-Command tailscale -ErrorAction SilentlyContinue
if (-not $tailscale) { Fail 'Hittar inte tailscale. Installera Tailscale från https://tailscale.com/download/windows och logga in, och kör skriptet igen.' }

# --- The key ----------------------------------------------------------------------------

# Read and checked before anything is built or stopped: a refused key or a closed prompt must leave
# a running gateway as it was.
function Read-ProviderKey([string]$prompt) {
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $secure = Read-Host -AsSecureString $prompt
        $plain = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure))
        if ($plain -and $plain.Trim()) { return $plain.Trim() }
        if ($attempt -lt 3) { Write-Host 'Inget kom in. Klistra in nyckeln igen.' }
    }
    Fail 'Ingen nyckel kom in efter tre försök. Kör skriptet igen och klistra in nyckeln.'
}

# Says what is wrong with the key, never the key itself: only its length and which kind of character
# does not belong. The prefix is optional, since Mistral keys have none.
function Test-ProviderKey([string]$name, [string]$key, [string]$pattern, [string]$hint) {
    if ($name -eq 'Mistral' -and $key.StartsWith('gsk_')) {
        Fail 'Det är en Groq-nyckel (börjar med gsk_). Kör ./install.ps1 -NyGroqNyckel för den.'
    }
    if ($key.StartsWith('sk-') -or $key.StartsWith('sk_')) {
        Fail "Det ser ut som en nyckel från en annan tjänst (börjar med sk-), inte en $name-nyckel."
    }
    if ($key -match $pattern) { return }
    $length = $key.Length - $(if ($name -eq 'Groq') { 4 } else { 0 })
    if ($length -le 0) { Fail "Ingen $name-nyckel kom in. Klistra in den och tryck Enter." }
    if ($key -match '\s') { Fail "$name-nyckeln har mellanslag eller radbrytning mitt i. Kopiera den igen, i ett stycke." }
    if ($name -eq 'Groq' -and -not $key.StartsWith('gsk_')) {
        Fail "Det ser inte ut som en Groq-nyckel: den börjar inte med gsk_ ($($key.Length) tecken)."
    }
    if ($length -lt 20 -or $length -gt 200) { Fail "$name-nyckeln är $length tecken lång, väntat 20-200. Kopiera hela nyckeln igen." }
    Fail "$name-nyckeln ($($key.Length) tecken) har andra tecken än $hint. Kopiera den igen."
}

$keyProvider = 'mistral'
$replaceKey = $NyMistralNyckel -or $NyGroqNyckel
$runTrial = [bool]$ProvaMistral
if ($NyGroqNyckel) { $keyProvider = 'groq' }
$providerKey = ''

if ($NyckelPaStdin) {
    $all = [Console]::In.ReadToEnd()
    $providerKey = (@($all -split "`n") | Where-Object { $_.Trim() } | Select-Object -First 1)
    if ($providerKey) { $providerKey = $providerKey.Trim() } else { $providerKey = '' }
}

# A value from gateway.env, read the way the gateway's own parser reads the file (server/src/tools.rs,
# environment_file): the last matching line wins, and the value is trimmed, stripped of a leading BOM
# and freed of one pair of matching quotes.
function Get-ConfigValue([string]$name) {
    $line = Get-Content -LiteralPath $config -Encoding UTF8 | Where-Object { $_ -cmatch "^\s*$name\s*=" } | Select-Object -Last 1
    if (-not $line) { return '' }
    $value = $line.Substring($line.IndexOf('=') + 1).Trim().TrimStart([char]0xFEFF).Trim()
    if ($value.Length -ge 2 -and $value[0] -eq $value[-1] -and ($value[0] -eq '"' -or $value[0] -eq "'")) {
        $value = $value.Substring(1, $value.Length - 2).TrimStart([char]0xFEFF).Trim()
    }
    return $value
}

$keepConfig = (Test-Path -LiteralPath $config) -and -not $replaceKey
if ($keepConfig) {
    if ((Get-ConfigValue 'MIO_GATEWAY_TOKEN') -match '^(sk-|sk_|gsk_|aiza)') {
        Fail 'Gatewaytoken börjar som en leverantörsnyckel och godtas inte av telefonen. Kör ./install.ps1 -NyGroqNyckel; då får gatewayen en ny token, och du parar telefonen igen med ./mio-pair.ps1.'
    }
} elseif ($keyProvider -eq 'groq') {
    if (-not $NyckelPaStdin) {
        Write-Host 'Skapa en nyckel på https://console.groq.com/keys (gratisnivån räcker).'
        $providerKey = Read-ProviderKey 'Klistra in Groq-nyckeln (syns inte) och tryck Enter: '
    }
    Test-ProviderKey 'Groq' $providerKey '^gsk_[A-Za-z0-9]{20,200}$' 'gsk_ följt av bokstäver och siffror'
} elseif ($replaceKey -or -not $UtanNyckel) {
    if (-not $NyckelPaStdin) {
        Write-Host 'Skapa en nyckel på https://console.mistral.ai/api-keys (Vibe Pro-provet ger krediter i tre månader).'
        Write-Host 'Stäng också av träning på din API-data i Mistrals admin-konsol, https://admin.mistral.ai (se server/README.md).'
        $providerKey = Read-ProviderKey 'Klistra in Mistral-nyckeln (syns inte) och tryck Enter: '
    }
    Test-ProviderKey 'Mistral' $providerKey '^[A-Za-z0-9_-]{20,200}$' 'bokstäver, siffror, _ och -'
}

# --- Build ------------------------------------------------------------------------------

Step 'Bygger gatewayen (första gången några minuter)'
& cargo build --release --locked --manifest-path (Join-Path $sourceDir 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { Fail 'Bygget gick inte igenom. Felet står ovan.' }
$binary = Join-Path $sourceDir 'target\release\mio-gateway.exe'

# --- Code and state directories ---------------------------------------------------------

Step "Kod i $appDir och tillstånd i $stateDir"
New-Item -ItemType Directory -Force -Path $appDir | Out-Null
New-Item -ItemType Directory -Force -Path $stateDir | Out-Null
# Windows keeps a running program's image file open, so an update must stop the service before the
# binary is replaced; it is started again further down, once the configuration is in place.
$running = Get-Service -Name $service -ErrorAction SilentlyContinue
if ($running -and $running.Status -ne 'Stopped') {
    Stop-Service -Name $service -Force
    $running.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
    Write-Host "Stoppade $service medan filerna byts ut."
}
Copy-Item -LiteralPath $binary -Destination (Join-Path $appDir 'mio-gateway.exe') -Force
Copy-Item -LiteralPath (Join-Path $sourceDir 'README.md') -Destination $appDir -Force
$exePath = Join-Path $appDir 'mio-gateway.exe'

# --- The service ------------------------------------------------------------------------

Step "Tjänsten $service"
# The virtual account exists once the service does, so it is created before the access control
# list below names it. `sc.exe` is the only registration that takes an account without a password.
$registered = $false
& sc.exe query $service > $null 2>&1
if ($LASTEXITCODE -eq 0) {
    & sc.exe config $service binPath= "`"$exePath`"" start= auto > $null
    if ($LASTEXITCODE -ne 0) { Fail "Kunde inte uppdatera tjänsten $service." }
    $registered = $true
} else {
    & sc.exe create $service binPath= "`"$exePath`"" start= auto obj= "$serviceAccount" DisplayName= "$serviceName" > $null
    if ($LASTEXITCODE -ne 0) { Fail "Kunde inte skapa tjänsten $service med kontot $serviceAccount." }
    $registered = $true
}
if (-not $registered) { Fail "Tjänsten $service finns inte." }
# Windows PowerShell 5.1 drops the quotes on the way to sc.exe, and Windows would then try
# C:\Program.exe before a path with a space in it. The service manager's own interface takes the path
# as it is written.
$quotedPath = "`"$exePath`""
$entry = Get-CimInstance Win32_Service -Filter "Name='$service'"
if ($entry.PathName -ne $quotedPath) {
    Invoke-CimMethod -InputObject $entry -MethodName Change -Arguments @{ PathName = $quotedPath } -ErrorAction SilentlyContinue | Out-Null
    $entry = Get-CimInstance Win32_Service -Filter "Name='$service'"
    if ($entry.PathName -ne $quotedPath) { Write-Host "OBS: tjänstens sökväg saknar citattecken: $($entry.PathName)" -ForegroundColor Yellow }
}
& sc.exe description $service 'Mios privata AI-gateway: tar emot frågor, vardagsutdrag och lektionsdelar från Mio och skickar dem till en granskad AI-modell. Lyssnar bara på loopback bakom Tailscale.' > $null
# Restart=on-failure in the systemd unit, in the SCM's words: three attempts, five seconds apart.
& sc.exe failure $service reset= 86400 actions= restart/5000/restart/5000/restart/5000 > $null
# Without the flag Windows restarts only after a crash, not when the gateway reports a failed start.
& sc.exe failureflag $service 1 > $null
if ($LASTEXITCODE -ne 0) { Write-Host 'OBS: Windows startar inte om gatewayen av sig själv om den avslutas med ett fel.' -ForegroundColor Yellow }

# --- Access control for the state directory ---------------------------------------------

# Windows has no mode bits. What keeps gateway.env, the counters and the backup key to the service
# account is this list: inheritance from %ProgramData% is removed, because every local user can read
# that directory, and only SYSTEM, Administrators and the service's own account keep access.
Step 'Rättigheter på tillståndsmappen (ACL i stället för 0600)'
& icacls.exe $stateDir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' "${serviceAccount}:(OI)(CI)M" > $null
if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på $stateDir." }
# The list above replaces the grants of those three principals, but an entry someone else added by
# hand, or one a file copied from the old, wider list when it was created, is still there. Resetting
# every object below makes each of them inherit this list and nothing else. An empty directory makes
# icacls report that it found nothing to do, which is not an error here.
& icacls.exe "$stateDir\*" /reset /T /C > $null

# --- Configuration ----------------------------------------------------------------------

# The service reads gateway.env and nothing else: the three variables systemd's unit sets are
# written into the file instead. A value you changed yourself is left alone.
function Set-ConfigLine([string]$path, [string]$name, [string]$value) {
    $lines = @()
    if (Test-Path -LiteralPath $path) { $lines = @(Get-Content -LiteralPath $path) }
    $assignment = "$name=$value"
    $kept = @($lines | Where-Object { $_ -notmatch ('^' + [regex]::Escape($name) + '=') })
    $text = (@($kept + $assignment) -join "`n") + "`n"
    [IO.File]::WriteAllText($path, $text, (New-Object Text.UTF8Encoding($false)))
}

Step "Konfiguration $config"
# An older installer piped the key through PowerShell 5.1, whose byte-order mark then sat in front of
# the value (MIO-100). The gateway ignores it when it reads the file, but PowerShell's own pipe turns it
# into "?" on the way into Prova, so the marks are taken out here once. Best effort, and only the ones
# in front of a value and at the start of the file: a file that cannot be read as UTF-8 or written is
# left as it is, since the gateway reads it either way.
if (Test-Path -LiteralPath $config) {
    try {
        $stored = [Text.UTF8Encoding]::new($false, $true).GetString([IO.File]::ReadAllBytes($config))
        # One expression: chaining two -replace operators makes PowerShell read the second one as part
        # of the first one's arguments.
        $cleaned = $stored -replace '(?m)(^|=)\uFEFF+', '$1'
        # -eq is a linguistic comparison and ignores U+FEFF, so two strings that differ only by the
        # mark compare equal; the ordinal one is what says whether there is anything to write.
        if (-not [String]::Equals($cleaned, $stored, [StringComparison]::Ordinal)) {
            [IO.File]::WriteAllText($config, $cleaned, [Text.UTF8Encoding]::new($false))
            Write-Host 'Tog bort ett osynligt tecken som en äldre installation lade i konfigurationen.'
        }
    } catch {
        Write-Host 'Kunde inte ta bort ett osynligt tecken ur konfigurationen; gatewayen läser den ändå.'
    }
}
if ($keepConfig) {
    Write-Host 'Finns redan; nycklar, vald leverantör och gatewaytoken behålls.'
    # An approval from before MIO-78 carries no key fingerprint and no longer counts.
    $outdated = @((Get-ConfigValue 'MIO_APPROVED_CANDIDATES') -split ',' | Where-Object { $_.Trim() -and $_ -notmatch '@' })
    if ($outdated -and -not $runTrial) {
        Write-Host "OBS: godkännandet av $($outdated -join ', ') är från en äldre version och gäller inte längre. Uppgifter som använder modellen har ingen AI förrän den har provats igen: kör ./install.ps1 -ProvaMistral, eller tryck Prova i Mio Kontroll." -ForegroundColor Yellow
    }
} elseif ($keyProvider -eq 'groq') {
    $providerKey | & $exePath write-config $config $groqModel $port
    if ($LASTEXITCODE -ne 0) { Fail 'Kunde inte skriva konfigurationen.' }
    Write-Host 'Sparad (bara tjänstekontot och administratörer kan läsa den).'
} elseif ($UtanNyckel -and -not $replaceKey) {
    # From Mio Kontroll: the file gets a gateway token and Mistral as the default with an empty key,
    # so the gateway starts and answers but no task runs until a key and a model are chosen.
    '' | & $exePath write-mistral-config $config $port
    if ($LASTEXITCODE -ne 0) { Fail 'Kunde inte skriva konfigurationen.' }
    Write-Host 'Sparad utan nyckel. Välj AI-leverantör, nyckel och modell i Mio Kontroll (Kom igång eller AI).'
} else {
    $providerKey | & $exePath write-mistral-config $config $port
    if ($LASTEXITCODE -ne 0) { Fail 'Kunde inte skriva konfigurationen.' }
    Write-Host 'Sparad (bara tjänstekontot och administratörer kan läsa den).'
    $runTrial = $true
}
$providerKey = ''

Set-ConfigLine $config 'MIO_STATE_FILE' (Join-Path $stateDir 'counters.json')
Set-ConfigLine $config 'MIO_USAGE_FILE' (Join-Path $stateDir 'usage.json')
Set-ConfigLine $config 'MIO_BACKUP_DIRECTORY' $stateDir

# The port in the file is the one the gateway listens on, also when you have changed it yourself.
if ((Get-ConfigValue 'PORT') -match '^\+?(\d{1,5})$') { $port = [int]$Matches[1] }

# --- Start --------------------------------------------------------------------------------

Step "Startar $service"
# Get-Service reports states as values, not as the localized words `sc.exe query` prints.
$controller = Get-Service -Name $service -ErrorAction SilentlyContinue
if ($controller -and $controller.Status -ne 'Stopped') {
    Stop-Service -Name $service -Force
    $controller.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
}
try {
    Start-Service -Name $service
} catch {
    Fail "Tjänsten startade inte. Kör: sc.exe query $service (koden 1 betyder att konfigurationen inte går att läsa, 2 att porten eller starten fallerade), och: Get-Content `"$config`" | & `"$exePath`" kontrollera-konfiguration"
}

# /health requires the gateway token like every other route (MIO-104). The token is read from the
# installed gateway.env the way the gateway's own parser reads it (server/src/tools.rs
# environment_file): the last matching line wins, the value is trimmed and one pair of matching
# quotes is removed, so the check sends exactly the token the gateway loaded. Sent as a header,
# never in argv.
$gatewayToken = Get-ConfigValue 'MIO_GATEWAY_TOKEN'
if (-not $gatewayToken) { Fail "Hittar ingen MIO_GATEWAY_TOKEN i $config." }
$healthHeaders = @{ Authorization = "Bearer $gatewayToken" }
$healthy = $false
for ($attempt = 0; $attempt -lt 20; $attempt++) {
    try {
        $response = Invoke-WebRequest -UseBasicParsing -Uri "http://127.0.0.1:$port/health" -TimeoutSec 2 -Headers $healthHeaders
        if ($response.StatusCode -eq 200) { $healthy = $true; break }
    } catch {
        Start-Sleep -Milliseconds 500
    }
}
if (-not $healthy) {
    Fail "Gatewayen svarar inte. Kör: sc.exe query $service (koden 1 betyder att konfigurationen inte går att läsa, 2 att porten eller starten fallerade), och: Get-Content `"$config`" | & `"$exePath`" kontrollera-konfiguration"
}
Write-Host "Gatewayen svarar på 127.0.0.1:$port."

# --- The trial ------------------------------------------------------------------------------

if ($runTrial) {
    Step 'Provar Mistral (ett påhittat anrop per uppgift, riktig trafik med din nyckel)'
    if (-not (Get-Content -LiteralPath $config | Where-Object { $_ -match '^MIO_AI_PROVIDER=mistral$' })) {
        Write-Host 'Gatewayen använder inte Mistral som standard. Byt och tryck Prova i Mio Kontroll.'
    } else {
        $approved = @()
        foreach ($pairModel in $mistralPairs) {
            # The file goes in on standard input; the answer is synthetic text and token counts.
            # Large 4 always reasons and is tried on the lesson task only.
            $result = (Get-Content -Raw -LiteralPath $config) | & $exePath prova mistral $pairModel
            if ($LASTEXITCODE -eq 0) {
                # The approval carries the fingerprint of the key it was tested with (MIO-78), so a
                # replaced key takes the approval with it. The gateway makes the line; PowerShell
                # never hashes anything.
                $entry = (Get-Content -Raw -LiteralPath $config) | & $exePath godkannande mistral $pairModel
                if ($LASTEXITCODE -ne 0 -or -not $entry) { Fail "Kunde inte läsa godkännandet för mistral $pairModel." }
                Write-Host "Godkänt: mistral $pairModel"
                $approved += ([string]$entry).Trim()
            } else {
                Write-Host ($result -join "`n")
                Fail "Provet av mistral $pairModel gick inte igenom, så Mistral godkändes inte och AI är av. Felkoden står ovan. Fel nyckel: kör ./install.ps1 -NyMistralNyckel. Annars: kör ./install.ps1 -ProvaMistral senare, eller tryck Prova i Mio Kontroll."
            }
        }
        # Written only after every pair passed, like the panel's helper does it. Any other approved
        # candidates on the line are kept.
        $written = (@(Get-Content -LiteralPath $config | Where-Object { $_ -match '^MIO_APPROVED_CANDIDATES=' }) | Select-Object -Last 1)
        $entries = @()
        if ($written) { $entries = @(($written -replace '^MIO_APPROVED_CANDIDATES=', '') -split ',' | Where-Object { $_ }) }
        # An older approval of the same pair was made with another key, so a passed trial replaces
        # it: one entry per pair (MIO-78).
        foreach ($pair in $approved) {
            $base = $pair -replace '@.*$', ''
            $entries = @($entries | Where-Object { ($_ -replace '@.*$', '') -ne $base })
            $entries += $pair
        }
        Set-ConfigLine $config 'MIO_APPROVED_CANDIDATES' ($entries -join ',')
        # Restart so the new approvals are read; stopping first, since Stop-Service on a running
        # service is fine but a start while it still runs is not.
        $controller = Get-Service -Name $service
        Stop-Service -Name $service -Force
        $controller.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
        Start-Service -Name $service
        Write-Host 'Mistral är godkänt och gatewayen är omstartad.'
    }
}

# --- HTTPS through Tailscale ----------------------------------------------------------------

Step "Tailscale (HTTPS på port $httpsPort, bredvid Pianissimo på 443)"
# Windows PowerShell 5.1 turns redirected stderr into an error that ends the script under Stop.
& { $ErrorActionPreference = 'Continue'; & tailscale status 2>&1 | Out-Null }
if ($LASTEXITCODE -ne 0) {
    Write-Host 'Tailscale är inte inloggat. Öppna Tailscale och logga in, och kör sedan skriptet igen.'
    exit 1
}
& tailscale serve --bg --https=$httpsPort "http://127.0.0.1:$port"
if ($LASTEXITCODE -ne 0) {
    # The gateway runs, but nothing reaches it over HTTPS, so pairing the phone would fail silently.
    Fail "tailscale serve gick inte igenom. Gatewayen är installerad och svarar på 127.0.0.1:$port, men HTTPS-rutten saknas: kör tailscale serve --bg --https=$httpsPort http://127.0.0.1:$port för hand och sedan ./server/mio-pair.ps1."
}
& tailscale serve status

# The commit this was installed from; Mio Kontroll compares it with the repo to show updates.
Push-Location $sourceDir
try {
    $commit = & { $ErrorActionPreference = 'Continue'; & git rev-parse HEAD 2>$null }
    if ($LASTEXITCODE -eq 0 -and $commit) {
        [IO.File]::WriteAllText((Join-Path $appDir 'commit'), ($commit -join "`n") + "`n", (New-Object Text.UTF8Encoding($false)))
    }
} finally {
    Pop-Location
}

Step 'Klart'
Write-Host 'Para telefonen: kör  ./server/mio-pair.ps1  och skanna QR-koden i Mio (Inställningar → Parning).'
