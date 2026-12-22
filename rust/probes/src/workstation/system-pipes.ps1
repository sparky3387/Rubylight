# Run from the repository root in an elevated console. Only an administrator
# may supply the trusted local build. The limited peer needs read/execute only.
[CmdletBinding(DefaultParameterSetName='Build')]
param(
    [Parameter(Mandatory, ParameterSetName='Staged')][string]$TestBinary,
    [Parameter(Mandatory, ParameterSetName='Staged')][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$Sha256
)
$ErrorActionPreference = 'Stop'
if (-not [Security.Principal.WindowsPrincipal]::new(
    [Security.Principal.WindowsIdentity]::GetCurrent()
).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'An elevated test console is required'
}
$test = 'ipc::workstation::pipe_tests::isolated_system_channels'
if ($PSCmdlet.ParameterSetName -eq 'Build') {
    $lines = python tools/dev.py cargo --incremental -- test -p butterpollo-win-io --lib --locked --offline --no-run --message-format=json-render-diagnostics
    if ($LASTEXITCODE) { throw 'I/O test build failed' }
    $bins = @($lines | Where-Object { $_ -like '{*"executable":"*butterpollo_win_io-*.exe"*' } |
        ForEach-Object { ($_ | ConvertFrom-Json).executable })
    if ($bins.Count -ne 1) { throw 'Expected one I/O test binary' }
    $TestBinary = $bins[0]
    $Sha256 = (Get-FileHash -LiteralPath $TestBinary).Hash
}
$name = 'Rubylight-PipeTest-' + [guid]::NewGuid().ToString('N')
$dir = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) $name
$exe = Join-Path $dir 'io-test.exe'
$registered = $false
$null = New-Item -ItemType Directory -Path $dir
try {
    $acl = Get-Acl -LiteralPath $dir
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in 'S-1-5-18','S-1-5-32-544','S-1-5-32-545') {
        $rights = if ($sid -eq 'S-1-5-32-545') { 'ReadAndExecute' } else { 'FullControl' }
        $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new(
            [Security.Principal.SecurityIdentifier]::new($sid), $rights,
            'ContainerInherit,ObjectInherit','None','Allow'))
    }
    Set-Acl -LiteralPath $dir -AclObject $acl
    [IO.File]::Copy($TestBinary, $exe, $false)
    if ((Get-FileHash -LiteralPath $exe).Hash -ne $Sha256) { throw 'Staged copy mismatch' }
    $list = & $exe --ignored --list --exact $test
    if ($LASTEXITCODE -or $list -notcontains "${test}: test") { throw 'Missing pipe test' }
    $action = New-ScheduledTaskAction -Execute $exe -WorkingDirectory $dir -Argument "--ignored --exact $test --test-threads=1"
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Seconds 60) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskName $name -User 'SYSTEM' -Action $action -Settings $settings | Out-Null
    $registered = $true
    $previous = (Get-ScheduledTaskInfo -TaskName $name).LastRunTime
    Start-ScheduledTask -TaskName $name
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        Start-Sleep -Milliseconds 250
        if ($timer.Elapsed.TotalSeconds -gt 65) { throw 'SYSTEM fixture timed out' }
        $done = (Get-ScheduledTask -TaskName $name).State -eq 'Ready'
        $info = Get-ScheduledTaskInfo -TaskName $name
    } until ($done -and $info.LastRunTime -gt $previous)
    if ($info.LastTaskResult -ne 0) {
        Get-ChildItem -LiteralPath $dir -Filter '*.log' | Get-Content
        throw "SYSTEM fixture failed ($($info.LastTaskResult))"
    }
} finally {
    if ($registered) {
        if ((Get-ScheduledTask -TaskName $name).State -eq 'Running') {
            Stop-ScheduledTask -TaskName $name
        }
        Unregister-ScheduledTask -TaskName $name -Confirm:$false
        if (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue) { throw 'Test task survived' }
    }
    if (Get-Process io-test -ErrorAction SilentlyContinue | Where-Object Path -eq $exe) {
        throw 'Test process survived'
    }
    Remove-Item -LiteralPath $dir -Recurse -Force
}
"PASS SYSTEM Owner/Confirmation/Media DACLs, limited clients, PID/session/owner refusals, crash and timeout cleanup. No test tasks or processes remain. SHA256=$Sha256"
