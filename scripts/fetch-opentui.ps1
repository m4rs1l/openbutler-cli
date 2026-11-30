# Downloads the native library the interactive surface links.
#
# Cargo does not build it, and it is too large to keep in git. The version here
# must match the `opentui` crate in Cargo.toml: the build checks the archive's
# opentui.h against the crates and fails when they differ.
#
# Usage: fetch-opentui.ps1 [-Os windows|linux|darwin] [-Arch x64|arm64]
# Both default to the machine's own. A cross build passes them explicitly:
#   ./scripts/fetch-opentui.ps1 -Os linux -Arch arm64
param(
    [string]$Os,
    [string]$Arch
)
$ErrorActionPreference = 'Stop'
$version = '0.9.9'

if (-not $Arch) {
    $Arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
}
if (-not $Os) {
    if ($IsWindows -or $env:OS -eq 'Windows_NT') {
        $Os = 'windows'
    } elseif ($IsMacOS) {
        $Os = 'darwin'
    } else {
        $Os = 'linux'
    }
}
$platform = "$Os-$Arch"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'vendor/opentui-native'
$zip = Join-Path ([System.IO.Path]::GetTempPath()) "opentui-native-$version-$platform.zip"
$url = "https://github.com/anomalyco/opentui/releases/download/v$version/opentui-native-v$version-$platform.zip"

New-Item -ItemType Directory -Path $dest -Force | Out-Null
Write-Host "downloading $url"
Invoke-WebRequest $url -OutFile $zip -UseBasicParsing
Expand-Archive $zip -DestinationPath $dest -Force

if (-not (Test-Path (Join-Path $dest 'opentui.h'))) {
    throw "the archive did not contain opentui.h"
}
Write-Host "opentui $version native library for $platform is in $dest"
