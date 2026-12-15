param([object]$Metadata)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$manifest = Join-Path $root 'Cargo.toml'
if (!$PSBoundParameters.ContainsKey('Metadata')) {
    $json = cargo metadata --manifest-path $manifest --format-version 1 --locked --no-deps
    if ($LASTEXITCODE) { throw 'Cannot read Cargo metadata.' }
    $Metadata = $json | ConvertFrom-Json
}

# Package order is unspecified. Only the root manifest owns the release version.
$product = @($Metadata.packages | Where-Object {
    $_.name -ceq 'winderust' -and
    $Metadata.workspace_members -ccontains $_.id -and
    [IO.Path]::GetFullPath($_.manifest_path) -eq $manifest
})
if ($product.Count -ne 1) { throw 'Expected one root winderust package.' }
$binary = @($product[0].targets | Where-Object {
    $_.name -ceq 'winderust' -and $_.kind -ccontains 'bin'
})
if ($binary.Count -ne 1 -or
    [IO.Path]::GetFullPath($binary[0].src_path) -ne (Join-Path $root 'src/main.rs')) {
    throw 'Expected one winderust binary from src/main.rs.'
}
$product[0]
