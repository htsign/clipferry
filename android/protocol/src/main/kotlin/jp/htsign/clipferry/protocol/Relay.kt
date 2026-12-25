package jp.htsign.clipferry.protocol

import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.TimeUnit
import kotlin.random.Random
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.Serializable
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString

internal class Relay(private val engine: Engine, private val keys: Keys) {
    private val sealer = Sealer.relay(keys)
    private val wake = Channel<Unit>(Channel.CONFLATED)
    @Volatile private var socket: WebSocket? = null
    /** 最後に何かを受け取った時刻。端末が眠っていた時間も数えたいので、壁時計を使う */
    @Volatile private var heard = 0L

    @Serializable
    private class Info(val t: String, val seq: Long = 0, val ids: List<String> = emptyList())

    /** 眠っている間に切れた接続は、繋がったままに見えることがある。返事がなければ繋ぎ直す */
    fun kick() {
        wake.trySend(Unit)
    }

    suspend fun run() = coroutineScope {
        var wait = 1L
        while (isActive) {
            engine.relayState(RelayState.Connecting)
            val end = session()
            if (end.connected) wait = 1
            engine.relayState(RelayState.Error(end.reason))
            if (end.fatal) wait = 60
            withTimeoutOrNull(wait * 1000 + Random.nextLong(500)) { wake.receive() }
            wait = minOf(wait * 2, 60)
        }
    }

    private class End(val reason: String, val connected: Boolean, val fatal: Boolean = false)

    private suspend fun session(): End = coroutineScope {
        val s = engine.settings
        val request = try {
            Request.Builder()
                .url("${relayBase(s.relayUrl)}/v1/room/${keys.room.hex()}?device=${s.deviceId}&since=${engine.relaySeq}")
                .header("Authorization", "Bearer ${engine.relayKey.trim()}")
                .header("X-Room-Token", keys.relayToken.hex())
                .build()
        } catch (e: IllegalArgumentException) {
            return@coroutineScope End(e.message ?: "中継の設定が正しくありません", false, true)
        }
        val done = CompletableDeferred<End>()
        val inbox = Channel<Any>(Channel.UNLIMITED)
        var opened = false
        val ws = client.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                opened = true
                heard = System.currentTimeMillis()
                inbox.trySend(Unit)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                heard = System.currentTimeMillis()
                inbox.trySend(text)
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                heard = System.currentTimeMillis()
                inbox.trySend(bytes)
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                done.complete(End("中継との接続が切れました。繋ぎ直しています", opened))
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                done.complete(when (val c = response?.code) {
                    null, 101 -> End("中継に接続できません。繋ぎ直しています", opened)
                    401 -> End("中継のアクセスキーが違います", false, true)
                    403 -> End("中継にこの部屋へ入ることを拒否されました", false, true)
                    404 -> End("中継が見つかりません。URL を確認してください", false, true)
                    409 -> End("接続できる端末数の上限に達しています", false, true)
                    503 -> End("中継にアクセスキーが設定されていません", false, true)
                    else -> End("中継がエラーを返しました（$c）", false)
                })
            }
        })
        socket = ws
        var out: Channel<Out>? = null
        val receiver = launch(Dispatchers.IO) {
            Assembler(engine, VIA).use { asm ->
                for (m in inbox) when (m) {
                    is String -> onText(m)
                    is ByteString -> onFrame(m, asm)
                    else -> out = engine.relayOpened().also { o -> launchSender(ws, o, done) }
                }
            }
        }
        val watcher = launch {
            while (isActive) {
                wake.receive()
                if (!opened || System.currentTimeMillis() - heard < 30_000) continue
                val before = heard
                ws.send("ping")
                delay(5_000)
                if (heard == before) done.complete(End("中継との接続が切れました。繋ぎ直しています", true))
            }
        }
        try {
            done.await()
        } finally {
            ws.cancel()
            inbox.close()
            receiver.cancel()
            watcher.cancel()
            out?.let(engine::relayClosed)
            coroutineContext[kotlinx.coroutines.Job]?.children?.forEach { it.cancel() }
        }
    }

    private fun CoroutineScope.launchSender(ws: WebSocket, out: Channel<Out>, done: CompletableDeferred<End>) = launch(Dispatchers.IO) {
        try {
            for (o in out) when (o) {
                is Out.Send -> engine.send(o, VIA) { write(ws, it, o.exclude, o.store) }
                Out.Hello -> write(ws, Message.Greeting(engine.relayHello()), emptyList(), false)
                Out.Pong, is Out.Ack -> {}
            }
        } catch (_: IOException) {
            done.complete(End("中継との接続が切れました。繋ぎ直しています", true))
        }
    }

    private suspend fun write(ws: WebSocket, m: Message, exclude: List<String>, store: Boolean) {
        val ex = exclude.take(255)
        val sealed = sealer.seal(m.encode())
        val b = ByteBuffer.allocate(2 + ex.size * 16 + sealed.size).put(if (store) 1 else 0).put(ex.size.toByte())
        ex.forEach { b.put(it.unhex(16)!!) }
        // OkHttp は溜めすぎると接続を切るので、はけるのを待つ
        while (ws.queueSize() > 2 * 1024 * 1024) delay(50)
        if (!ws.send(b.put(sealed).array().toByteString())) throw IOException("送信できない")
    }

    private fun onText(t: String) {
        val i = runCatching { json.decodeFromString<Info>(t) }.getOrNull() ?: return
        when (i.t) {
            // 初回は、参加する前の分を受け取らない。番号が戻っていたら中継が作り直されている
            "welcome" -> if (engine.relaySeq !in 0..i.seq) engine.updateRelaySeq(i.seq)
            "peers" -> engine.relayPeers(i.ids)
        }
    }

    private fun onFrame(f: ByteString, asm: Assembler) {
        if (f.size < 9) return
        val b = ByteBuffer.wrap(f.toByteArray())
        val late = b.get().toInt() == 1
        val seq = b.getLong()
        when (val m = sealer.open(ByteArray(b.remaining()).also(b::get))?.let(Message::decode)) {
            null -> {}
            is Message.Greeting -> engine.named(m.hello)
            else -> asm.handle(m, late)
        }
        if (seq > 0) engine.updateRelaySeq(seq)
    }

    companion object {
        const val VIA = "relay"
        private val client by lazy {
            OkHttpClient.Builder()
                .connectTimeout(20, TimeUnit.SECONDS)
                // 返事がなければ OkHttp が接続を失敗にする
                .pingInterval(45, TimeUnit.SECONDS)
                .build()
        }
    }
}
