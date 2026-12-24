# Installs or updates Mio Kontroll on Windows.
#
# Windows 11 blocks .ps1 files by default, so run it like this from the repo:
#   powershell -ExecutionPolicy Bypass -File .\control\install.ps1
#   powershell -ExecutionPolicy Bypass -File .\control\install.ps1 -UtanAutostart
#   powershell -ExecutionPolicy Bypass -File .\control\install.ps1 -Tjanst   (as administrator)
#   powershell -ExecutionPolicy Bypass -File .\control\install.ps1 -RegistreraKlient <sökväg>   (as administrator)
#
# -UtanAutostart leaves out the login entry; the panel then starts only from the Start menu.
#
# -Tjanst registers mio-control-service, which is what does everything that needs administrator
# rights on Windows: the panel asks it over \\.\pipe\mio-control instead of prompting (MIO-88).
# Creating a service needs an elevated PowerShell, so this switch does that one thing and stops;
# everything else here installs under your own profile and needs no administrator rights. Run it
# once, when the service is new or after a change to it, and run the plain script for the panel.
# It also registers the panel binary itself — its path and SHA-256 — which the service checks on
# every connection (MIO-102), so run -Tjanst again after every panel update too.
#
# -RegistreraKlient <sökväg> registers a panel binary without touching the service: a dev build,
# or the binary a --utan-tjanst console run should accept. Also elevated, also one thing and stops.
# The service reads the registration at startup, so restart it (or the console run) after.
#
# See avsnittet om rättigheter i control/README.md.
[CmdletBinding()]
param(
    [switch]$UtanAutostart,
    [switch]$Tjanst,
    [string]$RegistreraKlient
)

$ErrorActionPreference = 'Stop'

$sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$installDir = Join-Path $env:LOCALAPPDATA 'Mio Kontroll'
$program = Join-Path $installDir 'mio-control.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runValue = 'Mio Kontroll'
# The service is a SYSTEM program, so it goes where SYSTEM can read it, not under a profile.
$service = 'mio-control-service'
$serviceDir = Join-Path $env:ProgramFiles 'Mio Kontroll'
$serviceProgram = Join-Path $serviceDir 'mio-control-service.exe'
$serviceLog = Join-Path $env:ProgramData 'Mio\logs\mio-control-service.log'
# The registration the service reads at startup: the panel's absolute path and the SHA-256 of
# that file, two lines (MIO-102). Only SYSTEM and Administrators may write it; the installing
# user may read it, so a --utan-tjanst console run can load it too.
$registrationFile = Join-Path $env:ProgramData 'Mio\mio-control-klient'
$built = Join-Path $sourceDir 'target\release\mio-control.exe'
$builtService = Join-Path $sourceDir 'target\release\mio-control-service.exe'

function Step($text) { Write-Host ''; Write-Host "==> $text" }
function Fail($text) { Write-Host "FEL: $text" -ForegroundColor Red; exit 1 }

# Runs sc.exe and hands back its exit code and what it printed, so a refusal is shown instead of a
# sentence that cannot be acted on. Sc.exe writes its reason to stdout, not to stderr. The name must
# not be `Sc`: in Windows PowerShell 5.1 that is an alias for Set-Content, which wins over a function.
function Invoke-ServiceControl([string[]]$scArguments) {
    $text = (& sc.exe @scArguments 2>&1 | Out-String).Trim()
    [pscustomobject]@{ Code = $LASTEXITCODE; Text = $text }
}

# The two answers from sc.exe that need more than its own sentence.
function ServiceHint([int]$code) {
    switch ($code) {
        5 {
            'Kör raden i en PowerShell som administratör: att skapa en tjänst kräver det.'
        }
        1073 {
            'Tjänsten finns redan. Ta bort den med sc.exe delete först om den ska registreras om.'
        }
        1072 {
            'Tjänsten är markerad för borttagning. Stäng fönstret Tjänster (och allt annat som har det öppet) och kör om; hjälper inte det, starta om datorn.'
        }
        default { '' }
    }
}

# The command line and the account the service manager stored for a service, or $null when it has
# none. Read through CIM instead of parsed out of `sc.exe qc`, so that the path with spaces and the
# SID compare whole. Both halves matter: `--anvandare` is the pipe's access list and the account is
# what the commands may do, so a registration that differs in either has to be replaced.
function RegisteredService([string]$name) {
    $found = Get-CimInstance Win32_Service -Filter "Name='$name'"
    if ($found) {
        [pscustomobject]@{ Command = [string]$found.PathName; Account = [string]$found.StartName }
    } else {
        $null
    }
}

# Writes the registration the service checks every client against: the panel's absolute path and
# the SHA-256 of that file. The file holds no secret — anyone can hash the binary — so the boundary
# is the write list: SYSTEM and Administrators only, with the installing user allowed to read so a
# --utan-tjanst console run can load it. Must run elevated; both callers check that first.
function RegisterPanel([string]$panelPath, [string]$userSid) {
    $resolved = (Resolve-Path -LiteralPath $panelPath).Path
    if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) { Fail "Hittar inte $resolved." }
    $hash = (Get-FileHash -LiteralPath $resolved -Algorithm SHA256).Hash
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $registrationFile) | Out-Null
    # No BOM and LF endings: the service parses the file strictly, exactly two lines.
    [System.IO.File]::WriteAllText($registrationFile, "$resolved`n$hash`n", (New-Object System.Text.UTF8Encoding($false)))
    & icacls.exe $registrationFile /inheritance:r /grant:r '*S-1-5-18:(F)' '*S-1-5-32-544:(F)' "*${userSid}:(R)" | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "Kunde inte sätta rättigheterna på $registrationFile." }
    Write-Host "Registrerade panelen: $resolved"
    Write-Host "SHA-256: $hash"
}

# The elevation check both registration modes share.
function RequireAdmin([string]$reason) {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        Fail "Kör i en PowerShell som administratör: $reason Högerklicka på PowerShell, välj `"Kör som administratör`" och kör om."
    }
    $identity
}

if ($Tjanst -and $RegistreraKlient) { Fail 'Välj en av -Tjanst och -RegistreraKlient, inte båda.' }

if ($RegistreraKlient) {
    # Only the registration: for a dev build or a --utan-tjanst console run, whose panel binary is
    # not the installed one. The service reads the file at startup, so it is restarted after.
    Step 'Registrerar panelens sökväg och hash'
    $identity = RequireAdmin 'bara SYSTEM och administratörer får skriva registreringen.'
    RegisterPanel $RegistreraKlient $identity.User.Value
    Write-Host 'Starta om tjänsten så läser den registreringen: sc.exe stop mio-control-service ; sc.exe start mio-control-service'
    Write-Host 'En konsolkörning (--utan-tjanst) läser den vid nästa start.'
    exit 0
}

if ($Tjanst) {
    # Only the service: it is the one part that needs an elevated shell, so this mode does that and
    # leaves on its own. The panel is installed by a plain run, as the user.
    Step 'Registrerar tjänsten som kör kommandona med SYSTEM-rättigheter'
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        Fail 'Kör i en PowerShell som administratör: att skapa en tjänst kräver det. Högerklicka på PowerShell, välj "Kör som administratör" och kör om med -Tjanst.'
    }
    # Nothing is built or compiled here. An elevated build would run build scripts out of a folder
    # your own account can write to, and the binary it then runs as SYSTEM would be that folder's.
    if (-not (Test-Path $builtService)) {
        Fail "Hittar inte $builtService. Kör den vanliga raden utan -Tjanst först, som du själv, så att tjänsten byggs; den här raden kopierar och registrerar bara."
    }
    # The service asks this SID for every call, and the pipe's access list is made from it: only
    # you and SYSTEM can open the pipe, and nobody else.
    $userSid = $identity.User.Value
    if (-not $userSid.StartsWith('S-1-')) { Fail "Kunde inte läsa din SID (fick '$userSid')." }

    # A running service keeps its old file open, so it is stopped before the file is replaced.
    $running = Get-Service -Name $service -ErrorAction SilentlyContinue
    if ($running -and $running.Status -ne 'Stopped') {
        Stop-Service -Name $service -Force
        Write-Host "Stoppade $service medan filerna byts ut."
    }

    New-Item -ItemType Directory -Force -Path $serviceDir | Out-Null
    Copy-Item -LiteralPath $builtService -Destination $serviceProgram -Force

    # `--anvandare <SID>` is the whole of its access control, so it is part of the registration.
    $binPath = "`"$serviceProgram`" --anvandare $userSid"
    # `New-Service` takes the command line as one string. `sc.exe create` takes it as arguments that
    # Windows PowerShell 5.1 re-quotes, and a path with spaces can arrive mangled there: that is what
    # left the first run on this computer with nothing but "Kunde inte skapa tjänsten".
    $registered = RegisteredService $service
    $replaced = $false
    # A $null answer means the query found nothing, not that it failed: a failed query throws and
    # stops the script here, so a service that is there but unreadable never ends up recreated.
    $correct = $registered -and $registered.Command -eq $binPath -and $registered.Account -eq 'LocalSystem'
    if (-not $correct) {
        if ($registered) {
            # Neither the command line nor the account changes on an existing service, so it goes.
            $removed = Invoke-ServiceControl @('delete', $service)
            if ($removed.Code -ne 0) {
                Fail "Kunde inte ta bort den gamla tjänsten $service. sc.exe svarade:`n$($removed.Text)`n$(ServiceHint $removed.Code)"
            }
            $replaced = $true
        }
        try {
            New-Service -Name $service -BinaryPathName $binPath -DisplayName 'Mio Kontrolls tjänst' -StartupType Automatic -ErrorAction Stop | Out-Null
        } catch {
            # A failed create is usually the service still being marked for deletion from the
            # delete above, which doesn't finish until whatever holds it (the Services window,
            # typically) lets go. sc.exe query names that state; the message alone doesn't.
            $hint = ServiceHint (Invoke-ServiceControl @('query', $service)).Code
            $gone = if ($replaced) { "`nDen gamla registreringen togs bort innan den här raden; kör om så skapas tjänsten igen." } else { '' }
            Fail "Kunde inte skapa tjänsten $service. $($_.Exception.Message)`n$hint$gone"
        }
    }
    # What the service manager stored, not what was intended: a command line it has mangled, or an
    # account it did not take, would otherwise only surface as a service that dies at start or one
    # that cannot do what the panel asks, with the log as the sole clue.
    $stored = RegisteredService $service
    if (-not $stored -or $stored.Command -ne $binPath -or $stored.Account -ne 'LocalSystem') {
        Fail "Tjänsten $service registrerades inte som avsedd. Kommandorad:`n$($stored.Command)`nKonto: $($stored.Account)`nVäntat:`n$binPath`nsom LocalSystem. sc.exe qc svarar:`n$((Invoke-ServiceControl @('qc', $service)).Text)"
    }
    # The service checks every client against this registration (MIO-102), so the installed panel
    # is registered here, while the service is stopped and before it starts.
    if (-not (Test-Path -LiteralPath $program -PathType Leaf)) {
        Fail "Hittar inte $program. Kör den vanliga raden utan -Tjanst först, som du själv, så att panelen installeras."
    }
    RegisterPanel $program $userSid
    # A service registered right can still be set not to start, and `Start-Service` refuses a
    # disabled one. `sc.exe config ... start= auto` used to repair that on every run; this is that.
    Set-Service -Name $service -StartupType Automatic
    & sc.exe description $service 'Kör Mio Kontrolls kommandon med SYSTEM-rättigheter: läser och skriver tjänsternas inställningar, startar om dem och hämtar parningskoden. Panelen når den bara över röret mio-control, och bara som din användare i en inloggad session.' > $null
    & sc.exe failure $service reset= 86400 actions= restart/5000/restart/5000/restart/5000 > $null
    try { Start-Service -Name $service -ErrorAction Stop } catch { Fail "Tjänsten $service startade inte. Skälet står i $serviceLog." }
    $started = Get-Service -Name $service
    if ($started.Status -ne 'Running') {
        Fail "Tjänsten $service startade inte (status $($started.Status)). Skälet står i $serviceLog."
    }

    Step 'Klart'
    Write-Host "Tjänsten $service kör som SYSTEM och lyssnar på \\.\pipe\mio-control för $userSid."
    Write-Host 'Panelen behöver ingen förhöjd start: den når tjänsten som den är.'
    Write-Host 'Panelen är registrerad med sökväg och SHA-256: tjänsten känner igen bara den binären.'
    Write-Host 'Kör om -Tjanst efter varje uppdatering av panelen, annars nekas den.'
    Write-Host "Logg: $serviceLog"
    Write-Host "Avinstallera tjänsten:  sc.exe stop $service ; sc.exe delete $service"
    exit 0
}

Step 'Kontrollerar verktyg'
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { Fail 'Hittar inte cargo. Installera Rust från https://rustup.rs och kör om.' }
# gpui-kit 0.10 needs Rust 1.92; the same floor as on Linux.
$version = (& cargo --version) -replace '^cargo ([0-9]+)\.([0-9]+).*', '$1.$2'
if ([version]$version -lt [version]'1.92') { Fail "$((& cargo --version)) är för gammal. Mio Kontroll kräver Rust 1.92 eller senare." }
foreach ($file in 'Cargo.toml', 'Cargo.lock') {
    if (-not (Test-Path (Join-Path $sourceDir $file))) { Fail "Hittar inte $file bredvid install.ps1." }
}

# A running panel keeps its old file open, and the build takes minutes, so say it before, not after.
if (Get-Process -Name 'mio-control' -ErrorAction SilentlyContinue) {
    Fail 'Mio Kontroll kör. Välj Avsluta i ikonens meny och kör om.'
}

Step 'Bygger Mio Kontroll (första gången cirka tio minuter)'
& cargo build --release --locked --manifest-path (Join-Path $sourceDir 'Cargo.toml') --workspace
if ($LASTEXITCODE -ne 0) { Fail 'Bygget misslyckades.' }

Step 'Installerar programmet och en post i Startmenyn'
New-Item -ItemType Directory -Force -Path $installDir | Out-Null
Copy-Item -LiteralPath $built -Destination $program -Force

# A Start menu entry, so the panel can be started without a terminal. It needs no admin rights:
# the folder is the user's own.
$startMenu = [Environment]::GetFolderPath('Programs')
$shortcutPath = Join-Path $startMenu 'Mio Kontroll.lnk'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $program
# Without --visa only the tray icon starts, which Windows 11 usually hides.
$shortcut.Arguments = '--visa'
$shortcut.WorkingDirectory = $installDir
$shortcut.Description = 'Mio Kontroll'
$shortcut.Save()

Step 'Startar vid inloggning'
if ($UtanAutostart) {
    Remove-ItemProperty -Path $runKey -Name $runValue -ErrorAction SilentlyContinue
} else {
    # The same value the panel's own switch writes (see core/src/platform/windows.rs).
    New-ItemProperty -Path $runKey -Name $runValue -PropertyType String -Value "`"$program`"" -Force | Out-Null
}

Step 'Klart'
Write-Host "Starta nu: & `"$program`" --visa   (eller Mio Kontroll i Startmenyn)."
Write-Host 'Om panelen redan kör: välj Avsluta i ikonens meny och starta den igen.'
if (Get-Service -Name $service -ErrorAction SilentlyContinue) {
    Write-Host ''
    Write-Host "Tjänsten $service är installerad. Kör -Tjanst igen i en PowerShell som administratör, så att den känner igen den nya panel-filen."
}
