# clipferry プロトコル v1

Windows 版（`crates/core`）と Android 版（`android/`）が同じ仕様を別々に実装している。
変更するときは両方と `docs/test-vectors.json` を同時に直す。

整数はすべてビッグエンディアン。ID は 16 バイトの乱数で、JSON や URL の中では小文字 16 進 32 文字で書く。

## 1. ペアリング

1 台目が 32 バイトの乱数 `secret` を作り、全端末で共有する。受け渡しは次のリンク（文字列または QR コード）で行う。

```
clipferry://pair?v=1&s=<secret: base64url, パディングなし>&r=<中継の URL>&k=<中継のアクセスキー>
```

`r` と `k` は WAN を使う場合だけ付く。値はパーセントエンコードする。

## 2. 鍵

HKDF-SHA256（ikm = secret、salt = なし）で用途ごとに導出する。

| info | 長さ | 用途 |
|---|---|---|
| `clipferry/1 room` | 16 | 中継の部屋 ID（公開情報） |
| `clipferry/1 relay-token` | 32 | 部屋に入るためのトークン |
| `clipferry/1 e2e` | 32 | 中継に渡すデータの AES-256-GCM 鍵 |
| `clipferry/1 lan` | 32 | LAN のセッション鍵の元 |
| `clipferry/1 discovery` | 32 | 探索パケットの HMAC 鍵 |

## 3. メッセージ（LAN・中継で共通の平文）

先頭 1 バイトが種別。

| 種別 | 名前 | 本体 |
|---|---|---|
| 1 | HELLO | JSON `{"id","name","platform","version","lan"}`。`lan` は中継で送るときだけ付く、待ち受けアドレス（`IP:ポート`）の配列 |
| 2 | CLIP | u32 ヘッダー長、ヘッダー JSON、データ（合計 256 KiB 以下のクリップ） |
| 3 | BEGIN | ヘッダー JSON |
| 4 | CHUNK | クリップ ID 16 バイト、u32 連番、データ（256 KiB 以下） |
| 5 | ABORT | クリップ ID 16 バイト |
| 6 / 7 | PING / PONG | なし（LAN のみ） |
| 8 | ACK | クリップ ID 16 バイト（LAN のみ。CLIP を受け取ったら返す） |

クリップのヘッダー:

```json
{"id":"<hex>","origin":"<端末 ID>","origin_name":"PC","ts":1766660000000,
 "kind":"text|image|files","items":[{"name":"a/b.txt","mime":"text/plain","size":12}],
 "size":12,"catchup":false}
```

- `text`: データは UTF-8。`items` は空。
- `image`: データは画像ファイルそのもの。`items[0].mime` に形式が入る。
- `files`: `items` の順に中身を連結したもの。`name` は `/` 区切りの相対パス。受信側は必ず無害化する。
- `catchup`: 接続した直後に送る「最後のクリップ」。受信側は、自分が最後にコピーした時刻より新しいときだけクリップボードへ入れる。

同じ `id` を 2 回受け取ったら 2 回目を捨てる。LAN と中継の両方から届くことがあるため。

## 4. LAN

### 探索（UDP、既定ポート 47821）

47 バイト固定。

```
"CFD1" | 種別 u8 (1=probe, 2=reply) | 端末 ID 16 | TCP ポート u16（待ち受けない端末は 0）| 乱数 8 | HMAC-SHA256 の先頭 16
```

probe を受けた端末は、送信元へ reply を 1 回だけ返す。

### 接続（TCP）

1. 接続した側が `"CFL1" | 乱数 32`、受けた側が `"CFL1" | 乱数 32` を平文で送る。
2. セッション鍵 = HKDF-SHA256(ikm = lan 鍵, salt = 接続側の乱数 ‖ 受け側の乱数, info = `clipferry/1 c2s` または `clipferry/1 s2c`)。
3. 以降は `u32 長さ | AES-256-GCM 暗号文`。nonce は `0 が 4 バイト | u64 カウンター`（方向ごとに 0 から）。AAD なし。
4. 双方とも最初に HELLO を送る。復号に失敗したら切断する。

端末 ID の小さい側が先に接続し、4 秒たっても繋がらなければ大きい側からも接続する。
どちらからも繋がった場合は、小さい側から接続したものを残す。片方が受信を塞いでいても、これで繋がる。

探索が届かなくても、中継の HELLO で相手の `lan` が分かり、それが自分と同じサブネットにあれば直接接続する。
Android は探索パケットを待ち受けず、自分から送るだけにする（TCP は空いているポートで待ち受ける）。

### LAN の優先

LAN で繋がっている相手は、中継へ送るときの除外リストに入れる。CLIP（256 KiB 以下）を LAN で送って
3 秒以内に ACK がなければ、その相手にだけ中継で送り直す。

## 5. 中継（WebSocket）

```
GET /v1/room/<部屋 ID>?device=<端末 ID>&since=<最後に受け取った seq。初回は -1>
Authorization: Bearer <アクセスキー>
X-Room-Token: <relay-token を 16 進で>
```

- 端末 → 中継: `flags u8 (bit0 = 預かり可) | n u8 | 除外する端末 ID 16 × n | フレーム`
- 中継 → 端末: `種別 u8 (0 = 即時, 1 = 預かり分) | seq u64 | フレーム`
- 中継 → 端末（テキスト）: `{"t":"welcome","seq":N}`、`{"t":"peers","ids":[...]}`
- 端末 → 中継（テキスト）: `ping`。中継は `pong` を返す。

フレーム = `nonce 12 | AES-256-GCM 暗号文`。AAD は `clipferry/1 relay <部屋 ID>`。中継は中身を復号できない。

預かるのは 300 KiB 以下のフレームを最大 20 件、24 時間まで。
