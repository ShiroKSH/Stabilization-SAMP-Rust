[CmdletBinding()]
param([switch]$Check)

$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath $PSScriptRoot
try {
    function Invoke-ProjectCargo {
        & cargo @args
        if ($LASTEXITCODE -ne 0) { throw "Cargo failed ($LASTEXITCODE)" }
    }
    $platform = 'i686-pc-windows-msvc'
    $folder = 'dist'
    $name = 'Stabilization-SAMP-Rust'
    if ($Check) {
        Invoke-ProjectCargo fmt --check
        Invoke-ProjectCargo clippy --locked --all-targets '--' -D warnings
        # Concurrent WARP scenes can outlive the camera's 32 ms input window.
        # Keep each scene isolated, with its own worker pool still enabled.
        Invoke-ProjectCargo test --locked '--' '--test-threads=1'
        Invoke-ProjectCargo test --locked --release '--' '--test-threads=1'
    }
    $cargoDir = (Invoke-ProjectCargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json).target_directory
    # Dependencies can embed their absolute source paths in panic locations.
    # Apply the mapping to the complete release graph, including registry crates.
    $registry = if ($env:CARGO_HOME) { [IO.Path]::GetFullPath($env:CARGO_HOME) } else { Join-Path $HOME '.cargo' }
    $paths = [ordered]@{ profile = $HOME; cargo = $registry; project = $PSScriptRoot; build = $cargoDir }
    $flags = foreach ($entry in $paths.GetEnumerator()) {
        $prefix = $entry.Value
        "--remap-path-prefix=$prefix=$($entry.Key)"
        "--remap-path-prefix=$($prefix.Replace('\','/'))=$($entry.Key)"
    }
    $options = ConvertTo-Json -InputObject $flags -Compress
    if ($PSNativeCommandArgumentPassing -notin 'Windows','Standard') {
        $options = $options.Replace('"','\"')
    }
    Invoke-ProjectCargo build --locked --target $platform --release --lib --config "target.$platform.rustflags=$options"
    $source = Join-Path $cargoDir "$platform\release\samp_stabilizer.dll"
    if ($Check) {
        $image = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($source))
        foreach ($path in $paths.Values) {
            if ($image.Contains($path) -or $image.Contains($path.Replace('\','/'))) {
                throw 'Local source path in the release image'
            }
        }
    }
    $plugin = Join-Path $folder "$name.asi"
    New-Item -ItemType Directory -Path $folder -Force | Out-Null
    Copy-Item -LiteralPath $source -Destination $plugin -Force
    Copy-Item -LiteralPath "$name.ini",'LICENSE','THIRD-PARTY-NOTICES' -Destination $folder -Force
    $notices = Join-Path (rustc --print sysroot) 'share\doc\rust\COPYRIGHT-library.html'
    Copy-Item -LiteralPath $notices -Destination $folder -Force
    if ($Check) {
        Invoke-ProjectCargo run --locked --example load '--' $plugin
        Invoke-ProjectCargo run --locked --example render_asi '--' $plugin --warp
    }
    Get-FileHash -LiteralPath $plugin -Algorithm SHA256 | Format-List
} finally {
    Pop-Location
}
