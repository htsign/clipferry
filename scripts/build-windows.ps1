# Windows 版をビルドして dist に置く
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$root = Split-Path $PSScriptRoot

function Need($command, $message) {
    if (-not (Get-Command $command -ErrorAction SilentlyContinue)) {
        Write-Host $message -ForegroundColor Red
        exit 1
    }
}
function Check($what) {
    if ($LASTEXITCODE -ne 0) {
        Write-Host "$what に失敗しました。上の表示を確認してください" -ForegroundColor Red
        exit 1
    }
}

Need cargo "Rust が見つかりません。https://rustup.rs からインストールしてください"
Set-Location $root
$licenses = Join-Path $root "target\licenses.json"
& (Join-Path $PSScriptRoot "generate-licenses.ps1") $licenses
Check "ライセンス一覧の生成"
$env:CLIPFERRY_LICENSES = $licenses
cargo build --release --locked -p clipferry
Check "ビルド"
$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
# target の場所を変えている環境でも見つけられるよう、cargo に聞く
$target = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
try {
    Copy-Item (Join-Path $target "release\clipferry.exe") $dist -Force
} catch {
    Write-Host "dist の clipferry.exe を置き換えられません。起動中なら、トレイから終了してもう一度実行してください" -ForegroundColor Red
    exit 1
}
Write-Host "できました: $dist\clipferry.exe" -ForegroundColor Green
