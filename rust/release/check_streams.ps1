# check.ps1's locks, quiet-CPU waits and stream runs, dot-sourced (and by
# test_release.py with stand-ins for e2e.py and machine_load.py). Needs
# $python and $tools from the caller.
#
# Parallel sessions on the release workstation share two lock files in
# C:\src\butterpollo-release: BUILD-LOCK (build-lock.ps1: heavy builds; a
# lease never expires while work may still be running) and GPU-LOCK (streams and GPU
# tests; takelocks.sh, tools/hw/run.py; never broken). Other sessions' builds
# starved the fixtures: rc.4's check failed twice at 25-100 % CPU and passed
# on a quiet one. So the fixture builds hold BUILD-LOCK, each stream holds
# GPU-LOCK and BUILD-LOCK, and a stream starts only on a quiet CPU. A machine
# without the old workstation helper still uses the same shared lock files.

$EXIT_GPU_HANG = 3

function Initialize-CheckLocks([string] $Directory, [switch] $GpuLockHeld) {
    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    $script:CheckLocks = $true
    $script:CheckBuildGuards = @{}
    $script:CheckBuildLock = Join-Path $Directory 'BUILD-LOCK'
    $script:CheckGpuLock = Join-Path $Directory 'GPU-LOCK'
    $script:CheckPriority = Join-Path $Directory 'PRIORITY'
    $script:CheckRunLock = Join-Path $Directory 'RELEASE-LOCK'
    $script:CheckGpuHeld = [bool] $GpuLockHeld
    $script:CheckAncestors = $null
    # No pause between the check's own steps: its PRIORITY ticket already keeps
    # other sessions from taking BUILD-LOCK until it ends, and a 16 s pause after
    # each of the nine streams (2.4 minutes) only let a GPU-LOCK waiter's stream
    # in between them. GPU waiters get their turn once the streams are done.
    $script:CheckLockPause = 0
    $script:CheckLockBackoff = 20
    $script:CheckLockPoll = 3
    # One quiet-CPU budget for the whole check: once it is spent, each stream
    # only samples the load once and records it.
    $script:CheckQuietBudget = 900
    # GPU-LOCK is never broken as stale: a holder past this ends the check.
    $script:CheckGpuDeadline = 1800
    $script:CheckBuildDeadline = 1800
    # Past the build deadline, stages still running are named this often (Wait-CheckStages).
    $script:CheckStageWarning = 600
    $script:CheckGpuWarning = 60
    # Locks this run wrote that another session removed or took over.
    $script:CheckLockLost = [Collections.Generic.List[string]]::new()
    # Walked once, before any lock is taken.
    [void] (Get-AncestorIds)
}

function Get-AncestorIds {
    if ($null -eq $script:CheckAncestors) {
        $parents = @{}
        foreach ($process in Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId) {
            $parents[[int] $process.ProcessId] = [int] $process.ParentProcessId
        }
        $ids = [Collections.Generic.List[int]]::new()
        $id = $PID
        # A parent that exited left its id to be reused: only running ones count.
        while ($id -and -not $ids.Contains($id) -and $parents.ContainsKey($id)) {
            $ids.Add($id)
            $id = $parents[$id]
        }
        $script:CheckAncestors = $ids
    }
    $script:CheckAncestors
}

# This process or one that started it holds the lock: tools/hw/run.py's
# batch ("pid N"), or a script that took BUILD-LOCK ("pid=N") before calling
# the check. Taking it again would wait for ourselves.
function Test-LockOurs([string] $Path) {
    $holder = Read-Lock $Path
    [bool] ($holder -and $holder -match '\bpid[= ](\d+)' -and (Get-AncestorIds) -contains [int] $Matches[1] -and
        ($holder -notmatch '\bstart=' -or (Test-PriorityAlive $holder)))
}

# Writes the lock if it is free and returns what it wrote, else $null.
function Lock-Try([string] $Path, [string] $Owner) {
    $start = (Get-Process -Id $PID).StartTime.ToUniversalTime().ToString('o')
    $text = "$Owner $(Get-Date -Format o) pid=$PID start=$start"
    try { $file = [IO.File]::Open($Path, 'CreateNew', 'Write', 'None') } catch [IO.IOException] { return $null }
    try {
        $writer = [IO.StreamWriter]::new($file)
        $writer.Write($text)
        $writer.Flush()
    } finally { $file.Dispose() }
    if ($Path -eq $script:CheckBuildLock -or $Path -eq $script:CheckRunLock) {
        # Deny deletion while this owner is running, including by legacy
        # age-based waiters. Reads and ownership-change diagnostics still work.
        try {
            $script:CheckBuildGuards[$Path] = Invoke-LockFile { [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite') }
        } catch {
            try { Invoke-LockFile { [IO.File]::Delete($Path) } } catch { }
            throw
        }
    }
    $text
}

# Another session reading a lock (Python's read_text) holds it open without
# delete sharing for a moment: retry for about a second.
function Invoke-LockFile([scriptblock] $Action) {
    for ($try = 1; ; $try++) {
        try { return & $Action } catch [IO.IOException] {
            if ($try -ge 20) { throw }
            Start-Sleep -Milliseconds 50
        }
    }
}

function Read-Lock([string] $Path) {
    Invoke-LockFile { if ([IO.File]::Exists($Path)) { [IO.File]::ReadAllText($Path) } }
}

# A lock this run wrote that is gone or holds another session's text: said
# loudly, and Invoke-StreamCase adds it to the case's result.json.
function Test-LockStillOurs([string] $Path, [string] $Written) {
    $now = Read-Lock $Path
    if ($now -ceq $Written) { return $true }
    $lost = "$(Split-Path -Leaf $Path) written as '$Written' " + $(if ($null -eq $now) { 'was removed by another session' } else { "was taken over: $now" })
    if (-not $script:CheckLockLost.Contains($lost)) {
        $script:CheckLockLost.Add($lost)
        Write-Host "LOCK LOST: $lost. Another session may have streamed or built beside this check." -ForegroundColor Red
    }
    $false
}

# Only the lock this run wrote: a lock broken as stale and taken by another
# session stays theirs.
function Lock-Release([string] $Path, [string] $Written) {
    if ($Written -and $script:CheckBuildGuards.ContainsKey($Path)) {
        $script:CheckBuildGuards[$Path].Dispose()
        $script:CheckBuildGuards.Remove($Path)
    }
    if ($Written -and (Test-LockStillOurs $Path $Written)) {
        Invoke-LockFile { [IO.File]::Delete($Path) }
    }
}

# Keeps a long hold of BUILD-LOCK from looking stale to build-lock.ps1.
function Lock-Refresh([string] $Path, [string] $Written) {
    if ($Written -and (Test-LockStillOurs $Path $Written)) {
        Invoke-LockFile { [IO.File]::SetLastWriteTime($Path, (Get-Date)) }
    }
}

# An old file or an exited owner cannot prove compiler children have exited.
# Never break it automatically; a bounded wait reports the exact owner.
function Assert-BuildLockWait([Diagnostics.Stopwatch] $Waiting) {
    if ($Waiting.Elapsed.TotalSeconds -ge $script:CheckBuildDeadline) {
        throw "BUILD-LOCK still held after $($script:CheckBuildDeadline) s: $(Read-Lock $script:CheckBuildLock); priority: $(Read-Lock $script:CheckPriority). Inspect the owner and its children; no lock removed."
    }
}

function Write-Holder([string] $What, [string] $Path) {
    $holder = Get-Content -LiteralPath $Path -Raw -ErrorAction SilentlyContinue
    if ($holder -and $holder -ne $script:CheckLastHolder) { Write-Host "waiting for $What`: $holder" }
    $script:CheckLastHolder = $holder
}

# Serialize downloads, staging, installs and result uploads as well as streams:
# two checks must never clear the same release folder or share request.json.
function Enter-CheckRunLock {
    $waiting = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $written = Lock-Try $script:CheckRunLock 'release check.ps1'
        if ($written) { return $written }
        Write-Holder 'the release check' $script:CheckRunLock
        if ($waiting.Elapsed.TotalSeconds -ge $script:CheckBuildDeadline) {
            throw "RELEASE-LOCK still held: $(Read-Lock $script:CheckRunLock). No lock removed."
        }
        Start-Sleep -Milliseconds 250
    }
}

# BUILD-LOCK is exclusive: its owner then waits until the dev check's stage
# lanes (Cargo slots, warm target slots, the Gradle and web lanes;
# tools/build_lock.py) are given back. A stage that sees BUILD-LOCK gives its
# lanes back and waits, so no new stage starts meanwhile. A live stage that takes
# longer (a long manual Gradle run in the Gradle lane) is waited for, with its
# holder named every $CheckStageWarning seconds, rather than failing the gate;
# a lane whose owner is gone is not waited for.
function Wait-CheckStages([double] $Seconds) {
    $lockTool = Join-Path $PSScriptRoot '..\..\tools\build_lock.py'
    if (-not (Test-Path -LiteralPath $lockTool)) { return }
    $py = if ($python) { $python } elseif ($env:BUTTERPOLLO_TEST_PYTHON) { $env:BUTTERPOLLO_TEST_PYTHON } else { 'python' }
    $directory = Split-Path -Parent $script:CheckBuildLock
    $chunk = [math]::Max(1, [int] [math]::Ceiling($Seconds))
    $waited = 0
    while ($true) {
        & $py $lockTool --drain --lock-directory $directory --timeout $chunk | Write-Host
        if (-not $LASTEXITCODE) { return }
        $waited += $chunk
        Write-Host "BUILD-LOCK held; still waiting for the dev check's stages after $waited s (named above). No lock removed." -ForegroundColor Yellow
        $chunk = $script:CheckStageWarning
    }
}

# For the fixture builds: BUILD-LOCK, waiting like Enter-BuildLock, then the stages.
function Enter-CheckBuildLock([switch] $RespectPriority, [string] $Owner = 'check') {
    if (-not $script:CheckLocks -or (Test-LockOurs $script:CheckBuildLock)) { return @{} }
    $waiting = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        if ($RespectPriority -and (Test-PriorityAlive (Read-Lock $script:CheckPriority))) {
            Write-Holder 'release priority' $script:CheckPriority
        } else {
            $written = Lock-Try $script:CheckBuildLock $Owner
            if ($written) {
                $held = @{ build = $written }
                try { Wait-CheckStages ([math]::Max(0, $script:CheckBuildDeadline - $waiting.Elapsed.TotalSeconds)) }
                catch { Exit-CheckLocks $held -NoPause; throw }
                return $held
            }
            Write-Holder 'the build lock' $script:CheckBuildLock
        }
        Assert-BuildLockWait $waiting
        Start-Sleep -Milliseconds 250
    }
}

# The priority ticket: while this process lives, build-lock.ps1's
# Enter-BuildLock gives other sessions no new BUILD-LOCK, so their builds
# cannot queue up between the check's steps (rc.5's check waited hours behind
# them). "start=" tells a reused process id from this run. A ticket of
# another live check stays; one left by a process that is gone is replaced.
function Enter-CheckPriority {
    if (-not $script:CheckLocks) { return $null }
    $start = (Get-Process -Id $PID).StartTime.ToUniversalTime().ToString('o')
    $text = "release check.ps1 $(Get-Date -Format o) pid=$PID start=$start"
    while ($true) {
        try { $file = [IO.File]::Open($script:CheckPriority, 'CreateNew', 'Write', 'None') } catch [IO.IOException] {
            if (Test-PriorityAlive (Read-Lock $script:CheckPriority)) { return $null }
            Invoke-LockFile { [IO.File]::Delete($script:CheckPriority) }
            continue
        }
        try {
            $writer = [IO.StreamWriter]::new($file)
            $writer.Write($text)
            $writer.Flush()
        } finally { $file.Dispose() }
        return $text
    }
}

function Test-PriorityAlive([string] $Ticket) {
    if (-not $Ticket -or $Ticket -notmatch '\bpid=(\d+)') { return $false }
    $process = Get-Process -Id ([int] $Matches[1]) -ErrorAction SilentlyContinue
    if (-not $process) { return $false }
    if ($Ticket -notmatch '\bstart=(\S+)') { return $true }
    $process.StartTime.ToUniversalTime().ToString('o') -eq $Matches[1]
}

function Exit-CheckPriority([string] $Written) {
    if ($Written -and (Read-Lock $script:CheckPriority) -ceq $Written) {
        Invoke-LockFile { [IO.File]::Delete($script:CheckPriority) }
    }
}

# Between the fixture builds, so a long one never looks stale.
function Update-CheckBuildLock([hashtable] $Held) {
    if ($Held) { Lock-Refresh $script:CheckBuildLock $Held.build }
}

# For a stream: GPU-LOCK first, then BUILD-LOCK without waiting. Waiting for
# BUILD-LOCK while holding GPU-LOCK could deadlock with a session that holds
# BUILD-LOCK and waits for the GPU; with BUILD-LOCK busy the GPU goes back
# for a while and both are tried again.
function Enter-StreamLocks {
    if (-not $script:CheckLocks) { return @{} }
    $building = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $held = @{}
        try {
            if (-not $script:CheckGpuHeld -and -not (Test-LockOurs $script:CheckGpuLock)) {
                # Per GPU wait: time spent waiting for BUILD-LOCK is not the GPU holder's.
                $waiting = [Diagnostics.Stopwatch]::StartNew()
                $warned = 0
                while (-not ($held.gpu = Lock-Try $script:CheckGpuLock 'release check.ps1')) {
                    Write-Holder 'the GPU lock' $script:CheckGpuLock
                    $seconds = $waiting.Elapsed.TotalSeconds
                    if ($seconds -ge $script:CheckGpuDeadline) {
                        throw "GPU-LOCK still held after $([math]::Round($seconds)) s: $(Read-Lock $script:CheckGpuLock). Not breaking it: run the check once that session is done."
                    }
                    if ($seconds -ge ($warned + 1) * $script:CheckGpuWarning) {
                        $warned = [math]::Floor($seconds / $script:CheckGpuWarning)
                        Write-Warning "still waiting for the GPU lock after $([math]::Round($seconds)) s: $(Read-Lock $script:CheckGpuLock)"
                    }
                    Start-Sleep -Seconds $script:CheckLockPoll
                }
            }
            if (Test-LockOurs $script:CheckBuildLock) { return $held }
            if ($held.build = Lock-Try $script:CheckBuildLock 'check') {
                Wait-CheckStages ([math]::Max(0, $script:CheckBuildDeadline - $building.Elapsed.TotalSeconds))
                return $held
            }
            Assert-BuildLockWait $building
        } catch {
            Exit-CheckLocks $held -NoPause
            throw
        }
        Lock-Release $script:CheckGpuLock $held.gpu
        Write-Holder 'the build lock (the GPU lock is back for now)' $script:CheckBuildLock
        Start-Sleep -Seconds $script:CheckLockBackoff
    }
}

# GPU first, each in its own try: a lock that cannot be removed must not
# keep the other one held.
function Exit-CheckLocks([hashtable] $Held, [switch] $NoPause) {
    if (-not $Held) { return }
    foreach ($lock in @(@($script:CheckGpuLock, $Held.gpu), @($script:CheckBuildLock, $Held.build))) {
        try { Lock-Release $lock[0] $lock[1] } catch {
            $script:CheckLockLost.Add("$(Split-Path -Leaf $lock[0]) could not be removed: $_")
            Write-Host "LOCK LEFT BEHIND: $(Split-Path -Leaf $lock[0]) could not be removed: $_. Remove it by hand." -ForegroundColor Red
        }
    }
    if (($Held.build -or $Held.gpu) -and -not $NoPause -and $script:CheckLockPause) { Start-Sleep -Seconds $script:CheckLockPause }
}

# The case's result.json says which of its locks another session took.
function Write-LockLost([string] $ResultPath) {
    if (-not $script:CheckLockLost.Count -or -not (Test-Path -LiteralPath $ResultPath)) { return }
    $result = Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json -AsHashtable
    $result.lock_warnings = @($script:CheckLockLost)
    $result.warnings = @(@($result.warnings | Where-Object { $_ }) + $script:CheckLockLost)
    $result.passed = $false
    $result.failures = @(@($result.failures | Where-Object { $_ }) + $script:CheckLockLost)
    $result | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $ResultPath -Encoding utf8NoBOM
}

# machine_load.py's verdict goes to $Out for e2e.py to record as quiet_wait.
function Wait-Quiet([string] $Out) {
    & $python "$tools\machine_load.py" --timeout ([math]::Max(0, [int] $script:CheckQuietBudget)) --out $Out
    if ($LASTEXITCODE) { throw "machine_load.py failed with exit code $LASTEXITCODE" }
    $script:CheckQuietBudget -= (Get-Content -LiteralPath $Out -Raw | ConvertFrom-Json).waited_seconds
}

# Exit code 3, as e2e.py's: tools/hw/run.py stops its batch only on that.
function Stop-AtHang([string] $Case, [string] $ResultPath) {
    $script:StoppedAtGpuHang = $true
    $hang = 'unknown (result.json unavailable)'
    if (Test-Path -LiteralPath $ResultPath) {
        try {
            $parsed = (Get-Content -LiteralPath $ResultPath -Raw | ConvertFrom-Json).gpu_hang
            if ($parsed) { $hang = $parsed }
        } catch { }
    }
    Write-Host "stream $Case stopped at an AMD video engine hang: $hang. Not retried: reboot if Device Manager shows the Radeon with Code 31, then run the check again." -ForegroundColor Red
    exit $EXIT_GPU_HANG
}

function Invoke-StreamCase([string] $Case, [string[]] $Stream, [string] $Run) {
    $script:StoppedAtGpuHang = $false
    $script:CheckRetried = $false
    $quiet = Join-Path $Run "quiet-$Case.json"
    $resultPath = Join-Path $Run "e2e-$Case\result.json"
    $held = Enter-StreamLocks
    try {
        # A refusal before e2e.py creates its case must not recycle a previous result.
        if (Test-Path -LiteralPath $resultPath) { Remove-Item -LiteralPath $resultPath -Force }
        Wait-Quiet $quiet
        Lock-Refresh $script:CheckBuildLock $held.build
        try {
            & $python "$tools\e2e.py" @Stream --quiet-wait $quiet
            if ($LASTEXITCODE -eq $EXIT_GPU_HANG) { Stop-AtHang $Case $resultPath }
            if ($LASTEXITCODE) { throw "e2e.py failed with exit code $LASTEXITCODE" }
        } catch {
            # e2e.py stopped at an AMD video engine hang (gpu_hang.py). Windows is
            # resetting the GPU; a retry would stream on it and hang or fail again.
            if ($LASTEXITCODE -eq $EXIT_GPU_HANG) { Stop-AtHang $Case $resultPath }
            # Shared-machine load can starve the tone or motion fixture too. Keep
            # the evidence: a passing retry does not explain the first failure.
            if (Test-Path -LiteralPath $resultPath) {
                $result = Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json
                $load = $result.machine_load
                Write-Warning ("stream $Case failed: " + ($result.failures -join '; ') + $(if ($load) {
                    " (beside $($load.cpu_percent) % CPU" + $(if ($load.busy_tools) { ', ' + ($load.busy_tools -join ', ') }) + ')'
                }) + $(if ($result.warnings) { '. ' + ($result.warnings -join '; ') }))
            }
            Write-Warning "stream $Case failed; preserving its logs and retrying once. Check shared CPU/GPU load and tone.log; a second failure stops the check."
            $failed = Join-Path $Run "e2e-$Case-failed"
            if (([IO.Path]::GetFullPath($failed) | Split-Path -Parent) -ne [IO.Path]::GetFullPath($Run)) { throw 'Test output left the work directory' }
            if (Test-Path -LiteralPath $failed) { Remove-Item -LiteralPath $failed -Recurse -Force }
            # A run refused before it started (a busy installed host) left no logs.
            if (Test-Path -LiteralPath "$Run\e2e-$Case") { Move-Item -LiteralPath "$Run\e2e-$Case" -Destination $failed }
            $script:CheckRetried = Test-Path -LiteralPath (Join-Path $failed 'result.json')
            Lock-Refresh $script:CheckBuildLock $held.build
            Wait-Quiet $quiet
            Lock-Refresh $script:CheckBuildLock $held.build
            try {
                & $python "$tools\e2e.py" @Stream --quiet-wait $quiet
                if ($LASTEXITCODE -eq $EXIT_GPU_HANG) { Stop-AtHang $Case $resultPath }
                if ($LASTEXITCODE) { throw "e2e.py failed with exit code $LASTEXITCODE" }
            } catch {
                if ($LASTEXITCODE -eq $EXIT_GPU_HANG) { Stop-AtHang $Case $resultPath }
                throw
            }
        }
    } finally {
        Exit-CheckLocks $held
        if (-not $script:StoppedAtGpuHang) { Write-LockLost $resultPath }
        if ($script:CheckLockLost.Count -and -not $script:StoppedAtGpuHang) { throw 'Shared lock ownership lost; stopping validation. See result.json lock_warnings.' }
    }
}
