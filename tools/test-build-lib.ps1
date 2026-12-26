# Exercise the output helpers with stand-in files. No build or installer.
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "build-lib.ps1")

function Assert-Refused([scriptblock] $operation, [string] $reason) {
    try { & $operation } catch {
        if ($_.Exception.Message -notlike "*$reason*") { throw }
        return
    }
    throw "Expected refusal: $reason"
}

$temp = [System.IO.Path]::GetTempPath()
$root = Join-Path $temp ("aniwhale-test-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $root | Out-Null
try {
    $url = "https://example.com/releases/latest.json?channel=foo/bar"
    if ((Get-InstallerUrl $url "" "setup.exe") -cne "https://example.com/releases/setup.exe") { throw "Wrong sibling URL" }
    if ((Get-InstallerUrl $url "https://cdn.example.com/v1" "setup.exe") -cne "https://cdn.example.com/v1/setup.exe") { throw "Wrong download base" }
    $manifest = Get-UpdateManifestPath $root $url
    [System.IO.File]::WriteAllText($manifest, "previous")
    Assert-Refused { Get-UpdateManifestPath $root "" } "no update URL"
    if ([System.IO.File]::ReadAllText($manifest) -ne "previous") { throw "Existing manifest changed" }

    foreach ($tree in @("checks", "third_party\librqbit-9.1.0")) {
        Assert-Refused { Resolve-OutDir "$tree\out" $root } "overlaps the source tree"
    }
    $config = Join-Path $root "src-tauri\mpv-config"
    New-Item -ItemType Directory -Path $config | Out-Null
    $link = Join-Path $root "linked"
    New-Item -ItemType Junction -Path $link -Target $config | Out-Null
    try {
        Assert-Refused { Resolve-OutDir "linked\new\out" $root } "through a link"
    } finally {
        [System.IO.Directory]::Delete($link)
    }

    $exe = Join-Path $root "source.exe"
    $name = "$([char]0x9be8).conf"
    $file = Join-Path $config $name
    $out = Resolve-OutDir "out" $root
    [System.IO.File]::WriteAllText($exe, "exe1")
    [System.IO.File]::WriteAllText($file, "config1")
    $copy = Copy-ProgramBeside $out $exe $config
    if (-not (Test-BuildOutput $copy)) { throw "UTF-8 manifest did not round-trip" }

    [System.IO.File]::WriteAllText($exe, "exe2")
    [System.IO.File]::WriteAllText($file, "config2")
    $dest = Join-Path $out "anime-desktop.exe"
    $lock = [System.IO.File]::OpenRead($dest)
    try {
        Assert-Refused { Copy-ProgramBeside $out $exe $config } "Replace"
    } finally {
        $lock.Dispose()
    }
    if ([System.IO.File]::ReadAllText($dest) -ne "exe1" -or [System.IO.File]::ReadAllText((Join-Path $copy $name)) -ne "config1") {
        throw "A failed replacement split the previous program and config"
    }
    if (@(Get-ChildItem -LiteralPath $out -Force).Count -ne 2) { throw "Staging or backup left behind" }
    $copy = Copy-ProgramBeside $out $exe $config
    if ([System.IO.File]::ReadAllText($dest) -ne "exe2" -or [System.IO.File]::ReadAllText((Join-Path $copy $name)) -ne "config2") {
        throw "Retry failed after unlocking"
    }
} finally {
    $folder = Get-Item -LiteralPath $root
    if ($folder.Parent.FullName -eq $temp.TrimEnd('\') -and $folder.Name -match '^aniwhale-test-[0-9a-f]{32}$') {
        [System.IO.Directory]::Delete($folder.FullName, $true)
    }
}
