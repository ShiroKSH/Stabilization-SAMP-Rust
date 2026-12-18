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
        Invoke-ProjectCargo test --locked
        Invoke-ProjectCargo test --locked --release
    }
    Invoke-ProjectCargo build --locked --target $platform --release --lib
    $cargoDir = (Invoke-ProjectCargo metadata --locked --format-version 1 --no-deps | ConvertFrom-Json).target_directory
    $source = Join-Path $cargoDir "$platform\release\samp_stabilizer.dll"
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
