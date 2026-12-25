package jp.htsign.clipferry.protocol

import java.io.File
import java.security.MessageDigest

/**
 * 画像とファイルは、クリップボードから URI で渡せるよう必ず実ファイルとして持つ。
 * 置き場所は `received/<ID>/`。
 */
class Clip(val header: Header, val text: String?, val files: List<File>, val hash: String) {
    val id get() = header.id

    fun with(header: Header) = Clip(header, text, files, hash)

    companion object {
        fun hashOf(kind: Kind, items: List<Item>, text: String?, files: List<File>): String {
            val d = MessageDigest.getInstance("SHA-256")
            d.update(kind.ordinal.toByte())
            if (text != null) d.update(text.toByteArray())
            if (kind == Kind.FILES) items.forEach { d.update("${it.name}\u0000${it.size}\u0000".toByteArray()) }
            val buf = ByteArray(64 * 1024)
            for (f in files) {
                f.inputStream().use { s ->
                    while (true) {
                        val n = s.read(buf)
                        if (n < 0) break
                        d.update(buf, 0, n)
                    }
                }
            }
            return d.digest().hex()
        }
    }
}

private val reserved = Regex("(?i)(CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])")

/** 相手から届いたファイル名を安全な相対パスにする。親フォルダーへ抜ける指定などを無効にする */
fun sanitizePath(name: String): String {
    val parts = name.split('/', '\\').mapNotNull { part ->
        val s = part.map { if (it.isISOControl() || it in "<>:\"|?*") '_' else it }.joinToString("")
            .trimEnd('.', ' ').trimStart()
        when {
            s.isEmpty() -> null
            reserved.matches(s.substringBefore('.').trimEnd()) -> "_$s"
            else -> s
        }
    }.map(::shorten)
    return parts.joinToString("/").ifEmpty { "file" }
}

/** 拡張子を残して 80 文字以内に縮める（Android のファイル名は UTF-8 で 255 バイトまで） */
private fun shorten(s: String): String {
    val max = 80
    if (s.length <= max) return s
    val ext = s.substringAfterLast('.', "").takeIf { it.length in 1..16 }
    val cut = s.take(if (ext == null) max else max - ext.length - 1)
    // サロゲートペアの途中で切らない
    val safe = if (cut.last().isHighSurrogate()) cut.dropLast(1) else cut
    return if (ext == null) safe else "$safe.$ext"
}

/** 無害化した結果が重なったら番号を付ける */
fun uniquePaths(names: List<String>): List<String> {
    val used = HashSet<String>()
    return names.map { n ->
        val p = sanitizePath(n)
        val dir = p.substringBeforeLast('/', "")
        val file = p.substringAfterLast('/')
        val dot = file.lastIndexOf('.').takeIf { it > 0 } ?: file.length
        var cand = p
        var i = 2
        while (!used.add(cand.lowercase())) {
            val f = "${file.substring(0, dot)} ($i)${file.substring(dot)}"
            cand = if (dir.isEmpty()) f else "$dir/$f"
            i++
        }
        cand
    }
}
