# Compila e monta a pasta dist. Uso: powershell -ExecutionPolicy Bypass -File .\scripts\compilar.ps1 [-Cursores]
param([switch]$Cursores)
$ErrorActionPreference = 'Stop'
$raiz = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $raiz 'dist'
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if ($cargo) { $cargo = $cargo.Source } else { $cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }

Push-Location $raiz
try {
    & $cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'A compilacao falhou.' }
    $alvo = (& $cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
} finally { Pop-Location }

New-Item -ItemType Directory -Force $dist | Out-Null
$exe = Join-Path $dist 'mac-dock.exe'
$aberto = @(Get-Process mac-dock -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }).Count -gt 0
if ($aberto) {
    & $exe --sair
    for ($i = 0; $i -lt 80 -and (Get-Process mac-dock -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 100 }
}
Copy-Item (Join-Path $alvo 'release\mac-dock.exe') $exe -Force

if ($Cursores) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $url = 'https://github.com/ful1e5/apple_cursor/releases/download/v2.0.1/macOS-Windows.zip'
    $sha = '64a2c74780908954a2ec497f67919709280ebb8ebdf3e3b9336bac071589c9de'
    $zip = Join-Path $env:TEMP 'mac-dock-cursores.zip'
    Invoke-WebRequest $url -OutFile $zip -UseBasicParsing
    if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne $sha) { Remove-Item $zip; throw 'O pacote de cursores nao e o esperado.' }
    $pasta = Join-Path $dist 'cursores'
    New-Item -ItemType Directory -Force $pasta | Out-Null
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $z = [IO.Compression.ZipFile]::OpenRead($zip)
    try {
        # So os desenhos; o instalador do pacote nao e usado.
        $z.Entries | Where-Object { $_.FullName -match '^macOS-Extra-Large-Windows/[^/]+\.(cur|ani)$' } | ForEach-Object {
            [IO.Compression.ZipFileExtensions]::ExtractToFile($_, (Join-Path $pasta $_.Name), $true)
        }
    } finally { $z.Dispose() }
    Remove-Item $zip
}
if ($aberto) { explorer.exe "`"$exe`"" }
"Pronto: $exe"
