# Run in a limited interactive session on an idle, dedicated test machine.
# Use the same subcommand on both ends. The console emits child_ready for
# the existing limited child launcher. Neither end accepts input payloads.
# For a confirmed idle console with device jitter, the trusted hub runner
# supplies "<Unix seconds> <lab play status output>" immediately before launch.
# Only the input worker can opt in to observing unchanged clipboard settings.
# Marker trials still require history and roaming off and both boards empty.
[CmdletBinding(DefaultParameterSetName='Console')]
param(
    [Parameter(Mandatory, Position=0)]
    [ValidateSet('interactive-input','clipboard-markers')][string]$Trial,
    [Parameter(Mandatory)][string]$Probe,
    [Parameter(ParameterSetName='Console')][switch]$OperatorConfirmedIdle,
    [Parameter(ParameterSetName='Console')][string]$HubPlayCheck,
    [Parameter(ParameterSetName='Worker')][switch]$PreserveClipboardSettings,
    [Parameter(Mandatory, ParameterSetName='Worker')][uint32]$ParentProcess,
    [Parameter(Mandatory, ParameterSetName='Worker')][guid]$LinkId
)
$ErrorActionPreference = 'Stop'
if ($env:RUBYLIGHT_WORKSTATION_TRIAL -or $env:RUBYLIGHT_WORKSTATION_IDLE -or
    $env:RUBYLIGHT_WORKSTATION_INPUT_SETTINGS) { throw 'Existing workstation trial' }
if ($PreserveClipboardSettings -and $Trial -ne 'interactive-input') { throw 'Input trial options only' }
try {
    $env:RUBYLIGHT_WORKSTATION_TRIAL = $Trial
    if ($PSCmdlet.ParameterSetName -eq 'Worker') {
        if ($PreserveClipboardSettings) { $env:RUBYLIGHT_WORKSTATION_INPUT_SETTINGS = 'preserve' }
        & $Probe worker --link $ParentProcess $LinkId.ToString('D')
    } else {
        if ($OperatorConfirmedIdle) {
            if ($HubPlayCheck -cnotmatch '^([0-9]{10}) play-mode: OFF \(off\)$') {
                throw 'Missing hub confirmation of play mode off'
            }
            $checked = [long]$Matches[1]
            $age = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $checked
            if ($age -lt 0 -or $age -gt 45) { throw 'Stale play mode check' }
            [xml]$server = (Invoke-WebRequest -UseBasicParsing -TimeoutSec 3 -MaximumRedirection 0 -Uri 'http://127.0.0.1:47989/serverinfo').Content
            if ($server.root.state -cne 'SUNSHINE_SERVER_FREE' -or
                $server.root.RustHostSessionCount -cne '0' -or
                $server.root.RustHostPendingSessionCount -cne '0' -or
                $server.root.RustHostApplicationActive -cne '0') { throw 'Cannot confirm idle host' }
            # The probe also checks this console's quser idle time at both
            # preflight and trial preparation. No cached idle decision.
            $env:RUBYLIGHT_WORKSTATION_IDLE = "$checked"
        } elseif ($HubPlayCheck) { throw 'Operator confirmation missing' }
        & $Probe observe --automatic --link
    }
    if ($LASTEXITCODE) { throw "Workstation trial stopped ($LASTEXITCODE)" }
} finally {
    Remove-Item Env:\RUBYLIGHT_WORKSTATION_TRIAL -ErrorAction SilentlyContinue
    Remove-Item Env:\RUBYLIGHT_WORKSTATION_IDLE -ErrorAction SilentlyContinue
    Remove-Item Env:\RUBYLIGHT_WORKSTATION_INPUT_SETTINGS -ErrorAction SilentlyContinue
}
