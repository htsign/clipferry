// wrangler dev を起動して、実際の WebSocket で中継の動作を確かめる
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomBytes } from "node:crypto";
import WebSocket from "ws";

const PORT = 18787;
const KEY = "test-key";
const state = mkdtempSync(join(tmpdir(), "relay-test-"));
let proc;

before(async () => {
  proc = spawn(process.execPath, ["node_modules/wrangler/bin/wrangler.js", "dev", "--port", String(PORT),
    "--persist-to", state, "--var", `RELAY_KEY:${KEY}`], { stdio: "ignore" });
  for (let i = 0; i < 120; i++) {
    try {
      await fetch(`http://127.0.0.1:${PORT}/`);
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 500));
    }
  }
  throw new Error("wrangler dev did not start");
});

after(async () => {
  const done = new Promise((r) => proc.once("exit", r));
  proc.kill("SIGTERM");
  await done;
  rmSync(state, { recursive: true, force: true });
});

const id = () => randomBytes(16).toString("hex");
const token = () => randomBytes(32).toString("hex");

function connect(room, tok, device, since = -1, key = KEY) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${PORT}/v1/room/${room}?device=${device}&since=${since}`, {
      headers: { Authorization: `Bearer ${key}`, "X-Room-Token": tok },
    });
    const client = { ws, device, bin: [], text: [], closed: null };
    ws.on("message", (d, isBinary) => (isBinary ? client.bin.push(d) : client.text.push(d.toString())));
    ws.on("close", (code) => (client.closed = code));
    ws.on("open", () => resolve(client));
    ws.on("unexpected-response", (_q, res) => reject(new Error(`status ${res.statusCode}`)));
    ws.on("error", reject);
  });
}

async function until(fn, what) {
  for (let i = 0; i < 100; i++) {
    if (fn()) return;
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`timeout: ${what}`);
}

const pack = (store, exclude, frame) =>
  Buffer.concat([Buffer.from([store ? 1 : 0, exclude.length]), ...exclude.map((x) => Buffer.from(x, "hex")), frame]);
const unpack = (b) => ({ kind: b[0], seq: Number(b.readBigUInt64BE(1)), frame: b.subarray(9) });

test("アクセスキーと部屋のトークンが違うと入れない", async () => {
  const [room, tok] = [id(), token()];
  await assert.rejects(connect(room, tok, id(), -1, "wrong"), /401/);
  const a = await connect(room, tok, id());
  await assert.rejects(connect(room, token(), id()), /403/);
  a.ws.close();
});

test("他の端末へ届き、送信元と除外した端末には届かない", async () => {
  const [room, tok] = [id(), token()];
  const [a, b, c] = [await connect(room, tok, id()), await connect(room, tok, id()), await connect(room, tok, id())];
  await until(() => a.text.some((t) => JSON.parse(t).ids?.length === 3), "peers");
  const frame = randomBytes(64);
  a.ws.send(pack(false, [c.device], frame));
  await until(() => b.bin.length === 1, "b receives");
  assert.deepEqual(unpack(b.bin[0]), { kind: 0, seq: 0, frame });
  await new Promise((r) => setTimeout(r, 300));
  assert.equal(a.bin.length, 0);
  assert.equal(c.bin.length, 0);
  a.ws.send("ping");
  await until(() => a.text.includes("pong"), "pong");
  b.ws.close();
  await until(() => JSON.parse(a.text.filter((t) => t !== "pong").at(-1)).ids?.length === 2, "peers after close");
  a.ws.close();
  c.ws.close();
});

test("切断中の分を預かり、受け取り済みは送り直さない", async () => {
  const [room, tok, late] = [id(), token(), id()];
  const a = await connect(room, tok, id());
  const first = await connect(room, tok, late);
  await until(() => first.text.length > 0, "welcome");
  const since = JSON.parse(first.text[0]).seq;
  first.ws.close();
  const frames = Array.from({ length: 25 }, () => randomBytes(50));
  for (const f of frames) a.ws.send(pack(true, [], f));
  a.ws.send(pack(true, [], randomBytes(301 * 1024)));
  await new Promise((r) => setTimeout(r, 500));

  const again = await connect(room, tok, late, since);
  await until(() => again.bin.length >= 20, "backlog");
  const got = again.bin.map(unpack);
  assert.equal(got.length, 20);
  assert.ok(got.every((g) => g.kind === 1));
  assert.deepEqual(got.map((g) => g.frame), frames.slice(5));
  again.ws.close();

  const third = await connect(room, tok, late, got.at(-1).seq);
  const fresh = await connect(room, tok, id());
  await new Promise((r) => setTimeout(r, 400));
  assert.equal(third.bin.length, 0);
  assert.equal(fresh.bin.length, 0);
  for (const c of [a, third, fresh]) c.ws.close();
});

test("同じ端末が繋ぎ直すと古い接続を閉じる", async () => {
  const [room, tok, dev] = [id(), token(), id()];
  const old = await connect(room, tok, dev);
  const now = await connect(room, tok, dev);
  // TCP の切断はローカル環境では遅れて来るため、Close フレームを受けたかどうかで見る
  await until(() => old.ws.readyState >= WebSocket.CLOSING, "old closed");
  assert.equal(now.ws.readyState, WebSocket.OPEN);
  now.ws.close();
});
