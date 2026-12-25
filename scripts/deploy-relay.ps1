# WAN 用の中継を自分の Cloudflare アカウントに置く。2 回目以降は更新になる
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

Need npm "Node.js が見つかりません。https://nodejs.org からインストールしてください"
Set-Location (Join-Path $root "relay")
npm ci
Check "準備"

# アクセスキーは初回だけ作り、以後は同じものを使う
$keyFile = Join-Path (Get-Location) "relay-key.txt"
if (-not (Test-Path $keyFile)) {
    $b = New-Object byte[] 32
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    $rng.GetBytes($b)
    [IO.File]::WriteAllText($keyFile, [Convert]::ToBase64String($b).TrimEnd("=").Replace("+", "-").Replace("/", "_"))
}
$key = [IO.File]::ReadAllText($keyFile).Trim()

# 初回はブラウザーで Cloudflare へのログインを求められる
$secrets = [IO.Path]::GetTempFileName()
$result = [IO.Path]::GetTempFileName()
$url = $null
try {
    [IO.File]::WriteAllText($secrets, (@{ RELAY_KEY = $key } | ConvertTo-Json))
    # 画面の表示を加工すると対話できなくなるので、URL は結果ファイルから読む
    $env:WRANGLER_OUTPUT_FILE_PATH = $result
    npx wrangler deploy --secrets-file $secrets
    Check "デプロイ"
    foreach ($line in [IO.File]::ReadAllLines($result)) {
        if (-not $line.Trim()) { continue }
        $o = $line | ConvertFrom-Json
        if ($o.type -eq "deploy" -and $o.targets) { $url = @($o.targets)[0] }
    }
} finally {
    $env:WRANGLER_OUTPUT_FILE_PATH = $null
    Remove-Item $secrets, $result -ErrorAction SilentlyContinue
}
if ($url -and $url -notmatch "^https?://") { $url = "https://$url" }
if (-not $url) { $url = "（上の表示にある https://….workers.dev の URL）" }

Write-Host ""
Write-Host "中継を用意できました。clipferry の「設定」→「WAN」に入力してください" -ForegroundColor Green
Write-Host "  中継の URL    : $url"
Write-Host "  アクセスキー  : $key"
Write-Host "キーは relay\relay-key.txt にも保存しました。このファイルは公開しないでください"
