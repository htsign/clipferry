package jp.htsign.clipferry

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import androidx.core.content.IntentCompat

private fun message(r: Board.Result) = when (r) {
    Board.Result.SENT -> "送りました"
    Board.Result.SAME -> "この内容は共有済みです"
    Board.Result.EMPTY -> "クリップボードは空です"
    Board.Result.SECRET -> "秘密と指定された内容なので送りません"
    Board.Result.FAILED -> "送れませんでした。設定画面の記録を確認してください"
}

private fun Context.report(r: Board.Result) {
    val paired = app.secret.value != null
    app.toast(if (!paired) "先に端末をペアリングしてください" else message(r))
}

/** 通知とタイルから開く。フォーカスを得た瞬間にクリップボードを読み、すぐに閉じる */
class SendActivity : Activity() {
    private var started = false

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || started) return
        started = true
        app.board.readAndSend { r ->
            report(r)
            runOnUiThread(::finish)
        }
    }

    companion object {
        fun intent(c: Context): Intent = Intent(c, SendActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION)
    }
}

/** 共有メニューと、文字を選択したときのメニューから開く */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return finish()
        // 読み取りの権限はこの画面が閉じると消えるので、写し終えてから閉じる
        val done = { r: Board.Result ->
            report(r)
            runOnUiThread(::finish)
        }
        val i = intent
        val selected = i.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)
        val streams: List<Uri> = when (i.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(i, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE ->
                IntentCompat.getParcelableArrayListExtra(i, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else -> emptyList()
        }.filter { it.scheme == "content" }
        val text = selected ?: i.getCharSequenceExtra(Intent.EXTRA_TEXT)
        when {
            streams.isNotEmpty() -> app.board.sendUris(streams, done)
            !text.isNullOrEmpty() -> app.board.sendText(text.toString(), done)
            else -> done(Board.Result.EMPTY)
        }
    }
}

/** クイック設定のタイル */
class SendTile : TileService() {
    override fun onStartListening() {
        qsTile?.apply {
            state = Tile.STATE_INACTIVE
            updateTile()
        }
    }

    @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
    override fun onClick() {
        val i = SendActivity.intent(this)
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 1, i, PendingIntent.FLAG_IMMUTABLE))
        } else {
            startActivityAndCollapse(i)
        }
    }
}
