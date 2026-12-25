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
        assertEquals("https://a.workers.dev", relayBase(" a.workers.dev/ "))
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
