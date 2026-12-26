# Build the installer (setup.exe), its update signature and latest.json, and
# copy them to -Out (docs/releasing.md).
#
#   powershell -ExecutionPolicy Bypass -File tools\build.ps1 -Out target\release-out
#
# What is given here, not written in the repo (the names may still change):
#   -ReleaseRepo / RELEASE_REPO          owner/name of the repo whose GitHub Releases hold the
#                                        installers; the app asks its latest.json for updates
#   -UpdateUrl / UPDATE_URL              another update URL (a local test: http://127.0.0.1:…)
#   -DownloadBase / DOWNLOAD_BASE        where setup.exe will be (latest.json's "url"); default:
#                                        the release of this version, or next to -UpdateUrl
#   -ProductName / APP_PRODUCT_NAME      the installer's product name; default: tauri.conf.json's
#   -MpvDir / MPV_DIR                    the folder with mpv.exe to put in the installer
# Neither repo nor URL given: the app gets the placeholder URL and never asks for updates.
#
# -Out: never the repo or one of its source trees (refused before anything is built). Next to
# setup.exe it gets a copy of the program with mpv-config\ beside it; an mpv-config\ already there is
# replaced only when it is this script's own untouched output (see tools\build-lib.ps1).
#
# The update signing key: TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD when
# set (GitHub Actions), otherwise read from Doppler (-DopplerProject/-DopplerConfig, or
# SIGNING_DOPPLER_PROJECT/SIGNING_DOPPLER_CONFIG) for this
# build only. Neither is ever printed or written to a file.
#
# WebView2: Microsoft's bootstrapper goes inside the installer (embedBootstrapper; the installer
# never downloads it). It is downloaded here over https into target\webview2 (kept for the next
# build), and its Microsoft Authenticode signature is checked before every build; the installer
# template only takes the file this script checked (ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER).

param(
    [Parameter(Mandatory = $true)] [string] $Out,
    [string] $ReleaseRepo = $env:RELEASE_REPO,
    [string] $UpdateUrl = $env:UPDATE_URL,
    [string] $DownloadBase = $env:DOWNLOAD_BASE,
    [string] $ProductName = $env:APP_PRODUCT_NAME,
    [string] $MpvDir = $env:MPV_DIR,
    [string] $NotesFile = "",
    [string] $DopplerProject = $env:SIGNING_DOPPLER_PROJECT,
    [string] $DopplerConfig = $env:SIGNING_DOPPLER_CONFIG,
    [string] $DopplerKey = "ANIME_DESKTOP_UPDATER_PRIVATE_KEY",
    [string] $DopplerPassword = "ANIME_DESKTOP_UPDATER_KEY_PASSWORD",
    [double] $MinFreeGB = 2.0,
    [int] $Jobs = 2
)
$ErrorActionPreference = "Stop"

function Assert-BuildMemory {
    $free = (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB
    Write-Output "free memory: $([math]::Round($free, 2)) GB"
    if ($free -lt $MinFreeGB) { throw "only $free GB free (need $MinFreeGB GB): not building now" }
}

$repo = Split-Path -Parent $PSScriptRoot
Set-Location $repo

function Write-Utf8([string] $path, [string] $text) {
    [System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding $false))
}

# ---- the version: Cargo.toml's [workspace.package] (tauri.conf.json has none, so it is the app's)
$cargo = Get-Content (Join-Path $repo "Cargo.toml") -Raw
if ($cargo -notmatch '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw "no version in Cargo.toml [workspace.package]" }
$version = $Matches[1]
$conf = Get-Content (Join-Path $repo "src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json
$product = if ($ProductName) { $ProductName } else { $conf.productName }
Write-Output "version $version, product name $product"

# ---- where the output goes (phase 3 OSC fix 2, review 2 H2): resolved and checked now, before anything
# is built — never the repo or a source tree, so the program copy can
# never land on, or take the place of, the source mpv-config (tools\build-lib.ps1)
. (Join-Path $PSScriptRoot "build-lib.ps1")
$outDir = Resolve-OutDir $Out $repo
Write-Output "output folder $outDir"

# ---- the update URL
$urlFromRepo = $false
if (-not $UpdateUrl -and $ReleaseRepo) {
    $urlFromRepo = $true
    if ($ReleaseRepo -notmatch '^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$') { throw "RELEASE_REPO must be owner/name: $ReleaseRepo" }
    $UpdateUrl = "https://github.com/$ReleaseRepo/releases/latest/download/latest.json"
}
$insecure = $false
if ($UpdateUrl) {
    $u = [Uri] $UpdateUrl
    if ($u.Scheme -eq "http") {
        # plain http only for a test server on this computer
        if ($u.Host -ne "127.0.0.1" -and $u.Host -ne "localhost") { throw "an update URL must be https (http only for 127.0.0.1): $UpdateUrl" }
        $insecure = $true
        Write-Warning "test build: updates over plain http from $UpdateUrl"
    } elseif ($u.Scheme -ne "https") { throw "an update URL must be https: $UpdateUrl" }
    if (-not $DownloadBase -and $urlFromRepo) {
        $DownloadBase = "https://github.com/$ReleaseRepo/releases/download/v$version"
    }
    Write-Output "update URL $UpdateUrl"
} else {
    Write-Warning "no RELEASE_REPO or UPDATE_URL: this build never asks for updates (placeholder URL)"
}

# ---- mpv for the installer (mpv\mpv.exe next to the app, docs §1)
if (-not $MpvDir) { $MpvDir = Join-Path $env:USERPROFILE "scoop\apps\mpv\current" }
$mpvExe = Join-Path $MpvDir "mpv.exe"
if (-not (Test-Path $mpvExe)) { throw "no mpv.exe in $MpvDir (give -MpvDir or MPV_DIR)" }
$mpvExe = (Resolve-Path $mpvExe).Path
$resources = @{ $mpvExe = "mpv/mpv.exe" }
$mpvLicense = Join-Path $MpvDir "LICENSE.GPL"
# what the program contains, with the licence texts (tools\third_party_licenses.py)
$resources[(Join-Path $repo "THIRD-PARTY-LICENSES.txt")] = "THIRD-PARTY-LICENSES.txt"
if (-not (Test-Path $mpvLicense)) { throw "no LICENSE.GPL in ${MpvDir}: mpv is only shipped with its license" }
$resources[(Resolve-Path $mpvLicense).Path] = "mpv/LICENSE.GPL"
Write-Output "mpv $mpvExe ($((Get-Item $mpvExe).VersionInfo.ProductVersion))"

# ---- the app's own mpv configuration (phase 3 OSC): mpv-config\ next to the app, file by file
# (the control bar script, input.conf, mpv.conf, the Anime4K shaders and their license)
$mpvConfig = Join-Path $repo "src-tauri\mpv-config"
# every file the bar needs (the same list as osc::REQUIRED; the app refuses a folder missing any,
# so the installer never ships half a bar — phase 3 OSC fix 1, review H2)
$requiredConfig = @(
    "scripts/aniwhale.lua",
    "mpv.conf",
    "input.conf",
    "shaders/anime4k/Anime4K_Clamp_Highlights.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_M.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_VL.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_M.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_VL.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_S.glsl",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x2.glsl",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x4.glsl"
)
function Assert-MpvConfigComplete([string] $dir, [string] $what) {
    foreach ($r in $requiredConfig) {
        if (-not (Test-Path (Join-Path $dir $r) -PathType Leaf)) { throw "$what is missing $r : the control bar would be incomplete" }
    }
}
Assert-MpvConfigComplete $mpvConfig "src-tauri\mpv-config"
$configFiles = Get-ChildItem $mpvConfig -Recurse -File
foreach ($f in $configFiles) {
    $rel = $f.FullName.Substring($mpvConfig.Length + 1).Replace("\", "/")
    $resources[$f.FullName] = "mpv-config/$rel"
}
Write-Output "mpv-config: $($configFiles.Count) files"

# Cargo locks only one target directory. Coordinate installer builds across
# checkouts in this Windows session, after read-only validation and through output copies.
$buildSlot = [System.Threading.Mutex]::new($false, 'Local\AniWhale.InstallerBuild')
$ownsSlot = $false
try {
    try {
        $ownsSlot = $buildSlot.WaitOne(0)
        if (-not $ownsSlot) {
            Write-Output "Waiting for the other AniWhale installer build to finish..."
            $ownsSlot = $buildSlot.WaitOne()
        }
    } catch [System.Threading.AbandonedMutexException] {
        # Windows grants ownership to the waiter if the previous process died.
        $ownsSlot = $true
    }
    Assert-BuildMemory

# A queued build may have waited while an output path changed.
$outDir = Resolve-OutDir $Out $repo
$manifest = Get-UpdateManifestPath $outDir $UpdateUrl

# ---- the WebView2 bootstrapper put in the installer (docs §1): Microsoft's, checked
# Microsoft's code-signing roots (Microsoft Root Certificate Authority 2010 and 2011, Microsoft
# Identity Verification Root Certificate Authority 2020): the signature's chain must end in one
$MicrosoftRoots = @(
    "3B1EFD3A66EA28B16697394703A72CA340A05BD5",
    "8F43288AD272F3103B6FB1428485EA3014C0BCFE",
    "F40042E2E5F7E8EF8189FED15519AECE42C3BFA2"
)
function Assert-MicrosoftSigned([string] $path) {
    $sig = Get-AuthenticodeSignature -FilePath $path
    if ($sig.Status -ne [System.Management.Automation.SignatureStatus]::Valid -or $sig.SignatureType -ne "Authenticode") {
        throw "the WebView2 bootstrapper $path is not validly signed ($($sig.Status): $($sig.StatusMessage)); delete it and build again"
    }
    $cert = $sig.SignerCertificate
    if ($cert.Subject -ne "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US") {
        throw "the WebView2 bootstrapper $path is signed by $($cert.Subject), not Microsoft Corporation"
    }
    $chain = New-Object System.Security.Cryptography.X509Certificates.X509Chain
    # the signature itself was checked above (with its timestamp); here only where the chain ends
    $chain.ChainPolicy.RevocationMode = [System.Security.Cryptography.X509Certificates.X509RevocationMode]::NoCheck
    $chain.ChainPolicy.VerificationFlags = [System.Security.Cryptography.X509Certificates.X509VerificationFlags]::IgnoreNotTimeValid
    if (-not $chain.Build($cert)) { throw "the WebView2 bootstrapper's certificate chain does not build" }
    $root = $chain.ChainElements[$chain.ChainElements.Count - 1].Certificate
    if ($MicrosoftRoots -notcontains $root.Thumbprint) {
        throw "the WebView2 bootstrapper's signature ends in $($root.Subject) ($($root.Thumbprint)), not a Microsoft root"
    }
    $info = (Get-Item $path).VersionInfo
    if ($info.CompanyName -ne "Microsoft Corporation" -or $info.ProductName -ne "Microsoft Edge Update") {
        throw "$path is not the WebView2 bootstrapper ($($info.CompanyName) / $($info.ProductName))"
    }
    Write-Output "WebView2 bootstrapper: Authenticode valid, $($cert.Subject), root $($root.Subject), version $($info.ProductVersion)"
}
$wv2 = Join-Path $repo "target\webview2\MicrosoftEdgeWebview2Setup.exe"
if (-not (Test-Path $wv2)) {
    New-Item -ItemType Directory -Force -Path (Split-Path $wv2) | Out-Null
    $part = "$wv2.part"
    Write-Output "downloading the WebView2 bootstrapper (https, Microsoft)"
    $ProgressPreference = "SilentlyContinue"
    Invoke-WebRequest "https://go.microsoft.com/fwlink/p/?LinkId=2124703" -OutFile $part -UseBasicParsing
    Assert-MicrosoftSigned $part
    Move-Item $part $wv2 -Force
}
Assert-MicrosoftSigned $wv2
$wv2Hash = (Get-FileHash $wv2 -Algorithm SHA256).Hash
Write-Output "WebView2 bootstrapper sha256 $wv2Hash"

# ---- what this build adds to tauri.conf.json (merged by `cargo tauri build --config`)
$updater = @{}
if ($UpdateUrl) { $updater.endpoints = @($UpdateUrl) }
if ($insecure) { $updater.dangerousInsecureTransportProtocol = $true }
$extra = @{ bundle = @{ resources = $resources } }
if ($updater.Count) { $extra.plugins = @{ updater = $updater } }
if ($ProductName) {
    # the program keeps its file name (the one-app check and the data folder do not move)
    $extra.productName = $ProductName
    $extra.mainBinaryName = "anime-desktop"
}
$buildConf = Join-Path $repo "target\build-config.json"
New-Item -ItemType Directory -Force -Path (Split-Path $buildConf) | Out-Null
Write-Utf8 $buildConf ($extra | ConvertTo-Json -Depth 8)

# Setup may have downloaded the bootstrapper. Recheck before loading signing
# material and starting compilation.
Assert-BuildMemory

# ---- the signing key: from the environment (CI), or from Doppler for this build only
$fromDoppler = $false
if (-not $env:TAURI_SIGNING_PRIVATE_KEY) {
    if (-not $DopplerProject -or -not $DopplerConfig) { throw "no signing key: set TAURI_SIGNING_PRIVATE_KEY (and its password), or give -DopplerProject and -DopplerConfig" }
    $env:TAURI_SIGNING_PRIVATE_KEY = (& doppler secrets get $DopplerKey --project $DopplerProject --config $DopplerConfig --plain | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or -not $env:TAURI_SIGNING_PRIVATE_KEY) { throw "could not read $DopplerKey from Doppler ($DopplerProject/$DopplerConfig)" }
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = (& doppler secrets get $DopplerPassword --project $DopplerProject --config $DopplerConfig --plain | Out-String).Trim()
    if ($LASTEXITCODE -ne 0) { throw "could not read $DopplerPassword from Doppler" }
    $fromDoppler = $true
    Write-Output "signing key: Doppler $DopplerProject/$DopplerConfig"
} else {
    Write-Output "signing key: from the environment"
}

$env:CARGO_BUILD_JOBS = "$Jobs"
$bundleDir = Join-Path $repo "target\release\bundle\nsis"
if (Test-Path $bundleDir) { Remove-Item (Join-Path $bundleDir "*") -Force -ErrorAction SilentlyContinue }
# the installer template takes the bootstrapper from here (and refuses to build without it)
$env:ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER = $wv2
try {
    Push-Location (Join-Path $repo "src-tauri")
    try {
        cargo tauri build --config $buildConf
        if ($LASTEXITCODE -ne 0) { throw "cargo tauri build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
    # what went into the installer is still the file checked above
    if ((Get-FileHash $wv2 -Algorithm SHA256).Hash -ne $wv2Hash) { throw "the WebView2 bootstrapper changed during the build" }
} finally {
    Remove-Item Env:CARGO_BUILD_JOBS -ErrorAction SilentlyContinue
    Remove-Item Env:ANIME_DESKTOP_WEBVIEW2_BOOTSTRAPPER -ErrorAction SilentlyContinue
    if ($fromDoppler) {
        Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
        Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
    }
}

# ---- the installer, its signature, latest.json
$setup = Get-ChildItem $bundleDir -Filter "*_${version}_x64-setup.exe" | Select-Object -First 1
if (-not $setup) { throw "no setup.exe for $version in $bundleDir" }
$sigFile = "$($setup.FullName).sig"
if (-not (Test-Path $sigFile)) { throw "no update signature $sigFile (is bundle.createUpdaterArtifacts on?)" }
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
Copy-Item $setup.FullName, $sigFile $outDir -Force
$artifacts = @((Join-Path $outDir $setup.Name), (Join-Path $outDir "$($setup.Name).sig"))
# ---- a copy of the program as installed, for a run without the installer: the exe with
# mpv-config\ beside it. A release program takes ANIME_DESKTOP_MPV_CONFIG first when it is set and
# not empty, then the mpv-config\ next to it, never the source tree (src-tauri\src\osc.rs
# candidates; review H2): start it without that variable. mpv itself is not copied here (only the
# installer carries mpv\), so this copy finds no bundled mpv beside it. Fix 2
# (review 2 H2): prepared in a new folder of this run, checked there, then put in place; an
# mpv-config\ already in the output folder is replaced only when it is this script's own untouched
# output (its manifest matches every file) — anything else stops the script and is left as it is
$exe = Join-Path $repo "target\release\anime-desktop.exe"
if (-not (Test-Path $exe)) { throw "no $exe after the build" }
$outConfig = Copy-ProgramBeside -OutDir $outDir -Exe $exe -MpvConfig $mpvConfig -Verify { param($dir) Assert-MpvConfigComplete $dir "the program copy's mpv-config" }
Assert-MpvConfigComplete $outConfig "$outConfig"
Write-Output "program copy: $(Join-Path $outDir 'anime-desktop.exe') with mpv-config\ ($((Get-ChildItem $outConfig -Recurse -File).Count) files)"
if ($UpdateUrl) {
    if (-not $NotesFile) { $NotesFile = Join-Path $repo "docs\release-notes\$version.md" }
    $notes = if (Test-Path $NotesFile) { (Get-Content $NotesFile -Raw -Encoding UTF8).Trim() } else { "" }
    $latest = [ordered]@{
        version = $version
        notes = $notes
        pub_date = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
        platforms = [ordered]@{
            "windows-x86_64" = [ordered]@{
                signature = (Get-Content $sigFile -Raw).Trim()
                url = Get-InstallerUrl $u $DownloadBase $setup.Name
            }
        }
    }
    Write-Utf8 $manifest ($latest | ConvertTo-Json -Depth 8)
    $artifacts += $manifest
}
Get-Item -LiteralPath $artifacts | ForEach-Object { "{0}  {1} bytes  sha256 {2}" -f $_.Name, $_.Length, (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash }
} finally {
    if ($ownsSlot) { $buildSlot.ReleaseMutex() }
    $buildSlot.Dispose()
}
