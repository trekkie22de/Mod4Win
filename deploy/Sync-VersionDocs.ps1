<#
.SYNOPSIS
    Synchronizes static documentation headers (`README.md`, `help/help_*.html`, `mod4win-rs/help/help_*.html`)
    from the single source of truth `version = "MAJOR.MINOR.PATCH"` in `mod4win-rs/Cargo.toml`.
#>
$ErrorActionPreference = "Stop"

$RootDir  = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$CrateDir = Join-Path $RootDir "mod4win-rs"
$CargoToml = Join-Path $CrateDir "Cargo.toml"

$cargoContent = [System.IO.File]::ReadAllText($CargoToml, [System.Text.Encoding]::UTF8)
$m = [regex]::Match($cargoContent, '(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)(?:-([^"]+))?"')
if (-not $m.Success) {
    throw "Konnte 'version = ""MAJOR.MINOR.PATCH""' in $CargoToml nicht parsen."
}

$major = [int]$m.Groups[1].Value
$minor = [int]$m.Groups[2].Value
$patch = [int]$m.Groups[3].Value
$pre   = $m.Groups[4].Value

$dispVer = if ($patch -lt 10) { "$major.$minor$patch" } else { "$major.${minor}0.$patch" }
if (-not [string]::IsNullOrWhiteSpace($pre)) {
    if ($pre -match '^beta\.(.+)$') { $dispVer = "$dispVer Beta $($Matches[1])" }
    elseif ($pre -eq 'beta')        { $dispVer = "$dispVer Beta" }
    elseif ($pre -match '^rc\.(.+)$') { $dispVer = "$dispVer RC $($Matches[1])" }
    else                            { $dispVer = "$dispVer $pre" }
}

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)

# 1. README.md & PROJECT_STATE.md
foreach ($docName in @("README.md", "PROJECT_STATE.md")) {
    $docPath = Join-Path $RootDir $docName
    if (Test-Path $docPath) {
        $dt = [System.IO.File]::ReadAllText($docPath, [System.Text.Encoding]::UTF8)
        $dt = [regex]::Replace($dt, 'MOD4WIN [3-9]\.\d{2}(?:\.\d+)?(?:\s+(?:Beta|RC)(?:\s+\d+)?)?', "MOD4WIN $dispVer")
        [System.IO.File]::WriteAllText($docPath, $dt, $utf8NoBom)
    }
}

# 2. help/help_*.html & mod4win-rs/help/help_*.html
foreach ($lang in @("de", "en", "fr", "es", "it", "nl", "grk")) {
    $rootHelp  = Join-Path $RootDir "help/help_$lang.html"
    $crateHelp = Join-Path $CrateDir "help/help_$lang.html"
    if (Test-Path $rootHelp) {
        $ht = [System.IO.File]::ReadAllText($rootHelp, [System.Text.Encoding]::UTF8)
        $ht = [regex]::Replace($ht, 'MOD4WIN [3-9]\.\d{2}(?:\.\d+)?(?:\s+(?:Beta|RC)(?:\s+\d+)?)?', "MOD4WIN $dispVer")
        [System.IO.File]::WriteAllText($rootHelp, $ht, $utf8NoBom)
        Copy-Item -Path $rootHelp -Destination $crateHelp -Force
    }
}

Write-Host "[Sync-VersionDocs] Synchronisiert auf MOD4WIN $dispVer (Cargo SemVer: $($m.Groups[0].Value))" -ForegroundColor Green
