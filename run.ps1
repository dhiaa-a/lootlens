# LootLens launcher.
#   .\run.ps1                    start the overlay (Rust build; compiled on first run)
#   .\run.ps1 -Python            start the older Python build instead
#   .\run.ps1 --scan shot.png    run OCR + pricing once on a screenshot
#   .\run.ps1 --lookup "Heavy Belt" normal 80 82    one real trade-site lookup
param([switch]$Python, [Parameter(ValueFromRemainingArguments = $true)] $Rest)
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if ($Python) {
    if (-not (Test-Path ".venv\Scripts\python.exe")) {
        py -3.12 -m venv .venv
        .\.venv\Scripts\python.exe -m pip install --upgrade pip
        .\.venv\Scripts\python.exe -m pip install -r requirements.txt
    }
    .\.venv\Scripts\python.exe -m lootlens @Rest
    return
}

$exe = "rust\target\release\lootlens.exe"
$newest = (Get-ChildItem rust\src, rust\Cargo.toml -Recurse -File | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime
if (-not (Test-Path $exe) -or (Get-Item $exe).LastWriteTime -lt $newest) {
    Write-Host "Building LootLens (first run takes a few minutes)..."
    Push-Location rust
    cargo build --release
    if ($LASTEXITCODE -ne 0) { Pop-Location; throw "build failed" }
    Pop-Location
}
& $exe @Rest
