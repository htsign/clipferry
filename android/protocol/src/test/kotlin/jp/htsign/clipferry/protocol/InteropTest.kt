package jp.htsign.clipferry.protocol

import java.io.File
import java.net.ServerSocket
import java.nio.file.Files
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.TimeUnit
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import org.junit.jupiter.api.Assumptions.assumeTrue

/** Windows 版と同じ Rust 実装（examples/peer）と繋ぎ、相互に送れるか確かめる */
class InteropTest {
    private val peerPath = System.getenv("CLIPFERRY_PEER").orEmpty()
    private val relay = System.getenv("CLIPFERRY_TEST_RELAY").orEmpty()

    private class Node(settings: Settings, pairing: Pairing) : Listener, AutoCloseable {
        val dir: File = Files.createTempDirectory("node").toFile()
        val got = ConcurrentLinkedQueue<Pair<Clip, Boolean>>()
        @Volatile var seq = -1L
        val engine = Engine(dir, settings, Keys(pairing.secret), pairing.relayKey, ByteArray(32), -1, this)

        override fun onReceived(clip: Clip, apply: Boolean) {
            got += clip to apply
        }
        override fun onRelaySeq(seq: Long) {
            this.seq = seq
        }
        override fun close() {
            engine.close()
            dir.deleteRecursively()
        }
        fun file(name: String, data: ByteArray): Pair<String, List<File>> {
            val id = randomBytes(16).hex()
            val f = File(engine.folder(id), name).apply { parentFile.mkdirs(); writeBytes(data) }
            return id to listOf(f)
        }
    }

    private class RustPeer(path: String, p: Pairing, port: Int) : AutoCloseable {
        private val proc = ProcessBuilder(path, p.toLink(), "PC", port.toString()).redirectErrorStream(true).start()
        val lines = ConcurrentLinkedQueue<String>()

        init {
            Thread { proc.inputStream.bufferedReader().forEachLine { lines += it } }.apply { isDaemon = true }.start()
        }
        fun send(s: String) = proc.outputStream.run {
            write("$s\n".toByteArray())
            flush()
        }
        override fun close() {
            proc.outputStream.close()
            proc.waitFor(5, TimeUnit.SECONDS)
            proc.destroyForcibly()
        }
    }

    private fun until(what: String, f: () -> Boolean) {
        val end = System.nanoTime() + 30_000_000_000
        while (!f()) {
            check(System.nanoTime() < end) { "時間切れ: $what" }
            Thread.sleep(30)
        }
    }

    private fun freePort() = ServerSocket(0).use { it.localPort }

    private fun exchange(n: Node, p: RustPeer) {
        assertTrue(n.engine.copyText("Android から 🎉"))
        until("PC が受信") { p.lines.any { it.startsWith("RECV Text") && it.endsWith("Android から 🎉") } }
        p.send("text PC から")
        until("Android が受信") { n.got.any { it.first.text == "PC から" && it.second } }
        assertFalse(n.engine.copyText("PC から"), "受信した内容を送り返さない")

        val big = ByteArray(1_500_003) { (it * 31 shr 3).toByte() }
        val (id, files) = n.file("写真.png", big)
        assertTrue(n.engine.copyFiles(id, Kind.IMAGE, files, listOf("image/png")))
        until("PC が画像を受信") { p.lines.any { it.startsWith("RECV Image") && it.endsWith(sha256(big).hex()) } }

        for (size in listOf(10, 700_001)) {
            val f = Files.createTempFile("送信", ".bin").toFile().apply { writeBytes(big.copyOf(size)) }
            p.send("file ${f.path}")
            until("Android がファイルを受信") { n.got.any { it.first.header.kind == Kind.FILES && it.first.header.size == size.toLong() } }
            val c = n.got.first { it.first.header.size == size.toLong() && it.first.header.kind == Kind.FILES }.first
            assertContentEquals(big.copyOf(size), c.files.single().readBytes())
            f.delete()
        }
        until("進捗表示が消える") { n.engine.state.value.transfers.isEmpty() }
    }

    @Test
    fun `LAN で Rust 版と送受信できる`() {
        assumeTrue(peerPath.isNotEmpty())
        val port = freePort()
        val pair = Pairing(randomBytes(32))
        RustPeer(peerPath, pair, port).use { p ->
            Node(Settings(lanPeers = listOf("127.0.0.1:$port")), pair).use { n ->
                n.engine.start()
                until("接続") { n.engine.state.value.peers.any { it.lan != null && it.name == "PC" } }
                exchange(n, p)
            }
        }
    }

    @Test
    fun `中継で Rust 版と送受信でき、切断中の分も届く`() {
        assumeTrue(peerPath.isNotEmpty() && relay.isNotEmpty())
        val pair = Pairing(randomBytes(32), relay, "test-key")
        val s = Settings(lanEnabled = false, relayEnabled = true, relayUrl = relay)
        RustPeer(peerPath, pair, freePort()).use { p ->
            var seq: Long
            Node(s, pair).use { n ->
                n.engine.start()
                until("接続") { n.engine.state.value.peers.any { it.relay && it.name == "PC" } }
                exchange(n, p)
                until("受信位置") { n.seq > 0 }
                seq = n.seq
            }
            p.send("text 留守の間")
            Thread.sleep(500)
            Node(s, pair).use { n ->
                n.engine.relaySeq = seq
                n.engine.start()
                until("預かり分") { n.got.any { it.first.text == "留守の間" } }
                assertEquals(1, n.got.size)
            }
            Node(s, Pairing(pair.secret, relay, "wrong")).use { n ->
                n.engine.start()
                until("キー違い") { (n.engine.state.value.relay as? RelayState.Error)?.message?.contains("アクセスキー") == true }
            }
        }
    }

    @Test
    fun `鍵が違う相手とは繋がらない`() {
        assumeTrue(peerPath.isNotEmpty())
        val port = freePort()
        RustPeer(peerPath, Pairing(randomBytes(32)), port).use {
            Node(Settings(lanPeers = listOf("127.0.0.1:$port")), Pairing(randomBytes(32))).use { n ->
                n.engine.start()
                Thread.sleep(2500)
                assertTrue(n.engine.state.value.peers.isEmpty())
            }
        }
    }
}
