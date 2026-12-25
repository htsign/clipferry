package jp.htsign.clipferry

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PersistableBundle
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import jp.htsign.clipferry.protocol.Clip
import jp.htsign.clipferry.protocol.Kind
import jp.htsign.clipferry.protocol.randomBytes
import jp.htsign.clipferry.protocol.hex
import jp.htsign.clipferry.protocol.uniquePaths
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/** クリップボードの読み書き */
class Board(private val app: App) {
    private val manager = app.getSystemService(ClipboardManager::class.java)
    private val authority = "${app.packageName}.files"

    /** 自分が書き込んだ直後の検知を無視するために使う */
    @Volatile var writtenAt = 0L; private set

    enum class Result { SENT, SAME, EMPTY, SECRET, FAILED }

    fun uri(f: File): Uri = FileProvider.getUriForFile(app, authority, f)

    fun mime(f: File): String =
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(f.extension.lowercase()) ?: "application/octet-stream"

    /** 書き込みは、背面からでもできる */
    fun write(clip: Clip) {
        val text = clip.text
        val data = if (text != null) {
            ClipData.newPlainText(LABEL, text)
        } else {
            val mimes = clip.files.map(::mime).distinct().toTypedArray()
            val uris = clip.files.map(::uri)
            ClipData(ClipDescription(LABEL, mimes), ClipData.Item(uris[0])).apply {
                uris.drop(1).forEach { addItem(ClipData.Item(it)) }
            }
        }
        put(data)
    }

    /** ペアリングリンク用。内容をプレビューに出さず、共有もしない */
    fun writeSecret(text: String) = put(
        ClipData.newPlainText(LABEL, text).apply {
            description.extras = PersistableBundle().apply { putBoolean(SENSITIVE, true) }
        },
    )

    private fun put(data: ClipData) {
        writtenAt = SystemClock.elapsedRealtime()
        try {
            manager.setPrimaryClip(data)
        } catch (e: RuntimeException) {
            // 大きすぎるテキストはシステムに渡せない（Binder の上限）
            app.engine.log("クリップボードに入れられません: ${e.message}")
        }
    }

    /** フォーカスがある間に呼ぶ。中身の取り込みは別スレッドで行い、終わったら `done` を呼ぶ */
    fun readAndSend(done: (Result) -> Unit) {
        val clip = try {
            manager.primaryClip
        } catch (_: RuntimeException) {
            null
        }
        if (clip == null || clip.itemCount == 0) return done(Result.EMPTY)
        if (clip.description.extras?.getBoolean(SENSITIVE) == true) return done(Result.SECRET)
        if (clip.description.label == LABEL) return done(Result.SAME)
        val items = (0 until clip.itemCount).map(clip::getItemAt)
        val uris = items.mapNotNull { it.uri }.filter { it.scheme == ContentResolver.SCHEME_CONTENT }
        if (uris.isNotEmpty()) return sendUris(uris, done)
        val text = items.mapNotNull { it.coerceToText(app)?.toString() }.joinToString("\n")
        if (text.isEmpty()) return done(Result.EMPTY)
        app.scope.launchCatching(done) { if (app.engine.copyText(text)) Result.SENT else Result.SAME }
    }

    fun sendText(text: String, done: (Result) -> Unit) =
        app.scope.launchCatching(done) { if (app.engine.copyText(text)) Result.SENT else Result.SAME }

    /** URI を読む権限は一時的なものなので、すぐに手元へ写す */
    fun sendUris(uris: List<Uri>, done: (Result) -> Unit) = app.scope.launchCatching(done) {
        val id = randomBytes(16).hex()
        val dir = app.engine.folder(id)
        val limit = app.engine.settings.maxBytes
        try {
            val info = uris.map(::describe)
            val files = uniquePaths(info.map { it.first }).map { File(dir, it) }
            dir.mkdirs()
            var total = 0L
            for ((u, f) in uris.zip(files)) {
                val input = app.contentResolver.openInputStream(u) ?: throw IOException("読み取れません")
                input.use { i ->
                    f.outputStream().use { o ->
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            val n = i.read(buf)
                            if (n < 0) break
                            total += n
                            if (total > limit) throw IOException("上限 ${app.engine.settings.maxMb} MB を超えています")
                            o.write(buf, 0, n)
                        }
                    }
                }
            }
            val mimes = info.map { it.second }
            val kind = if (files.size == 1 && mimes[0].startsWith("image/")) Kind.IMAGE else Kind.FILES
            if (app.engine.copyFiles(id, kind, files, mimes)) Result.SENT else Result.SAME
        } catch (e: Exception) {
            dir.deleteRecursively()
            throw e
        }
    }

    /** (ファイル名, 種類) */
    private fun describe(u: Uri): Pair<String, String> {
        val mime = app.contentResolver.getType(u) ?: "application/octet-stream"
        val name = runCatching {
            app.contentResolver.query(u, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        }.getOrNull() ?: u.lastPathSegment?.substringAfterLast('/') ?: "file"
        val ext = MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)
        return (if ('.' in name || ext == null) name else "$name.$ext") to mime
    }

    private fun CoroutineScope.launchCatching(done: (Result) -> Unit, f: () -> Result) {
        launch {
            val r = try {
                f()
            } catch (e: IOException) {
                app.engine.log("送れませんでした: ${e.message}")
                Result.FAILED
            } catch (_: SecurityException) {
                app.engine.log("送れませんでした: コピー元のアプリが読み取りを許可していません")
                Result.FAILED
            }
            done(r)
        }
    }

    fun shareIntent(clip: Clip): Intent {
        val i = Intent()
        val text = clip.text
        if (text != null) {
            i.setAction(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
        } else {
            val uris = ArrayList(clip.files.map(::uri))
            i.type = clip.files.map(::mime).distinct().singleOrNull() ?: "*/*"
            if (uris.size == 1) i.setAction(Intent.ACTION_SEND).putExtra(Intent.EXTRA_STREAM, uris[0])
            else i.setAction(Intent.ACTION_SEND_MULTIPLE).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris)
            i.clipData = ClipData.newRawUri(null, uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
            i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return Intent.createChooser(i, null)
    }

    /** 「ダウンロード/clipferry」に保存する。保存した数を返す */
    fun saveToDownloads(clip: Clip): Int {
        val r = app.contentResolver
        val base = app.engine.folder(clip.id)
        for (f in clip.files) {
            val sub = f.relativeTo(base).parent?.let { "/$it" }.orEmpty()
            val v = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, f.name)
                put(MediaStore.Downloads.MIME_TYPE, mime(f))
                put(MediaStore.Downloads.RELATIVE_PATH, "Download/clipferry$sub")
            }
            val u = r.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, v) ?: throw IOException("保存先を作れません")
            r.openOutputStream(u)?.use { o -> f.inputStream().use { it.copyTo(o) } } ?: throw IOException("保存できません")
        }
        return clip.files.size
    }

    companion object {
        const val LABEL = "clipferry"
        private val SENSITIVE =
            if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE"
    }
}
