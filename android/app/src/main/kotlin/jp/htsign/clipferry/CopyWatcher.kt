package jp.htsign.clipferry

import android.accessibilityservice.AccessibilityService
import android.app.KeyguardManager
import android.content.Context
import android.graphics.PixelFormat
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.view.WindowManager.LayoutParams
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityWindowInfo
import android.widget.Toast

/**
 * コピーしたことを検知して自動で送る。
 *
 * Android 10 以降、クリップボードを読めるのは標準のキーボードと、フォーカスのあるアプリだけ。
 * そこで、検知したら 1 ピクセルの透明なウィンドウを一瞬だけ出し、フォーカスを得て読む。
 *
 * 検知に使う手がかり:
 *  - Android 13 以降で、コピーのたびにシステムが出すプレビュー
 *  - 「コピー」「切り取り」のボタンを押したこと
 *  - 「コピーしました」のような短い表示
 */
class CopyWatcher : AccessibilityService() {
    private val main = Handler(Looper.getMainLooper())
    private var probe: View? = null
    private val read = Runnable(::readNow)

    override fun onServiceConnected() {
        running = true
    }

    override fun onDestroy() {
        running = false
        main.removeCallbacksAndMessages(null)
        close()
        super.onDestroy()
    }

    override fun onInterrupt() {}

    override fun onAccessibilityEvent(e: AccessibilityEvent) {
        if (e.packageName == packageName) return
        val app = app
        if (!app.prefs.value.autoSend || app.secret.value == null || !app.settings.value.send) return
        // 受信した内容を自分で書き込んだときにも、同じ表示が出る
        if (SystemClock.elapsedRealtime() - app.board.writtenAt < 1500) return
        val copied = when (e.eventType) {
            AccessibilityEvent.TYPE_WINDOWS_CHANGED ->
                e.windowChanges and AccessibilityEvent.WINDOWS_CHANGE_ADDED != 0 && previewShown()
            AccessibilityEvent.TYPE_ANNOUNCEMENT -> e.packageName == SYSTEM_UI && isCopiedMessage(e)
            AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED ->
                e.className?.startsWith(Toast::class.java.name) == true && isCopiedMessage(e)
            AccessibilityEvent.TYPE_VIEW_CLICKED -> isCopyButton(e)
            else -> false
        }
        if (copied) {
            // 手がかりが続けて届くので 1 回にまとめる。クリップボードに入るのも少し待つ
            main.removeCallbacks(read)
            main.postDelayed(read, 250)
        }
    }

    private fun previewShown(): Boolean = Build.VERSION.SDK_INT >= 33 && windows.any { w ->
        w.type == AccessibilityWindowInfo.TYPE_SYSTEM &&
            w.root?.takeIf { it.packageName == SYSTEM_UI }
                ?.findAccessibilityNodeInfosByViewId("$SYSTEM_UI:id/clipboard_ui")?.isNotEmpty() == true
    }

    private fun isCopyButton(e: AccessibilityEvent): Boolean {
        val label = e.contentDescription?.toString() ?: e.text.joinToString(" ")
        return label.length <= 40 && COPY_BUTTON.containsMatchIn(label)
    }

    private fun isCopiedMessage(e: AccessibilityEvent): Boolean {
        val t = e.text.joinToString(" ")
        return t.length <= 80 && COPIED.containsMatchIn(t)
    }

    private fun readNow() {
        if (probe != null || getSystemService(KeyguardManager::class.java).isKeyguardLocked) return
        val v = object : View(this) {
            private var done = false

            override fun onWindowFocusChanged(hasFocus: Boolean) {
                super.onWindowFocusChanged(hasFocus)
                if (hasFocus && probe === this && !done) {
                    done = true
                    app.board.readAndSend { r ->
                        if (r == Board.Result.FAILED) app.toast("コピーした内容を送れませんでした")
                    }
                    // この通知の処理中に外すと、呼び出し元の ViewRootImpl が落ちる
                    main.post { if (probe === this) close() }
                }
            }
        }
        val p = LayoutParams(
            1, 1, LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            // キーボードを閉じさせず、画面の操作も妨げない
            LayoutParams.FLAG_NOT_TOUCH_MODAL or LayoutParams.FLAG_NOT_TOUCHABLE or LayoutParams.FLAG_ALT_FOCUSABLE_IM or
                LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            softInputMode = LayoutParams.SOFT_INPUT_STATE_UNCHANGED
            title = "clipferry"
        }
        probe = v
        try {
            (getSystemService(Context.WINDOW_SERVICE) as WindowManager).addView(v, p)
        } catch (_: RuntimeException) {
            probe = null
            return
        }
        // フォーカスを得られなくても残さない。動作の重い端末では、得るまでに 1 秒以上かかることがある
        main.postDelayed({ if (probe === v) close() }, 5000)
    }

    private fun close() {
        val v = probe ?: return
        probe = null
        runCatching { (getSystemService(Context.WINDOW_SERVICE) as WindowManager).removeViewImmediate(v) }
    }

    companion object {
        @Volatile var running = false; private set
        private const val SYSTEM_UI = "com.android.systemui"
        private val COPY_BUTTON = Regex("コピー|切り取り|カット|(?i:\\b(copy|cut)\\b)")
        // 読み取ったときにシステムが出す「クリップボードから貼り付けました」には反応させない
        private val COPIED = Regex("コピー(しました|済み|完了)|(?i:\\bcopied\\b)")
    }
}
