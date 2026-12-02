param(
    [string]$DatabaseUrl = $env:LANXI_DATABASE_URL,
    [string]$ObjectsDir = $env:LANXI_OBJECTS_DIR,
    [string]$Listen = "127.0.0.1:0",
    [string]$AddressFile = (Join-Path ([IO.Path]::GetTempPath()) "lanxi-server-address.txt"),
    [string]$GoBin = $env:LANXI_GO
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if (-not $DatabaseUrl) { throw "Set LANXI_DATABASE_URL or pass -DatabaseUrl." }
if (-not $ObjectsDir) { throw "Set LANXI_OBJECTS_DIR or pass -ObjectsDir." }

function Resolve-Go {
    param([string]$Candidate)
    if ($Candidate -and (Test-Path $Candidate)) { return (Resolve-Path $Candidate).Path }
    $command = Get-Command go -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $bundled = Join-Path $root "..\sync-engine-submission\.toolchain\go\bin\go.exe"
    if (Test-Path $bundled) { return (Resolve-Path $bundled).Path }
    throw "Go not found. Set LANXI_GO or -GoBin."
}

$go = Resolve-Go $GoBin
$env:GOTOOLCHAIN = "local"
$env:GOWORK = "off"
New-Item -ItemType Directory -Force -Path $ObjectsDir | Out-Null

Write-Host "Starting LANXI P1 server on $Listen"
Write-Host "Database: $DatabaseUrl"
Write-Host "Objects:  $ObjectsDir"
Write-Host "Address file: $AddressFile"
Push-Location $root
try {
    & $go run ./cmd/lanxi-server serve `
        -database-url $DatabaseUrl `
        -objects-dir $ObjectsDir `
        -listen $Listen `
        -address-file $AddressFile
} finally {
    Pop-Location
}
