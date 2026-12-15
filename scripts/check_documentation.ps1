$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$docs = Join-Path $root 'docs'
$files = @(Get-ChildItem -LiteralPath $docs -Filter '*.md' -File)
foreach ($name in 'README.md', 'AGENTS.md', 'CONTRIBUTING.md', 'benchmark/README.md') {
    $files += Get-Item -LiteralPath (Join-Path $root $name)
}

$anchors = @{}
foreach ($file in $files) {
    $lineNumber = 0
    foreach ($line in Get-Content -LiteralPath $file.FullName -Encoding UTF8) {
        $lineNumber++
        $location = "$($file.Name):$lineNumber"
        foreach ($link in [regex]::Matches($line, '\]\(([^)]+)\)')) {
            $ref = $link.Groups[1].Value
            if ($ref -match '^[a-z][a-z0-9+.-]*:') { continue }
            $path, $fragment = $ref -split '#', 2
            $target = $file.FullName
            if ($path) {
                $target = Join-Path $file.DirectoryName $path
                if (!(Test-Path -LiteralPath $target)) { throw "$location missing target $ref" }
            }
            if (!$fragment) { continue }
            if (!$anchors.ContainsKey($target)) {
                $anchors[$target] = @(foreach ($heading in Get-Content -LiteralPath $target -Encoding UTF8) {
                    if ($heading -match '^#+ (.+)$') {
                        $Matches[1].Trim().ToLowerInvariant() -replace '[^\w -]', '' -replace ' ', '-'
                    }
                })
            }
            if ($fragment -cnotin $anchors[$target]) { throw "$location missing heading $ref" }
        }
        foreach ($code in [regex]::Matches($line, '`((?:src|scripts)/[\w./-]+)(?=`|::)')) {
            $path = $code.Groups[1].Value
            if (!(Test-Path -LiteralPath (Join-Path $root $path))) { throw "$location missing path $path" }
        }
    }
}

$navigation = Get-Content -Raw -LiteralPath (Join-Path $root 'src/application/navigation.rs')
$enum = [regex]::Match($navigation, '(?ms)^pub enum Page \{(.*?)^\}').Groups[1].Value
$pages = @([regex]::Matches($enum, '(?m)^\s*(\w+),') | ForEach-Object { $_.Groups[1].Value })
if (!$pages.Count) { throw 'Cannot find Page variants in navigation.rs' }
$map = Get-Content -LiteralPath (Join-Path $docs 'features.md') -Encoding UTF8
$rows = @(foreach ($line in $map) {
    if ($line -notmatch '^\| [^|]+\(`(\w+)`\) \|') { continue }
    $page = $Matches[1]
    $cells = $line.Split('|')
    if ($cells.Count -ne 7 -or $cells[2] -notmatch '\]\(\.\./src/' -or
        $cells[3] -notmatch '\]\(\.\./src/' -or $cells[4] -notmatch '\.md#') {
        throw "features.md needs implementation, test, and guide links for $page"
    }
    $page
})
foreach ($delta in Compare-Object $pages $rows -CaseSensitive) {
    $issue = if ($delta.SideIndicator -eq '<=') { 'missing' } else { 'duplicate or unknown' }
    throw "features.md has a $issue page entry for $($delta.InputObject)"
}
Write-Host "Documentation checks passed for $($files.Count) files and $($pages.Count) pages."
