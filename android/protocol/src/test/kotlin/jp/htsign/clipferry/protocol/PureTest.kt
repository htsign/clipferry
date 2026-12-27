package jp.htsign.clipferry.protocol

import java.io.File
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class PureTest {
    /** Windows 版（Rust）が作った値と一致するか */
    @Test
    fun `共通のテストベクトルと一致する`() {
        val v = json.parseToJsonElement(File("../../docs/test-vectors.json").readText()).jsonObject
        fun s(k: String) = v.getValue(k).jsonPrimitive.content
        fun b(k: String) = s(k).let { it.unhex(it.length / 2)!! }
        val keys = Keys(b("secret"))
        assertEquals(s("room"), keys.room.hex())
        assertEquals(s("relay_token"), keys.relayToken.hex())
        val (c2s, s2c) = keys.lanSession(b("client_random"), b("server_random"))
        assertEquals(s("lan_c2s"), c2s.hex())
        assertEquals(s("lan_s2c"), s2c.hex())
        val st = StreamCipher(c2s)
        assertEquals(s("lan_frame0"), st.seal(b("plain")).hex())
        assertEquals(s("lan_frame1"), st.seal(b("plain")).hex())
        assertEquals(s("relay_frame"), Sealer.relay(keys).seal(b("plain"), b("nonce12")).hex())
        assertContentEquals(b("plain"), Sealer.relay(keys).open(b("relay_frame")))
        assertEquals(s("discovery"), Discovery(true, s("device_id"), 47821).encode(keys, b("nonce8")).hex())
        val p = Pairing(b("secret"), s("relay_url"), s("relay_key"))
        val q = Pairing.fromLink(s("link"))
        assertContentEquals(p.secret, q.secret)
        assertEquals(p.relayUrl to p.relayKey, q.relayUrl to q.relayKey)
        val m = Message.decode(b("clip_message")) as Message.Clip
        assertEquals("こんにちは", m.data.decodeToString())
        assertEquals(Kind.TEXT, m.header.kind)
        assertEquals(1766660000000, m.header.ts)
    }

    @Test
    fun `壊れた入力を受け付けない`() {
        val keys = Keys(ByteArray(32))
        val d = Discovery(false, "00".repeat(16), 1).encode(keys)
        assertEquals(1, Discovery.decode(d, keys)?.port)
        d[22] = 9
        assertNull(Discovery.decode(d, keys))
        for (b in listOf(byteArrayOf(), byteArrayOf(2, 127, 0, 0, 0), byteArrayOf(1, 1), byteArrayOf(4, 1), byteArrayOf(99))) {
            assertNull(Message.decode(b))
        }
        assertFailsWith<IllegalArgumentException> { Pairing.fromLink("https://example.com") }
        assertFailsWith<IllegalArgumentException> { Pairing.fromLink("clipferry://pair?v=1&s=AAAA") }
        assertFailsWith<IllegalArgumentException> { relayBase("http://example.com") }
        val portZero = assertFailsWith<IllegalArgumentException> { relayBase("https://relay.example.com:0") }
        assertEquals("中継の URL が正しくありません", portZero.message)
        assertEquals("https://a.workers.dev", relayBase(" a.workers.dev/ "))
    }

    @Test
    fun `中継の URL の書き方が違っても、書かれた所へ接続する`() {
        for ((case, url, want) in listOf(
            Triple("符号化されたパス", "https://relay.example.com/a%3Fb", "https://relay.example.com/a%3Fb"),
            Triple("スキームに大文字がある", "HTTPS://relay.example.com", "https://relay.example.com"),
            Triple("日本語のホスト", "https://中継.example", "https://xn--fiqz96i.example"),
            Triple("パスワードに @ がある", "https://user:p@ss@relay.example.com", "https://relay.example.com"),
            Triple("WebSocket のスキーム", "wss://relay.example.com", "https://relay.example.com"),
            Triple("ローカルの平文の WebSocket", "ws://localhost:8787", "http://localhost:8787"),
        )) {
            assertEquals(want, relayBase(url), case)
        }
    }

    @Test
    fun `中継の接続先は書き方だけの違いなら同じで、指す先が違えば別になる`() {
        for ((case, url, want) in listOf(
            Triple("前後に空白がある", " https://relay.example.com\n", "https://relay.example.com"),
            Triple("スキームが無い", "relay.example.com", "https://relay.example.com"),
            Triple("末尾に / がある", "https://relay.example.com/", "https://relay.example.com"),
            Triple("スキームとホストに大文字がある", "HTTPS://Relay.example.com", "https://relay.example.com"),
            Triple("既定のポートを書いている", "https://relay.example.com:443", "https://relay.example.com"),
            Triple("認証情報が付いている", "https://user:pass@relay.example.com", "https://relay.example.com"),
            Triple("クエリとフラグメントが付いている", "https://relay.example.com?a=1#b", "https://relay.example.com"),
            Triple("既定でないポート", "https://relay.example.com:8443", "https://relay.example.com:8443"),
            Triple("大文字のあるパス", "https://relay.example.com/Sub", "https://relay.example.com/Sub"),
            Triple("パスに .. がある", "https://relay.example.com/a/../b", "https://relay.example.com/b"),
            Triple("符号化していない日本語のパス", "https://relay.example.com/経路", "https://relay.example.com/%E7%B5%8C%E8%B7%AF"),
            Triple("省略していない IPv6", "https://[2001:db8:0:0::1]", "https://[2001:db8::1]"),
            Triple("https と同じ相手に繋がる wss", "wss://relay.example.com", "https://relay.example.com"),
            Triple("http と同じ相手に繋がる ws", "ws://localhost:8787", "http://localhost:8787"),
            Triple("URL として読めない", " relay example.com ", "relay example.com"),
        )) {
            assertEquals(want, relayDestination(url), case)
        }
    }

    private object Ignore : Listener {
        override fun onReceived(clip: Clip, apply: Boolean) {}
        override fun onRelaySeq(seq: Long) {}
    }

    @Test
    fun `鍵が同じなら中継の接続先が変わったときだけ受信位置を最初に戻す`() {
        for ((case, url, want) in listOf(
            Triple("表記だけが違う同じ接続先", "https://relay.example/", 7L),
            Triple("別の接続先", "https://other.example", -1L),
        )) {
            val dir = Files.createTempDirectory("e").toFile()
            try {
                val s = Settings(lanEnabled = false, relayUrl = "https://relay.example")
                val engine = Engine(dir, s, Keys(ByteArray(32)), "", ByteArray(32), 7, Ignore)
                try {
                    engine.configure(s.copy(relayUrl = url), Keys(ByteArray(32)), "")

                    assertEquals(want, engine.relaySeq, case)
                } finally {
                    engine.close()
                }
            } finally {
                dir.deleteRecursively()
            }
        }
    }

    @Test
    fun `危険なファイル名を無害化する`() {
        assertEquals("etc/passwd", sanitizePath("../../etc/passwd"))
        assertEquals("C_/Windows/a.txt", sanitizePath("C:\\Windows\\a.txt"))
        assertEquals("_NUL.txt", sanitizePath("NUL.txt"))
        assertEquals("file", sanitizePath("/"))
        assertEquals(listOf("a.txt", "a (2).txt", "b/a.txt", "a (3).txt"), uniquePaths(listOf("a.txt", "/a.txt", "b/a.txt", "A.txt")).map { it.lowercase() })
        val long = sanitizePath("あ".repeat(300) + ".png")
        assertTrue(long.endsWith(".png") && long.toByteArray().size <= 255)
    }

    private fun text(s: String, ts: Long): Clip {
        val h = Header(randomBytes(16).hex(), randomBytes(16).hex(), "t", ts, Kind.TEXT, size = s.toByteArray().size.toLong())
        return Clip(h, s, emptyList(), Clip.hashOf(Kind.TEXT, emptyList(), s, emptyList()))
    }

    @Test
    fun `履歴の上限と重複と保存`() {
        val dir = Files.createTempDirectory("h").toFile()
        val key = ByteArray(32) { 7 }
        var h = History(dir, 3, null)
        listOf("a", "b", "c", "a").forEachIndexed { i, s -> h.add(text(s, i * 10L), true, null) }
        h.add(text("late", 15), false, null)
        assertEquals(listOf("a", "c", "late"), h.entries.map { it.text })
        assertFalse(File(dir, "history").exists(), "メモリのみなら何も書かない")
        h.setStore(key)
        h = History(dir, 3, key)
        assertEquals(listOf("a", "c", "late"), h.entries.map { it.text })
        assertTrue(History(dir.resolve("other"), 3, key).entries.isEmpty())
        h.setStore(null)
        assertFalse(File(dir, "history").exists())
        dir.deleteRecursively()
    }
}
