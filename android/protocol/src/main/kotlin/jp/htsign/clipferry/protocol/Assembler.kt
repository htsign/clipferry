package jp.htsign.clipferry.protocol

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.io.OutputStream

private const val MAX_INCOMING = 4

/** 1 つの接続から届くメッセージをクリップに組み立てる。1 つのスレッドから順に呼ぶ */
internal class Assembler(private val engine: Engine, private val via: String) : AutoCloseable {
    private class Incoming(val header: Header, val late: Boolean, val sink: Sink?) {
        val bytes = java.io.ByteArrayOutputStream()
        var next = 0
        var got = 0L
    }

    /** items の順に連結されたデータを、それぞれのファイルへ書き分ける */
    private class Sink(dir: File, header: Header) : AutoCloseable {
        private val names = uniquePaths(header.items.map { it.name })
        val files = names.map { File(dir, it) }
        private val sizes = header.items.map { it.size }
        private var current = 0
        private var left = sizes[0]
        private var out: OutputStream? = null

        init {
            open()
            advance()
        }

        private fun open() {
            val f = files[current]
            f.parentFile?.mkdirs()
            out = FileOutputStream(f)
        }

        private fun advance() {
            while (left == 0L && current < files.size) {
                out?.close()
                out = null
                current++
                if (current < files.size) {
                    left = sizes[current]
                    open()
                }
            }
        }

        fun write(b: ByteArray) {
            var at = 0
            while (at < b.size) {
                val o = out ?: throw IOException("宣言より多いデータ")
                val n = minOf(left, (b.size - at).toLong()).toInt()
                o.write(b, at, n)
                at += n
                left -= n
                advance()
            }
        }

        override fun close() {
            out?.close()
        }
    }

    private val incoming = HashMap<String, Incoming>()

    /** `late` は中継に預けられていた分 */
    fun handle(m: Message, late: Boolean) {
        when (m) {
            is Message.Clip -> if (begin(m.header, late || m.header.catchup) && m.data.isNotEmpty()) chunk(m.header.id, 0, m.data)
            is Message.Begin -> begin(m.header, late || m.header.catchup)
            is Message.Chunk -> chunk(m.id, m.index, m.data)
            is Message.Abort -> drop(m.id)
            is Message.Greeting, Message.Ping, Message.Pong, is Message.Ack -> {}
        }
    }

    private fun begin(h: Header, late: Boolean): Boolean {
        if (!h.isValid() || !engine.accepts(h) || incoming.size >= MAX_INCOMING || !engine.markSeen(h.id)) return false
        val sink = if (h.kind == Kind.TEXT) null else try {
            Sink(engine.folder(h.id), h)
        } catch (e: IOException) {
            engine.log("受信ファイルを作成できません: ${e.message}")
            engine.folder(h.id).deleteRecursively()
            engine.unmarkSeen(h.id)
            return false
        }
        incoming[h.id] = Incoming(h, late, sink)
        if (h.size > INLINE_MAX) engine.progress(h, via, false, 0)
        finishIfDone(h.id)
        return true
    }

    private fun chunk(id: String, index: Int, data: ByteArray) {
        val i = incoming[id] ?: return
        try {
            if (index != i.next || i.got + data.size > i.header.size) throw IOException("データの順序または大きさが合いません")
            if (i.sink != null) i.sink.write(data) else i.bytes.write(data)
        } catch (e: IOException) {
            engine.log("受信を中止しました: ${e.message}")
            drop(id)
            return
        }
        i.next++
        i.got += data.size
        if (i.header.size > INLINE_MAX) engine.progress(i.header, via, false, i.got)
        finishIfDone(id)
    }

    private fun finishIfDone(id: String) {
        val i = incoming[id] ?: return
        if (i.got < i.header.size) return
        incoming.remove(id)
        engine.progressEnd(id, via)
        i.sink?.close()
        val h = i.header.copy(catchup = false)
        val text = if (h.kind == Kind.TEXT) i.bytes.toByteArray().decodeToString() else null
        val files = i.sink?.files.orEmpty()
        engine.received(Clip(h, text, files, Clip.hashOf(h.kind, h.items, text, files)), i.late)
    }

    private fun drop(id: String) {
        val i = incoming.remove(id) ?: return
        engine.progressEnd(id, via)
        i.sink?.close()
        engine.folder(id).deleteRecursively()
        // 別の経路や再接続で同じものが届いたら受け取れるようにする
        engine.unmarkSeen(id)
    }

    override fun close() = incoming.keys.toList().forEach(::drop)
}
