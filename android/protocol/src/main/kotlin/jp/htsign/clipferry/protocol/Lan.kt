package jp.htsign.clipferry.protocol

import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.InterfaceAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.security.GeneralSecurityException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Semaphore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withTimeoutOrNull

private const val CONNECT_MS = 5_000
private const val HANDSHAKE_MS = 10_000
private const val FALLBACK_NS = 4_000_000_000L
/** PC 側が 45 秒ごとに PING を送ってくる。それより十分に長く待つ */
private const val SILENCE_MS = 150_000

internal class Lan(private val engine: Engine, private val keys: Keys) {
    private val wake = Channel<Unit>(Channel.CONFLATED)
    private val dialing: MutableSet<String> = ConcurrentHashMap.newKeySet()

    private val firstHeard = ConcurrentHashMap<String, Long>()
    /** 待ち受けているポート。0 は待ち受けなし */
    @Volatile private var port = 0

    fun kick() {
        wake.trySend(Unit)
    }

    /** 中継で相手の LAN アドレスが分かった */
    fun introduced() = kick()

    /** 相手に伝える、この端末のアドレス */
    fun addresses(): List<String> =
        if (port == 0) emptyList() else localNets().map { "${it.address.hostAddress}:$port" }.take(8)

    suspend fun run() = coroutineScope {
        launch(Dispatchers.IO) { listen() }
        var fast = 3
        var told = emptyList<String>()
        while (isActive) {
            val now = addresses()
            if (now != told) {
                // Wi-Fi に繋がった、変わったなど。中継経由の相手にも伝える
                told = now
                engine.sendRelayHello()
            }
            dialIntroduced()
            try {
                probe()
            } catch (e: IOException) {
                // 圏外や機内モードでは送れない。次の機会に試す
            }
            dialManual()
            val wait = if (fast > 0) 2_000L else 30_000L
            fast = if (withTimeoutOrNull(wait) { wake.receive() } != null) 3 else maxOf(0, fast - 1)
        }
    }

    /**
     * PC 側が受信を塞いでいても、PC からこちらへは繋げる。待ち受けるだけなら電池はほとんど使わない。
     * 相手は接続時に鍵で確かめる
     */
    private suspend fun CoroutineScope.listen() {
        val server = try {
            ServerSocket(0)
        } catch (_: IOException) {
            return
        }
        val closer = launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                awaitCancellation()
            } finally {
                server.close()
            }
        }
        port = server.localPort
        kick()
        val slots = Semaphore(8)
        try {
            while (isActive) {
                val sock = server.accept()
                if (!slots.tryAcquire()) {
                    sock.close()
                    continue
                }
                launch(Dispatchers.IO) {
                    try {
                        session(sock, null, "${sock.inetAddress.hostAddress}:${sock.port}")
                    } catch (_: IOException) {
                        // 途中で切れるのは普通のことなので、記録しない
                    } catch (_: GeneralSecurityException) {
                        // 別のグループの端末
                    } finally {
                        slots.release()
                    }
                }
            }
        } catch (_: IOException) {
            // 終了時に閉じた
        } finally {
            port = 0
            closer.cancel()
        }
    }

    /** 探索のブロードキャストが届かなくても、中継で教わったアドレスへ直接繋ぐ */
    private fun CoroutineScope.dialIntroduced() {
        val nets = localNets()
        for (h in engine.relayOnly()) {
            val addrs = h.lan.mapNotNull { a ->
                val ip = a.substringBeforeLast(':').toIpv4() ?: return@mapNotNull null
                val p = a.substringAfterLast(':').toIntOrNull()?.takeIf { it in 1..65535 } ?: return@mapNotNull null
                InetSocketAddress(ip, p).takeIf { nets.any { n -> n.contains(ip) } }
            }.take(8)
            if (addrs.isNotEmpty()) heard(this, h.id, addrs)
        }
    }

    /** ID の小さい側が先に繋ぐ。大きい側は、少し待っても繋がらなければ自分から繋ぐ */
    private fun heard(scope: CoroutineScope, id: String, addrs: List<InetSocketAddress>) {
        if (engine.isOnLan(id)) {
            firstHeard.remove(id)
            return
        }
        val now = System.nanoTime()
        val first = firstHeard.putIfAbsent(id, now) ?: now
        if (engine.settings.deviceId < id || now - first >= FALLBACK_NS) {
            launchDial(scope, id) { addrs.map { it to "${it.address.hostAddress}:${it.port}" } }
        } else {
            scope.launch {
                delay(FALLBACK_NS / 1_000_000 + 100)
                kick()
            }
        }
    }

    /** IPv4 アドレスの表記だけを受け付け、名前解決はしない */
    private fun String.toIpv4(): Inet4Address? {
        val b = split('.').map { it.toIntOrNull()?.takeIf { n -> n in 0..255 } ?: return null }
        if (b.size != 4) return null
        return InetAddress.getByAddress(ByteArray(4) { b[it].toByte() }) as? Inet4Address
    }

    private fun InterfaceAddress.contains(ip: Inet4Address): Boolean {
        if (address == ip) return false
        val bits = 32 - networkPrefixLength
        fun v(a: InetAddress) = java.nio.ByteBuffer.wrap(a.address).int
        return (v(address) xor v(ip)) ushr bits == 0
    }

    private fun localNets(): List<InterfaceAddress> =
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { runCatching { it.isUp && !it.isLoopback }.getOrDefault(false) }
            .flatMap { it.interfaceAddresses }
            .filter { it.address is Inet4Address && it.networkPrefixLength in 1..31 }

    /** 探索パケットを送り、1 秒間だけ返事を待つ。待ち受けを続けないので電池を使わない */
    private suspend fun CoroutineScope.probe() = runInterruptible(Dispatchers.IO) {
        DatagramSocket().use { u ->
            u.broadcast = true
            val s = engine.settings
            val p = Discovery(false, s.deviceId, port).encode(keys)
            for (b in broadcastTargets()) {
                try {
                    u.send(DatagramPacket(p, p.size, b, s.lanPort))
                } catch (_: IOException) {
                    // 使えないアダプターは飛ばす
                }
            }
            val end = System.nanoTime() + 1_000_000_000
            val buf = DatagramPacket(ByteArray(128), 128)
            while (true) {
                val left = (end - System.nanoTime()) / 1_000_000
                if (left <= 0) break
                u.soTimeout = left.toInt()
                try {
                    buf.length = 128
                    u.receive(buf)
                } catch (_: SocketTimeoutException) {
                    break
                }
                val d = Discovery.decode(buf.data.copyOf(buf.length), keys) ?: continue
                if (d.reply && d.port != 0 && d.id != s.deviceId && !engine.isOnLan(d.id)) {
                    launchDial(this@probe, d.id) { listOf(InetSocketAddress(buf.address, d.port)).map { it to "${it.address.hostAddress}:${it.port}" } }
                }
            }
        }
    }

    private fun broadcastTargets(): List<InetAddress> =
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { runCatching { it.isUp && !it.isLoopback && !it.isPointToPoint }.getOrDefault(false) }
            .flatMap { it.interfaceAddresses }
            .filter { it.address is Inet4Address }
            .mapNotNull { it.broadcast }
            .distinct()

    private fun CoroutineScope.dialManual() {
        val connected = engine.lanAddresses()
        for (p in engine.settings.lanPeers) {
            val port = p.substringAfterLast(':', "").toIntOrNull()
            val host = if (port != null) p.substringBeforeLast(':') else p
            val target = "$host:${port ?: DEFAULT_PORT}"
            if (target !in connected) launchDial(this, target) { listOf(InetSocketAddress(host, port ?: DEFAULT_PORT) to target) }
        }
    }

    private fun launchDial(scope: CoroutineScope, key: String, targets: () -> List<Pair<InetSocketAddress, String>>) {
        if (!dialing.add(key)) return
        scope.launch(Dispatchers.IO) {
            try {
                for ((addr, label) in targets()) {
                    try {
                        session(Socket(), addr, label)
                        break
                    } catch (_: IOException) {
                        // 相手の終了や圏外は普通のことなので、記録しない
                    } catch (_: GeneralSecurityException) {
                        // 別のグループの端末
                    }
                }
            } finally {
                dialing.remove(key)
            }
        }
    }

    /** `addr` があれば自分から接続し、なければ接続された側として扱う */
    private suspend fun session(sock: Socket, addr: InetSocketAddress?, label: String) = coroutineScope {
        // 取り消されたときにソケットを閉じて、読み取りの待ちを解く
        val closer = launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                awaitCancellation()
            } finally {
                sock.close()
            }
        }
        try {
            if (addr != null) sock.connect(addr, CONNECT_MS)
            sock.tcpNoDelay = true
            sock.soTimeout = HANDSHAKE_MS
            val input = DataInputStream(sock.getInputStream().buffered())
            val output = DataOutputStream(sock.getOutputStream())

            val mine = randomBytes(32)
            output.write(MAGIC + mine)
            val head = ByteArray(36).also(input::readFully)
            if (!head.copyOf(4).contentEquals(MAGIC)) throw IOException("clipferry ではない接続")
            val theirs = head.copyOfRange(4, 36)
            val (c2s, s2c) = if (addr != null) keys.lanSession(mine, theirs) else keys.lanSession(theirs, mine)
            val enc = StreamCipher(if (addr != null) c2s else s2c)
            val dec = StreamCipher(if (addr != null) s2c else c2s)
            fun write(m: Message) {
                val ct = enc.seal(m.encode())
                output.write(java.nio.ByteBuffer.allocate(4 + ct.size).putInt(ct.size).put(ct).array())
            }
            fun read(): Message? {
                val n = input.readInt()
                if (n !in 16..MAX_FRAME) throw IOException("フレーム長が範囲外")
                return Message.decode(dec.open(ByteArray(n).also(input::readFully)))
            }

            write(Message.Greeting(engine.hello()))
            val hello = (read() as? Message.Greeting)?.hello ?: throw IOException("HELLO がない")
            if (hello.id == engine.settings.deviceId) return@coroutineScope
            val dialer = if (addr != null) engine.settings.deviceId else hello.id
            val out = engine.lanOpened(hello, label, dialer) { runCatching { sock.close() } } ?: return@coroutineScope
            sock.soTimeout = SILENCE_MS
            val writer = launch(Dispatchers.IO) {
                try {
                    for (o in out) when (o) {
                        is Out.Send -> engine.send(o, hello.id) { write(it) }
                        Out.Pong -> write(Message.Pong)
                        is Out.Ack -> write(Message.Ack(o.id))
                        Out.Hello -> {}
                    }
                } catch (_: IOException) {
                    sock.close()
                }
            }
            try {
                Assembler(engine, hello.id).use { asm ->
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        when (val m = read()) {
                            Message.Ping -> out.trySend(Out.Pong)
                            is Message.Ack -> engine.acked(m.id, hello.id)
                            is Message.Clip -> {
                                out.trySend(Out.Ack(m.header.id))
                                asm.handle(m, false)
                            }
                            null -> {}
                            else -> asm.handle(m, false)
                        }
                    }
                }
            } finally {
                writer.cancel()
                engine.lanClosed(hello.id, out)
                kick()
            }
        } finally {
            closer.cancel()
            sock.close()
        }
    }

    private companion object {
        val MAGIC = "CFL1".toByteArray()
    }
}
