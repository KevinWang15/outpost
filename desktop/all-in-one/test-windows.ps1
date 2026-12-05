# Run on a disposable Windows CI host. WSL 1 works without nested virtualization.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$rootfs = Join-Path $env:RUNNER_TEMP 'ubuntu-base.tar.gz'
curl.exe -fsSL --retry 3 --output $rootfs https://cdimage.ubuntu.com/ubuntu-base/releases/22.04/release/ubuntu-base-22.04.5-base-amd64.tar.gz
$expected = '242cd8898b33ea806ef5f13b1076ed7c76f9f989d18384452f7166692438ff1a'
if ((Get-FileHash -Algorithm SHA256 $rootfs).Hash -ne $expected) { throw 'Unexpected Ubuntu Base checksum' }

# WSL 1 stores Linux metadata on NTFS. The runner workspace can use ReFS.
wsl.exe --import OutpostTest (Join-Path $env:LOCALAPPDATA 'OutpostTest') $rootfs --version 1
try {
    wsl.exe --set-default OutpostTest
    wsl.exe --exec /bin/sh -ec 'command -v flock && command -v tar && command -v sha256sum'
    $setup = Start-Process -Wait -PassThru -FilePath $Installer -ArgumentList '/S'
    if ($setup.ExitCode) { throw "Installer exited with $($setup.ExitCode)" }
    python "$PSScriptRoot/smoke.py" windows "$env:LOCALAPPDATA\Programs\Outpost All-in-One\Outpost.exe"
} finally {
    wsl.exe --unregister OutpostTest
}
