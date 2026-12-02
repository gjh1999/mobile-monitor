param(
    [string]$PgBin = $env:LANXI_PGBIN,
    [string]$GoBin = $env:LANXI_GO,
    [string]$EvidenceDir = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $EvidenceDir) {
    $EvidenceDir = Join-Path $root ("evidence\run-" + (Get-Date -Format "yyyyMMdd-HHmmss"))
}
New-Item -ItemType Directory -Force -Path $EvidenceDir | Out-Null
$EvidenceDir = (Resolve-Path $EvidenceDir).Path

function Resolve-Go {
    param([string]$Candidate)
    if ($Candidate -and (Test-Path $Candidate)) { return (Resolve-Path $Candidate).Path }
    $command = Get-Command go -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $bundled = Join-Path $root "..\sync-engine-submission\.toolchain\go\bin\go.exe"
    if (Test-Path $bundled) { return (Resolve-Path $bundled).Path }
    throw "Go not found. Set LANXI_GO or -GoBin."
}

function Resolve-PgBin {
    param([string]$Candidate)
    if ($Candidate -and (Test-Path (Join-Path $Candidate "initdb.exe"))) { return (Resolve-Path $Candidate).Path }
    $command = Get-Command initdb.exe -ErrorAction SilentlyContinue
    if ($command) { return (Split-Path -Parent $command.Source) }
    $installed = Get-ChildItem "C:\Program Files\PostgreSQL" -Directory -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    if ($installed -and (Test-Path (Join-Path $installed.FullName "bin\initdb.exe"))) {
        return (Join-Path $installed.FullName "bin")
    }
    throw "PostgreSQL not found. Set LANXI_PGBIN or -PgBin to a directory containing initdb.exe and postgres.exe."
}

$go = Resolve-Go $GoBin
$pg = Resolve-PgBin $PgBin

$env:GOTOOLCHAIN = "local"
$env:GOWORK = "off"
$env:LANXI_PGBIN = $pg
$env:LANXI_EVIDENCE_DIR = $EvidenceDir

@(
    "go=$go"
    "pgbin=$pg"
    "evidence=$EvidenceDir"
    "started=$((Get-Date).ToString('o'))"
) | Set-Content -Encoding UTF8 (Join-Path $EvidenceDir "environment.txt")
$utf8 = New-Object System.Text.UTF8Encoding($false)
$versionOutput = & $go version 2>&1 | Out-String
[System.IO.File]::WriteAllText((Join-Path $EvidenceDir "go-version.txt"), $versionOutput, $utf8)

Push-Location $root
try {
    $testOutput = & $go test ./... -count=1 -v -timeout 300s 2>&1 | Out-String
    $exitCode = $LASTEXITCODE
    [System.IO.File]::WriteAllText((Join-Path $EvidenceDir "go-test.txt"), $testOutput, $utf8)
    Write-Host $testOutput
} finally {
    Pop-Location
}
"exit_code=$exitCode" | Add-Content -Encoding UTF8 (Join-Path $EvidenceDir "environment.txt")
Write-Host "Evidence: $EvidenceDir"
exit $exitCode
