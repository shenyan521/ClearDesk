[CmdletBinding()]
param(
    [string]$TargetDir = 'target',
    [string]$OutputDir = '',
    [string]$Iscc = '',
    [string]$Cargo = (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'),
    [string]$AppId = 'ClearDesk.Desktop',
    [string]$ShortcutName = '格屿桌面',
    [string]$MsiUpgradeCode = '{EBA398BB-4D82-4ABA-970F-C30C8DDA719A}',
    [ValidateSet('lzma2', 'lzma2/normal', 'lzma2/fast', 'zip')]
    [string]$CompressionMode = 'lzma2/normal',
    [string]$OutputBaseFilename = '',
    [string]$CapturePluginDir = '',
    [switch]$LocalUnsigned,
    [switch]$TestMode,
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$absolutePathPattern = '^(?:[a-z]:[\\/]|\\\\)'
if ($Cargo -notmatch $absolutePathPattern -or !(Test-Path -LiteralPath $Cargo -PathType Leaf)) {
    throw 'Set -Cargo to an absolute path to cargo.exe.'
}
$cargoExe = (Resolve-Path -LiteralPath $Cargo).ProviderPath

. (Join-Path $PSScriptRoot 'common-licenses.ps1')

function Resolve-Iscc([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:INNO_ISCC) { $candidates += $env:INNO_ISCC }
    $candidates += @(
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe'
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and $candidate -match $absolutePathPattern -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    throw 'Could not locate Inno Setup compiler (ISCC.exe). Pass -Iscc <path> or set INNO_ISCC.'
}

$targetPath = if ([IO.Path]::IsPathRooted($TargetDir)) { $TargetDir } else { Join-Path $root $TargetDir }
$target = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($targetPath)
if (!$OutputDir) { $OutputDir = Join-Path $root 'dist' }
$outPath = if ([IO.Path]::IsPathRooted($OutputDir)) { $OutputDir } else { Join-Path $root $OutputDir }
$outFull = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($outPath)

$stageDir = Join-Path $env:TEMP ("cleardesk-installer-stage-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$tempOutDir = Join-Path $env:TEMP ("cleardesk-installer-out-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$tempIssDir = Join-Path $env:TEMP ("cleardesk-installer-iss-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$tempInnoDir = ''

Push-Location -LiteralPath $root
try {
    $signScript = Join-Path $PSScriptRoot 'sign-installer-artifact.ps1'
    if (!$TestMode -and !$LocalUnsigned -and !$env:CLEARDESK_SIGN_CERT) {
        throw 'Set CLEARDESK_SIGN_CERT to the code-signing PFX file for release builds.'
    }
    $signInstaller = !$LocalUnsigned -and [bool]$env:CLEARDESK_SIGN_CERT
    $isccExe = Resolve-Iscc $Iscc
    if ($isccExe -match '[^\x00-\x7F]') {
        $tempInnoDir = Join-Path $env:TEMP ("cleardesk-inno-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
        Copy-Item -LiteralPath (Split-Path -Parent $isccExe) -Destination $tempInnoDir -Recurse -Force
        Get-ChildItem -LiteralPath $tempInnoDir -Recurse -File | Unblock-File -ErrorAction SilentlyContinue
        $isccExe = Join-Path $tempInnoDir 'ISCC.exe'
    }
    $version = (Get-Content -Raw -LiteralPath (Join-Path $root 'VERSION')).Trim()
    if (!$OutputBaseFilename) { $OutputBaseFilename = "ClearDesk-$version-windows-x64-setup" }

    if (!$SkipBuild) {
        & $cargoExe build --locked --release --target-dir $target -p pecofence -p pecofence-cli -p cleardesk-mcp
        if ($LASTEXITCODE -ne 0) { throw "ClearDesk release build failed ($LASTEXITCODE)" }
    }

    $releaseDir = Join-Path $target 'release'
    if (!$CapturePluginDir) { $CapturePluginDir = Join-Path $releaseDir 'plugin' }
    $executables = @('cleardesk.exe', 'cleardesk-cli.exe', 'cleardesk-mcp.exe')
    foreach ($file in $executables) {
        $full = Join-Path $releaseDir $file
        if (!(Test-Path -LiteralPath $full -PathType Leaf)) {
            throw "Missing release executable: $full"
        }
        $prodVer = (Get-Item -LiteralPath $full).VersionInfo.ProductVersion
        if ($prodVer -ne $version) {
            throw "Executable version mismatch for ${file}: expected $version, found $prodVer"
        }
    }

    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
    New-Item -ItemType Directory -Path $tempOutDir -Force | Out-Null
    New-Item -ItemType Directory -Path $tempIssDir -Force | Out-Null
    New-Item -ItemType Directory -Path $outFull -Force | Out-Null

    foreach ($file in $executables) {
        Copy-Item -LiteralPath (Join-Path $releaseDir $file) -Destination $stageDir
    }
    Copy-Item -LiteralPath (Join-Path $root 'crates\app\assets\geyu.ico') -Destination (Join-Path $stageDir 'geyu.ico')
    $modelFiles = @('ocr-models/ppocr-v6/cls.lwm','ocr-models/ppocr-v6/det.lwm','ocr-models/ppocr-v6/rec.lwm',
        'ocr-models/ppocr-v6/ppocr_keys.txt','ocr-models/ppocr-v6/pack.id','translate/bergamot.dll',
        'translate/models/en-zh/config.intgemm8bitalpha.yml','translate/models/en-zh/lex.50.50.enzh.s2t.bin',
        'translate/models/en-zh/model.enzh.intgemm.alphas.bin','translate/models/en-zh/srcvocab.enzh.spm',
        'translate/models/en-zh/trgvocab.enzh.spm','translate/models/zh-en/config.intgemm8bitalpha.yml',
        'translate/models/zh-en/lex.50.50.zhen.s2t.bin','translate/models/zh-en/model.zhen.intgemm.alphas.bin',
        'translate/models/zh-en/vocab.zhen.spm')
    foreach ($dll in @('lw_ppocr_c','msvcp140','msvcp140_1','msvcp140_2','msvcp140_atomic_wait','msvcp140_codecvt_ids','vcruntime140','vcruntime140_1')) {
        $modelFiles += "ocr-runtime/ppocr-v6/$dll.dll"
    }
    foreach ($relative in $modelFiles) {
        $src = Get-Item -LiteralPath (Join-Path $CapturePluginDir $relative)
        if (!$src.Length) { throw "Empty plugin file: $relative" }
        $dst = Join-Path $stageDir "plugin/$relative"
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dst) | Out-Null
        Copy-Item -LiteralPath $src.FullName -Destination $dst
    }
    Copy-ThirdPartyLicenseFiles $root $stageDir
    Write-ThirdPartyLicenses $root (Join-Path $stageDir 'THIRD-PARTY-LICENSES.txt') $cargoExe

    # Stage Inno script, translations, marker, and icon into an ASCII directory with UTF-8 BOM.
    $utf8Bom = [Text.UTF8Encoding]::new($true)
    foreach ($name in @('cleardesk.iss', 'ChineseSimplified.isl')) {
        $src = Join-Path $root "packaging\inno\$name"
        $dst = Join-Path $tempIssDir $name
        [IO.File]::WriteAllText($dst, [IO.File]::ReadAllText($src, [Text.UTF8Encoding]::new($false)), $utf8Bom)
    }
    Copy-Item -LiteralPath (Join-Path $root 'packaging\inno\cleardesk-installed') -Destination (Join-Path $tempIssDir 'cleardesk-installed')
    $stagedIcon = Join-Path $tempIssDir 'geyu.ico'
    Copy-Item -LiteralPath (Join-Path $root 'crates\app\assets\geyu.ico') -Destination $stagedIcon

    $batteryShutdown = @'
$ErrorActionPreference = 'Stop'
$target = [IO.Path]::GetFullPath((Join-Path (Get-Location).ProviderPath 'x-battery.exe'))
foreach ($process in @(Get-Process -Name x-battery -ErrorAction SilentlyContinue)) {
    try {
        try {
            $null = $process.Handle
            $procPath = $process.Path
        } catch {
            continue
        }
        if (!$procPath -or ![string]::Equals([IO.Path]::GetFullPath($procPath), $target, [StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        if (!$process.CloseMainWindow() -or !$process.WaitForExit(3000)) {
            if (!$process.HasExited) {
                $process.Kill()
                $null = $process.WaitForExit(5000)
            }
        }
    } catch {
        if (!$process.HasExited) { throw }
    } finally {
        $process.Dispose()
    }
}
'@
    $batteryShutdownEncoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($batteryShutdown))

    $isccArgs = @(
        "/DPayloadDir=$stageDir",
        "/DAppVersion=$version",
        "/DOutputDir=$tempOutDir",
        "/DAppId=$AppId",
        "/DShortcutName=$ShortcutName",
        "/DMsiUpgradeCode=$MsiUpgradeCode",
        "/DCompressionMode=$CompressionMode",
        "/DOutputBaseFilename=$OutputBaseFilename",
        "/DSetupIconFile=$stagedIcon",
        "/DBatteryShutdownCommand=$batteryShutdownEncoded"
    )
    if ($TestMode) { $isccArgs += '/DTestMode' }
    if ($signInstaller) {
        $isccArgs += '/DSignInstaller'
        $isccArgs += '/SClearDesk=powershell.exe -NoProfile -ExecutionPolicy Bypass -File $q' + $signScript + '$q $f'
    }
    $isccArgs += (Join-Path $tempIssDir 'cleardesk.iss')

    Write-Host "Running ISCC: $isccExe"
    & $isccExe @isccArgs
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed ($LASTEXITCODE)" }

    $builtExe = Join-Path $tempOutDir "$OutputBaseFilename.exe"
    if (!(Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "Expected installer was not created: $builtExe"
    }

    & python -X utf8 (Join-Path $root 'scripts\set-installer-elevation.py') $builtExe
    if ($LASTEXITCODE -ne 0) { throw "Installer bootstrap elevation configuration failed ($LASTEXITCODE)" }
    if ($signInstaller) { & $signScript -Artifact $builtExe }

    $finalExe = Join-Path $outFull "$OutputBaseFilename.exe"
    Copy-Item -LiteralPath $builtExe -Destination $finalExe -Force

    if (!$LocalUnsigned) {
        $hash = (Get-FileHash -LiteralPath $finalExe -Algorithm SHA256).Hash.ToLowerInvariant()
        $shaFile = "$finalExe.sha256"
        [IO.File]::WriteAllText($shaFile, "$hash  $OutputBaseFilename.exe`n", [Text.UTF8Encoding]::new($false))
        Write-Host "SHA256:    $hash"
    }

    Write-Host "Installer: $finalExe"
    Write-Output $finalExe
} finally {
    Pop-Location
    foreach ($dir in @($stageDir, $tempOutDir, $tempIssDir, $tempInnoDir)) {
        if ($dir -and (Test-Path -LiteralPath $dir)) {
            Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
