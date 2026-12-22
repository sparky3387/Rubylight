#Requires -Version 7
<#
.SYNOPSIS
A 60-second real-client smoke test of a release from the measurement laptop.

.DESCRIPTION
Runs on the laptop (Moonlight-qt paired with the host as client "lap", whose
Extended layout streams a virtual display). For each codec it streams the
Desktop app at the owner's native settings, closes Moonlight after -Seconds,
and reads Moonlight's "Global video stats" from its log. A run passes when
Moonlight received at least -MinFps and the host processing average stayed
under -MaxHostMs. Moonlight's stats are session averages; they include the
first seconds of the session, before the probe draws. At 120 fps a 30 s run
read 114.3 to 114.5 fps in the 3.8.0 and 3.10.0 checks while the host sent
120; 60 s runs read 117.6 to 118.4, so -Seconds defaults to 60.

The host must be idle and must draw motion on the streamed display for the
whole session: motion_probe at twice the stream rate (240 Hz for 120 fps),
running at least -Seconds + 15 s from the launch. The host only sends frames
when the picture changes, so a static desktop streams at about 20 fps and a
probe that stops early or draws too slowly pulls the session average below
-MinFps. -App can name a host app that starts the probe itself.

Run it after check.ps1 installed the release on the host. Writes -Out
(JSON), uploads it to the release as REAL-CLIENT.json when -Version is given
and -NoUpload is not set, confirms REAL-CLIENT.json is listed on the remote
release via gh release view --json assets, and exits 1 if a run or upload
verification fails. If the laptop is offline, the release simply has no
REAL-CLIENT.json.

.EXAMPLE
pwsh rust/release/smoke.ps1 -Version v2.2.2
#>
param(
    [string] $Version = '',
    [string] $Server = '192.168.4.69',
    [string] $App = 'Desktop',
    [string] $Moonlight = "$env:ProgramFiles\Moonlight Game Streaming\Moonlight.exe",
    [string[]] $Codecs = @('AV1', 'HEVC'),
    [string] $Resolution = '1968x2184',
    [int] $Fps = 120,
    [int] $Bitrate = 80000,
    [int] $Seconds = 60,
    [double] $MinFps = 115,
    [double] $MaxHostMs = 5,
    [string] $Out = (Join-Path $PWD "smoke-$(if ($Version) { $Version } else { 'host' }).json"),
    [switch] $NoUpload
)
$ErrorActionPreference = 'Stop'

# Started over ssh, the script runs in session 0, which has no display: Moonlight can't open a
# decoder there (D3D9 not available, Vulkan out of device memory) and logs no stats, which
# failed the 3.11.0 smoke test. Run it again in the signed-in user's desktop session through a
# one-time Interactive scheduled task, and pass its output and exit code on.
if ((Get-Process -Id $PID).SessionId -eq 0) {
    $console = (Get-CimInstance Win32_ComputerSystem).UserName
    if (-not $console) { throw 'nobody is signed in at the console: the smoke test needs a desktop session' }
    if (($console -split '\\')[-1] -ne $env:USERNAME) {
        throw "the console session is ${console}'s: Moonlight needs $env:USERNAME's desktop"
    }
    $name = "rubylight-smoke-$PID"
    $output = Join-Path $env:TEMP "$name.log"
    $exitFile = Join-Path $env:TEMP "$name.exit"
    Remove-Item $output, $exitFile -ErrorAction SilentlyContinue
    $quote = { param($v) "'" + ([string]$v -replace "'", "''") + "'" }
    $bound = @{} + $PSBoundParameters
    $bound['Out'] = [IO.Path]::GetFullPath($Out)
    $forward = foreach ($key in $bound.Keys) {
        $value = $bound[$key]
        if ($value -is [switch]) {
            if ($value.IsPresent) { "-$key" }
        } else {
            "-$key " + $(if ($value -is [array]) { ($value | ForEach-Object { & $quote $_ }) -join ',' } else { & $quote $value })
        }
    }
    $qOut, $qExit = (& $quote $output), (& $quote $exitFile)
    $command = "`$code = 1; try { & $(& $quote $PSCommandPath) $($forward -join ' ') *> $qOut; `$code = [int]`$LASTEXITCODE } catch { `$_ | Out-String | Add-Content -LiteralPath $qOut }; Set-Content -LiteralPath $qExit `$code"
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($command))
    $action = New-ScheduledTaskAction -Execute "$env:WINDIR\System32\conhost.exe" -WorkingDirectory $PWD `
        -Argument "--headless `"$((Get-Process -Id $PID).Path)`" -NoProfile -ExecutionPolicy Bypass -EncodedCommand $encoded"
    # The console's own account name: over ssh USERDOMAIN may name no account.
    $principal = New-ScheduledTaskPrincipal -UserId $console -LogonType Interactive
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Settings $settings -Force | Out-Null
    # The laptop-host rig (tools/hw/laptop-host.ps1) streams from this laptop's own test host: the
    # two take the same lock and exclude each other. Taken atomically (the folder is created, as the
    # rig creates it, so neither runs unlocked); waits up to 30 minutes while it or the old
    # C:\tests\LAP-LOCK is held, never breaks it; only our own text is removed.
    $laptopLock = 'C:\src\butterpollo-release\LAPTOP-LOCK'
    $laptopLockText = $null
    try {
        New-Item -ItemType Directory -Force (Split-Path $laptopLock) | Out-Null
        $lockDeadline = (Get-Date).AddMinutes(30); $lockSaid = $false
        while (-not $laptopLockText) {
            $holder = $null
            if (Test-Path 'C:\tests\LAP-LOCK') {
                $holder = "C:\tests\LAP-LOCK ($(Get-Content 'C:\tests\LAP-LOCK' -Raw -ErrorAction SilentlyContinue))"
            } else {
                try {
                    $stream = [IO.File]::Open($laptopLock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
                    $text = "smoke $(Get-Date -Format s) pid=$PID"
                    $writer = [IO.StreamWriter]::new($stream)
                    $writer.Write($text)
                    $writer.Dispose()
                    $laptopLockText = $text
                    break
                } catch [IO.IOException] {
                    $holder = "$laptopLock ($(Get-Content $laptopLock -Raw -ErrorAction SilentlyContinue))"
                }
            }
            if ((Get-Date) -gt $lockDeadline) { throw "the laptop is in use: $holder is still held after 30 minutes" }
            if (-not $lockSaid) { Write-Host "waiting for the laptop: $holder"; $lockSaid = $true }
            Start-Sleep -Seconds 30
        }
        Start-ScheduledTask -TaskName $name
        Write-Host "running in $env:USERNAME's desktop session (task $name)"
        $deadline = (Get-Date).AddSeconds($Codecs.Count * ($Seconds + 120) + 120)
        while (-not (Test-Path $exitFile)) {
            if ((Get-Date) -gt $deadline) { throw "the smoke test in the desktop session did not finish; see $output" }
            Start-Sleep -Seconds 5
        }
    } finally {
        Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
        if ($laptopLockText -and (Test-Path $laptopLock) -and (Get-Content $laptopLock -Raw) -eq $laptopLockText) {
            Remove-Item $laptopLock -Force
        }
    }
    Get-Content $output
    exit [int](Get-Content $exitFile)
}

$tag = $Version
$Version = $Version -replace '^v', ''

function Wait-Idle {
    $deadline = (Get-Date).AddSeconds(60)
    while ($true) {
        try {
            $info = [xml](Invoke-WebRequest "http://${Server}:47989/serverinfo" -TimeoutSec 5 -NoProxy).Content
            if ($info.root.state -eq 'SUNSHINE_SERVER_FREE') { return $info.root.RustHostVersion }
        } catch { }
        if ((Get-Date) -gt $deadline) { throw "$Server is not reachable or not idle" }
        Start-Sleep -Seconds 2
    }
}

function Read-Stats([string] $text) {
    $at = $text.LastIndexOf('Global video stats')
    if ($at -lt 0) { return $null }
    $block = $text.Substring($at)
    # The numbers of the first line matching $pattern, or zeros when Moonlight
    # did not log it.
    function Numbers([string] $pattern, [int] $count = 1) {
        $m = [regex]::Match($block, $pattern)
        1..$count | ForEach-Object { if ($m.Success) { [double]$m.Groups[$_].Value } else { 0.0 } }
    }
    $hostMs = @(Numbers 'Host processing latency min/max/average: ([0-9.]+)/([0-9.]+)/([0-9.]+) ms' 3)
    [ordered]@{
        incoming_fps = Numbers 'Incoming frame rate from network: ([0-9.]+)'
        decoding_fps = Numbers 'Decoding frame rate: ([0-9.]+)'
        rendering_fps = Numbers 'Rendering frame rate: ([0-9.]+)'
        host_min_ms = $hostMs[0]
        host_max_ms = $hostMs[1]
        host_avg_ms = $hostMs[2]
        network_drop_pct = Numbers 'Frames dropped by your network connection: ([0-9.]+)'
        jitter_drop_pct = Numbers 'Frames dropped due to network jitter: ([0-9.]+)'
        network_ms = Numbers 'Average network latency: ([0-9.]+) ms'
        decode_ms = Numbers 'Average decoding time: ([0-9.]+)'
        render_ms = Numbers 'Average rendering time[^:]*: ([0-9.]+)'
    }
}

if (-not (Test-Path $Moonlight)) { throw "Moonlight-qt is not installed at $Moonlight" }
$gpu = (Get-CimInstance Win32_VideoController | Select-Object -First 1)
$runs = foreach ($codec in $Codecs) {
    $hostVersion = Wait-Idle
    if ($Version -and $hostVersion -ne $Version) { throw "$Server runs $hostVersion, not $Version" }
    Write-Host "[$codec] streaming $Resolution@$Fps HDR for $Seconds s" -ForegroundColor Cyan
    $started = Get-Date
    $arguments = 'stream', $Server, $App, '--resolution', $Resolution, '--fps', $Fps, '--bitrate', $Bitrate,
        '--video-codec', $codec, '--hdr', '--display-mode', 'windowed', '--no-vsync', '--no-frame-pacing',
        '--audio-on-host', '--quit-after'
    $process = Start-Process $Moonlight -ArgumentList $arguments -PassThru
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $early = $process.WaitForExit($Seconds * 1000)
    $clock.Stop()
    $failures = @()
    if ($early) {
        $failures += "Moonlight exited before $Seconds seconds (exit $($process.ExitCode))"
    } else {
        # Only a normal window close produces trustworthy session averages.
        try { $closed = $process.CloseMainWindow() }
        catch [System.InvalidOperationException] { $closed = $false }
        if (-not $closed) { $failures += 'Moonlight did not accept the window close' }
        if (-not $process.WaitForExit(30000)) {
            $process.Kill()
            $process.WaitForExit()
            $failures += 'Moonlight required forced termination'
        } elseif ($process.ExitCode -ne 0) {
            $failures += "Moonlight exited with code $($process.ExitCode)"
        }
    }
    $log = Get-ChildItem $env:TEMP -Filter 'Moonlight-*.log' | Where-Object LastWriteTime -GE $started |
        Sort-Object LastWriteTime | Select-Object -Last 1
    $stats = if (-not $failures.Count -and $log) { Read-Stats (Get-Content $log.FullName -Raw) }
    if (-not $failures.Count -and -not $stats) { $failures += 'no Moonlight video stats' }
    if ($stats) {
        if ($stats.incoming_fps -lt $MinFps) {
            $failures += "incoming $($stats.incoming_fps) fps < $MinFps"
            # The host only sends frames when the picture changes.
            if ($stats.incoming_fps -lt $Fps * .75) { $failures += "too few frames for a moving picture: was motion_probe drawing on the streamed display at $($Fps * 2) Hz for the whole $Seconds s?" }
        }
        if ($stats.host_avg_ms -ge $MaxHostMs -or $stats.host_avg_ms -le 0) { $failures += "host processing average $($stats.host_avg_ms) ms, limit $MaxHostMs" }
    }
    $run = [ordered]@{ codec = $codec; mode = "${Resolution}x$Fps"; hdr = $true; bitrate_kbps = $Bitrate
        seconds = $clock.Elapsed.TotalSeconds; requested_seconds = $Seconds
        host_version = $hostVersion; stats = $stats; log = $log.FullName; passed = $failures.Count -eq 0; failures = $failures }
    Write-Host ("[$codec] " + $(if ($run.passed) { "passed: $($stats.incoming_fps) fps, host $($stats.host_avg_ms) ms avg ($($stats.host_max_ms) max)" } else { 'FAILED: ' + ($failures -join '; ') }))
    $run
}
$result = [ordered]@{
    client = "$env:COMPUTERNAME, $($gpu.Name), driver $($gpu.DriverVersion), $((Get-Item $Moonlight).VersionInfo.ProductVersion)"
    server = $Server
    criteria = "incoming fps >= $MinFps and host processing average < $MaxHostMs ms (Moonlight session averages)"
    at_utc = (Get-Date).ToUniversalTime().ToString('o')
    runs = @($runs)
    passed = -not ($runs | Where-Object { -not $_.passed })
}
$result | ConvertTo-Json -Depth 5 | Set-Content $Out -Encoding utf8
$uploadFailed = $false
if ($Version -and -not $NoUpload) {
    if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
        Write-Error "gh CLI is required to upload REAL-CLIENT.json for $tag (pass -NoUpload to skip)" -ErrorAction Continue
        $uploadFailed = $true
    } else {
        $upload = Join-Path ([IO.Path]::GetTempPath()) 'REAL-CLIENT.json'
        Copy-Item $Out $upload -Force
        & gh release upload $tag -R RamazanKara/Rubylight --clobber $upload
        if ($LASTEXITCODE -ne 0) {
            Write-Error "gh release upload failed for $tag (exit $LASTEXITCODE)" -ErrorAction Continue
            $uploadFailed = $true
        } else {
            $assetsRaw = & gh release view $tag -R RamazanKara/Rubylight --json assets
            if ($LASTEXITCODE -ne 0) {
                Write-Error "gh release view failed while verifying REAL-CLIENT.json for $tag (exit $LASTEXITCODE)" -ErrorAction Continue
                $uploadFailed = $true
            } else {
                try {
                    $assetsJson = $assetsRaw | ConvertFrom-Json
                    $listed = @($assetsJson.assets | Where-Object { $_.name -eq 'REAL-CLIENT.json' })
                    if ($listed.Count -eq 0) {
                        Write-Error "REAL-CLIENT.json is missing from remote release assets for $tag" -ErrorAction Continue
                        $uploadFailed = $true
                    }
                } catch {
                    Write-Error "failed to parse gh release view assets JSON for ${tag}: $_" -ErrorAction Continue
                    $uploadFailed = $true
                }
            }
        }
    }
}
Write-Host "smoke test $(if ($result.passed) { 'passed' } else { 'FAILED' }): $Out"
if (-not $result.passed -or $uploadFailed) { exit 1 }
