<#
.SYNOPSIS
    Guided one-click launcher for larp (zero-asset Option A).

.DESCRIPTION
    Double-click PLAY.bat (or run .\play.ps1) to:
      1. Download official runtime DLLs (D3D12 Agility SDK, SDL3, FSR, DLSS) if missing.
      2. Locate or copy your shader-replace\ folder (or launch with LARP_SHADER_REPLACE=0).
      3. Pick your unpacked Xbox Series game folder once (saved in game-dir.txt).
      4. Check and optionally apply the one-time NVIDIA 2048/1024 MiB shader-heap fix.
      5. Save your console profile (Series X/S) and input mode (KB+M / Xbox / PlayStation).
      6. Launch larp.exe with logging to logs\.

    Pass -Setup (or run PLAY.bat --setup) to re-run setup and change saved choices.
#>
param(
    [switch]$Setup
)

$ErrorActionPreference = 'Continue'

# Support --setup / /setup / setup passed from PLAY.bat or cmd.exe.
if (-not $Setup -and $args) {
    foreach ($arg in $args) {
        if ($arg -ieq '--setup' -or $arg -ieq '-setup' -or $arg -ieq '/setup' -or $arg -ieq 'setup') {
            $Setup = $true
        }
    }
}

# ---------------------------------------------------------------------------
# Helpers (strict Windows PowerShell 5.1+ compatible)
# ---------------------------------------------------------------------------

function Get-NormalizedDir {
    param([string]$PathValue)
    if ([string]::IsNullOrWhiteSpace($PathValue)) {
        return ''
    }
    $full = [System.IO.Path]::GetFullPath($PathValue.Trim())
    if ($full.Length -gt 3) {
        $full = $full.TrimEnd('\')
    }
    return $full
}

function Write-Utf8NoBom {
    param(
        [string]$FilePath,
        [string]$Content
    )
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($FilePath, $Content, $utf8NoBom)
}

function Read-FirstLineUtf8 {
    param([string]$FilePath)
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        return $null
    }
    try {
        $lines = [System.IO.File]::ReadAllLines($FilePath, [System.Text.Encoding]::UTF8)
        foreach ($line in $lines) {
            if ($null -eq $line) { continue }
            $clean = $line.Trim().Trim([char]0xFEFF).Trim('"').Trim()
            if (-not [string]::IsNullOrWhiteSpace($clean)) {
                return $clean
            }
        }
    } catch {
        return $null
    }
    return $null
}

function Read-Prefs {
    param([string]$FilePath)
    $prefs = @{}
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        return $prefs
    }
    try {
        $lines = [System.IO.File]::ReadAllLines($FilePath, [System.Text.Encoding]::UTF8)
        foreach ($raw in $lines) {
            if ($null -eq $raw) { continue }
            $line = $raw.Trim().Trim([char]0xFEFF)
            if ([string]::IsNullOrWhiteSpace($line)) { continue }
            if ($line.StartsWith('#') -or $line.StartsWith(';')) { continue }
            $eq = $line.IndexOf('=')
            if ($eq -gt 0) {
                $k = $line.Substring(0, $eq).Trim().ToLowerInvariant()
                $v = $line.Substring($eq + 1).Trim()
                if (-not [string]::IsNullOrWhiteSpace($k)) {
                    $prefs[$k] = $v
                }
            }
        }
    } catch {
        # Ignore malformed prefs and let setup rewrite cleanly.
    }
    return $prefs
}

function Get-Pref {
    param(
        [hashtable]$Prefs,
        [string]$Key,
        [string]$DefaultValue
    )
    if ($Prefs -and $Prefs.ContainsKey($Key) -and (-not [string]::IsNullOrWhiteSpace($Prefs[$Key]))) {
        return $Prefs[$Key]
    }
    return $DefaultValue
}

function Save-Prefs {
    param(
        [string]$FilePath,
        [hashtable]$Prefs
    )
    $orderedKeys = @('console', 'input', 'allow_no_shaders', 'skip_nv_prompt')
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($k in $orderedKeys) {
        if ($Prefs.ContainsKey($k) -and (-not [string]::IsNullOrWhiteSpace($Prefs[$k]))) {
            $lines.Add("$k=$($Prefs[$k])")
        }
    }
    foreach ($k in ($Prefs.Keys | Sort-Object)) {
        if ($orderedKeys -notcontains $k -and (-not [string]::IsNullOrWhiteSpace($Prefs[$k]))) {
            $lines.Add("$k=$($Prefs[$k])")
        }
    }
    $text = ($lines.ToArray() -join "`r`n")
    if ($text.Length -gt 0) {
        $text = $text + "`r`n"
    }
    Write-Utf8NoBom -FilePath $FilePath -Content $text
}

function Copy-DirectoryContents {
    param(
        [string]$SourceDir,
        [string]$DestDir
    )
    if (-not (Test-Path -LiteralPath $DestDir -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    }
    $entries = @(Get-ChildItem -LiteralPath $SourceDir -Force)
    foreach ($entry in $entries) {
        $target = Join-Path $DestDir $entry.Name
        if ($entry.PSIsContainer) {
            Copy-DirectoryContents -SourceDir $entry.FullName -DestDir $target
        } else {
            Copy-Item -LiteralPath $entry.FullName -Destination $target -Force
        }
    }
}

function Read-Choice {
    param(
        [string]$Prompt,
        [string[]]$ValidChoices,
        [string]$DefaultChoice = ''
    )
    while ($true) {
        $raw = Read-Host $Prompt
        if ($null -eq $raw) {
            return $DefaultChoice
        }
        $ans = $raw.Trim().ToLowerInvariant()
        if ([string]::IsNullOrWhiteSpace($ans) -and (-not [string]::IsNullOrWhiteSpace($DefaultChoice))) {
            return $DefaultChoice.ToLowerInvariant()
        }
        foreach ($v in $ValidChoices) {
            if ($ans -eq $v.ToLowerInvariant()) {
                return $ans
            }
        }
        Write-Host ("Please enter one of: " + ($ValidChoices -join ', ')) -ForegroundColor Yellow
    }
}

function Read-YesNo {
    param(
        [string]$Prompt,
        [bool]$DefaultYes = $true
    )
    $suffix = if ($DefaultYes) { '[Y/n]' } else { '[y/N]' }
    $def = if ($DefaultYes) { 'y' } else { 'n' }
    $ans = Read-Choice -Prompt "$Prompt $suffix" -ValidChoices @('y', 'yes', 'n', 'no') -DefaultChoice $def
    return ($ans -eq 'y' -or $ans -eq 'yes')
}

function Show-FolderDialog {
    param(
        [string]$Description,
        [string]$InitialPath = ''
    )
    Add-Type -AssemblyName System.Windows.Forms
    $owner = New-Object System.Windows.Forms.Form
    $owner.TopMost = $true
    $owner.ShowInTaskbar = $false
    $owner.WindowState = 'Minimized'
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = $Description
    $dlg.ShowNewFolderButton = $false
    if (-not [string]::IsNullOrWhiteSpace($InitialPath) -and (Test-Path -LiteralPath $InitialPath -PathType Container)) {
        $dlg.SelectedPath = $InitialPath
    }
    try {
        $result = $dlg.ShowDialog($owner)
        if ($result -eq [System.Windows.Forms.DialogResult]::OK -and (-not [string]::IsNullOrWhiteSpace($dlg.SelectedPath))) {
            return (Get-NormalizedDir $dlg.SelectedPath)
        }
        return $null
    } finally {
        $dlg.Dispose()
        $owner.Dispose()
    }
}

function Show-ExeFileDialog {
    param(
        [string]$Title,
        [string]$InitialDirectory = ''
    )
    Add-Type -AssemblyName System.Windows.Forms
    $owner = New-Object System.Windows.Forms.Form
    $owner.TopMost = $true
    $owner.ShowInTaskbar = $false
    $owner.WindowState = 'Minimized'
    $dlg = New-Object System.Windows.Forms.OpenFileDialog
    $dlg.Title = $Title
    $dlg.Filter = 'Game Executable (*.exe)|*.exe|All Files (*.*)|*.*'
    $dlg.CheckFileExists = $true
    $dlg.Multiselect = $false
    if (-not [string]::IsNullOrWhiteSpace($InitialDirectory) -and (Test-Path -LiteralPath $InitialDirectory -PathType Container)) {
        $dlg.InitialDirectory = $InitialDirectory
    }
    try {
        $result = $dlg.ShowDialog($owner)
        if ($result -eq [System.Windows.Forms.DialogResult]::OK -and (-not [string]::IsNullOrWhiteSpace($dlg.FileName))) {
            return [System.IO.Path]::GetFullPath($dlg.FileName)
        }
        return $null
    } finally {
        $dlg.Dispose()
        $owner.Dispose()
    }
}

function Test-HasDxil {
    param([string]$DirPath)
    if ([string]::IsNullOrWhiteSpace($DirPath)) {
        return $false
    }
    if (-not (Test-Path -LiteralPath $DirPath -PathType Container)) {
        return $false
    }
    $found = @(Get-ChildItem -LiteralPath $DirPath -Filter '*.dxil' -File -ErrorAction SilentlyContinue | Select-Object -First 1)
    return ($found.Count -gt 0)
}

function Resolve-GameExe {
    param([string]$CandidatePath)
    if ([string]::IsNullOrWhiteSpace($CandidatePath)) {
        return $null
    }
    $p = $CandidatePath.Trim().Trim('"').Trim()
    if ([string]::IsNullOrWhiteSpace($p)) {
        return $null
    }
    if (Test-Path -LiteralPath $p -PathType Leaf) {
        if ($p -imatch '\.exe$') {
            return [System.IO.Path]::GetFullPath($p)
        }
        return $null
    }
    if (Test-Path -LiteralPath $p -PathType Container) {
        $dir = Get-NormalizedDir $p
        $defaultExe = Join-Path $dir 'game_scarlett_master.exe'
        if (Test-Path -LiteralPath $defaultExe -PathType Leaf) {
            return $defaultExe
        }
        $configPath = Join-Path $dir 'MicrosoftGame.config'
        if (Test-Path -LiteralPath $configPath -PathType Leaf) {
            $exes = @(Get-ChildItem -LiteralPath $dir -Filter '*.exe' -File -ErrorAction SilentlyContinue)
            if ($exes.Count -eq 1) {
                return $exes[0].FullName
            }
        }
    }
    return $null
}

function Format-ConsoleLabel {
    param([string]$Val)
    if ($Val -eq 'series-s') { return 'Xbox Series S' }
    return 'Xbox Series X'
}

function Format-InputLabel {
    param([string]$Val)
    if ($Val -eq 'xbox') { return 'Xbox Controller' }
    if ($Val -eq 'ps') { return 'PlayStation Controller (DualSense / DS4)' }
    return 'Keyboard + Mouse'
}

# ---------------------------------------------------------------------------
# Guard: ensure the entire ZIP was extracted to a real folder
# ---------------------------------------------------------------------------

$Root = Get-NormalizedDir (Split-Path -Parent $MyInvocation.MyCommand.Path)
$larpExe = Join-Path $Root 'larp.exe'

$looksLikeTempZip = ($Root -match '\\Temp\\Temp\d+_.*\.zip') -or ($Root -match '\\Temp\\Rar\$') -or ($Root -match '\\Temp\\7zO')
if ($looksLikeTempZip -or (-not (Test-Path -LiteralPath $larpExe -PathType Leaf))) {
    Write-Host ''
    Write-Host '====================================================================' -ForegroundColor Red
    Write-Host ' ERROR: Please extract the ENTIRE ZIP file to a normal folder first.' -ForegroundColor Red
    Write-Host '====================================================================' -ForegroundColor Red
    Write-Host ''
    Write-Host '  1. Right-click the downloaded .zip -> Extract All...'
    Write-Host '  2. Extract it to a normal folder such as C:\Larp\'
    Write-Host '  3. Open C:\Larp\ and double-click PLAY.bat'
    Write-Host ''
    if (-not (Test-Path -LiteralPath $larpExe -PathType Leaf)) {
        Write-Host "  (larp.exe was not found in: $Root)" -ForegroundColor DarkGray
        Write-Host ''
    }
    exit 1
}

$parentRoot = Split-Path -Parent $Root
$prefsPath = Join-Path $Root 'play-prefs.ini'
$prefs = Read-Prefs -FilePath $prefsPath
$localGameDirTxt = Join-Path $Root 'game-dir.txt'
$localShadersDir = Join-Path $Root 'shader-replace'

Write-Host ''
Write-Host '====================================================================' -ForegroundColor Cyan
Write-Host '  larp - Quick Play Launcher' -ForegroundColor Cyan
Write-Host '====================================================================' -ForegroundColor Cyan
Write-Host ''

# ---------------------------------------------------------------------------
# Step 1: Runtime DLLs (100% automatic)
# ---------------------------------------------------------------------------

$d3d12Core = Join-Path (Join-Path $Root 'D3D12') 'D3D12Core.dll'
$sdl3Dll = Join-Path $Root 'SDL3.dll'
$fetcherPath = Join-Path $Root 'fetch-runtime-deps.ps1'

$needD3D12 = -not ((Test-Path -LiteralPath $d3d12Core -PathType Leaf) -and ((Get-Item -LiteralPath $d3d12Core).Length -gt 0))
$needSdl3 = -not ((Test-Path -LiteralPath $sdl3Dll -PathType Leaf) -and ((Get-Item -LiteralPath $sdl3Dll).Length -gt 0))

if ($needD3D12 -or $needSdl3) {
    if (Test-Path -LiteralPath $fetcherPath -PathType Leaf) {
        Write-Host 'Runtime DLLs missing - downloading official publisher DLLs automatically...' -ForegroundColor Yellow
        try {
            & $fetcherPath -TargetDir $Root
        } catch {
            Write-Host ''
            Write-Host ('ERROR: Failed to download runtime DLLs: ' + $_.Exception.Message) -ForegroundColor Red
            Write-Host 'Check your internet connection and re-run PLAY.bat (or run .\fetch-runtime-deps.ps1).' -ForegroundColor Yellow
            exit 1
        }
        $stillMissingD3D12 = -not ((Test-Path -LiteralPath $d3d12Core -PathType Leaf) -and ((Get-Item -LiteralPath $d3d12Core).Length -gt 0))
        $stillMissingSdl3 = -not ((Test-Path -LiteralPath $sdl3Dll -PathType Leaf) -and ((Get-Item -LiteralPath $sdl3Dll).Length -gt 0))
        if ($stillMissingD3D12 -or $stillMissingSdl3) {
            Write-Host ''
            Write-Host 'ERROR: Runtime DLL download did not complete (D3D12\D3D12Core.dll or SDL3.dll still missing).' -ForegroundColor Red
            Write-Host 'Check your internet connection and try running PLAY.bat again.' -ForegroundColor Yellow
            exit 1
        }
    } else {
        Write-Host 'ERROR: Missing runtime DLLs (D3D12\D3D12Core.dll and/or SDL3.dll) and fetch-runtime-deps.ps1 was not found.' -ForegroundColor Red
        Write-Host 'Re-extract the release ZIP or drop larp.exe into an existing Larp\bin\ folder.' -ForegroundColor Yellow
        exit 1
    }
}

$vcrtPath = Join-Path $env:SystemRoot 'System32\vcruntime140_1.dll'
if (-not (Test-Path -LiteralPath $vcrtPath -PathType Leaf)) {
    Write-Host ''
    Write-Host 'WARNING: Microsoft Visual C++ Redistributable (x64) appears to be missing.' -ForegroundColor Yellow
    Write-Host '  larp.exe requires vcruntime140_1.dll to run.' -ForegroundColor Yellow
    Write-Host '  Official download: https://aka.ms/vs/17/release/vc_redist.x64.exe' -ForegroundColor Cyan
    if (Read-YesNo -Prompt 'Open the download link in your browser now?' -DefaultYes $true) {
        try {
            Start-Process 'https://aka.ms/vs/17/release/vc_redist.x64.exe'
            Write-Host 'Install vc_redist.x64.exe, then press Enter to continue (or close this window).' -ForegroundColor Green
            [void](Read-Host)
        } catch {
            Write-Host 'Could not open browser automatically - copy the link above into your browser.' -ForegroundColor Yellow
        }
    }
    Write-Host ''
}

# ---------------------------------------------------------------------------
# Steps 2-5 wrapped in a loop so pressing [S] on repeat runs enters Setup
# ---------------------------------------------------------------------------

$shaderReplaceValue = ''
$gameExe = $null
$consoleArg = ''
$inputMode = ''

while ($true) {
    # -----------------------------------------------------------------------
    # Step 2: shader-replace\ (DMCA-safe Option A)
    # -----------------------------------------------------------------------
    $shaderReplaceValue = ''
    $envShaderRaw = $env:LARP_SHADER_REPLACE
    if (-not [string]::IsNullOrWhiteSpace($envShaderRaw)) {
        $envTrim = $envShaderRaw.Trim().Trim('"')
        $isOff = ($envTrim -ieq '0') -or ($envTrim -ieq 'off') -or ($envTrim -ieq 'none')
        if (-not $isOff -and (Test-HasDxil $envTrim)) {
            $shaderReplaceValue = Get-NormalizedDir $envTrim
        }
    }
    if ([string]::IsNullOrWhiteSpace($shaderReplaceValue) -and (Test-HasDxil $localShadersDir)) {
        $shaderReplaceValue = $localShadersDir
    }

    if ([string]::IsNullOrWhiteSpace($shaderReplaceValue)) {
        $allowNoShaders = (Get-Pref -Prefs $prefs -Key 'allow_no_shaders' -DefaultValue '0') -eq '1'
        if ($allowNoShaders -and (-not $Setup)) {
            $shaderReplaceValue = '0'
        } else {
            while ([string]::IsNullOrWhiteSpace($shaderReplaceValue)) {
                Write-Host 'Replacement shaders (shader-replace\) were not found.' -ForegroundColor Yellow
                Write-Host 'This release ships zero game shaders. Copy shader-replace\ from an existing'
                Write-Host 'Larp, LarpCity, Bandaid, or VODKA folder, or launch with the built-in translator.'
                Write-Host ''
                Write-Host '  [1] Copy shader-replace from an existing Larp / LarpCity / Bandaid / VODKA folder (Recommended)'
                Write-Host '  [2] Launch anyway without replacement shaders (LARP_SHADER_REPLACE=0)'
                Write-Host '  [3] Exit'
                Write-Host ''
                $shChoice = Read-Choice -Prompt 'Choose 1, 2, or 3' -ValidChoices @('1', '2', '3') -DefaultChoice '1'
                if ($shChoice -eq '3') {
                    exit 0
                }
                if ($shChoice -eq '2') {
                    Write-Host ''
                    Write-Host 'Note: The game will still boot with the built-in translator, though some RT/HDR visuals may look wrong until shader-replace\ is added.' -ForegroundColor Yellow
                    if (Read-YesNo -Prompt 'Remember this choice so you are not asked again?' -DefaultYes $false) {
                        $prefs['allow_no_shaders'] = '1'
                        Save-Prefs -FilePath $prefsPath -Prefs $prefs
                    } else {
                        $prefs['allow_no_shaders'] = '0'
                        Save-Prefs -FilePath $prefsPath -Prefs $prefs
                    }
                    $shaderReplaceValue = '0'
                    Write-Host ''
                    break
                }

                # Choice 1: browse and smartly detect shader-replace
                $picked = Show-FolderDialog -Description 'Select an existing Larp / LarpCity / Bandaid / VODKA folder (or its shader-replace folder)'
                if ([string]::IsNullOrWhiteSpace($picked)) {
                    Write-Host 'Folder selection cancelled.' -ForegroundColor Yellow
                    Write-Host ''
                    continue
                }
                $candidates = @(
                    $picked,
                    (Join-Path $picked 'shader-replace'),
                    (Join-Path (Join-Path $picked 'bin') 'shader-replace')
                )
                $matchedDir = $null
                foreach ($cand in $candidates) {
                    if (Test-HasDxil $cand) {
                        $matchedDir = Get-NormalizedDir $cand
                        break
                    }
                }
                if (-not $matchedDir) {
                    Write-Host ''
                    Write-Host "No .dxil shader files were found in: $picked" -ForegroundColor Red
                    Write-Host 'Checked the selected folder, \shader-replace, and \bin\shader-replace. Please try another folder.' -ForegroundColor Yellow
                    Write-Host ''
                    continue
                }

                if ($matchedDir -ine $localShadersDir) {
                    Write-Host "Copying shader-replace from: $matchedDir" -ForegroundColor Cyan
                    try {
                        Copy-DirectoryContents -SourceDir $matchedDir -DestDir $localShadersDir
                    } catch {
                        Write-Host ('ERROR copying shader-replace: ' + $_.Exception.Message) -ForegroundColor Red
                        Write-Host ''
                        continue
                    }
                }

                $copiedDxil = @(Get-ChildItem -LiteralPath $localShadersDir -Filter '*.dxil' -File -ErrorAction SilentlyContinue).Count
                Write-Host "Ready: shader-replace\ copied ($copiedDxil .dxil files)." -ForegroundColor Green
                Write-Host ''
                $prefs['allow_no_shaders'] = '0'
                Save-Prefs -FilePath $prefsPath -Prefs $prefs
                $shaderReplaceValue = $localShadersDir
            }
        }
    }

    # -----------------------------------------------------------------------
    # Step 3: Game folder (game-dir.txt, picked once)
    # -----------------------------------------------------------------------
    $savedGamePath = Read-FirstLineUtf8 -FilePath $localGameDirTxt
    $gameExe = Resolve-GameExe -CandidatePath $savedGamePath
    if (-not $gameExe -and (-not [string]::IsNullOrWhiteSpace($parentRoot))) {
        $parentGameDirTxt = Join-Path $parentRoot 'game-dir.txt'
        $parentSaved = Read-FirstLineUtf8 -FilePath $parentGameDirTxt
        $gameExe = Resolve-GameExe -CandidatePath $parentSaved
    }

    $needGamePick = ($null -eq $gameExe)
    if ($Setup -and (-not $needGamePick)) {
        Write-Host "Current game executable: $gameExe" -ForegroundColor Cyan
        if (Read-YesNo -Prompt 'Change game folder?' -DefaultYes $false) {
            $needGamePick = $true
        }
    }

    while ($needGamePick) {
        Write-Host 'Please select your unpacked Xbox Series game folder (containing game_scarlett_master.exe)...' -ForegroundColor Cyan
        $pickedGameDir = Show-FolderDialog -Description 'Select your unpacked Xbox Series game folder (containing game_scarlett_master.exe)'
        if ([string]::IsNullOrWhiteSpace($pickedGameDir)) {
            if ($gameExe) {
                Write-Host 'Keeping previously saved game folder.' -ForegroundColor Yellow
                $needGamePick = $false
                break
            }
            Write-Host 'Game folder selection cancelled.' -ForegroundColor Yellow
            exit 1
        }

        $resolvedExe = Resolve-GameExe -CandidatePath $pickedGameDir
        if ($resolvedExe) {
            Write-Utf8NoBom -FilePath $localGameDirTxt -Content ($pickedGameDir + "`r`n")
            $gameExe = $resolvedExe
            Write-Host "Saved game folder: $pickedGameDir" -ForegroundColor Green
            Write-Host ''
            $needGamePick = $false
            break
        }

        Write-Host "Could not find game_scarlett_master.exe inside: $pickedGameDir" -ForegroundColor Yellow
        Write-Host 'Please select the game .exe file directly...' -ForegroundColor Cyan
        $pickedExe = Show-ExeFileDialog -Title 'Select your Xbox Series game executable (*.exe)' -InitialDirectory $pickedGameDir
        if (-not [string]::IsNullOrWhiteSpace($pickedExe) -and (Test-Path -LiteralPath $pickedExe -PathType Leaf)) {
            Write-Utf8NoBom -FilePath $localGameDirTxt -Content ($pickedExe + "`r`n")
            $gameExe = $pickedExe
            Write-Host "Saved game executable: $pickedExe" -ForegroundColor Green
            Write-Host ''
            $needGamePick = $false
            break
        }

        Write-Host 'No valid game executable selected.' -ForegroundColor Red
        if (-not (Read-YesNo -Prompt 'Try selecting the game folder again?' -DefaultYes $true)) {
            exit 1
        }
    }

    # -----------------------------------------------------------------------
    # Step 4: NVIDIA shader heap check (one-time, 1-click UAC)
    # -----------------------------------------------------------------------
    $skipNvPrompt = (Get-Pref -Prefs $prefs -Key 'skip_nv_prompt' -DefaultValue '0') -eq '1'
    if ((-not $skipNvPrompt) -or $Setup) {
        $nvLines = @()
        $nvExit = 0
        try {
            $global:LASTEXITCODE = 0
            $nvLines = @(& $larpExe nv-profile 2>&1)
            if ($null -ne $LASTEXITCODE) {
                $nvExit = [int]$LASTEXITCODE
            }
        } catch {
            $nvExit = 1
        }
        $nvOut = ($nvLines | ForEach-Object { "$_" }) -join "`n"
        $hasNvidiaStore = ($nvExit -eq 0) -and (-not [string]::IsNullOrWhiteSpace($nvOut)) -and (-not ($nvOut -match 'no NVIDIA|nvapi64\.dll'))
        $nvAlreadyFixed = ($nvOut -match '(1024|2048)\s*MiB') -and (-not ($nvOut -match '512\s*MiB|driver default|not set'))

        if ($hasNvidiaStore -and (-not $nvAlreadyFixed)) {
            Write-Host 'NVIDIA GPU detected: driver shader heap is still at the default 512 MiB.' -ForegroundColor Yellow
            Write-Host 'Increasing it once prevents Device Lost (0x887A0005) crashes after loading.'
            Write-Host ''
            Write-Host '  [1] Apply 2048 MiB fix (12 GB+ VRAM - Recommended, triggers Windows Admin prompt)'
            Write-Host '  [2] Apply 1024 MiB fix (8-10 GB VRAM, triggers Windows Admin prompt)'
            Write-Host '  [3] Skip for now'
            Write-Host ''
            $nvChoice = Read-Choice -Prompt 'Choose 1, 2, or 3' -ValidChoices @('1', '2', '3') -DefaultChoice '1'
            if ($nvChoice -eq '1' -or $nvChoice -eq '2') {
                $mb = if ($nvChoice -eq '2') { '1024' } else { '2048' }
                try {
                    $proc = Start-Process -FilePath $larpExe -ArgumentList @('nv-profile', '--mb', $mb) -WorkingDirectory $Root -Verb RunAs -Wait -PassThru
                    if ($proc -and $proc.ExitCode -eq 0) {
                        Write-Host "NVIDIA shader heap set to $mb MiB." -ForegroundColor Green
                        $prefs['skip_nv_prompt'] = '0'
                        Save-Prefs -FilePath $prefsPath -Prefs $prefs
                    } else {
                        $codeText = if ($proc) { $proc.ExitCode } else { 'unknown' }
                        Write-Host "WARNING: nv-profile returned exit code $codeText. You can re-try later with PLAY.bat --setup." -ForegroundColor Yellow
                    }
                } catch {
                    Write-Host 'Admin prompt was cancelled - continuing without changing the NVIDIA shader heap.' -ForegroundColor Yellow
                }
            } else {
                if (Read-YesNo -Prompt 'Hide this NVIDIA prompt on future launches?' -DefaultYes $false) {
                    $prefs['skip_nv_prompt'] = '1'
                    Save-Prefs -FilePath $prefsPath -Prefs $prefs
                }
            }
            Write-Host ''
        }
    }

    # -----------------------------------------------------------------------
    # Step 5: Saved preferences (console profile + input mode)
    # -----------------------------------------------------------------------
    $savedConsole = Get-Pref -Prefs $prefs -Key 'console' -DefaultValue ''
    $savedInput = Get-Pref -Prefs $prefs -Key 'input' -DefaultValue ''
    $hasValidPrefs = (($savedConsole -eq 'series-x' -or $savedConsole -eq 'series-s') -and ($savedInput -eq 'kbm' -or $savedInput -eq 'xbox' -or $savedInput -eq 'ps'))

    if ((-not $hasValidPrefs) -or $Setup) {
        Write-Host 'Choose console profile:' -ForegroundColor Cyan
        Write-Host '  [1] Xbox Series X (Recommended, 12 GB+ VRAM)'
        Write-Host '  [2] Xbox Series S (8-10 GB VRAM)'
        Write-Host ''
        $defConsole = if ($savedConsole -eq 'series-s') { '2' } else { '1' }
        $cChoice = Read-Choice -Prompt 'Choose 1 or 2' -ValidChoices @('1', '2') -DefaultChoice $defConsole
        $consoleArg = if ($cChoice -eq '2') { 'series-s' } else { 'series-x' }
        Write-Host ''

        Write-Host 'Choose input mode:' -ForegroundColor Cyan
        Write-Host '  [1] Keyboard + Mouse'
        Write-Host '  [2] Xbox Controller'
        Write-Host '  [3] PlayStation Controller (DualSense / DS4)'
        Write-Host ''
        $defInput = '1'
        if ($savedInput -eq 'xbox') { $defInput = '2' }
        elseif ($savedInput -eq 'ps') { $defInput = '3' }
        $iChoice = Read-Choice -Prompt 'Choose 1, 2, or 3' -ValidChoices @('1', '2', '3') -DefaultChoice $defInput
        if ($iChoice -eq '2') { $inputMode = 'xbox' }
        elseif ($iChoice -eq '3') { $inputMode = 'ps' }
        else { $inputMode = 'kbm' }
        Write-Host ''

        $prefs['console'] = $consoleArg
        $prefs['input'] = $inputMode
        Save-Prefs -FilePath $prefsPath -Prefs $prefs
        $Setup = $false
        break
    }

    $consoleArg = $savedConsole
    $inputMode = $savedInput

    # Repeat run: show active settings + 2-second non-blocking [S] Setup window
    $shaderLabel = if ($shaderReplaceValue -eq '0') { 'Built-in translator (LARP_SHADER_REPLACE=0)' } else { $shaderReplaceValue }
    Write-Host ('  Game:    ' + $gameExe)
    Write-Host ('  Profile: ' + (Format-ConsoleLabel $consoleArg) + '  |  Input: ' + (Format-InputLabel $inputMode))
    Write-Host ('  Shaders: ' + $shaderLabel)
    Write-Host ''

    $enterSetup = $false
    try {
        if (-not [Console]::IsInputRedirected) {
            Write-Host 'Press [S] within 2 seconds to change setup (or Enter to launch now)...' -ForegroundColor DarkGray
            $deadline = [DateTime]::UtcNow.AddSeconds(2)
            while ([DateTime]::UtcNow -lt $deadline) {
                if ([Console]::KeyAvailable) {
                    $key = [Console]::ReadKey($true)
                    if ($key.Key -eq [ConsoleKey]::S) {
                        $enterSetup = $true
                        break
                    }
                    if ($key.Key -eq [ConsoleKey]::Enter -or $key.Key -eq [ConsoleKey]::Spacebar) {
                        break
                    }
                }
                Start-Sleep -Milliseconds 50
            }
        }
    } catch {
        # Non-interactive host; continue straight to launch.
    }

    if ($enterSetup) {
        Write-Host ''
        Write-Host 'Entering setup...' -ForegroundColor Cyan
        Write-Host ''
        $Setup = $true
        continue
    }
    break
}

# ---------------------------------------------------------------------------
# Step 6: Configure environment and launch larp.exe
# ---------------------------------------------------------------------------

$dlssDir = Join-Path $Root 'dlss'
if (Test-Path -LiteralPath $dlssDir -PathType Container) {
    $env:LARP_DLSS_PATH = $dlssDir
}

$fsrDir = Join-Path $Root 'fsr'
if (Test-Path -LiteralPath $fsrDir -PathType Container) {
    $env:LARP_FSR_PATH = $fsrDir
}

$env:LARP_SHADER_REPLACE = $shaderReplaceValue
$env:LARP_DISPLAY_MODE = 'borderless'
$env:LARP_PRELOAD_THREADS = 'high'

if ($inputMode -eq 'kbm') {
    $env:LARP_CONTROLS = 'mnk'
    $env:LARP_PROMPTS = 'keys'
    $env:LARP_MOUSE_CAMERA = 'direct'
    $env:LARP_KEYBOARD_DRIVING = '1'
    $env:LARP_VEHICLE_AUTO_CENTER = '0'
    Remove-Item Env:LARP_DS_TRIGGERS -ErrorAction SilentlyContinue
} elseif ($inputMode -eq 'xbox') {
    $env:LARP_CONTROLS = 'pad'
    $env:LARP_PROMPTS = 'xbox'
    $env:LARP_KEYBOARD_DRIVING = '0'
    Remove-Item Env:LARP_MOUSE_CAMERA -ErrorAction SilentlyContinue
    Remove-Item Env:LARP_VEHICLE_AUTO_CENTER -ErrorAction SilentlyContinue
    Remove-Item Env:LARP_DS_TRIGGERS -ErrorAction SilentlyContinue
} elseif ($inputMode -eq 'ps') {
    $env:LARP_CONTROLS = 'pad'
    $env:LARP_PROMPTS = 'playstation'
    $env:LARP_DS_TRIGGERS = '1'
    $env:LARP_KEYBOARD_DRIVING = '0'
    Remove-Item Env:LARP_MOUSE_CAMERA -ErrorAction SilentlyContinue
    Remove-Item Env:LARP_VEHICLE_AUTO_CENTER -ErrorAction SilentlyContinue
}

$localControlsIni = Join-Path $Root 'controls.ini'
if (Test-Path -LiteralPath $localControlsIni -PathType Leaf) {
    $env:LARP_CONTROLS_INI = $localControlsIni
} elseif (-not [string]::IsNullOrWhiteSpace($parentRoot)) {
    $parentControlsIni = Join-Path $parentRoot 'controls.ini'
    if (Test-Path -LiteralPath $parentControlsIni -PathType Leaf) {
        $env:LARP_CONTROLS_INI = $parentControlsIni
    }
}

$leafName = Split-Path -Leaf $Root
$isBinDir = ($leafName -ieq 'bin') -and (-not [string]::IsNullOrWhiteSpace($parentRoot))

if ([string]::IsNullOrWhiteSpace($env:LARP_DATA_DIR)) {
    if (Test-Path -LiteralPath (Join-Path $Root 'data') -PathType Container) {
        $env:LARP_DATA_DIR = Join-Path $Root 'data'
    } elseif ($isBinDir -and (Test-Path -LiteralPath (Join-Path $parentRoot 'data') -PathType Container)) {
        $env:LARP_DATA_DIR = Join-Path $parentRoot 'data'
    }
}

if ([string]::IsNullOrWhiteSpace($env:LARP_CACHE_DIR)) {
    if (Test-Path -LiteralPath (Join-Path $Root 'cache') -PathType Container) {
        $env:LARP_CACHE_DIR = Join-Path $Root 'cache'
    } elseif ($isBinDir -and (Test-Path -LiteralPath (Join-Path $parentRoot 'cache') -PathType Container)) {
        $env:LARP_CACHE_DIR = Join-Path $parentRoot 'cache'
    }
}

$logsDir = Join-Path $Root 'logs'
if (-not (Test-Path -LiteralPath $logsDir -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $logsDir | Out-Null
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$logPath = Join-Path $logsDir ("larp-{0}-{1}-{2}.log" -f $consoleArg, $inputMode, $stamp)

Write-Host ('Launching larp (' + (Format-ConsoleLabel $consoleArg) + ', ' + (Format-InputLabel $inputMode) + ')...') -ForegroundColor Green
Write-Host ('In-game: F10 = Settings, F9 = Overlay, F7 = 1st-Person, Alt+Enter = Fullscreen') -ForegroundColor DarkGray
Write-Host ('Log:     ' + $logPath) -ForegroundColor DarkGray
Write-Host ''

$rc = 0
Push-Location -LiteralPath $Root
try {
    $global:LASTEXITCODE = 0
    & $larpExe run $gameExe --console $consoleArg --execute 2>&1 | ForEach-Object { "$_" } | Tee-Object -LiteralPath $logPath
    if ($null -ne $LASTEXITCODE) {
        $rc = [int]$LASTEXITCODE
    }
} catch {
    Write-Host ''
    Write-Host ('ERROR launching larp.exe: ' + $_.Exception.Message) -ForegroundColor Red
    $rc = 1
} finally {
    Pop-Location
}

if ($rc -ne 0) {
    Write-Host ''
    Write-Host "larp.exe exited with code $rc." -ForegroundColor Red
    Write-Host "Log saved to: $logPath" -ForegroundColor Yellow
}

exit $rc
