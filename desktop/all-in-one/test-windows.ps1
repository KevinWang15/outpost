# Run on a disposable Windows host.
param([Parameter(Mandatory)][string]$Installer)
$ErrorActionPreference = 'Stop'
$setup = Start-Process -Wait -PassThru -FilePath $Installer -ArgumentList '/S'
if ($setup.ExitCode) { throw "Installer exited with $($setup.ExitCode)" }
python "$PSScriptRoot/smoke.py" installed "$env:LOCALAPPDATA/Outpost/App/Outpost.exe"
exit $LASTEXITCODE
