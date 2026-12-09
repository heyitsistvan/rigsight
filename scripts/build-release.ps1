# Builds the published release of Rigsight: an exe and a zip (exe + README + licences) in dist\, with SHA-256 sums.
# Local source paths (which contain the builder's user name) are replaced by neutral ones in the binary.
# Usage: powershell -File scripts\build-release.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
# /PDBALTPATH:%_PDB% makes the linker record only the PDB's file name in the exe, not its full path.
$env:RUSTFLAGS = "--remap-path-prefix=$cargoHome=/cargo --remap-path-prefix=$rustupHome=/rustup --remap-path-prefix=$root=/rigsight -Clink-arg=/PDBALTPATH:%_PDB%"

cargo build --release --target-dir target\dist
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

# Look for the user's folder, user name and source folder in the exe, as ASCII and UTF-16, any case, either slash.
$exe = 'target\dist\release\rigsight.exe'
$raw = [System.IO.File]::ReadAllBytes((Resolve-Path $exe))
$texts = @([System.Text.Encoding]::ASCII.GetString($raw), [System.Text.Encoding]::Unicode.GetString($raw), [System.Text.Encoding]::Unicode.GetString($raw, 1, $raw.Length - 1))
$needles = @($env:USERPROFILE, $root, "\users\$env:USERNAME\") | ForEach-Object { $_.ToLowerInvariant().Replace('/', '\') }
foreach ($t in $texts) {
    $t = $t.ToLowerInvariant().Replace('/', '\')
    foreach ($n in $needles) { if ($t.Contains($n)) { throw "local path '$n' is still embedded in $exe" } }
}

$name = "rigsight-v$version-windows-x64"
$dist = Join-Path $root 'dist'
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force (Join-Path $dist $name) | Out-Null
Copy-Item $exe (Join-Path $dist "$name.exe")
Copy-Item $exe, LICENSE, README.md, THIRD-PARTY-NOTICES.md (Join-Path $dist $name)
# the PawnIO modules built into the exe are LGPL-2.1: their licence text goes with them
Copy-Item assets\pawnio\COPYING (Join-Path $dist "$name\PawnIO-modules-COPYING.txt")
Compress-Archive -Path (Join-Path $dist "$name\*") -DestinationPath (Join-Path $dist "$name.zip")
Remove-Item -Recurse -Force (Join-Path $dist $name)
# ASCII, one "hash  name" line each, so `sha256sum -c SHA256SUMS.txt` can check it.
$sums = Get-ChildItem $dist -File | ForEach-Object { "{0}  {1}" -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower(), $_.Name }
[System.IO.File]::WriteAllText((Join-Path $dist 'SHA256SUMS.txt'), (($sums -join "`n") + "`n"), [System.Text.Encoding]::ASCII)
$sums
