package jp.htsign.clipferry.protocol

import java.io.File
import java.io.IOException
import kotlinx.serialization.Serializable

/** 新しい順の履歴。`key` があるときだけ、暗号化してディスクにも書く。呼び出し側で排他する */
class History(private val data: File, private var limit: Int, key: ByteArray?) {
    private val dir = File(data, "history")
    private val received = File(data, "received")
    private val list = ArrayList<Clip>()
    private var store = key?.let(::sealer)

    @Serializable
    private class Meta(val header: Header, val text: String? = null, val files: List<String> = emptyList(), val hash: String)

    val entries: List<Clip> get() = list.toList()

    init {
        if (store != null) load() else dir.deleteRecursively()
        removeOrphans(null)
    }

    fun folder(id: String) = File(received, id)

    operator fun get(id: String) = list.firstOrNull { it.id == id }

    /** 同じ内容があれば古い方を消してから入れる。`newest` が false なら時刻順の位置に入れる */
    fun add(clip: Clip, newest: Boolean, keep: String?) {
        list.firstOrNull { it.hash == clip.hash }?.let {
            list.remove(it)
            // 同じ ID のまま入れ直すときは、実ファイルをそのまま使う
            erase(it, if (it.id == clip.id) clip.id else keep)
        }
        val at = if (newest) 0 else list.indexOfFirst { it.header.ts <= clip.header.ts }.let { if (it < 0) list.size else it }
        list.add(at, clip)
        write(clip)
        trim(keep)
        writeIndex()
    }

    fun remove(id: String, keep: String?) {
        list.firstOrNull { it.id == id }?.let {
            list.remove(it)
            erase(it, keep)
        }
        writeIndex()
    }

    fun clear(keep: String?) {
        list.forEach { erase(it, keep) }
        list.clear()
        writeIndex()
    }

    fun setLimit(n: Int, keep: String?) {
        limit = n
        trim(keep)
        writeIndex()
    }

    /** 「メモリのみ」にしたときはディスク上の履歴を消す */
    fun setStore(key: ByteArray?) {
        store = key?.let(::sealer)
        if (store == null) {
            dir.deleteRecursively()
        } else {
            list.forEach(::write)
            writeIndex()
        }
    }

    private fun trim(keep: String?) {
        while (list.size > limit) erase(list.removeAt(list.lastIndex), keep)
    }

    /** `keep` はいまクリップボードに載っているもの。貼り付けられなくなるので実ファイルは残す */
    private fun erase(c: Clip, keep: String?) {
        if (store != null) file(c.id).delete()
        if (c.id != keep) folder(c.id).deleteRecursively()
    }

    fun removeOrphans(keep: String?) {
        received.listFiles()?.forEach { if (it.name != keep && get(it.name) == null) it.deleteRecursively() }
    }

    private fun file(id: String) = File(dir, "$id.bin")

    private fun write(c: Clip) {
        val s = store ?: return
        val base = folder(c.id)
        val files = c.files.map { it.relativeTo(base).path }
        writeAtomic(file(c.id), s.seal(json.encodeToString(Meta(c.header, c.text, files, c.hash)).toByteArray()))
    }

    private fun writeIndex() {
        val s = store ?: return
        writeAtomic(File(dir, "index.bin"), s.seal(json.encodeToString(list.map { it.id }).toByteArray()))
    }

    private fun load() {
        val s = store ?: return
        fun read(f: File) = runCatching { s.open(f.readBytes())?.decodeToString() }.getOrNull()
        val ids = read(File(dir, "index.bin"))?.let { runCatching { json.decodeFromString<List<String>>(it) }.getOrNull() }
        for (id in ids.orEmpty().take(limit)) {
            val m = read(file(id))?.let { runCatching { json.decodeFromString<Meta>(it) }.getOrNull() } ?: continue
            val files = m.files.map { File(folder(id), it) }
            if (files.all { it.isFile }) list += Clip(m.header, m.text, files, m.hash)
        }
        // 索引にない残骸（書き込み途中の終了など）を消す
        dir.listFiles()?.forEach { if (it.name != "index.bin" && get(it.nameWithoutExtension) == null) it.delete() }
    }

    private fun sealer(key: ByteArray) = Sealer(key, "clipferry history")

    private fun writeAtomic(f: File, b: ByteArray) {
        dir.mkdirs()
        val tmp = File(dir, "${f.name}.tmp")
        tmp.writeBytes(b)
        if (!tmp.renameTo(f)) throw IOException("${f.name} を保存できません")
    }
}
