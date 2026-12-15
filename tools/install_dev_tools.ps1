[CmdletBinding()]
param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$InstallerArgs
)

$ErrorActionPreference = 'Stop'
$Root = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$Installer = Join-Path $Root 'tools/install_dev_tools.py'

$Python = Get-Command python -ErrorAction SilentlyContinue
if ($Python) {
    & $Python.Source $Installer @InstallerArgs
    exit $LASTEXITCODE
}

$Launcher = Get-Command py -ErrorAction SilentlyContinue
if ($Launcher) {
    & $Launcher.Source -3 $Installer @InstallerArgs
    exit $LASTEXITCODE
}

Write-Error 'Python 3.10+ is required. Install Python and enable Add Python to PATH.'
exit 1
