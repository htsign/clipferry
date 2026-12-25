# Android 版をビルドして dist に置く。端末を USB で繋いであれば、続けてインストールできる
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

$sdk = @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT, "$env:LOCALAPPDATA\Android\Sdk") |
    Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $sdk) {
    Write-Host "Android SDK が見つかりません。Android Studio を入れるか、ANDROID_HOME を設定してください" -ForegroundColor Red
    exit 1
}
$env:ANDROID_HOME = $sdk
# java がなければ、Android Studio に付属のものを使う
if (-not $env:JAVA_HOME -and -not (Get-Command java -ErrorAction SilentlyContinue)) {
    $jbr = "$env:ProgramFiles\Android\Android Studio\jbr"
    if (Test-Path $jbr) { $env:JAVA_HOME = $jbr }
    else {
        Write-Host "Java が見つかりません。JDK 17 以降を入れてください" -ForegroundColor Red
        exit 1
    }
}
Set-Location (Join-Path $root "android")
& .\gradlew.bat :app:assembleRelease
Check "ビルド"
$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
Copy-Item "app\build\outputs\apk\release\app-release.apk" "$dist\clipferry.apk" -Force
Write-Host "できました: $dist\clipferry.apk" -ForegroundColor Green

$adb = Join-Path $sdk "platform-tools\adb.exe"
if ((Test-Path $adb) -and (& $adb devices | Select-String "\tdevice$")) {
    if ((Read-Host "繋がっている端末にインストールしますか？ (y/N)") -eq "y") {
        & $adb install -r "$dist\clipferry.apk"
        Check "インストール"
    }
}
