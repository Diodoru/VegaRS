<#
.SYNOPSIS
  Install, update and remove for real what package.ps1 has packed.

.DESCRIPTION
  Under another name: the VegaRS of this computer is left alone.
#>
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
. (Join-Path $PSScriptRoot 'inno-setup.ps1')

$version = [regex]::Match((Get-Content (Join-Path $root 'Cargo.toml') -Raw), '(?m)^version = "(.+)"').Groups[1].Value
$source = Join-Path $root "dist/VegaRS-v$version-win64"
if (-not (Test-Path $source)) { throw "there is no ${source}: run package.ps1 first" }

$identity = 'VegaRSEssai'
$folder = Join-Path ([IO.Path]::GetTempPath()) "vegars-installeur-$([guid]::NewGuid())"
$app = Join-Path $env:LOCALAPPDATA "Programs/$identity"
$program = Join-Path $app 'vegars.exe'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$identity.lnk"
$desktop = Join-Path ([Environment]::GetFolderPath('Desktop')) "$identity.lnk"
$uninstall = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\${identity}_is1"
$classes = 'HKCU:\Software\Classes'

function Confirm-That([string]$What, [bool]$IsTrue) {
    if (-not $IsTrue) { throw "Not true: $What" }
    Write-Host "  $What"
}
function Invoke-Setup([string]$Path) {
    $arguments = '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/TASKS=desktopicon'
    (Start-Process $Path -Wait -PassThru -ArgumentList $arguments).ExitCode
}
function Uninstall { Invoke-Setup (Get-ItemProperty $uninstall).UninstallString.Trim('"') }
function Test-Same([string]$One, [string]$Other) { (Get-FileHash $One).Hash -eq (Get-FileHash $Other).Hash }
function Test-Installed {
    $wanted = (Get-ChildItem $source -File).Name
    $found = (Get-ChildItem $app -File | Where-Object Name -notlike 'unins*').Name
    -not (Compare-Object $wanted $found) -and
        -not ($wanted | Where-Object { -not (Test-Same (Join-Path $source $_) (Join-Path $app $_)) })
}

New-Item $folder -ItemType Directory | Out-Null
$refused = 7 # it said why, and began nothing; a copy that fails gives another code
try {
    & (Get-InnoSetup) /Qp "/DName=$identity" "/DVersion=$version" "/DSource=$source" "/O$folder" (Join-Path $root 'installer/VegaRS.iss')
    if ($LASTEXITCODE -ne 0) { throw 'the installer could not be made' }
    $installer = (Get-Item (Join-Path $folder '*.exe')).FullName

    Write-Host '== First installation'
    Confirm-That 'it succeeds' ((Invoke-Setup $installer) -eq 0)
    Confirm-That 'every file is there, and nothing else' (Test-Installed)
    Confirm-That 'it is in the start menu and on the desktop' ((Test-Path $shortcut) -and (Test-Path $desktop))
    Confirm-That "Windows lists version $version" ((Get-ItemProperty $uninstall).DisplayVersion -eq $version)
    Confirm-That 'the executable tells it too' ((Get-Item $program).VersionInfo.ProductVersion -eq $version)
    $kind = (Get-ItemProperty "$classes\.$identity").'(default)'
    $command = (Get-ItemProperty "$classes\$kind\shell\open\command").'(default)'
    Confirm-That 'a double-click on a project opens it' ($command -eq "`"$(Join-Path (Resolve-Path $app) 'vegars.exe')`" `"%1`"")

    Write-Host '== Update'
    Set-Content $program 'an older version'
    Set-Content (Join-Path $app 'avcodec-1.dll') 'an older FFmpeg'
    Confirm-That 'it succeeds' ((Invoke-Setup $installer) -eq 0)
    Confirm-That 'the older files are gone' (Test-Installed)

    Write-Host '== Over a newer version'
    # Any program with a greater version will do.
    $newer = Join-Path $env:SystemRoot 'System32/notepad.exe'
    Copy-Item $newer $program -Force
    Confirm-That 'silently, it refuses' ((Invoke-Setup $installer) -eq $refused)
    Confirm-That 'the newer one is kept' (Test-Same $program $newer)

    Write-Host '== While it runs'
    Set-Content $program 'an older version'
    # Windows locks the file of a running program in the same way.
    $running = [IO.File]::Open($program, 'Open', 'Read', 'Read')
    try {
        Confirm-That 'the installation refuses' ((Invoke-Setup $installer) -eq $refused)
        Confirm-That 'the removal refuses' ((Uninstall) -ne 0)
        Confirm-That 'nothing is removed' ((Test-Path $program) -and (Test-Path $shortcut))
    } finally {
        $running.Dispose()
    }

    Write-Host '== Removal'
    Confirm-That 'it succeeds' ((Uninstall) -eq 0)
    # The program that removes also removes itself, a moment later.
    for ($i = 0; $i -lt 40 -and (Test-Path $app); $i++) { Start-Sleep -Milliseconds 250 }
    $left = $app, $shortcut, $desktop, $uninstall, "$classes\.$identity", "$classes\$identity.Project" | Where-Object { Test-Path $_ }
    Confirm-That "nothing is left $left" (-not $left)
} finally {
    if (Test-Path $uninstall) { [void](Uninstall) }
    Remove-Item $folder -Recurse
}
Write-Host 'The installer works.'
