# Helpers of tools\build.ps1 (phase 3 OSC fix 2, review 2 H2): where the output goes, and how the
# copy of the program (anime-desktop.exe with mpv-config\ beside it) is made. Dot-sourced by
# build.ps1 and by the tests (src-tauri\src\osc_fix2_tests.rs).
#
# The rule: an output folder that overlaps the source tree (the repo itself, src-tauri, crates, web,
# tools — the source mpv-config above all) is refused before anything is built. The program copy is
# prepared in a new folder this run makes, checked there, and only then put in place. An mpv-config\
# already in the output folder is replaced only when it is, file for file, what an earlier run of
# this script left there (its manifest, .build-manifest.json, lists every file with its hash);
# anything else — a folder made by hand, a file added, changed or removed, a link inside — stops the
# script and is left exactly as it is. Nothing here removes a folder it did not check that way, and
# the removal goes through .NET, which never follows a junction or symbolic link.

$ManifestName = ".build-manifest.json"

# The full path of $path ($base for a relative one); a junction or symbolic link resolved to where it
# points, so a link into the source tree is seen as the source tree.
function Get-FullPath([string] $path, [string] $base) {
    $p = if ([System.IO.Path]::IsPathRooted($path)) { $path } else { Join-Path $base $path }
    $p = [System.IO.Path]::GetFullPath($p)
    if (Test-Path -LiteralPath $p) {
        try {
            $item = Get-Item -LiteralPath $p -Force
            if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -and $item.Target) {
                $p = [System.IO.Path]::GetFullPath(@($item.Target)[0])
            }
        } catch { }
    }
    return $p.TrimEnd('\')
}

# One path is the other, or inside it (case does not matter on Windows).
function Test-PathOverlap([string] $a, [string] $b) {
    $a = $a.TrimEnd('\') + '\'
    $b = $b.TrimEnd('\') + '\'
    return $a.StartsWith($b, [System.StringComparison]::OrdinalIgnoreCase) -or $b.StartsWith($a, [System.StringComparison]::OrdinalIgnoreCase)
}

# The output folder of -Out, resolved against the repo; refused when it is the repo or overlaps one
# of its source trees. Called before anything is built or copied.
function Resolve-OutDir([string] $out, [string] $repo) {
    if (-not $out) { throw "no output folder (-Out)" }
    $repoFull = Get-FullPath $repo (Get-Location).Path
    $outDir = Get-FullPath $out $repoFull
    if ($outDir -ieq $repoFull) { throw "the output folder is the repo itself ($outDir): refused, nothing was built or copied" }
    foreach ($tree in @("src-tauri", "crates", "web", "tools")) {
        $t = Join-Path $repoFull $tree
        if (Test-PathOverlap $outDir $t) { throw "the output folder $outDir overlaps the source tree ($t): refused, nothing was built or copied" }
    }
    return $outDir
}

# Every file under $dir (relative path, forward slashes) with its SHA-256; the manifest left out.
function Get-FileHashes([string] $dir) {
    $h = @{}
    $root = $dir.TrimEnd('\')
    foreach ($f in Get-ChildItem -LiteralPath $root -Recurse -File -Force) {
        $rel = $f.FullName.Substring($root.Length + 1).Replace("\", "/")
        if ($rel -eq $ManifestName) { continue }
        $h[$rel] = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash
    }
    return $h
}

# Any junction or symbolic link under $dir (a file or a folder).
function Test-HasLink([string] $dir) {
    foreach ($i in Get-ChildItem -LiteralPath $dir -Recurse -Force) {
        if ($i.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { return $true }
    }
    return $false
}

# The manifest of $dir as it is now: what this run put there.
function Write-BuildManifest([string] $dir) {
    $hashes = Get-FileHashes $dir
    $files = [ordered]@{}
    foreach ($k in ($hashes.Keys | Sort-Object)) { $files[$k] = $hashes[$k] }
    $m = [ordered]@{
        built_by = "tools/build.ps1"
        note     = "the files this folder held when the build script made it; the script replaces the folder only while every file still matches"
        files    = $files
    }
    [System.IO.File]::WriteAllText((Join-Path $dir $ManifestName), ($m | ConvertTo-Json -Depth 4), (New-Object System.Text.UTF8Encoding $false))
}

# True only for a folder that is, file for file, what Write-BuildManifest recorded: the manifest is
# there, every file in it is present with the same hash, nothing else is present, no link inside.
function Test-BuildOutput([string] $dir) {
    $mf = Join-Path $dir $ManifestName
    if (-not (Test-Path -LiteralPath $mf -PathType Leaf)) { return $false }
    if (Test-HasLink $dir) { return $false }
    try { $m = Get-Content -LiteralPath $mf -Raw | ConvertFrom-Json } catch { return $false }
    if ($null -eq $m.files) { return $false }
    $recorded = @{}
    foreach ($p in $m.files.PSObject.Properties) { $recorded[$p.Name] = $p.Value }
    $now = Get-FileHashes $dir
    if ($now.Count -ne $recorded.Count) { return $false }
    foreach ($k in $now.Keys) {
        if (-not $recorded.ContainsKey($k) -or $recorded[$k] -ne $now[$k]) { return $false }
    }
    return $true
}

# The copy of the program as installed: $Exe as anime-desktop.exe with $MpvConfig as mpv-config\
# beside it, in $OutDir. Prepared in a new folder of this run (inside $OutDir), checked there
# ($Verify gets the staged mpv-config), then put in place. Returns the path of the mpv-config copy.
function Copy-ProgramBeside([string] $OutDir, [string] $Exe, [string] $MpvConfig, [scriptblock] $Verify) {
    $here = (Get-Location).Path
    $OutDir = Get-FullPath $OutDir $here
    $MpvConfig = Get-FullPath $MpvConfig $here
    $Exe = Get-FullPath $Exe $here
    if (-not (Test-Path -LiteralPath $MpvConfig -PathType Container)) { throw "no mpv-config folder at $MpvConfig" }
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw "no program at $Exe" }
    if (Test-PathOverlap $OutDir $MpvConfig) { throw "the output folder $OutDir overlaps the source mpv-config ($MpvConfig): refused, nothing copied" }
    if ($OutDir -ieq (Split-Path -Parent $Exe)) { throw "the output folder is the program's own folder ($OutDir): refused, nothing copied" }
    $outConfig = Join-Path $OutDir "mpv-config"
    # what is there already: this script's own untouched output, or someone else's (left alone)
    if (Test-Path -LiteralPath $outConfig) {
        if (-not (Test-BuildOutput $outConfig)) {
            throw "$outConfig exists and is not untouched output of this script (no $ManifestName, a file added, changed or missing, or a link inside): refused, left as it is. Move it aside to build here"
        }
    }
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    # prepared in a new folder of this run's own (an error when it exists, which it never should)
    $stage = Join-Path $OutDir (".program-{0}" -f [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $stage -ErrorAction Stop | Out-Null
    try {
        Copy-Item -LiteralPath $Exe -Destination (Join-Path $stage "anime-desktop.exe")
        $staged = Join-Path $stage "mpv-config"
        Copy-Item -LiteralPath $MpvConfig -Destination $staged -Recurse
        if (Test-HasLink $staged) { throw "the source mpv-config holds a link: not shipped" }
        if ($Verify) { & $Verify $staged }
        Write-BuildManifest $staged
        # into place: the earlier output (checked above, and again now) aside first, removed last
        $old = $null
        if (Test-Path -LiteralPath $outConfig) {
            if (-not (Test-BuildOutput $outConfig)) { throw "$outConfig changed while the copy was prepared: refused, left as it is" }
            $old = Join-Path $OutDir (".mpv-config-previous-{0}" -f [guid]::NewGuid().ToString("N"))
            Move-Item -LiteralPath $outConfig -Destination $old
        }
        Move-Item -LiteralPath $staged -Destination $outConfig
        Move-Item -LiteralPath (Join-Path $stage "anime-desktop.exe") -Destination (Join-Path $OutDir "anime-desktop.exe") -Force
        if ($old) { [System.IO.Directory]::Delete($old, $true) }
    } finally {
        if (Test-Path -LiteralPath $stage) { [System.IO.Directory]::Delete($stage, $true) }
    }
    return $outConfig
}
