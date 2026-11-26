$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

$root = Split-Path -Parent $PSScriptRoot
$nativeDir = Join-Path $root 'native'
$releaseDir = Join-Path $root 'release'
$portableDir = Join-Path $releaseDir 'SpecTerm-Portable'
$portableZip = Join-Path $releaseDir 'SpecTerm-Portable.zip'
$stageDir = Join-Path $releaseDir '_installer_stage'
$issPath = Join-Path $root 'installer\SpecTerm.iss'
$isccCandidates = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
    (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe')
)
$iscc = $isccCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) {
    $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($cmd) { $iscc = $cmd.Source }
}

if (-not $iscc) {
    throw "ISCC.exe (Inno Setup 6) not found. Install Inno Setup 6 and retry."
}

# 1. Stop any running SpecTerm / legacy binary, run unit tests, and build fresh optimized release binary
Get-Process specterm,spectre-term -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 250

Write-Host "=== Step 1: Running Rust unit tests ==="
Push-Location $nativeDir
try {
    & cargo test --bin specterm
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed!" }

    Write-Host "=== Step 2: Building optimized release specterm.exe ==="
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed!" }
} finally {
    Pop-Location
}

$builtExe = Join-Path $nativeDir 'target\release\specterm.exe'
Copy-Item -Force $builtExe (Join-Path $root 'specterm.exe')
# Remove old misnamed files cleanly
Remove-Item -Force (Join-Path $root 'spectre-term.exe') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $root 'installer\SpectreTerm.iss') -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force (Join-Path $releaseDir 'SpectreTerm-Portable') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $releaseDir 'SpectreTerm-Portable.zip') -ErrorAction SilentlyContinue
Remove-Item -Force (Join-Path $releaseDir 'SpectreTerm-Setup.exe') -ErrorAction SilentlyContinue

# 2. Clean & stage clean runtime files (ZERO source files, ZERO native/target!)
Write-Host "=== Step 3: Staging clean runtime files (Portable & Installer) ==="
if (Test-Path $portableDir) { Remove-Item -Recurse -Force $portableDir }
if (Test-Path $portableZip) { Remove-Item -Force $portableZip }
if (Test-Path $stageDir)    { Remove-Item -Recurse -Force $stageDir }
New-Item -ItemType Directory -Force -Path $portableDir | Out-Null
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

function Copy-RuntimePayload([string]$dest) {
    Copy-Item -Force $builtExe (Join-Path $dest 'specterm.exe')
    Copy-Item -Force (Join-Path $root '.spectre_rc') (Join-Path $dest '.spectre_rc')
    Copy-Item -Recurse -Force (Join-Path $root 'conpty') (Join-Path $dest 'conpty')
    $srcGit = Join-Path $root 'git-bash'
    $dstGit = Join-Path $dest 'git-bash'
    & robocopy $srcGit $dstGit /E /NFL /NDL /NJH /NJS /NC /NS /NP /MT:16 | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy failed with exit code $LASTEXITCODE" }
}

Copy-RuntimePayload $stageDir
Copy-RuntimePayload $portableDir

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText((Join-Path $portableDir 'portable.mode'), "SpecTerm Portable Mode: settings & .spectre_rc stay inside this folder.`r`n", $utf8NoBom)
$portableCfg = @'
{
  "fontSize": 14,
  "glassOpacity": 0.86,
  "scrollback": 5000,
  "defaultShell": "git-bash",
  "inheritCwd": true,
  "confirmCloseBusyTab": true,
  "minimizeEffect": "liquid-genie",
  "promptName": "VECNA"
}
'@
[System.IO.File]::WriteAllText((Join-Path $portableDir 'config.json'), $portableCfg, $utf8NoBom)

$portableReadme = @'
SpecTerm Portable
=================
1. Double-click specterm.exe to launch (includes embedded fonts, ConPTY, and full Git Bash).
2. Because portable.mode is present, all settings stay right here in config.json (zero traces left on the PC).
3. To change your symbol header username, edit "promptName" in config.json (letters, numbers, and "_" only, max 16 chars).
4. Right-click inside the terminal for Copy, Paste, Splits, Shells, Minimize Effects, and Explorer Context Menu toggle.
'@
[System.IO.File]::WriteAllText((Join-Path $portableDir 'README.txt'), $portableReadme, $utf8NoBom)

# 3. Create SpecTerm-Portable.zip (Fastest compression = ~10x faster build, still ~170 MB)
Write-Host "=== Step 4: Creating SpecTerm-Portable.zip ==="
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $portableDir,
    $portableZip,
    [System.IO.Compression.CompressionLevel]::Fastest,
    $true
)

# 4. Compile Inno Setup Installer (SpecTerm-Setup.exe)
Write-Host "=== Step 5: Compiling SpecTerm-Setup.exe via Inno Setup 6 ==="
& $iscc $issPath
if ($LASTEXITCODE -ne 0) { throw "ISCC.exe failed with exit code $LASTEXITCODE" }

Remove-Item -Recurse -Force $stageDir

$pDirMB = [Math]::Round(((Get-ChildItem $portableDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB), 2)
$pZipMB = [Math]::Round(((Get-Item $portableZip).Length / 1MB), 2)
$setupExe = Join-Path $releaseDir 'SpecTerm-Setup.exe'
$setupMB = [Math]::Round(((Get-Item $setupExe).Length / 1MB), 2)

Write-Host ""
Write-Host "=== RELEASE BUILD COMPLETE ==="
Write-Host ("Portable Folder : {0} ({1} MB)" -f $portableDir, $pDirMB)
Write-Host ("Portable ZIP    : {0} ({1} MB)" -f $portableZip, $pZipMB)
Write-Host ("Windows Setup   : {0} ({1} MB)" -f $setupExe, $setupMB)
