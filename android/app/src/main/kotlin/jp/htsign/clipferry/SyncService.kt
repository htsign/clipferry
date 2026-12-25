package jp.htsign.clipferry

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.IBinder
import jp.htsign.clipferry.protocol.Clip
import jp.htsign.clipferry.protocol.Kind
import jp.htsign.clipferry.protocol.State
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

/** 画面を閉じても接続を保つための常駐サービス */
class SyncService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = app.engine.kick()
        override fun onLost(network: Network) = app.engine.kick()
    }

    private val screen = object : BroadcastReceiver() {
        // 眠っている間に切れた接続を、使い始めたときに直す
        override fun onReceive(context: Context, intent: Intent) = app.engine.kick()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        startForeground(ID_SYNC, notification(app.engine.state.value), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(network)
        registerReceiver(screen, IntentFilter(Intent.ACTION_SCREEN_ON))
        scope.launch {
            app.engine.state.map { text(it) }.distinctUntilChanged().collect {
                getSystemService(NotificationManager::class.java).notify(ID_SYNC, notification(app.engine.state.value))
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int) = START_STICKY

    override fun onDestroy() {
        scope.cancel()
        getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(network)
        unregisterReceiver(screen)
        super.onDestroy()
    }

    private fun text(s: State) = when (s.peers.size) {
        0 -> "接続を待っています"
        1 -> "${s.peers[0].name} と接続中"
        else -> "${s.peers.size} 台と接続中"
    }

    private fun notification(s: State): Notification {
        val open = PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val send = PendingIntent.getActivity(this, 1, SendActivity.intent(this), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL_SYNC)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle(text(s))
            .setContentIntent(open)
            .setOngoing(true)
            .setShowWhen(false)
            .addAction(Notification.Action.Builder(null, "クリップボードを送る", send).build())
            .build()
    }

    companion object {
        private const val CHANNEL_SYNC = "sync"
        private const val CHANNEL_RECEIVED = "received"
        private const val ID_SYNC = 1
        private const val ID_RECEIVED = 2

        /** ペアリング済みなら常駐を始め、そうでなければ止める */
        fun update(c: Context) {
            val m = c.getSystemService(NotificationManager::class.java)
            m.createNotificationChannel(NotificationChannel(CHANNEL_SYNC, "接続状態", NotificationManager.IMPORTANCE_LOW))
            m.createNotificationChannel(NotificationChannel(CHANNEL_RECEIVED, "受信", NotificationManager.IMPORTANCE_DEFAULT))
            val i = Intent(c, SyncService::class.java)
            if (c.app.secret.value == null) {
                c.stopService(i)
                return
            }
            try {
                c.startForegroundService(i)
            } catch (e: IllegalStateException) {
                // 背面からの開始が許されない場面。次に画面を開いたときに始まる
                c.app.engine.log("常駐を開始できません: ${e.message}")
            }
        }

        fun notifyReceived(c: Context, clip: Clip) {
            val open = PendingIntent.getActivity(c, 0, Intent(c, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
            val body = when (clip.header.kind) {
                Kind.TEXT -> clip.text.orEmpty().take(200)
                Kind.IMAGE -> "画像"
                Kind.FILES -> clip.header.items.take(3).joinToString("、") { it.name }
            }
            val n = Notification.Builder(c, CHANNEL_RECEIVED)
                .setSmallIcon(R.drawable.ic_ferry)
                .setContentTitle("${clip.header.originName} から受信")
                .setContentText(body)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(open)
                .setAutoCancel(true)
                .build()
            c.getSystemService(NotificationManager::class.java).notify(ID_RECEIVED, n)
        }
    }
}

/** 端末の起動後とアプリの更新後に、常駐を再開する */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            SyncService.update(context)
        }
    }
}
