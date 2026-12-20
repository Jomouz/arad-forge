# Collect upstream license and attribution files from the locked Cargo sources.
$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$graph = $metadata | ConvertFrom-Json
$dest = Join-Path (Get-Location) 'dist/third-party'
New-Item -ItemType Directory -Force $dest | Out-Null
# Include all resolved packages (including build/dev dependencies) conservatively.
$index = @()
foreach ($pkg in $graph.packages) {
    if (-not $pkg.source) { continue }
    $root = Split-Path $pkg.manifest_path
    $folder = Join-Path $dest ($pkg.name + '-' + $pkg.version)
    $files = @(Get-ChildItem -LiteralPath $root -Recurse -File | Where-Object {
        $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT|UNLICENSE)([._-].*)?$'
    })
    if ($pkg.license_file) {
        $files += Get-Item -LiteralPath (Join-Path $root $pkg.license_file)
    }
    $files = @($files | Sort-Object FullName -Unique)
    if ($pkg.name -in @('cpui','cpui-icons','cpui-render')) {
        if (-not ($files | Where-Object Name -Match '^LICENSE') -or
            -not ($files | Where-Object Name -Match '^NOTICE')) {
            throw "Missing upstream license or NOTICE for $($pkg.name)"
        }
    }
    foreach ($file in $files) {
        $relative = [IO.Path]::GetRelativePath($root, $file.FullName)
        $target = Join-Path $folder $relative
        New-Item -ItemType Directory -Force (Split-Path $target) | Out-Null
        Copy-Item -LiteralPath $file.FullName -Destination $target
    }
    $index += "$($pkg.name) $($pkg.version) | $($pkg.license) | $($pkg.repository)"
}
$index | Set-Content -Encoding utf8 (Join-Path $dest 'DEPENDENCIES.txt')
