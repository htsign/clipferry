# clipferry

Windows と Android の間でクリップボードを共有するアプリ。テキスト、画像、ファイルに対応する。

- 同じネットワークの端末は自動で見つけて直接繋ぐ（LAN）
- 外からは、自分の Cloudflare アカウントに置いた中継を通す（WAN）
- LAN で繋がっている相手には LAN で送る。WAN は、LAN で返事がないときの予備と、切断中の相手への預かりに使う
- どちらの経路でも内容を端末側で暗号化する。中継は中身を読めない
- 履歴は 1〜100 件（既定 20 件）。メモリだけに持つか、ディスクにも残すかを選べる

## ビルド

どれもダブルクリックで動く。できたものは `dist` に入る。

| ファイル | 内容 | 必要なもの |
|---|---|---|
| `build-windows.bat` | `dist\clipferry.exe` | Rust 1.95 以降と Visual Studio の C++ ビルドツール |
| `build-android.bat` | `dist\clipferry.apk` | Android SDK と JDK 17 以降（Android Studio に付属） |
| `deploy-relay.bat` | WAN 用の中継を配置・更新 | Node.js と Cloudflare アカウント |

## 使い始める

1. PC で `clipferry.exe` を起動し、「キーを作る」を押す。
2. 他の PC では「リンクをコピー」で得たリンクを貼り付けて「参加する」を押す。
   Android では「QR コードを読み取る」を使う。初回だけカメラの許可を求める。
3. WAN も使うなら、先に `deploy-relay.bat` を実行し、表示された URL とアクセスキーを PC の「設定」→「WAN」に入れる。
   その後に表示したリンクと QR コードには、URL とキーも入る。

初回の起動で Windows ファイアウォールの確認が出たら、「プライベート ネットワーク」を許可する。TCP と UDP の 47821 番を使う。
許可しそびれたときは、「設定」→「LAN」の「Windows ファイアウォールで許可」を使う。

## Windows 版

- 閉じてもタスクトレイに残る。開くにはトレイのアイコンか Ctrl+Alt+V（変更可）を使う。
- 履歴は矢印キーと Enter でも選べる。選んだ項目は他の端末にも送られる。
- 設定は exe と同じフォルダーの `clipferry.json`、履歴と受信ファイルは `data` に置く。書き込めない場所なら `%APPDATA%\clipferry` を使う。
- キーと履歴は DPAPI で保護する。フォルダーを別の PC に移すと読めなくなり、ペアリングし直しになる。
- パスワード管理アプリなどが「履歴に残さない」と指定したコピーは、記録も共有もしない（設定で変更可）。

## Android 版（Android 10 以降）

PC からの受信は自動。Android から送る方法は次のとおり。

- コピーしたら自動で送る。ユーザー補助で「clipferry 自動送信」を有効にする
- 通知の「クリップボードを送る」
- クイック設定のタイル
- 共有メニュー、または文字を選択したときのメニューの「他の端末へ送る」

Android 10 以降、背面のアプリはクリップボードを読めない。自動送信は、コピーを検知した瞬間に見えないウィンドウでフォーカスを得て読む方式で、
アプリや機種によっては検知できないことがある。読み取りのたびに、システムが「貼り付けました」と表示する場合がある。

ブラウザーなどから入れた APK では、ユーザー補助が「制限付き設定」として止められることがある。
その場合は、アプリ情報の右上のメニューから「制限付き設定を許可」を選ぶ。

受信したファイルは、履歴の「⋮」から共有したり「ダウンロード」に保存したりできる。

## 制限

- Android どうしが LAN で繋がるのは、中継も有効にしているときだけ。相手のアドレスを中継経由で知るため。
- 書式付きテキスト（太字や表など）は、文字だけを送る。
- フォルダーは中のファイルごと送る。空のフォルダーは送らない。
- 「メモリにだけ保持する」でも、受信したファイルと Android の画像は、貼り付けに使うため一時的にディスクへ置く。終了時か次回の起動時に消す。
- 中継に預けられるのは 256 KB 以下の内容だけ。大きいものは、相手が繋がっているときだけ届く。

## 構成

```
crates/core   通信・暗号化・履歴（OS に依存しない）
crates/app    Windows 版の画面・トレイ・クリップボード
android/protocol  通信・暗号化・履歴の Kotlin 版（Android に依存しない）
android/app   Android 版
relay         中継（Cloudflare Workers + Durable Objects）
docs          通信仕様と、両方の実装が共有するテストベクトル
assets        アイコン。SVG を直したら
              cargo run --release --locked --manifest-path tools/make_icons/Cargo.toml
```

`crates/core/examples/peer.rs` は画面のない端末で、相互接続の確認に使える。

## テスト

```
cargo test --workspace                 # 中継を使う分は CLIPFERRY_TEST_RELAY があるときだけ動く
cd relay && npm test
cd android && gradlew :protocol:test   # Rust 版と繋ぐ分は CLIPFERRY_PEER があるときだけ動く
```

`.github/workflows/ci.yml` は、環境変数もそろえて全部を実行し、exe と APK を作る。
APK の署名を固定するには、リポジトリの Secrets に `CLIPFERRY_KEYSTORE_BASE64` と `CLIPFERRY_KEYSTORE_PASSWORD`
（別名は `clipferry`）を登録する。登録しないと毎回違う鍵になり、上書きインストールできない。

## ライセンス

[MIT](LICENSE)
