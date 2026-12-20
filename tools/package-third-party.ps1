# Collect upstream license and attribution files from the locked Cargo sources.
$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
$graph = $metadata | ConvertFrom-Json
$dest = Join-Path (Get-Location) 'dist/third-party'
New-Item -ItemType Directory -Force $dest | Out-Null
# AccessKit's published crates omit the workspace license files. These files
# are vendored from the corresponding upstream release tags. All four tags
# have identical license and author files; update this map and the files
# together when upgrading. Fail closed on a version change.
$accesskitVersions = @{
    'accesskit' = '0.25.2'
    'accesskit_consumer' = '0.39.3'
    'accesskit_windows' = '0.35.3'
    'accesskit_winit' = '0.34.3'
}
$accesskitFiles = @('LICENSE-MIT', 'LICENSE-APACHE', 'LICENSE.chromium', 'AUTHORS')
$accesskitRoot = Join-Path (Get-Location) 'third-party/accesskit'
foreach ($name in $accesskitVersions.Keys) {
    $matches = @($graph.packages | Where-Object { $_.name -eq $name })
    if ($matches.Count -ne 1 -or $matches[0].version -ne $accesskitVersions[$name]) {
        throw "AccessKit license mapping out of date for $name; update vendored upstream licenses and version map"
    }
}
foreach ($file in $accesskitFiles) {
    $path = Join-Path $accesskitRoot $file
    if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
        throw "Missing or empty AccessKit license/attribution: $file"
    }
}
$accesskitDest = Join-Path $dest 'accesskit'
New-Item -ItemType Directory -Force $accesskitDest | Out-Null
foreach ($file in $accesskitFiles) {
    Copy-Item -LiteralPath (Join-Path $accesskitRoot $file) -Destination $accesskitDest
}
@(
    'AccessKit upstream license and attribution files:'
    'https://github.com/AccessKit/accesskit'
    'accesskit-v0.25.2'
    'accesskit_consumer-v0.39.3'
    'accesskit_windows-v0.35.3'
    'accesskit_winit-v0.34.3'
) | Set-Content -Encoding utf8 (Join-Path $accesskitDest 'SOURCE.txt')
# Include all resolved packages (including build/dev dependencies) conservatively.
$index = @()
$accesskitFiles = @('LICENSE-MIT', 'LICENSE-APACHE', 'LICENSE.chromium', 'AUTHORS')
$accesskitCache = @{}
$accesskitNames = @('accesskit', 'accesskit_consumer', 'accesskit_windows', 'accesskit_winit')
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
    if ($pkg.name -in $accesskitNames) {
        # Fetch workspace notices at the exact revision of the published crate.
        $vcsPath = Join-Path $root '.cargo_vcs_info.json'
        if (-not (Test-Path -LiteralPath $vcsPath)) { throw "Missing VCS metadata: $($pkg.name)" }
        $vcs = Get-Content -Raw -LiteralPath $vcsPath | ConvertFrom-Json
        $rev = $vcs.git.sha1
        if ($rev -notmatch '^[0-9a-fA-F]{40}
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
 -or $vcs.git.dirty) {
            throw "Invalid or dirty upstream revision: $($pkg.name)"
        }
        New-Item -ItemType Directory -Force $folder | Out-Null
        foreach ($name in $accesskitFiles) {
            $key = "$rev/$name"
            if (-not $accesskitCache.ContainsKey($key)) {
                $url = "https://raw.githubusercontent.com/AccessKit/accesskit/$rev/$name"
                $body = [string](Invoke-WebRequest -Uri $url -UseBasicParsing).Content
                if ([string]::IsNullOrWhiteSpace($body)) { throw "Empty upstream file: $url" }
                $accesskitCache[$key] = $body
            }
            $accesskitCache[$key] | Set-Content -Encoding utf8 -LiteralPath (Join-Path $folder $name)
        }
        @(
            "Package: $($pkg.name) $($pkg.version)"
            "Declared license: $($pkg.license)"
            "Upstream: https://github.com/AccessKit/accesskit/tree/$rev"
            "Copyright holders: see AUTHORS and LICENSE.chromium for Chromium portions."
        ) | Set-Content -Encoding utf8 -LiteralPath (Join-Path $folder 'ATTRIBUTION.txt')
    }
    if ($pkg.name -eq 'cpui') {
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

# Require all AccessKit notices for every resolved version, including upgrades.
foreach ($name in $accesskitNames) {
    $packages = @($graph.packages | Where-Object { $_.name -eq $name -and $_.source })
    if ($packages.Count -eq 0) { throw "Missing expected dependency: $name" }
    foreach ($pkg in $packages) {
        $folder = Join-Path $dest ($pkg.name + '-' + $pkg.version)
        foreach ($file in ($accesskitFiles + @('ATTRIBUTION.txt'))) {
            $path = Join-Path $folder $file
            if (-not (Test-Path -LiteralPath $path -PathType Leaf) -or (Get-Item -LiteralPath $path).Length -eq 0) {
                throw "Missing or empty AccessKit notice: $path"
            }
        }
    }
}
