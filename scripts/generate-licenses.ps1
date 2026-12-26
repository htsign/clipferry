# exe に埋め込む、外部ライブラリのライセンス一覧 (JSON) を作る
param([Parameter(Mandatory)][string]$Output)
$ErrorActionPreference = "Stop"
# Invoke-WebRequest の進捗表示は、Windows PowerShell ではダウンロードを大きく遅らせる
$ProgressPreference = "SilentlyContinue"
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$root = Split-Path $PSScriptRoot
$Output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)

# 版を上げるときは、リリースに付いている .sha256 の値に合わせる
$version = "0.9.3"
$sha256 = "9e2942533ef1c592c4a70bdb384cae1550a3f5fc9ae40379b6662e3d2f16fe02"

function Fail($message) {
    Write-Host $message -ForegroundColor Red
    exit 1
}

$name = "cargo-about-$version-x86_64-pc-windows-msvc"
$tools = Join-Path $root "target\tools"
$archive = Join-Path $tools "$name.tar.gz"
if (-not (Test-Path $archive) -or (Get-FileHash $archive -Algorithm SHA256).Hash -ne $sha256) {
    New-Item -ItemType Directory -Force $tools | Out-Null
    Invoke-WebRequest "https://github.com/EmbarkStudios/cargo-about/releases/download/$version/$name.tar.gz" -OutFile $archive -UseBasicParsing
    if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne $sha256) {
        Fail "$archive の sha256 が合いません"
    }
}
# GNU の tar は "C:" をホスト名と解釈するので、相対パスで渡す
Push-Location $tools
tar -xf "$name.tar.gz"
$extracted = $LASTEXITCODE
Pop-Location
if ($extracted -ne 0) { Fail "cargo-about を展開できません" }

$app = Join-Path $root "crates\app"
# about.toml の指定で元のリポジトリから取る本文は、一時的な通信の失敗で欠けることがある
$waits = @(10, 30)
for ($attempt = 0; ; $attempt++) {
    & (Join-Path $tools "$name\cargo-about.exe") generate --locked --fail -m (Join-Path $app "Cargo.toml") -o $Output (Join-Path $app "about.hbs")
    if ($LASTEXITCODE -ne 0) { Fail "cargo-about の実行に失敗しました" }

    # cargo-about は、本文を見つけられないと雛形を出力して成功する
    $licenses = Get-Content $Output -Raw -Encoding UTF8 | ConvertFrom-Json
    $errors = @()
    foreach ($license in $licenses) {
        if ($license.text -match "<(year|yyyy|owner|copyright holders?|name of (author|copyright (holder|owner)))>") {
            $crates = ($license.crates | ForEach-Object { "$($_.name) $($_.version)" }) -join ", "
            $errors += "$($license.id) の著作権表示が雛形のままです: $crates"
        }
    }
    # このフォントの表示は about.toml の指定でだけ入る
    if (@($licenses | ForEach-Object { $_.id }) -notcontains "Bitstream-Vera") {
        $errors += "Hack フォントのライセンスが入っていません: epaint_default_fonts"
    }
    if (-not $errors) { break }

    # やり直しの cargo-about が失敗しても、検査に通らなかった一覧を残さない
    Remove-Item $Output
    if ($attempt -ge $waits.Count) {
        Fail (($errors -join "`n") + "`n上に failed to fetch の警告があれば、通信を確かめてもう一度実行してください`n警告が無ければ、crates\app\about.toml の clarify を直してください")
    }
    Write-Host "ライセンス一覧が検査に通らないので、$($waits[$attempt]) 秒待ってやり直します"
    Start-Sleep -Seconds $waits[$attempt]
}
