package jp.htsign.clipferry

import android.app.Application
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.widget.Toast
import java.io.File
import jp.htsign.clipferry.protocol.Clip
import jp.htsign.clipferry.protocol.Engine
import jp.htsign.clipferry.protocol.Keys
import jp.htsign.clipferry.protocol.Listener
import jp.htsign.clipferry.protocol.Settings
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

class App : Application(), Listener {
    lateinit var store: Store; private set
    lateinit var engine: Engine; private set
    lateinit var board: Board; private set
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val main = Handler(Looper.getMainLooper())

    private val _settings = MutableStateFlow(Settings())
    val settings: StateFlow<Settings> = _settings
    private val _prefs = MutableStateFlow(AppPrefs())
    val prefs: StateFlow<AppPrefs> = _prefs
    private val _secret = MutableStateFlow<ByteArray?>(null)
    val secret: StateFlow<ByteArray?> = _secret
    private val _relayKey = MutableStateFlow("")
    val relayKey: StateFlow<String> = _relayKey

    override fun onCreate() {
        super.onCreate()
        store = Store(this)
        board = Board(this)
        _settings.value = store.settings()
        _prefs.value = store.app
        _secret.value = store.secret
        _relayKey.value = store.relayKey
        engine = Engine(
            data = File(filesDir, "clips"),
            settings = _settings.value,
            keys = _secret.value?.let(::Keys),
            relayKey = _relayKey.value,
            historyKey = store.historyKey(),
            relaySeq = store.relaySeq,
            listener = this,
            version = BuildConfig.VERSION_NAME,
        )
        engine.start()
    }

    fun update(
        settings: Settings = _settings.value,
        secret: ByteArray? = _secret.value,
        relayKey: String = _relayKey.value,
    ) {
        val s = settings.normalized()
        _settings.value = s
        _secret.value = secret
        _relayKey.value = relayKey
        store.save(s)
        store.secret = secret
        store.relayKey = relayKey
        // 履歴の書き直しが起きることがあるので、画面を止めない
        engineQueue.execute { engine.configure(s, secret?.let(::Keys), relayKey) }
        SyncService.update(this)
    }

    private val engineQueue = java.util.concurrent.Executors.newSingleThreadExecutor()

    fun update(prefs: AppPrefs) {
        _prefs.value = prefs
        store.app = prefs
    }

    override fun onReceived(clip: Clip, apply: Boolean) {
        main.post {
            if (apply) board.write(clip)
            if (_prefs.value.notifyReceived) SyncService.notifyReceived(this, clip)
        }
    }

    override fun onRelaySeq(seq: Long) {
        store.relaySeq = seq
    }

    fun toast(text: String) = main.post { Toast.makeText(this, text, Toast.LENGTH_SHORT).show() }
}

val Context.app get() = applicationContext as App
