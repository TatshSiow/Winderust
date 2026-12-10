function Get-CounterPaths {
    param([string]$CounterSetName)

    try {
        Get-Counter -ListSet $CounterSetName | Select-Object -ExpandProperty PathsWithInstances
    } catch {
        return
    }
}

function Resolve-PowerCounterPath {
    param([string]$CounterPath)

    if (-not [string]::IsNullOrWhiteSpace($CounterPath)) {
        [void](Get-Counter -Counter $CounterPath -MaxSamples 1)
        return $CounterPath
    }

    $paths = @(
        Get-CounterPaths 'Energy Meter'
        Get-CounterPaths 'Power Meter'
    )
    $powerPaths = @($paths | Where-Object { $_ -match '\\Power$' })
    foreach ($pattern in @(
        '\\Energy Meter\(RAPL_Package\d+_PKG\)\\Power$',
        '\\Energy Meter\(.*Package.*\)\\Power$',
        '\\Energy Meter\(Current Socket Power\)\\Power$',
        '\\Energy Meter\(Apu Power\)\\Power$',
        '\\Energy Meter\(_Total\)\\Power$',
        '\\Power Meter\(_Total\)\\Power$'
    )) {
        $match = $powerPaths | Where-Object { $_ -match $pattern } | Select-Object -First 1
        if ($match) {
            return $match
        }
    }
    if ($powerPaths.Length -gt 0) {
        return $powerPaths[0]
    }
    return ''
}

function Get-PowerCounterScale {
    param([string]$CounterPath)

    # Common Energy Meter providers expose package power in milliwatts.
    if ($CounterPath -match '\\Energy Meter\(') {
        return 0.001
    }
    return 1.0
}
