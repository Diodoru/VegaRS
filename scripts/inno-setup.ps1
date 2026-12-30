# The compiler of the installer: Inno Setup, pinned and checked by hash. It
# stays in .deps: the portable mode writes nothing in Windows.
function Get-InnoSetup {
    $version = '7.1.1'
    $address = 'https://github.com/jrsoftware/issrc/releases/download/is-7_1_1/innosetup-7.1.1-x64.exe'
    $hash = '8A5A6711C3766A6E5FB74F280BA0E3551E719CE94538D901FDBD1F8F9920B3F0'
    $downloads = Join-Path (Split-Path $PSScriptRoot -Parent) '.deps'
    $archive = Join-Path $downloads "innosetup-$version-x64.exe"
    $folder = Join-Path $downloads "innosetup-$version"
    $compiler = Join-Path $folder 'ISCC.exe'
    if (Test-Path $compiler) { return $compiler }

    New-Item $downloads -ItemType Directory -Force | Out-Null
    if (-not (Test-Path $archive)) { Invoke-WebRequest $address -OutFile $archive }
    if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne $hash) {
        Remove-Item $archive
        throw "Inno Setup $version does not have the expected hash: it was not run"
    }
    $setup = Start-Process $archive -Wait -PassThru -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART',
        '/CURRENTUSER', '/PORTABLE=1', "/DIR=`"$folder`""
    if ($setup.ExitCode -ne 0 -or -not (Test-Path $compiler)) {
        throw "Inno Setup could not be unpacked ($($setup.ExitCode))"
    }
    $compiler
}
