import { DurableObject } from "cloudflare:workers";

const MAX_STORED_FRAME = 300 * 1024;
const MAX_STORED_COUNT = 20;
const STORE_TTL_MS = 24 * 60 * 60 * 1000;
const MAX_FRAME = 1024 * 1024;
const MAX_DEVICES = 32;

const HEX32 = /^[0-9a-f]{32}$/;
const HEX64 = /^[0-9a-f]{64}$/;

async function sha256Hex(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return hex(new Uint8Array(digest));
}

function hex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** 長さの違いも含めて一定時間で比べる。 */
async function secretEquals(a: string, b: string): Promise<boolean> {
  const enc = new TextEncoder();
  const [x, y] = await Promise.all([
    crypto.subtle.digest("SHA-256", enc.encode(a)),
    crypto.subtle.digest("SHA-256", enc.encode(b)),
  ]);
  return crypto.subtle.timingSafeEqual(x, y);
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const match = /^\/v1\/room\/([0-9a-f]{32})$/.exec(url.pathname);
    if (!match) return new Response("not found", { status: 404 });

    // キーが未設定のまま公開されても、誰にも使わせない
    if (!env.RELAY_KEY) return new Response("RELAY_KEY is not configured", { status: 503 });
    const auth = request.headers.get("Authorization") ?? "";
    const key = auth.startsWith("Bearer ") ? auth.slice(7) : "";
    if (!(await secretEquals(key, env.RELAY_KEY))) return new Response("unauthorized", { status: 401 });

    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected websocket", { status: 426 });
    }
    return env.ROOM.getByName(match[1]).fetch(request);
  },
} satisfies ExportedHandler<Env>;

interface Attachment {
  device: string;
}

export class Room extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec(`
      CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
      CREATE TABLE IF NOT EXISTS frames (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        sender TEXT NOT NULL,
        ts INTEGER NOT NULL,
        data BLOB NOT NULL
      );
    `);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const device = url.searchParams.get("device") ?? "";
    const since = Number(url.searchParams.get("since") ?? "-1");
    const token = request.headers.get("X-Room-Token") ?? "";
    if (!HEX32.test(device) || !HEX64.test(token) || !Number.isSafeInteger(since)) {
      return new Response("bad request", { status: 400 });
    }

    // 最初に入った端末のトークンを部屋の鍵にする。以後は一致しないと入れない
    const hash = await sha256Hex(token);
    const sql = this.ctx.storage.sql;
    sql.exec("INSERT OR IGNORE INTO meta (k, v) VALUES ('token', ?)", hash);
    const known = sql.exec<{ v: string }>("SELECT v FROM meta WHERE k = 'token'").one().v;
    if (!(await secretEquals(known, hash))) return new Response("forbidden", { status: 403 });

    // 同じ端末の古い接続は閉じる
    for (const old of this.ctx.getWebSockets(device)) old.close(4000, "replaced");
    if (this.peerIds().length >= MAX_DEVICES) return new Response("room is full", { status: 409 });

    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    this.ctx.acceptWebSocket(server, [device]);
    server.serializeAttachment({ device } satisfies Attachment);

    this.purge();
    const last = this.lastSeq();
    server.send(JSON.stringify({ t: "welcome", seq: last }));
    if (since >= 0) {
      // 中継を作り直して番号が戻った場合は、残っている分をすべて渡す
      const from = since > last ? 0 : since;
      const rows = sql.exec<{ seq: number; data: ArrayBuffer }>(
        "SELECT seq, data FROM frames WHERE seq > ? AND sender <> ? ORDER BY seq", from, device);
      for (const row of rows) server.send(envelope(1, row.seq, new Uint8Array(row.data)));
    }
    this.broadcastPeers();
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message === "string") return;
    if (message.byteLength > MAX_FRAME) {
      ws.close(1009, "frame too large");
      return;
    }
    const bytes = new Uint8Array(message);
    if (bytes.length < 2) return;
    const store = (bytes[0] & 1) !== 0;
    const count = bytes[1];
    const start = 2 + count * 16;
    // nonce 12 + タグ 16 に満たないものは正しいフレームではない
    if (bytes.length < start + 28) return;
    const exclude = new Set<string>();
    for (let i = 0; i < count; i++) exclude.add(hex(bytes.subarray(2 + i * 16, 18 + i * 16)));
    const frame = bytes.subarray(start);
    const sender = (ws.deserializeAttachment() as Attachment).device;

    let seq = 0;
    if (store && frame.length <= MAX_STORED_FRAME) {
      seq = this.ctx.storage.sql
        .exec<{ seq: number }>("INSERT INTO frames (sender, ts, data) VALUES (?, ?, ?) RETURNING seq",
          sender, Date.now(), frame)
        .one().seq;
      this.purge();
      if ((await this.ctx.storage.getAlarm()) === null) {
        await this.ctx.storage.setAlarm(Date.now() + STORE_TTL_MS);
      }
    }

    const out = envelope(0, seq, frame);
    for (const peer of this.ctx.getWebSockets()) {
      if (peer === ws || peer.readyState !== WebSocket.OPEN) continue;
      const id = (peer.deserializeAttachment() as Attachment).device;
      if (id === sender || exclude.has(id)) continue;
      try {
        peer.send(out);
      } catch {
        // 切れかけの相手は webSocketClose で片付く
      }
    }
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    this.broadcastPeers(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    this.broadcastPeers(ws);
  }

  async alarm(): Promise<void> {
    this.purge();
    const oldest = this.ctx.storage.sql
      .exec<{ ts: number | null }>("SELECT MIN(ts) AS ts FROM frames").one().ts;
    if (oldest !== null) await this.ctx.storage.setAlarm(oldest + STORE_TTL_MS);
  }

  private purge(): void {
    this.ctx.storage.sql.exec(
      "DELETE FROM frames WHERE ts <= ? OR seq <= (SELECT MAX(seq) FROM frames) - ?",
      Date.now() - STORE_TTL_MS, MAX_STORED_COUNT);
  }

  private lastSeq(): number {
    // 削除後も番号が戻らないよう、AUTOINCREMENT の管理表を見る
    const row = this.ctx.storage.sql
      .exec<{ seq: number }>("SELECT seq FROM sqlite_sequence WHERE name = 'frames'").toArray()[0];
    return row?.seq ?? 0;
  }

  private peerIds(except?: WebSocket): string[] {
    const ids = new Set<string>();
    for (const ws of this.ctx.getWebSockets()) {
      if (ws !== except && ws.readyState === WebSocket.OPEN) {
        ids.add((ws.deserializeAttachment() as Attachment).device);
      }
    }
    return [...ids].sort();
  }

  private broadcastPeers(except?: WebSocket): void {
    const text = JSON.stringify({ t: "peers", ids: this.peerIds(except) });
    for (const ws of this.ctx.getWebSockets()) {
      if (ws === except || ws.readyState !== WebSocket.OPEN) continue;
      try {
        ws.send(text);
      } catch {
        // 切れかけの相手は webSocketClose で片付く
      }
    }
  }
}

function envelope(kind: 0 | 1, seq: number, frame: Uint8Array): Uint8Array {
  const out = new Uint8Array(9 + frame.length);
  out[0] = kind;
  new DataView(out.buffer).setBigUint64(1, BigInt(seq));
  out.set(frame, 9);
  return out;
}
