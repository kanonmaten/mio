# Proves the gateway's service layer on Windows (MIO-87): the service control manager accepts the
# registration, the service reaches Running, and /health answers after a real service start with
# `gateway.env` read from %ProgramData%\mio-gateway. `cargo test` cannot reach any of that: the SCM
# is the caller, and only a registered service gets a start request from it.
#
#   powershell -ExecutionPolicy Bypass -File .\server\service-smoke.ps1
#
# Build the binary first, as the CI job does:
#
#   cargo build --locked --manifest-path server/Cargo.toml --release
#
# Registering a service needs an elevated PowerShell, so the script says that and stops elsewhere.
# The binary dispatches under the name `mio-gateway` and one name holds one service, so the script
# refuses to run on a computer where the real gateway is registered instead of replacing it.
#
# What it proves, and what it does not: the registration, the state change and the first request are
# the SCM's own answers, with the service running as LocalSystem. `server/install.ps1` registers it
# as the per-service account `NT SERVICE\mio-gateway` and locks the state folder to that account, so
# the access control list is not part of this proof.
[CmdletBinding()]
param(
    [string]$Program,
    # The gateway refuses anything below 8787 in PORT (server/src/config.rs), so a lower port would
    # show up as "the service stopped" instead of as the argument it is.
    [ValidateRange(8787, 65535)][int]$Port = 18787,
    [int]$TimeoutSeconds = 90
)

$ErrorActionPreference = 'Stop'

function Step($text) { Write-Host ''; Write-Host "==> $text" }

# The name the binary's own dispatcher registers under, so it cannot be a parameter.
$service = 'mio-gateway'
$stateDir = Join-Path $env:ProgramData 'mio-gateway'
$envFile = Join-Path $stateDir 'gateway.env'
$envKept = Join-Path $stateDir 'gateway.env.före-rökprovet'

if (-not $Program) { $Program = Join-Path $PSScriptRoot 'target\release\mio-gateway.exe' }

# Nothing is built here: a smoke test that compiles is a smoke test that hides a broken build.
if (-not (Test-Path -LiteralPath $Program)) {
    Write-Host "FEL: Hittar inte $Program. Bygg den först: cargo build --locked --manifest-path server/Cargo.toml --release" -ForegroundColor Red
    exit 1
}
$Program = [IO.Path]::GetFullPath($Program)

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host 'FEL: Kör i en PowerShell som administratör: att registrera en tjänst kräver det.' -ForegroundColor Red
    exit 1
}

$installed = Get-Service -Name $service -ErrorAction SilentlyContinue
if ($installed) {
    Write-Host "FEL: Tjänsten $service finns redan på den här datorn ($($installed.Status)). Rökprovet registrerar samma namn som den riktiga gatewayen och rör den inte: kör det på en dator utan gateway, som en CI-körare." -ForegroundColor Red
    exit 1
}

# What the SCM made of the service, and why it stopped, if it did. The service cannot print: its
# reason is the exit code the SCM stores, and the event log holds the start and the failures.
function ShowFailure {
    Write-Host ''
    Write-Host 'Tjänstehanterarens svar:'
    & sc.exe qc $service 2>&1 | Out-String | Write-Host
    & sc.exe query $service 2>&1 | Out-String | Write-Host
    $events = Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Service Control Manager'; StartTime = (Get-Date).AddMinutes(-10) } -ErrorAction SilentlyContinue
    if ($events) {
        Write-Host 'Händelseloggen:'
        $events | Select-Object -First 6 | ForEach-Object { Write-Host ("{0}: {1}" -f $_.TimeCreated, ($_.Message -split "`n")[0]) }
    }
}

$created = $false
$madeDir = $false
$kept = $false
# Whether the smoke file was written at all. The cleanup may only remove gateway.env when it wrote
# it: a run that never got that far must not delete the real one it found (MIO-87).
$wrote = $false
$ok = $false
$reason = ''
try {
    Step 'Skriver en gateway.env som bara rökprovet använder'
    # Whether the folder is this run's: one the installer made belongs to the installed gateway and
    # is left alone, while an empty one this run created is removed again.
    $madeDir = -not (Test-Path -LiteralPath $stateDir)
    New-Item -ItemType Directory -Force -Path $stateDir | Out-Null
    # A real installation's file is put back afterwards, so a run on a development machine does not
    # cost its settings. A copy, not a move: what the service reads stays in the folder until this
    # run has written its own line, and the copy is what the cleanup puts back if anything fails.
    # A copy left behind by an earlier run is that run's evidence of what the real file held, so it
    # is never written over: the operator moves it away and runs again.
    if (Test-Path -LiteralPath $envKept) {
        throw "$envKept finns redan, från en tidigare körning som inte städade. Titta i den och flytta undan den, kör sedan om; den här körningen skriver inte över den."
    }
    if (Test-Path -LiteralPath $envFile) {
        Copy-Item -LiteralPath $envFile -Destination $envKept
        $kept = $true
    }
    $token = 'rokprov_0123456789abcdef0123456789abcdef'
    $lines = @(
        '# Skriven av server/service-smoke.ps1 medan den provar tjänstelagret (MIO-87).'
        "MIO_GATEWAY_TOKEN=$token"
        "PORT=$Port"
        "MIO_STATE_FILE=$(Join-Path $stateDir 'counters.json')"
        "MIO_USAGE_FILE=$(Join-Path $stateDir 'usage.json')"
        "MIO_BACKUP_DIRECTORY=$stateDir"
    )
    # No byte-order mark: the file is read with the same parser as systemd's EnvironmentFile.
    [IO.File]::WriteAllText($envFile, (($lines -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
    $wrote = $true

    Step 'Registrerar tjänsten'
    # `New-Service` takes the whole command line as one string, the way `New-Service` in
    # control/install.ps1 had to (MIO-98): sc.exe's arguments are re-quoted by PowerShell 5.1.
    New-Service -Name $service -BinaryPathName "`"$Program`"" -DisplayName 'Mio AI-gateway (rökprov)' -StartupType Manual | Out-Null
    $created = $true

    Step 'Startar tjänsten'
    # The SCM takes the request at once and reports StartPending until the gateway says Running, so
    # the state is what is waited for, not the call.
    Start-Service -Name $service
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ($true) {
        $status = (Get-Service -Name $service).Status
        if ($status -eq 'Running') { break }
        if ($status -eq 'Stopped') { throw "Tjänsten stannade innan den blev Running. Starttiden gick ut: se händelseloggen nedan." }
        if ((Get-Date) -gt $deadline) { throw "Tjänsten blev aldrig Running inom $TimeoutSeconds sekunder (status $status)." }
        Start-Sleep -Milliseconds 250
    }
    Write-Host "Tjänsten är Running."
    # A deadline of its own: the start budget must not be spent twice, or a slow start leaves no time
    # to ask and the failure reads as "health never answered" when no request was ever sent.
    $healthDeadline = (Get-Date).AddSeconds($TimeoutSeconds)

    Step "Frågar http://127.0.0.1:$Port/health"
    # /health is the gateway's answer that it is serving, not just that a process exists: the port is
    # bound by the service itself, so a request that arrives proves the whole start. The request
    # carries the token this run wrote, which /health requires like every other route (MIO-104).
    $answered = $false
    while ((Get-Date) -lt $healthDeadline) {
        try {
            $response = Invoke-WebRequest -UseBasicParsing -Uri "http://127.0.0.1:$Port/health" -TimeoutSec 5 -Headers @{ Authorization = "Bearer $token" }
            $answered = $response.StatusCode -eq 200 -and $response.Content -match '"status"\s*:\s*"ok"'
        } catch {
            # Not up yet, or the port is still closed: the answer comes when the gateway has bound.
            $answered = $false
        }
        if ($answered) { break }
        # Waited here and not only in the catch: an answer that arrives but does not say ok must not
        # spin the loop for the rest of the deadline.
        Start-Sleep -Milliseconds 250
    }
    if (-not $answered) { throw "/health svarade inte 200 med status ok inom $TimeoutSeconds sekunder, fast tjänsten är Running." }

    Step 'Klart'
    Write-Host "Tjänstehanteraren tog emot mio-gateway, tjänsten blev Running, och /health svarade på port $Port."
    $ok = $true
} catch {
    $reason = $_.Exception.Message
    ShowFailure
} finally {
    # The service is cleaned up first and inside its own try: a stop or a delete that goes wrong must
    # not keep the real gateway.env from being put back, which is the worse of the two to lose.
    try {
        if ($created) {
            Step 'Tar bort tjänsten'
            Stop-Service -Name $service -Force -ErrorAction SilentlyContinue
            # sc.exe prints its refusal on stdout and reports it in the exit code, never as an error
            # record, so the code is what says whether the delete was accepted at all.
            & sc.exe delete $service > $null 2>&1
            $deleted = $LASTEXITCODE
            # Deleting is asynchronous: the name is free only when the SCM has let go of it, and a
            # rerun that arrives first is answered 1072 instead of creating anything.
            for ($i = 0; $i -lt 40; $i++) {
                if (-not (Get-Service -Name $service -ErrorAction SilentlyContinue)) { break }
                Start-Sleep -Milliseconds 250
            }
            # What is left is asked of the SCM, not of the exit code alone: the service is gone only
            # when it no longer answers, and a service left behind must not end the run green.
            if (Get-Service -Name $service -ErrorAction SilentlyContinue) {
                $ok = $false
                $cleanup = "tjänsten $service finns kvar (sc.exe delete svarade $deleted); datorn är inte återställd: sc.exe stop $service ; sc.exe delete $service"
                $reason = if ($reason) { "$reason`n$cleanup" } else { $cleanup }
            }
        }
    } catch {
        # The proof itself may have passed, but the machine is not as it was, so the run is not green:
        # a service left registered would keep the next run out and quietly serve the test config.
        $ok = $false
        $cleanup = "tjänsten kunde inte tas bort ($($_.Exception.Message)); datorn är inte återställd: sc.exe stop $service ; sc.exe delete $service"
        $reason = if ($reason) { "$reason`n$cleanup" } else { $cleanup }
    }
    # The file is put back after the service is gone, and its own failure is caught too: a restore
    # that throws would otherwise end the script without a sentence saying what is left where. The
    # service reads gateway.env once, when it starts, so a service the cleanup could not remove keeps
    # the settings it started with either way.
    if ($kept) {
        try {
            Copy-Item -LiteralPath $envKept -Destination $envFile -Force
        } catch {
            $ok = $false
            $restore = "den riktiga gateway.env kunde inte ställas tillbaka ($($_.Exception.Message)); kopian ligger i $envKept"
            $reason = if ($reason) { "$reason`n$restore" } else { $restore }
        }
        # The copy goes only once the file is back, and a copy that will not go is reported as what
        # it is: the real file is restored, and the leftover is named so the next run is not refused.
        if (Test-Path -LiteralPath $envKept) {
            try {
                Remove-Item -LiteralPath $envKept -Force
            } catch {
                Write-Host "Varning: kopian $envKept ligger kvar, men gateway.env är återställd." -ForegroundColor Yellow
            }
        }
    } elseif ($wrote -and (Test-Path -LiteralPath $envFile)) {
        # Only the smoke file is removed: a run that failed before it wrote one found a real
        # gateway.env, and that file is not this script's to delete.
        try {
            Remove-Item -LiteralPath $envFile -Force
        } catch {
            $ok = $false
            $remove = "rökprovets gateway.env kunde inte tas bort ($($_.Exception.Message))"
            $reason = if ($reason) { "$reason`n$remove" } else { $remove }
        }
    }
    if ($madeDir -and (Test-Path -LiteralPath $stateDir) -and -not (Get-ChildItem -LiteralPath $stateDir -Force | Select-Object -First 1)) {
        # Only when this run made it and nothing is left in it: an installed gateway's folder stays.
        Remove-Item -LiteralPath $stateDir -Force -ErrorAction SilentlyContinue
    }
}

if (-not $ok) {
    Write-Host ''
    Write-Host "FEL: $reason" -ForegroundColor Red
    exit 1
}
