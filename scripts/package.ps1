<#
.SYNOPSIS
  Build VegaRS and pack it with what it needs to run on any Windows 10 or 11.

.DESCRIPTION
  Writes the installer, dist/VegaRS-v<version>-installeur.exe, and the same
  files as an archive, dist/VegaRS-v<version>-win64.zip, each with its SHA-256
  next to it. They hold the application, the FFmpeg libraries it uses, and the
  licences of everything in them. FFMPEG_DIR must be the folder of an FFmpeg
  shared build.
  The symbols go to another archive, dist/VegaRS-v<version>-win64-symbols.zip:
  with vegars.pdb next to vegars.exe, crash reports name functions and lines.

.PARAMETER Tag
  The Git tag being released, if any: it must match the version in Cargo.toml.
#>
[CmdletBinding()]
param([string]$Tag = '')

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = Split-Path $PSScriptRoot -Parent
Set-Location $root
. (Join-Path $PSScriptRoot 'inno-setup.ps1')

function Invoke-Tool {
    # Run a program, and stop if it fails.
    $program, $arguments = $args
    $output = & $program @arguments
    if ($LASTEXITCODE -ne 0) { throw "$program $arguments failed ($LASTEXITCODE)" }
    $output
}

if (-not $env:FFMPEG_DIR) { throw 'FFMPEG_DIR is not set' }
$target = 'x86_64-pc-windows-msvc'
$metadata = Invoke-Tool cargo metadata --format-version 1 --locked --filter-platform $target | ConvertFrom-Json
$version = ($metadata.packages | Where-Object name -eq 'vegars').version
if ($Tag -and $Tag -ne "v$version") {
    throw "the tag is $Tag but Cargo.toml says ${version}: change one of them"
}

Invoke-Tool cargo build --release --locked -p vegars | Out-Null

$name = "VegaRS-v$version-win64"
$folder = Join-Path $root "dist/$name"
$archive = "$folder.zip"
if (Test-Path $folder) { Remove-Item $folder -Recurse }
New-Item $folder -ItemType Directory | Out-Null
Copy-Item (Join-Path $metadata.target_directory 'release/vegars.exe') $folder
Copy-Item LICENSE (Join-Path $folder 'LICENSE.txt')
Copy-Item README.md $folder
foreach ($library in 'avcodec', 'avformat', 'avutil', 'swresample', 'swscale') {
    Copy-Item (Join-Path $env:FFMPEG_DIR "bin/$library-*.dll") $folder
}

# --- Licences -----------------------------------------------------------------

$notices = [System.Text.StringBuilder]::new()
$line = '=' * 78
$ffmpeg = Invoke-Tool (Join-Path $env:FFMPEG_DIR 'bin/ffmpeg.exe') -hide_banner -version
$build = $ffmpeg[0] -replace '^ffmpeg version (\S+).*$', '$1'
$commit = if ($build -match '-g([0-9a-f]+)') { $Matches[1] } else { $build }
$source = if ($env:GITHUB_REPOSITORY) { "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/tree/v$version" } else { "the Git tag v$version" }
[void]$notices.AppendLine(@"
VegaRS $version is free software under the GNU General Public License, version 3
(see LICENSE.txt). Its source code: $source

$line
FFmpeg $build
$line
The files av*.dll and sw*.dll are FFmpeg libraries, built with x264, x265 and
others under the GNU General Public License, version 3 (see LICENSE.txt).

Source code:    https://github.com/FFmpeg/FFmpeg/tree/$commit
Build scripts, with the sources of the other libraries:
                https://github.com/FFmpeg-Builds/FFmpeg-Builds
Binary build:   $(if ($env:FFMPEG_URL) { $env:FFMPEG_URL } else { 'local build' })
$($ffmpeg | Where-Object { $_ -like 'configuration:*' })
"@)

# The crates that end up in the executable.
$used = Invoke-Tool cargo tree --locked -p vegars -e normal --target $target --prefix none --format '{p}' |
    ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
$missing = @()
foreach ($package in $metadata.packages | Where-Object source | Sort-Object name, version) {
    if ("$($package.name) v$($package.version)" -notin $used) { continue }
    [void]$notices.AppendLine("$line`n$($package.name) $($package.version) - $($package.license) - $($package.repository)`n$line")
    $sources = Split-Path $package.manifest_path -Parent
    $texts = Get-ChildItem $sources -Recurse -Depth 2 -File |
        Where-Object {
            # Fonts have theirs beside them, under their own name.
            ($_.Name -match '^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)' -and $_.Extension -notin '.rs', '.py') -or
            ($_.Directory.Name -eq 'fonts' -and $_.Extension -eq '.txt')
        }
    if (-not $texts) {
        $missing += $package.name
        [void]$notices.AppendLine('This package comes without the text of its licence: see https://spdx.org/licenses/')
    }
    foreach ($text in $texts) {
        [void]$notices.AppendLine((Get-Content $text.FullName -Raw))
    }
}
[System.IO.File]::WriteAllText((Join-Path $folder 'THIRD-PARTY-NOTICES.txt'), $notices.ToString())
if ($missing) { Write-Host "Crates without a licence text, named with their licence only: $($missing -join ', ')" }

# --- Check and pack -------------------------------------------------------------

# With nothing but Windows on the PATH, as on the computer of a user.
$path, $env:PATH = $env:PATH, "$env:SystemRoot\System32"
try {
    $check = Start-Process (Join-Path $folder 'vegars.exe') '--version' -Wait -PassThru -RedirectStandardOutput (Join-Path $folder 'version.txt')
    $said = Get-Content (Join-Path $folder 'version.txt')
    Remove-Item (Join-Path $folder 'version.txt')
} finally {
    $env:PATH = $path
}
if ($check.ExitCode -ne 0 -or $said -ne "VegaRS $version") {
    throw "the packed application does not start (code $($check.ExitCode), said '$said')"
}

if (Test-Path $archive) { Remove-Item $archive }
Compress-Archive (Join-Path $folder '*') $archive
$installer = Join-Path $root "dist/VegaRS-v$version-installeur.exe"
if (Test-Path $installer) { Remove-Item $installer }
Invoke-Tool (Get-InnoSetup) /Qp "/DVersion=$version" "/DSource=$folder" "/O$(Join-Path $root dist)" installer/VegaRS.iss | Out-Null
foreach ($file in Get-Item $installer, $archive) {
    $hash = (Get-FileHash $file -Algorithm SHA256).Hash.ToLower()
    # A Unix line ending: sha256sum refuses the other one.
    "$hash  $($file.Name)`n" | Out-File "$file.sha256" -Encoding ascii -NoNewline
    Write-Host ("{0}: {1:N0} MB, SHA-256 {2}" -f $file.Name, ($file.Length / 1MB), $hash)
}

$symbols = "$folder-symbols.zip"
if (Test-Path $symbols) { Remove-Item $symbols }
Compress-Archive (Join-Path $metadata.target_directory 'release/vegars.pdb') $symbols
Write-Host ("{0}: {1:N0} MB" -f "$name-symbols.zip", ((Get-Item $symbols).Length / 1MB))
