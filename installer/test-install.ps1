$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class GuacInstallerNative {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern IntPtr FindWindow(IntPtr className, string title);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
}
'@
function Test-InstalledManager {
    $tray = Start-Process -FilePath "$dest/guac-bridge.exe" -ArgumentList 'tray' -PassThru
    try {
        $deadline = (Get-Date).AddSeconds(30)
        do {
            $title = 'Guac Bridge ' + [char]0x2014 + ' running bridges'
            $window = [GuacInstallerNative]::FindWindow([IntPtr]::Zero, $title)
            if ($window -ne [IntPtr]::Zero) { break }
            if ($tray.HasExited) { throw 'Installed tray exited before the manager opened' }
            Start-Sleep -Milliseconds 100
        } while ((Get-Date) -lt $deadline)
        if ($window -eq [IntPtr]::Zero) {
            Get-Process guac* -ErrorAction SilentlyContinue |
                Select-Object Id, ProcessName, MainWindowTitle, Path | Format-List
            throw 'Installed manager did not open'
        }
        [uint32]$managerProcess = 0
        [void][GuacInstallerNative]::GetWindowThreadProcessId($window, [ref]$managerProcess)
        $manager = Get-Process -Id $managerProcess
        if ($manager.Path -ne (Join-Path $dest 'guac-bridge-ui.exe')) {
            throw 'The installed tray launched a different manager'
        }
        if ($manager.Modules.ModuleName -contains 'Microsoft.UI.Xaml.dll') {
            throw 'GPUI unexpectedly loaded WinUI'
        }
    } finally {
        & "$dest/guac-bridge.exe" prepare-update
        if ($LASTEXITCODE -ne 0 -or !$tray.WaitForExit(20000)) { throw 'Cannot close installed manager and tray' }
        Get-ChildItem "$env:LOCALAPPDATA/guac-bridge" -Recurse -Filter manager.log -ErrorAction SilentlyContinue |
            ForEach-Object { Write-Host "Manager log: $($_.FullName)"; Get-Content $_.FullName }
        Get-WinEvent -FilterHashtable @{LogName='Application'; StartTime=(Get-Date).AddMinutes(-3)} -ErrorAction SilentlyContinue |
            Where-Object { $_.ProviderName -in 'Application Error', 'Windows Error Reporting', 'SideBySide' } |
            Select-Object TimeCreated, Id, ProviderName, Message | Format-List
    }
}

$installer = (Get-ChildItem dist/*-setup.exe | Select-Object -First 1).FullName
$expectedVersion = ((Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches.Groups[1].Value)
$versionInfo = (Get-Item $installer).VersionInfo
if ($versionInfo.ProductVersion.Trim([char[]]@(0, 32)) -ne $expectedVersion) { throw "Incorrect installer ProductVersion: $($versionInfo.ProductVersion)" }
$expectedNumericVersion = $expectedVersion.Split('-')[0]
if ((@($versionInfo.FileMajorPart, $versionInfo.FileMinorPart, $versionInfo.FileBuildPart, $versionInfo.FilePrivatePart) -join '.') -ne "$expectedNumericVersion.0") { throw "Incorrect installer FileVersion: $($versionInfo.FileVersion)" }
$dest = Join-Path $env:RUNNER_TEMP 'guac-installer-test'
function Run-Setup($tasks) {
    $process = Start-Process -FilePath $installer -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/DIR=`"$dest`"", $tasks) -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "Installer exit: $($process.ExitCode)" }
    & "$dest/guac-bridge.exe" --version
    if ($LASTEXITCODE -ne 0) { throw 'Installed executable failed' }
}
function Uninstall {
    $process = Start-Process -FilePath "$dest/unins000.exe" -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "Uninstaller exit: $($process.ExitCode)" }
    if ((Test-Path "$dest/guac-bridge.exe") -or (Test-Path "$dest/guac-bridge-ui.exe")) {
        throw 'Uninstall left a client executable behind'
    }
}
Run-Setup '/TASKS=addtopath'
foreach ($file in @('LICENSE', 'THIRD-PARTY-NOTICES.txt', 'guac-bridge-ui.exe')) {
    if (!(Test-Path (Join-Path $dest $file))) { throw "Installer omitted $file" }
}
$licenseText = & "$dest/guac-bridge.exe" licenses
if ($LASTEXITCODE -ne 0 -or !($licenseText -match 'gpui_platform')) { throw 'Installed license command omitted GPUI notices' }
if (Test-Path "$dest/Microsoft.WindowsAppRuntime.dll") { throw 'Installer bundled the obsolete XAML runtime' }
Test-InstalledManager
if (-not ([Environment]::GetEnvironmentVariable('Path','User').Split(';') -contains $dest)) { throw 'PATH option did not add the install directory' }
# An update must release the installed executable held by the tray automatically.
$tray = Start-Process -FilePath "$dest/guac-bridge.exe" -ArgumentList 'ui' -PassThru
$deadline = (Get-Date).AddSeconds(30)
do {
    $title = 'Guac Bridge ' + [char]0x2014 + ' running bridges'
    $window = [GuacInstallerNative]::FindWindow([IntPtr]::Zero, $title)
    if ($window -ne [IntPtr]::Zero) { break }
    Start-Sleep -Milliseconds 100
} while ((Get-Date) -lt $deadline)
if ($window -eq [IntPtr]::Zero) { throw 'Manager did not open for installer update test' }
if ($tray.HasExited) { throw 'Tray failed to start for update test' }
# Updating the current installation must release the running UI and tray.
Run-Setup '/TASKS=addtopath'
if (-not $tray.WaitForExit(15000)) { throw 'Installer did not stop the old tray before replacing binaries' }
Uninstall
if ([Environment]::GetEnvironmentVariable('Path','User').Split(';') -contains $dest) { throw 'Uninstall did not remove the PATH entry it added' }
Run-Setup '/MERGETASKS=!addtopath'
if ([Environment]::GetEnvironmentVariable('Path','User').Split(';') -contains $dest) { throw 'Installer added PATH despite disabled task' }
Uninstall
