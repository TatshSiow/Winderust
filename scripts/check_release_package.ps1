$ErrorActionPreference = 'Stop'
$selector = Join-Path $PSScriptRoot 'release_package.ps1'
$root = & $selector
$other = $root.PSObject.Copy()
$other.id = 'fixture'
$other.version = '0.0.0'
$other.manifest_path = Join-Path $PSScriptRoot 'architecture/Cargo.toml'
$metadata = @{ packages = @($other, $root); workspace_members = @($other.id, $root.id) }
if ((& $selector -Metadata $metadata).id -cne $root.id) {
    throw 'The first package displaced the root product.'
}

function Assert-RejectedPackage($InputMetadata, $Reason) {
    try {
        & $selector -Metadata $InputMetadata | Out-Null
    } catch {
        if ($_.Exception.Message -cne $Reason) { throw }
        return
    }
    throw "Invalid release metadata accepted. $Reason"
}

$packageError = 'Expected one root winderust package.'
$metadata.packages = @($other)
Assert-RejectedPackage $metadata $packageError
$metadata.packages = @($root, $root)
Assert-RejectedPackage $metadata $packageError
$metadata.packages = @($root)
$metadata.workspace_members = @($other.id)
Assert-RejectedPackage $metadata $packageError

$metadata.workspace_members = @($root.id)
$binary = $root.targets | Where-Object { $_.kind -ccontains 'bin' -and $_.name -ceq 'winderust' }
$wrongSource = $binary.PSObject.Copy()
$wrongSource.src_path = Join-Path $PSScriptRoot 'architecture/src/main.rs'
foreach ($targets in @(), @($binary, $binary), @($wrongSource)) {
    $root.targets = $targets
    Assert-RejectedPackage $metadata 'Expected one winderust binary from src/main.rs.'
}
Write-Host 'Release package selection passed.'
