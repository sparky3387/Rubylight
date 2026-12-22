param([int] $HostId, [switch] $ProcessesOnly, [switch] $GpuAdapters)
$ErrorActionPreference = 'Stop'
$process = Get-Process -Id $HostId
$processes = @(Get-CimInstance Win32_Process | Where-Object {
    $_.Name -match 'butterpollo|moonlight|gpu_load|cargo|rustc|_probe' -or
    ($_.Name -match 'python' -and $_.CommandLine -match 'e2e|soak|measure|gpu')
} | Select-Object ProcessId, ParentProcessId, Name, CommandLine)
if ($ProcessesOnly) {
    @{ utc = [DateTime]::UtcNow.ToString('o'); processes = $processes } | ConvertTo-Json -Depth 4 -Compress
    return
}
$gpu = $null
$gpuError = $null
$fields = @('DedicatedUsage', 'SharedUsage', 'TotalCommitted')
# Only settled churn snapshots need instance names for the in-memory join.
if ($GpuAdapters) { $fields += 'Name' }
try {
    $gpu = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory |
        Where-Object Name -Match "^pid_${HostId}_" |
        Select-Object -Property $fields)
} catch { $gpuError = 'process counters unavailable' }
$memory = @{ gpu_memory = $gpu; gpu_memory_error = $gpuError }
if ($GpuAdapters) {
    # Keep the two CIM reads adjacent. They are separate observations.
    $memory.gpu_adapter_memory = $null
    $memory.gpu_adapter_error = $null
    try {
        $memory.gpu_adapter_memory = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUAdapterMemory |
            Select-Object -Property $fields)
    } catch { $memory.gpu_adapter_error = 'adapter counters unavailable' }
}
$devices = @(Get-CimInstance Win32_PnPEntity |
    Where-Object { $_.Present -and ($_.PNPClass -eq 'Monitor' -or $_.Name -match 'Xbox|Virtual.*Gamepad|VHF|DualSense|DualShock') } |
    Select-Object Name, PNPClass, DeviceID)
$inventory = @{
    utc = [DateTime]::UtcNow.ToString('o')
    pid = $HostId
    working_set = $process.WorkingSet64
    handles = $process.HandleCount
    threads = $process.Threads.Count
    devices = $devices
    processes = $processes
}
($inventory + $memory) | ConvertTo-Json -Depth 5 -Compress
