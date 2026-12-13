param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$Portable,
    [string]$PreviousInstaller
)

$ErrorActionPreference = 'Stop'
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$portablePath = (Resolve-Path -LiteralPath $Portable).Path
$previousPath = if ($PreviousInstaller) { (Resolve-Path -LiteralPath $PreviousInstaller).Path }
$registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$profile = Join-Path $env:APPDATA 'MARS'
$existing = Get-ItemProperty -LiteralPath $registry -Name MARS -ErrorAction SilentlyContinue
if ($existing -or (Test-Path -LiteralPath $profile)) {
    throw 'Run the installer tests in a disposable Windows user profile without an existing MARS configuration.'
}

$scratch = Join-Path ([IO.Path]::GetTempPath()) ('mars-installer-' + [guid]::NewGuid().ToString('N'))
$install = Join-Path $scratch 'install'
New-Item -ItemType Directory -Path $scratch, $profile -Force | Out-Null
$settings = Join-Path $profile 'settings.txt'
$marker = 'island_position=right'
Set-Content -LiteralPath $settings -Value $marker

function Run-Installer([string]$Path, [string]$LogName, [string[]]$Arguments) {
    $log = Join-Path $scratch $LogName
    $process = Start-Process -FilePath $Path -ArgumentList ($Arguments + ('/LOG="{0}"' -f $log)) `
        -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log -Tail 55 | Write-Host }
        throw "$LogName exited with code $($process.ExitCode)."
    }
}

function Check-Settings {
    if ((Get-Content -LiteralPath $settings -Raw).Trim() -ne $marker) {
        throw 'The installer changed the saved settings.'
    }
}

$quiet = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
$setup = $quiet + @('/SP-', ('/DIR="{0}"' -f $install), '/TASKS=startup')
$app = Join-Path $install 'mars.exe'
if ($previousPath) {
    Run-Installer $previousPath 'previous-install.log' $setup
    if (-not (Test-Path -LiteralPath $app -PathType Leaf)) { throw 'The earlier installer did not create mars.exe.' }
    if ((Get-Item -LiteralPath $app).VersionInfo.ProductVersion.Trim() -eq (Get-Item -LiteralPath $portablePath).VersionInfo.ProductVersion.Trim()) {
        throw 'The upgrade fixture has the same version as the candidate.'
    }
    Check-Settings
}

Run-Installer $installerPath 'candidate-install.log' $setup
Check-Settings
if ((Get-FileHash -LiteralPath $app).Hash -ne (Get-FileHash -LiteralPath $portablePath).Hash) {
    throw 'The installed executable differs from the release executable.'
}
foreach ($name in 'LICENSE', 'NOTICE') {
    if (-not (Test-Path -LiteralPath (Join-Path $install $name) -PathType Leaf)) { throw "Missing installed file $name." }
}
$startup = (Get-ItemProperty -LiteralPath $registry -Name MARS).MARS
if ($startup -ne ('"{0}" --startup' -f $app)) { throw "Unexpected startup command: $startup" }
$installedBytes = (Get-ChildItem -LiteralPath $install -File -Recurse | Measure-Object -Property Length -Sum).Sum
Write-Host "Installed footprint: $installedBytes bytes"

$uninstaller = Get-ChildItem -LiteralPath $install -File -Filter 'unins*.exe' | Select-Object -First 1
if (-not $uninstaller) { throw 'The installation is missing an uninstaller.' }
Run-Installer $uninstaller.FullName 'uninstall.log' $quiet
Check-Settings
if (Test-Path -LiteralPath $app) { throw 'Uninstall left mars.exe behind.' }
if (Get-ItemProperty -LiteralPath $registry -Name MARS -ErrorAction SilentlyContinue) {
    throw 'Uninstall did not remove the startup entry for the installed executable.'
}
Remove-Item -LiteralPath $settings
$mode = if ($previousPath) { 'Upgrade' } else { 'Clean install' }
if (-not (Get-ChildItem -LiteralPath $profile -Force)) { [IO.Directory]::Delete($profile) }
if ($env:GITHUB_STEP_SUMMARY) { "$mode and uninstall passed. Installed footprint: **$installedBytes bytes**. User settings were preserved." | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY }
Write-Host 'Installer, startup registration, and uninstall checks passed.'
