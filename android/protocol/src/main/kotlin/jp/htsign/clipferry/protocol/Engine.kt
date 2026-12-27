package jp.htsign.clipferry.protocol

import java.io.File
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** 預かり分・追いつき分として受け付ける古さの上限（時計のずれを見込んで 25 時間） */
private const val LATE_MAX_MS = 25 * 60 * 60 * 1000L
/** 切断はすぐには分からないので、繋ぎ直したときに直前の分を送り直す */
private const val RESEND_MS = 120_000L
private const val ACK_WAIT_MS = 3_000L

data class Peer(val id: String, val name: String, val platform: String, val lan: String?, val relay: Boolean)
data class Transfer(val id: String, val via: String, val sending: Boolean, val label: String, val done: Long, val total: Long)

sealed interface RelayState {
    data object Off : RelayState
    data object Connecting : RelayState
    data object Connected : RelayState
    data class Error(val message: String) : RelayState
}

data class State(
    val entries: List<Clip> = emptyList(),
    val peers: List<Peer> = emptyList(),
    val relay: RelayState = RelayState.Off,
    val transfers: List<Transfer> = emptyList(),
    val log: List<Pair<Long, String>> = emptyList(),
)

/** 接続ごとの送信キューに入れるもの */
internal sealed interface Out {
    class Send(val clip: Clip, val exclude: List<String>, val store: Boolean, val catchup: Boolean) : Out
    data object Hello : Out
    class Ack(val id: String) : Out
    data object Pong : Out
}

interface Listener {
    /** 他の端末から届いた。`apply` ならクリップボードへ入れる */
    fun onReceived(clip: Clip, apply: Boolean)

    /** 中継の受信位置が進んだ。次回の起動のために保存する */
    fun onRelaySeq(seq: Long)
}

/**
 * 通信と履歴の中心。Windows 版の engine.rs と同じ規則で動く。
 * Android は待ち受けをせず、LAN では常に接続する側になる。
 */
class Engine(
    data: File,
    settings: Settings,
    keys: Keys?,
    relayKey: String,
    private val historyKey: ByteArray,
    @Volatile var relaySeq: Long,
    private val listener: Listener,
    private val platform: String = "android",
    private val version: String = "",
) {
    @Volatile var settings = settings.normalized(); private set
    @Volatile var relayKey = relayKey; private set
    @Volatile private var keys = keys

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var network: CoroutineScope? = null
    private var lan: Lan? = null
    private var relay: Relay? = null

    private val historyLock = Any()
    private val history = History(data, this.settings.historyLimit, historyKey.takeIf { settings.historyPersist })

    private val lock = Any()
    private val seen = LinkedHashSet<String>()
    private var lastHash: String? = null
    private var lastChanged = System.currentTimeMillis()
    /** いまクリップボードに載っているもの */
    private var lastId: String? = null
    private var lastClip: Clip? = null
    private val lanOut = HashMap<String, LanConn>()
    /** LAN で送って、まだ受け取りの返事がない (クリップ, 相手) */
    private val unacked = HashSet<Pair<String, String>>()
    private var relayOut: Channel<Out>? = null
    private var relayPeers = listOf<String>()
    private val names = HashMap<String, Hello>()
    private var recent: Clip? = null
    /** `recent` を送信キューに入れた時刻。入れられなかったら null */
    private var recentQueued: Long? = null

    private val _state = MutableStateFlow(State(entries = history.entries))
    val state: StateFlow<State> = _state

    // ---- 起動と設定 ----

    @Synchronized
    fun start() {
        network?.cancel()
        synchronized(lock) {
            lanOut.clear()
            unacked.clear()
            relayOut = null
            relayPeers = emptyList()
        }
        _state.update { it.copy(relay = RelayState.Off, transfers = emptyList()) }
        publishPeers()
        val k = keys ?: return
        val s = settings
        val net = CoroutineScope(scope.coroutineContext + SupervisorJob(scope.coroutineContext[Job]))
        network = net
        lan = if (s.lanEnabled) Lan(this, k).also { net.launch { it.run() } } else null
        relay = if (s.relayEnabled) Relay(this, k).also { net.launch { it.run() } } else null
    }

    fun close() {
        scope.cancel()
        // 「メモリのみ」なら受信ファイルも残さない
        if (!settings.historyPersist) synchronized(historyLock) { history.clear(null) }
    }

    /** ネットワークが変わったときや画面が点いたときに呼ぶ。待たずに繋ぎ直しを試みる */
    fun kick() {
        lan?.kick()
        relay?.kick()
    }

    @Synchronized
    fun configure(new: Settings, newKeys: Keys?, newRelayKey: String) {
        val s = new.normalized()
        val old = settings
        val sameKeys = keys?.room.contentEquals(newKeys?.room)
        val sameRelayKey = relayKey == newRelayKey
        settings = s
        keys = newKeys
        relayKey = newRelayKey
        // 部屋か中継が変わったら、受信位置を最初から数える
        if (!sameKeys || relayDestination(s.relayUrl) != relayDestination(old.relayUrl)) updateRelaySeq(-1)
        historyEdit { keep ->
            if (s.historyPersist != old.historyPersist) setStore(historyKey.takeIf { s.historyPersist })
            if (s.historyLimit != old.historyLimit) setLimit(s.historyLimit, keep)
        }
        if (!sameKeys || !sameRelayKey || !s.sameNetwork(old)) start()
    }

    internal fun updateRelaySeq(seq: Long) {
        if (relaySeq == seq) return
        relaySeq = seq
        listener.onRelaySeq(seq)
    }

    // ---- 自分のコピー ----

    fun folder(id: String): File = synchronized(historyLock) { history.folder(id) }

    /** この端末でコピーしたテキスト。直前と同じ内容か、ペアリングリンクなら何もしない */
    fun copyText(text: String): Boolean {
        if (text.isEmpty() || text.trimStart().startsWith(Pairing.PREFIX)) return false
        val size = text.toByteArray().size.toLong()
        return local(Clip(header(randomBytes(16).hex(), Kind.TEXT, emptyList(), size), text, emptyList(),
            Clip.hashOf(Kind.TEXT, emptyList(), text, emptyList())))
    }

    /** `files` は、あらかじめ `folder(id)` の中に写しておく */
    fun copyFiles(id: String, kind: Kind, files: List<File>, mimes: List<String>): Boolean {
        val base = folder(id)
        val items = files.mapIndexed { i, f -> Item(f.relativeTo(base).path.replace('\\', '/'), mimes[i], f.length()) }
        val ok = items.isNotEmpty() && items.size <= MAX_ITEMS && items.sumOf { it.size } > 0 &&
            local(Clip(header(id, kind, items, items.sumOf { it.size }), null, files, Clip.hashOf(kind, items, null, files)))
        if (!ok) base.deleteRecursively()
        return ok
    }

    private fun header(id: String, kind: Kind, items: List<Item>, size: Long) =
        Header(id, settings.deviceId, settings.deviceName, System.currentTimeMillis(), kind, items, size)

    private fun local(clip: Clip): Boolean {
        synchronized(lock) {
            if (lastHash == clip.hash) return false
            lastHash = clip.hash
            lastChanged = clip.header.ts
            lastId = clip.id
            lastClip = clip
        }
        markSeen(clip.id)
        historyEdit { add(clip, true, it) }
        publish(clip)
        return true
    }

    /** 履歴の項目をもう一度コピーしたことにする。クリップボードへ入れるクリップを返す */
    fun reuse(id: String): Clip? {
        val old = synchronized(historyLock) { history[id] } ?: return null
        // 実ファイルの置き場所は ID で決まるので変えず、送るときだけ新しい ID にする
        val now = System.currentTimeMillis()
        val clip = old.with(old.header.copy(ts = now, origin = settings.deviceId))
        val outgoing = clip.with(clip.header.copy(id = randomBytes(16).hex(), originName = settings.deviceName))
        synchronized(lock) {
            lastHash = clip.hash
            lastChanged = now
            lastId = clip.id
            lastClip = outgoing
        }
        markSeen(outgoing.id)
        historyEdit { add(clip, true, it) }
        publish(outgoing)
        return clip
    }

    fun remove(id: String) = historyEdit { remove(id, it) }
    fun clear() = historyEdit { clear(it) }

    private inline fun historyEdit(f: History.(keep: String?) -> Unit) {
        val keep = synchronized(lock) { lastId }
        val list = synchronized(historyLock) {
            try {
                history.f(keep)
            } catch (e: IOException) {
                log("履歴をディスクに保存できません: ${e.message}")
            }
            history.entries
        }
        _state.update { it.copy(entries = list) }
    }

    // ---- 送信 ----

    private fun publish(clip: Clip) {
        val s = settings
        val h = clip.header
        if (!s.send || !s.shares(h.kind)) return
        if (h.size > s.maxBytes) return log("上限 ${s.maxMb} MB を超えるため送りませんでした")
        val small = h.size <= INLINE_MAX
        var note: String? = null
        var waitAck = false
        synchronized(lock) {
            lanOut.values.forEach { it.out.trySend(Out.Send(clip, emptyList(), false, false)) }
            if (!s.relayEnabled) return@synchronized
            val needed = relayPeers.any { it != s.deviceId && it !in lanOut }
            val store = small && s.relayDeposit
            // LAN で繋がっている相手には中継で送らない。LAN の切断はすぐには分からないので、
            // 小さいものは返事を待ち、なければ中継で送り直す
            val onLan = lanOut.keys.toList()
            if (small && onLan.isNotEmpty()) {
                onLan.forEach { unacked += h.id to it }
                waitAck = true
            }
            if (h.size > s.relayMaxBytes) {
                if (needed) note = "${s.relayMaxMb} MB を超えるため中継には送りませんでした"
            } else if (needed || store || relayOut == null) {
                val sent = relayOut?.trySend(Out.Send(clip, onLan, store, false))?.isSuccess == true
                if (small) {
                    recent = clip
                    recentQueued = if (sent) monotonicMs() else null
                }
            }
        }
        note?.let(::log)
        if (waitAck) scope.launch {
            delay(ACK_WAIT_MS)
            resendUnacked(clip)
        }
    }

    /** LAN で返事がなかった相手にだけ、中継で送り直す */
    private fun resendUnacked(clip: Clip) = synchronized(lock) {
        val missing = unacked.filter { it.first == clip.id }.toSet()
        unacked -= missing
        val to = missing.map { it.second }.filter { it in relayPeers }
        if (to.isNotEmpty()) relayOut?.trySend(Out.Send(clip, relayPeers - to.toSet(), false, false))
    }

    internal fun acked(clip: String, peer: String) = synchronized(lock) { unacked.remove(clip to peer) }

    private fun monotonicMs() = System.nanoTime() / 1_000_000

    /** 繋がった相手に渡す、最後のクリップ */
    private fun catchup(): Clip? {
        val s = settings
        return lastClip?.takeIf {
            s.send && it.header.size <= INLINE_MAX && s.shares(it.header.kind) &&
                System.currentTimeMillis() - it.header.ts < LATE_MAX_MS
        }
    }

    /** クリップをメッセージに分けて順に渡す。ファイルは読みながら送る。通信の失敗は例外で伝える */
    internal suspend fun send(o: Out.Send, via: String, write: suspend (Message) -> Unit) {
        val clip = o.clip
        val h = clip.header.copy(catchup = o.catchup)
        if (h.size <= INLINE_MAX) {
            val data = clip.text?.toByteArray() ?: try {
                clip.files.map { it.readBytes() }.fold(ByteArray(0), ByteArray::plus)
            } catch (e: IOException) {
                return log("送れませんでした: ${e.message}")
            }
            if (data.size.toLong() != h.size) return log("コピー後に内容が変わったため送りませんでした")
            return write(Message.Clip(h, data))
        }
        write(Message.Begin(h))
        try {
            var index = 0
            var done = 0L
            suspend fun part(b: ByteArray) {
                write(Message.Chunk(h.id, index++, b))
                done += b.size
                progress(h, via, true, done)
            }
            if (clip.text != null) {
                val all = clip.text.toByteArray()
                for (at in all.indices step CHUNK_SIZE) part(all.copyOfRange(at, minOf(at + CHUNK_SIZE, all.size)))
                return
            }
            val buf = ByteArray(CHUNK_SIZE)
            var fill = 0
            for (f in clip.files) {
                val input = try {
                    f.inputStream()
                } catch (e: IOException) {
                    write(Message.Abort(h.id))
                    return log("送れませんでした: ${e.message}")
                }
                input.use {
                    while (true) {
                        val n = it.read(buf, fill, buf.size - fill)
                        if (n < 0) break
                        fill += n
                        if (fill == buf.size) {
                            part(buf.copyOf())
                            fill = 0
                        }
                    }
                }
            }
            if (fill > 0) part(buf.copyOf(fill))
            if (done != h.size) write(Message.Abort(h.id))
        } finally {
            progressEnd(h.id, via)
        }
    }

    // ---- 受信 ----

    internal fun accepts(h: Header): Boolean {
        val s = settings
        return s.receive && s.shares(h.kind) && h.size <= s.maxBytes && h.origin != s.deviceId
    }

    /** 初めて見る ID なら true。LAN と中継の両方から届くことがある */
    internal fun markSeen(id: String): Boolean = synchronized(lock) {
        if (!seen.add(id)) return false
        if (seen.size > 1000) seen.remove(seen.first())
        true
    }

    internal fun unmarkSeen(id: String) = synchronized(lock) { seen.remove(id) }

    internal fun received(clip: Clip, late: Boolean) {
        val now = System.currentTimeMillis()
        if (late && now - clip.header.ts > LATE_MAX_MS) {
            folder(clip.id).deleteRecursively()
            return
        }
        val apply = synchronized(lock) {
            (!late || clip.header.ts > lastChanged).also {
                if (it) {
                    lastHash = clip.hash
                    lastChanged = if (late) clip.header.ts else now
                    lastId = clip.id
                    lastClip = clip
                }
            }
        }
        historyEdit { add(clip, !late, it) }
        listener.onReceived(clip, apply)
    }

    // ---- 接続の管理 ----

    /** `dialer` は接続を始めた側の端末 ID、`since` は接続した時刻 */
    private class LanConn(val peer: Peer, val out: Channel<Out>, val dialer: String, val since: Long, val close: () -> Unit)

    internal fun hello() = Hello(settings.deviceId, settings.deviceName, platform, version)

    /** 中継で名乗るときは、LAN のアドレスも伝える。相手は同じネットワークにいれば直接繋ぎに来る */
    internal fun relayHello() = hello().copy(lan = lan?.addresses().orEmpty())

    internal fun sendRelayHello() {
        synchronized(lock) { relayOut?.trySend(Out.Hello) }
    }

    /** 中継にはいるが、LAN では繋がっていない相手 */
    internal fun relayOnly(): List<Hello> = synchronized(lock) {
        relayPeers.filter { it != settings.deviceId && it !in lanOut }.mapNotNull { names[it] }
    }

    internal fun isOnLan(id: String) = synchronized(lock) { id in lanOut }
    internal fun lanAddresses() = synchronized(lock) { lanOut.values.mapNotNull { it.peer.lan } }

    /**
     * 同じ端末との接続は 1 つだけにする。双方が同時に接続したときは、ID の小さい側からの接続を残す
     * （Windows 版と同じ規則）。この接続を使わないなら null
     */
    internal fun lanOpened(h: Hello, addr: String, dialer: String, close: () -> Unit): Channel<Out>? {
        val ch = Channel<Out>(Channel.UNLIMITED)
        synchronized(lock) {
            lanOut[h.id]?.let { old ->
                val bothNew = monotonicMs() - old.since < 5_000
                if (bothNew && old.dialer != dialer && old.dialer == minOf(settings.deviceId, h.id)) return null
                old.close()
            }
            lanOut[h.id] = LanConn(Peer(h.id, h.name, h.platform, addr, false), ch, dialer, monotonicMs(), close)
            names[h.id] = h
            catchup()?.let { ch.trySend(Out.Send(it, emptyList(), false, true)) }
        }
        publishPeers()
        return ch
    }

    internal fun lanClosed(id: String, ch: Channel<Out>) {
        synchronized(lock) { if (lanOut[id]?.out === ch) lanOut.remove(id) }
        publishPeers()
    }

    internal fun relayOpened(): Channel<Out> {
        val ch = Channel<Out>(Channel.UNLIMITED)
        synchronized(lock) {
            ch.trySend(Out.Hello)
            val r = recent
            val q = recentQueued
            if (r != null && (q == null || monotonicMs() - q < RESEND_MS)) {
                ch.trySend(Out.Send(r, emptyList(), settings.relayDeposit, false))
            }
            recent = null
            relayOut = ch
        }
        relayState(RelayState.Connected)
        return ch
    }

    internal fun relayClosed(ch: Channel<Out>) {
        synchronized(lock) {
            if (relayOut !== ch) return
            relayOut = null
            relayPeers = emptyList()
        }
        publishPeers()
    }

    internal fun relayState(s: RelayState) = _state.update { it.copy(relay = s) }

    internal fun relayPeers(ids: List<String>) {
        synchronized(lock) {
            if (ids.any { it != settings.deviceId && it !in relayPeers }) relayOut?.trySend(Out.Hello)
            relayPeers = ids
        }
        publishPeers()
    }

    internal fun named(h: Hello) {
        synchronized(lock) { names[h.id] = h }
        publishPeers()
        if (h.lan.isNotEmpty()) lan?.introduced()
    }

    private fun publishPeers() {
        val list = synchronized(lock) {
            val me = settings.deviceId
            lanOut.values.map { it.peer.copy(relay = it.peer.id in relayPeers) } +
                relayPeers.filter { it != me && it !in lanOut }.map {
                    Peer(it, names[it]?.name ?: "（接続中）", names[it]?.platform.orEmpty(), null, true)
                }
        }
        _state.update { it.copy(peers = list.sortedBy { p -> p.name + p.id }) }
    }

    // ---- 表示用 ----

    internal fun progress(h: Header, via: String, sending: Boolean, done: Long) = _state.update { s ->
        val label = when {
            h.kind == Kind.TEXT -> "テキスト"
            h.kind == Kind.IMAGE -> "画像"
            h.items.size == 1 -> h.items[0].name
            else -> "${h.items.size} 個のファイル"
        }
        s.copy(transfers = s.transfers.filterNot { it.id == h.id && it.via == via } +
            Transfer(h.id, via, sending, label, done, h.size))
    }

    internal fun progressEnd(id: String, via: String) = _state.update { s ->
        s.copy(transfers = s.transfers.filterNot { it.id == id && it.via == via })
    }

    fun log(message: String) = _state.update { it.copy(log = (it.log + (System.currentTimeMillis() to message)).takeLast(100)) }
}
