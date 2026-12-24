param(
    [switch]$Force
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
$BinDir = Join-Path $Root "bin"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$Headers = @{ "User-Agent" = "YoutubeBrowser-Setup/1.0" }

# 1. yt-dlp (--onedir zip: yt-dlp_win.zip -> bin/yt-dlp/)
$YtDlpDir = Join-Path $BinDir "yt-dlp"
$YtDlpPath = Join-Path $YtDlpDir "yt-dlp.exe"
$LegacyOneFile = Join-Path $BinDir "yt-dlp.exe"
if ($Force -or -not (Test-Path $YtDlpPath)) {
    Write-Host "Fetching latest yt-dlp_win.zip (--onedir)..."
    $ytRel = Invoke-RestMethod -Uri "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest" -Headers $Headers
    $asset = $ytRel.assets | Where-Object { $_.name -eq "yt-dlp_win.zip" } | Select-Object -First 1
    if (-not $asset) { throw "yt-dlp_win.zip asset not found in latest release" }

    $TempZipDir = Join-Path $env:TEMP ("yb_ytdlp_" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $TempZipDir | Out-Null
    try {
        $ZipPath = Join-Path $TempZipDir $asset.name
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $ZipPath -Headers $Headers
        $ExtractDir = Join-Path $TempZipDir "extracted"
        Expand-Archive -Path $ZipPath -DestinationPath $ExtractDir -Force
        if (Test-Path $YtDlpDir) {
            Remove-Item -Recurse -Force $YtDlpDir
        }
        $InnerExe = Get-ChildItem -Path $ExtractDir -Recurse -Filter "yt-dlp.exe" | Select-Object -First 1
        if (-not $InnerExe) { throw "yt-dlp.exe not found inside yt-dlp_win.zip" }
        Move-Item -Path $InnerExe.Directory.FullName -Destination $YtDlpDir
        if (Test-Path $LegacyOneFile) {
            Remove-Item -Force $LegacyOneFile -ErrorAction SilentlyContinue
        }
        Write-Host "Saved: $YtDlpPath"
    } finally {
        Remove-Item -Recurse -Force $TempZipDir -ErrorAction SilentlyContinue
    }
} else {
    Write-Host "Already exists: $YtDlpPath"
}

# 2. libmpv-2.dll (from shinchiro/mpv-winbuild-cmake mpv-dev-x86_64)
$LibMpvPath = Join-Path $BinDir "libmpv-2.dll"
if ($Force -or -not (Test-Path $LibMpvPath)) {
    Write-Host "Fetching latest libmpv-2.dll..."
    $mpvRel = Invoke-RestMethod -Uri "https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest" -Headers $Headers
    $asset = $mpvRel.assets | Where-Object { $_.name -match '^mpv-dev-x86_64-\d+.*\.7z$' } | Select-Object -First 1
    if (-not $asset) { throw "mpv-dev-x86_64 asset not found in latest release" }

    $TempDir = Join-Path $env:TEMP ("yb_mpv_" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force -Path $TempDir | Out-Null
    try {
        $ArchivePath = Join-Path $TempDir $asset.name
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $ArchivePath -Headers $Headers

        $SevenZip = "C:\Program Files\7-Zip\7z.exe"
        if (Test-Path $SevenZip) {
            & $SevenZip e $ArchivePath "libmpv-2.dll" "-o$BinDir" -y | Out-Null
        } else {
            Push-Location $TempDir
            try {
                & tar -xf $ArchivePath
                $found = Get-ChildItem -Path $TempDir -Recurse -Filter "libmpv-2.dll" | Select-Object -First 1
                if (-not $found) { throw "libmpv-2.dll not found in archive" }
                Copy-Item $found.FullName $LibMpvPath -Force
            } finally {
                Pop-Location
            }
        }
        if (-not (Test-Path $LibMpvPath)) {
            throw "Failed to extract libmpv-2.dll"
        }
        Write-Host "Saved: $LibMpvPath"
    } finally {
        Remove-Item -Recurse -Force $TempDir -ErrorAction SilentlyContinue
    }
} else {
    Write-Host "Already exists: $LibMpvPath"
}

Write-Host "Done! Runtime dependencies are ready in $BinDir"
