function Get-XBatteryRelease([string]$RepoRoot, [string]$TargetDir, [bool]$SkipBuild, [string]$CargoExe = 'cargo') {
    $sourceDir = Join-Path $RepoRoot 'third_party/x-battery/source'
    $componentTarget = Join-Path $TargetDir 'x-battery'
    if (!$SkipBuild) {
        Push-Location -LiteralPath $sourceDir
        try {
            & $CargoExe build --locked --release --target x86_64-pc-windows-msvc --target-dir $componentTarget --bin x-battery
            if ($LASTEXITCODE -ne 0) { throw "X-Battery release build failed ($LASTEXITCODE)" }
        } finally {
            Pop-Location
        }
    }
    $binary = Join-Path $componentTarget 'x86_64-pc-windows-msvc/release/x-battery.exe'
    if (!(Test-Path -LiteralPath $binary -PathType Leaf)) { throw "Missing X-Battery release executable: $binary" }
    return $binary
}

function Copy-ThirdPartyLicenseFiles([string]$RepoRoot, [string]$DestDir) {
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'LICENSE') -Destination $DestDir
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'third_party/x-battery/LICENSE') -Destination (Join-Path $DestDir 'LICENSE-X-Battery.txt')
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'third_party/x-battery/THIRD_PARTY_NOTICES.md') -Destination (Join-Path $DestDir 'THIRD-PARTY-X-Battery.md')
    $componentSource = Join-Path $RepoRoot 'third_party/x-battery'
    & "$env:SystemRoot/System32/tar.exe" -a -cf (Join-Path $DestDir 'X-Battery-source.zip') -C $componentSource reader source/.cargo source/assets source/src source/vendor source/msix source/Cargo.toml source/Cargo.lock source/build.rs source/LICENSE source/THIRD_PARTY_NOTICES.md
    if ($LASTEXITCODE -ne 0) { throw 'Could not package the corresponding X-Battery source' }
    $sourceInfo = Get-Content -Raw -LiteralPath (Join-Path $RepoRoot 'third_party/x-battery/SOURCE.txt') -Encoding UTF8
    $sourceInfo = $sourceInfo -replace '(?m)^SHA-256 .*$', ''
    Set-Content -LiteralPath (Join-Path $DestDir 'SOURCE-X-Battery.txt') -Encoding UTF8 -Value ($sourceInfo.TrimEnd() + "`r`nClearDesk uses the embedded x-battery-reader library.")
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'NOTICE') -Destination $DestDir
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'third_party\clipboardx\LICENSE-MIT') -Destination (Join-Path $DestDir 'LICENSE-ClipboardX.txt')
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'third_party\snowair\LICENSE') -Destination (Join-Path $DestDir 'LICENSE-SnowAir.txt')
    Copy-Item -LiteralPath (Join-Path $RepoRoot 'third_party\snowair\NOTICE') -Destination (Join-Path $DestDir 'NOTICE-SnowAir.txt')
}

function Write-ThirdPartyLicenses([string]$RepoRoot, [string]$DestFile, [string]$CargoExe = 'cargo') {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $metadataJson = & $CargoExe metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Could not read Cargo licenses ($LASTEXITCODE)" }
    $metadata = $metadataJson | ConvertFrom-Json
    $notices = [System.Collections.Generic.List[string]]::new()
    $notices.Add('ClearDesk (格屿桌面) native edition - Third-party dependency notices')
    foreach ($package in ($metadata.packages | Sort-Object name, version)) {
        if ($package.id -in $metadata.workspace_members) { continue }
        $notices.Add("`n$($package.name) $($package.version) - $($package.license)")
        $directory = Split-Path -Parent $package.manifest_path
        $licenseFiles = @(Get-ChildItem -LiteralPath $directory -File |
            Where-Object { $_.Name -match '^(LICENSE|COPYING|NOTICE)' } |
            ForEach-Object FullName)
        if ($package.license_file) { $licenseFiles += Join-Path $directory $package.license_file }
        foreach ($path in ($licenseFiles | Sort-Object -Unique)) {
            if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing license file: $path" }
            $notices.Add("`n$(Split-Path -Leaf $path)`n$([IO.File]::ReadAllText($path))")
        }
    }
    $bundled = @(
        'clipboardx/LICENSE-MIT', 'ling/LICENSE', 'ling/yoga/LICENSE', 'zxing/LICENSE',
        'libwebp/COPYING', 'libwebp/PATENTS', 'snowair/Native/Src/Win/cgif/LICENSE'
    )
    foreach ($rel in $bundled) {
        $full = Join-Path $RepoRoot "third_party/$rel"
        if (!(Test-Path -LiteralPath $full -PathType Leaf)) { throw "Missing license file: $full" }
        $notices.Add("`n$rel`n$([IO.File]::ReadAllText($full))")
    }
    [IO.File]::WriteAllLines($DestFile, $notices.ToArray(), [Text.UTF8Encoding]::new($false))
}
