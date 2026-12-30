param([switch]$Offline)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
Add-Type -AssemblyName System.IO.Compression
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $hostLine = rustc -vV | Where-Object { $_ -match '^host: ' }
    if ($hostLine -ne 'host: x86_64-pc-windows-msvc' -or $env:CARGO_BUILD_TARGET) {
        throw 'Use the Windows x64 MSVC host toolchain without CARGO_BUILD_TARGET.'
    }
    $flags = @('--locked')
    if ($Offline) { $flags += '--offline' }
    cargo build @flags --release --target-dir target/portable --bin veyrasub --bin veyrasub-core
    if ($LASTEXITCODE) { throw 'Portable build failed.' }
    # Cargo emits UTF-8 even when the Windows console uses a legacy code page.
    $previousEncoding = [Console]::OutputEncoding
    try {
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        $json = cargo metadata @flags --format-version 1 --filter-platform x86_64-pc-windows-msvc
        if ($LASTEXITCODE) { throw 'Cannot read package metadata.' }
    } finally {
        [Console]::OutputEncoding = $previousEncoding
    }
    $packages = ($json | ConvertFrom-Json).packages
    $version = ($packages | Where-Object name -eq 'veyrasub').version
    $files = [ordered]@{
        'VeyraSub.exe' = 'target/portable/release/veyrasub.exe'
        'bin/veyrasub-core.exe' = 'target/portable/release/veyrasub-core.exe'
        'README.md' = 'docs/WINDOWS_PORTABLE.md'
        'CHANGELOG.md' = 'CHANGELOG.md'
        'SUBTITLE_API.md' = 'SUBTITLE_API.md'
    }
    foreach ($file in @('LICENSE', 'licenses/LICENSE-audfprint',
            'licenses/Veyra-LocalizationPlus-GPL-3.0.txt',
            'licenses/THIRD_PARTY_NOTICES.md')) {
        $files[$file] = $file
    }
    foreach ($pkg in $packages) {
        if (!$pkg.source) { continue }
        $dir = Split-Path -Parent $pkg.manifest_path
        foreach ($license in Get-ChildItem -LiteralPath $dir -File -Filter 'LICENSE*') {
            $files["licenses/rust/$($pkg.name)-$($pkg.version)/$($license.Name)"] = $license.FullName
        }
    }
    foreach ($key in @($files.Keys)) {
        $files[$key] = (Get-Item -LiteralPath $files[$key] -ErrorAction Stop).FullName
    }
    $dist = [IO.Directory]::CreateDirectory((Join-Path $root 'dist')).FullName
    $base = Join-Path $dist "VeyraSub-$version-windows-x64-rust"
    $output = "$base.zip"
    if (Test-Path -LiteralPath $output) { $output = "$base-$(Get-Date -Format yyyyMMdd-HHmmss).zip" }
    # Only named software files enter the archive. No staging or resource discovery.
    $archive = [IO.Compression.ZipFile]::Open($output, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($key in $files.Keys) {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $files[$key], "VeyraSub/$key")
        }
    } finally { $archive.Dispose() }
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $output).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$output.sha256", "$hash  $([IO.Path]::GetFileName($output))" + [char]10, [Text.Encoding]::ASCII)
    Write-Output $output
} finally { Pop-Location }
