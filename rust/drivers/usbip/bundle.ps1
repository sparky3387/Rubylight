# Package only: this never launches the USB/IP installer or changes drivers.
param([Parameter(Mandatory)][string]$Cache, [Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'package.ps1')
New-Item -ItemType Directory -Path $Cache, $Destination -Force | Out-Null
$installer = Join-Path $Cache $UsbIpInstallerName
if (!(Test-Path -LiteralPath $installer)) {
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    }
    $tmp = "$installer.$PID.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        Invoke-WebRequest -Uri $UsbIpInstallerUrl -OutFile $tmp -TimeoutSec 180 -UseBasicParsing
        Assert-UsbIpInstaller $tmp
        Move-Item -LiteralPath $tmp -Destination $installer -Force
    } catch {
        if (Test-Path -LiteralPath $tmp) {
            Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        }
        throw
    }
}
Assert-UsbIpInstaller $installer
Copy-Item -LiteralPath $installer -Destination $Destination -Force
foreach ($name in @('install.ps1', 'package.ps1', 'actions.ps1', 'LICENSE.txt')) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination $Destination -Force
}
Write-Output "Bundled usbip-win2 $UsbIpVersion for Steam Deck and DualSense USB audio and haptics."
