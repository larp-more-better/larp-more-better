<#
.SYNOPSIS
    Downloads official third-party runtime DLLs beside larp.exe directly from
    their respective publishers (Microsoft, libsdl-org, AMD GPUOpen, NVIDIA).

.DESCRIPTION
    Fetches ONLY official publisher SDK binaries and saves each publisher's
    license notice alongside them:
      - Microsoft DirectX 12 Agility SDK 1.620.2 (NuGet) -> .\D3D12\
      - SDL3 3.4.22 (libsdl-org GitHub Releases)         -> .\SDL3.dll + .\licenses\
      - AMD FidelityFX SDK 2.4.0 (GPUOpen GitHub, MIT)   -> .\fsr\
      - NVIDIA DLSS 310.9.16 (NVIDIA GitHub)             -> .\dlss\

    IMPORTANT: This script does NOT download game shaders or game files.
    You must supply your own shader-replace\ folder separately.

.PARAMETER TargetDir
    Destination folder (defaults to the directory containing this script).

.PARAMETER SkipDlss
    Skip downloading NVIDIA DLSS DLLs (useful on non-NVIDIA GPUs).

.PARAMETER SkipFsr
    Skip downloading AMD FidelityFX SDK (FSR) DLLs.

.PARAMETER Force
    Re-download files even if they already exist in TargetDir.
#>
[CmdletBinding()]
param(
    [string]$TargetDir = $PSScriptRoot,
    [switch]$SkipDlss,
    [switch]$SkipFsr,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Ensure TLS 1.2 is enabled on Windows PowerShell 5.1.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # PowerShell 7+ manages TLS automatically.
}

Add-Type -AssemblyName System.IO.Compression.FileSystem

if ([string]::IsNullOrWhiteSpace($TargetDir)) {
    $TargetDir = (Get-Location).Path
}
$TargetDir = [System.IO.Path]::GetFullPath($TargetDir)
New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null

$ProgressPreference = 'SilentlyContinue'

function Get-PublisherFile {
    param(
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$OutFile
    )
    if (-not $Force -and (Test-Path -LiteralPath $OutFile) -and ((Get-Item -LiteralPath $OutFile).Length -gt 0)) {
        Write-Host "  [skip] $OutFile (already present; pass -Force to re-download)"
        return
    }
    $parent = Split-Path -Parent $OutFile
    if ($parent) {
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
    }
    $tmp = "$OutFile.download"
    try {
        Write-Host "  [get]  $Url"
        Invoke-WebRequest -Uri $Url -OutFile $tmp -UseBasicParsing
        Move-Item -LiteralPath $tmp -Destination $OutFile -Force
    } finally {
        if (Test-Path -LiteralPath $tmp) {
            Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        }
    }
}

function Expand-ZipEntries {
    param(
        [Parameter(Mandatory)][string]$ZipUrl,
        [Parameter(Mandatory)][hashtable]$EntryMap
    )
    $needed = @{}
    foreach ($entryPath in $EntryMap.Keys) {
        $dest = $EntryMap[$entryPath]
        if ($Force -or -not (Test-Path -LiteralPath $dest) -or ((Get-Item -LiteralPath $dest).Length -eq 0)) {
            $needed[$entryPath] = $dest
        } else {
            Write-Host "  [skip] $dest (already present; pass -Force to re-download)"
        }
    }
    if ($needed.Count -eq 0) {
        return
    }

    $tmpZip = Join-Path ([System.IO.Path]::GetTempPath()) ("larp-dep-" + [guid]::NewGuid().ToString("N") + ".zip")
    try {
        Write-Host "  [get]  $ZipUrl"
        Invoke-WebRequest -Uri $ZipUrl -OutFile $tmpZip -UseBasicParsing
        $archive = [System.IO.Compression.ZipFile]::OpenRead($tmpZip)
        try {
            foreach ($entryPath in $needed.Keys) {
                $dest = $needed[$entryPath]
                $entry = $archive.Entries | Where-Object { $_.FullName -ieq $entryPath } | Select-Object -First 1
                if (-not $entry) {
                    throw "Expected entry '$entryPath' not found in archive $ZipUrl"
                }
                $parent = Split-Path -Parent $dest
                if ($parent) {
                    New-Item -ItemType Directory -Force -Path $parent | Out-Null
                }
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true)
                Write-Host "  [ok]   $dest"
            }
        } finally {
            $archive.Dispose()
        }
    } finally {
        if (Test-Path -LiteralPath $tmpZip) {
            Remove-Item -LiteralPath $tmpZip -Force -ErrorAction SilentlyContinue
        }
    }
}

Write-Host ""
Write-Host "larp runtime dependency fetcher (official publisher binaries only)"
Write-Host "Target directory: $TargetDir"
Write-Host ""

# 1. Microsoft DirectX 12 Agility SDK 1.620.2 (official NuGet package)
Write-Host "[1/4] Microsoft DirectX 12 Agility SDK 1.620.2 -> D3D12\"
$agilityUrl = 'https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/1.620.2/microsoft.direct3d.d3d12.1.620.2.nupkg'
$d3d12Dir = Join-Path $TargetDir 'D3D12'
Expand-ZipEntries -ZipUrl $agilityUrl -EntryMap @{
    'build/native/bin/x64/D3D12Core.dll'      = Join-Path $d3d12Dir 'D3D12Core.dll'
    'build/native/bin/x64/d3d12SDKLayers.dll' = Join-Path $d3d12Dir 'd3d12SDKLayers.dll'
    'LICENSE.txt'                             = Join-Path $d3d12Dir 'LICENSE.txt'
}

# 2. SDL3 3.4.22 (official libsdl-org GitHub release)
Write-Host "[2/4] SDL3 3.4.22 -> .\SDL3.dll + licenses\SDL3-LICENSE.txt"
$sdlUrl = 'https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-3.4.22-win32-x64.zip'
$licensesDir = Join-Path $TargetDir 'licenses'
Expand-ZipEntries -ZipUrl $sdlUrl -EntryMap @{
    'SDL3.dll'    = Join-Path $TargetDir 'SDL3.dll'
    'LICENSE.txt' = Join-Path $licensesDir 'SDL3-LICENSE.txt'
}

# 3. AMD FidelityFX SDK 2.4.0 (official GPUOpen GitHub, MIT)
if ($SkipFsr) {
    Write-Host "[3/4] AMD FidelityFX SDK 2.4.0 -> skipped (-SkipFsr)"
} else {
    Write-Host "[3/4] AMD FidelityFX SDK 2.4.0 -> fsr\"
    $fsrBase = 'https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/Kits/FidelityFX'
    $fsrDir = Join-Path $TargetDir 'fsr'
    foreach ($dll in @(
        'amd_fidelityfx_loader_dx12.dll',
        'amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll'
    )) {
        Get-PublisherFile -Url "$fsrBase/signedbin/$dll" -OutFile (Join-Path $fsrDir $dll)
    }
    Get-PublisherFile -Url "$fsrBase/docs/license.md" -OutFile (Join-Path $fsrDir 'LICENSE.txt')
}

# 4. NVIDIA DLSS 310.9.16 (official NVIDIA/DLSS GitHub)
if ($SkipDlss) {
    Write-Host "[4/4] NVIDIA DLSS 310.9.16 -> skipped (-SkipDlss)"
} else {
    Write-Host "[4/4] NVIDIA DLSS 310.9.16 -> dlss\"
    $dlssBase = 'https://raw.githubusercontent.com/NVIDIA/DLSS/v310.9.16'
    $dlssDir = Join-Path $TargetDir 'dlss'
    foreach ($dll in @(
        'nvngx_dlss.dll',
        'nvngx_dlssd.dll',
        'nvngx_dlssg.dll'
    )) {
        Get-PublisherFile -Url "$dlssBase/lib/Windows_x86_64/rel/$dll" -OutFile (Join-Path $dlssDir $dll)
    }
    Get-PublisherFile -Url "$dlssBase/LICENSE.txt" -OutFile (Join-Path $dlssDir 'LICENSE.txt')
}

Write-Host ""
Write-Host "Done fetching official runtime DLLs into: $TargetDir"
Write-Host ""
Write-Host "Additional required items (not downloaded by this script):"
Write-Host "  1. Microsoft Visual C++ Redistributable (x64), if not already installed:"
Write-Host "     https://aka.ms/vs/17/release/vc_redist.x64.exe"
Write-Host "  2. shader-replace\ folder: this script does NOT download game shaders or game files."
Write-Host "     Place your own compiled shader-replace\ folder beside larp.exe (or set LARP_SHADER_REPLACE)."
Write-Host ""
