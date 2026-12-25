# Build the mpv.exe that goes into the installer, and pack the complete source it was built from.
#
# mpv is GPL: whoever hands out mpv.exe also offers the source of exactly that program, FFmpeg and the
# other libraries in it included. Upstream's own Windows downloads are built from whatever those
# projects' newest source was that day and do not come with it, so we build with upstream's script
# (ci/build-win32.ps1) and keep everything it fetched.
#
# Run by .github/workflows/mpv.yml inside a Visual Studio developer shell. -Out gets:
#   mpv-<version>-<revision>-x86_64.zip          mpv.exe, mpv.com, LICENSE.GPL, SOURCES.txt
#   mpv-<version>-<revision>-source.tar.gz       the whole source tree, how to build it, SOURCES.txt
#   SHA256SUMS.txt
param(
    [Parameter(Mandatory = $true)] [string] $Out,
    [Parameter(Mandatory = $true)] [string] $Work,
    [Parameter(Mandatory = $true)] [string] $Version,
    [Parameter(Mandatory = $true)] [string] $Commit,
    [Parameter(Mandatory = $true)] [string] $Revision
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
Set-StrictMode -Version Latest

$here = $PSScriptRoot
New-Item -ItemType Directory -Force -Path $Out, $Work | Out-Null
$Out = (Resolve-Path $Out).Path
$Work = (Resolve-Path $Work).Path
$name = "mpv-$Version-$Revision"
$src = Join-Path $Work "$name-source"

git clone --quiet --depth 1 --branch "v$Version" https://github.com/mpv-player/mpv $src
$head = (git -C $src rev-parse HEAD).Trim()
if ($head -ne $Commit) { throw "mpv v$Version is $head now, not $Commit" }

# ---- what the app does not use is left out of upstream's script
$script = Join-Path $src "ci/build-win32.ps1"
$text = [IO.File]::ReadAllText($script).Replace("`r`n", "`n")
foreach ($change in @(
        # Vulkan: the app draws with Direct3D 11; without it mpv.exe needs no vulkan-1.dll next to it
        @("-Dvulkan=enabled ``", "-Dvulkan=disabled ``"),
        @("-Dlibplacebo:vulkan=enabled ``", "-Dlibplacebo:vulkan=disabled ``"),
        @("-Dffmpeg:vulkan=auto ``", "-Dffmpeg:vulkan=disabled ``"),
        @("cp ./build/subprojects/vulkan-loader/vulkan.dll ./build/vulkan-1.dll`n", ""),
        # the C and C++ runtime goes into mpv.exe: not every Windows has the Visual C++ one
        @("meson setup build ```n", "meson setup build ```n    -Db_vscrt=mt ```n"),
        # subrandr (YouTube's subtitle format): a Rust library that needs a nightly compiler
        @("-Dsubrandr=enabled ``", "-Dsubrandr=disabled ``")
    )) {
    $parts = $text.Split([string[]] @($change[0]), [StringSplitOptions]::None)
    if ($parts.Count -ne 2) { throw "ci/build-win32.ps1 has '$($change[0])' $($parts.Count - 1) times, expected once" }
    $text = $parts[0] + $change[1] + $parts[1]
}
[IO.File]::WriteAllText($script, $text)
# the script only fetches subrandr when this folder is missing
New-Item -ItemType Directory -Force -Path (Join-Path $src "subprojects/subrandr") | Out-Null

Push-Location $src
try {
    meson wrap update-db
    foreach ($wrap in "expat", "harfbuzz", "libpng", "zlib") { meson wrap install $wrap }
    & $script
} finally { Pop-Location }

# ---- the program: what it can do, and that it needs nothing but Windows
$build = Join-Path $Work "$name-build"
Move-Item (Join-Path $src "build") $build
$exe = Join-Path $build "mpv.exe"
$com = Join-Path $build "mpv.com"
$about = (& $com --no-config --version) -join "`n"
Write-Output $about
if ($about -notmatch [regex]::Escape("v$Version")) { throw "not mpv v$Version" }
foreach ($ask in @(
        @("--vo=help", "gpu-next"), @("--gpu-context=help", "d3d11"), @("--ao=help", "wasapi"), @("--hwdec=help", "d3d11va"),
        @("--vd=help", "libdav1d"), @("--vd=help", "hevc"), @("--ad=help", "flac"), @("--ad=help", "opus"),
        @("--list-protocols", "https://"), @("--list-options", "--input-ipc-server")
    )) {
    $said = (& $com --no-config $ask[0]) -join "`n"
    if (-not $said.Contains($ask[1])) { throw "mpv $($ask[0]) does not name $($ask[1]):`n$said" }
}
# the app's control bar is a Lua script: one has to run
$lua = Join-Path $Work "runs.lua"
[IO.File]::WriteAllText($lua, "require 'mp.assdraw'`nprint('lua runs in mpv ' .. mp.get_property('mpv-version'))`nmp.command('quit')`n")
$heard = Join-Path $Work "runs.txt"
$run = Start-Process $com -ArgumentList "--no-config", "--idle=yes", "--vo=null", "--ao=null", "--script=`"$lua`"" -RedirectStandardOutput $heard -NoNewWindow -PassThru
if (-not $run.WaitForExit(60000)) {
    # a script that does not load never says quit
    Get-Process mpv -ErrorAction SilentlyContinue | Stop-Process -Force
    throw "mpv runs no Lua script (60 s):`n$(Get-Content $heard -Raw)"
}
$said = [string] (Get-Content $heard -Raw)
if (-not $said.Contains("lua runs in mpv")) { throw "mpv runs no Lua script:`n$said" }

# DLLs that are part of every Windows 10 (1903 and later) and 11, the N editions included (those have no
# Media Foundation: mf*.dll). Anything else, such as a compiler's runtime or vulkan-1.dll, may be on this
# machine and missing on a member's
$windowsDlls = "advapi32", "avrt", "bcrypt", "bcryptprimitives", "cfgmgr32", "crypt32", "d3d11", "dwmapi", "dwrite", "dxgi", "gdi32", "icu", "imm32",
    "iphlpapi", "kernel32", "ncrypt", "normaliz", "ntdll", "ole32", "oleaut32", "opengl32", "secur32", "setupapi", "shell32", "shlwapi", "user32",
    "userenv", "uxtheme", "version", "winmm", "wldap32", "ws2_32"
$dlls = @(dumpbin /nologo /dependents $exe | Where-Object { $_ -match '^\s+(\S+\.dll)\s*$' } | ForEach-Object { $_.Trim() })
if (-not $dlls) { throw "dumpbin named no DLL" }
$other = @($dlls | Where-Object { $_ -notlike "api-ms-win-*" -and ($_ -replace '\.dll$') -notin $windowsDlls })
if ($other) { throw "mpv.exe needs what not every Windows has: $($other -join ', ')" }
Write-Output "mpv.exe needs: $($dlls -join ', ')"

# ---- the source: every project built, at the commit it was built from
$lines = @("mpv v$Version $head https://github.com/mpv-player/mpv", "")
$repos = Get-ChildItem (Join-Path $src "subprojects") -Recurse -Force -Filter ".git" | Sort-Object FullName
foreach ($r in $repos) {
    $dir = Split-Path $r.FullName
    $url = (git -C $dir remote get-url origin).Trim()
    $lines += "$([IO.Path]::GetRelativePath($src, $dir).Replace('\', '/')) $((git -C $dir rev-parse HEAD).Trim()) $url"
}
$lines += "", "The other folders in subprojects/ are release archives; subprojects/*.wrap names each one's address and hash."
$lines += "", "meson $((meson --version).Trim())", (((clang --version) | Select-Object -First 1).Trim())
$sources = Join-Path $src "SOURCES.txt"
$lines -join "`n" | Set-Content $sources -Encoding utf8
foreach ($p in Get-ChildItem (Join-Path $build "subprojects") -Directory) {
    if (-not (Test-Path (Join-Path $src "subprojects/$($p.Name)"))) { throw "the source of $($p.Name) is not in the tree" }
}
New-Item -ItemType Directory -Path (Join-Path $src "aniwhale") | Out-Null
Copy-Item (Join-Path $here "build.ps1"), (Join-Path $here "README.md"), (Join-Path $here "../../.github/workflows/mpv.yml") (Join-Path $src "aniwhale")

# packagecache: the same archives again, still packed
$sourceTar = Join-Path $Out "$name-source.tar.gz"
& "$env:SystemRoot\System32\tar.exe" -czf $sourceTar --exclude ".git" --exclude "packagecache" -C $Work "$name-source"

$bin = Join-Path $Work "bin"
New-Item -ItemType Directory -Path $bin | Out-Null
Copy-Item $exe, $com, (Join-Path $src "LICENSE.GPL"), $sources $bin
Compress-Archive (Join-Path $bin "*") (Join-Path $Out "$name-x86_64.zip")

Get-ChildItem $Out -File | Where-Object Name -ne "SHA256SUMS.txt" | ForEach-Object {
    "$((Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower())  $($_.Name)"
} | Set-Content (Join-Path $Out "SHA256SUMS.txt") -Encoding ascii
Get-Content (Join-Path $Out "SHA256SUMS.txt")
Get-ChildItem $Out | ForEach-Object { "$($_.Name) $([math]::Round($_.Length / 1MB, 1)) MB" }
