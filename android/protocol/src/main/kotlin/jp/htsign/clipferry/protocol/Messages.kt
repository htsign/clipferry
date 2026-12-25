package jp.htsign.clipferry.protocol

import java.nio.ByteBuffer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json

const val CHUNK_SIZE = 256 * 1024
/** これ以下のクリップは 1 メッセージで送る */
const val INLINE_MAX = 256 * 1024L
const val MAX_FRAME = 4 * 1024 * 1024
const val MAX_ITEMS = 2000
const val DEFAULT_PORT = 47821

val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }

@Serializable
enum class Kind {
    @SerialName("text") TEXT,
    @SerialName("image") IMAGE,
    @SerialName("files") FILES,
}

@Serializable
data class Item(val name: String, val mime: String = "", val size: Long)

@Serializable
data class Header(
    val id: String,
    val origin: String,
    @SerialName("origin_name") val originName: String = "",
    val ts: Long,
    val kind: Kind,
    val items: List<Item> = emptyList(),
    val size: Long,
    val catchup: Boolean = false,
) {
    /** 相手から届いたヘッダーが矛盾していないか */
    fun isValid(): Boolean = id.unhex(16) != null && origin.unhex(16) != null && size >= 0 && when (kind) {
        Kind.TEXT -> items.isEmpty()
        Kind.IMAGE -> items.size == 1 && items[0].size == size
        Kind.FILES -> items.size in 1..MAX_ITEMS && items.all { it.size in 0..size } && items.sumOf { it.size } == size
    }
}

@Serializable
data class Hello(
    val id: String,
    val name: String,
    val platform: String,
    val version: String = "",
    /** 中継で送るときだけ付ける、LAN で待ち受けているアドレス（`IP:ポート`） */
    val lan: List<String> = emptyList(),
)

sealed interface Message {
    data class Greeting(val hello: Hello) : Message
    class Clip(val header: Header, val data: ByteArray) : Message
    data class Begin(val header: Header) : Message
    class Chunk(val id: String, val index: Int, val data: ByteArray) : Message
    data class Abort(val id: String) : Message
    data object Ping : Message
    data object Pong : Message
    /** LAN で 1 メッセージのクリップを受け取った */
    data class Ack(val id: String) : Message

    fun encode(): ByteArray = when (this) {
        is Greeting -> byteArrayOf(1) + json.encodeToString(hello).toByteArray()
        is Clip -> {
            val h = json.encodeToString(header).toByteArray()
            ByteBuffer.allocate(5 + h.size + data.size).put(2).putInt(h.size).put(h).put(data).array()
        }
        is Begin -> byteArrayOf(3) + json.encodeToString(header).toByteArray()
        is Chunk -> ByteBuffer.allocate(21 + data.size).put(4).put(id.unhex(16)!!).putInt(index).put(data).array()
        is Abort -> byteArrayOf(5) + id.unhex(16)!!
        Ping -> byteArrayOf(6)
        Pong -> byteArrayOf(7)
        is Ack -> byteArrayOf(8) + id.unhex(16)!!
    }

    companion object {
        /** 解釈できないものは null。将来の種別が増えても切断しないよう、呼び出し側は読み飛ばす */
        fun decode(b: ByteArray): Message? = try {
            when (b.firstOrNull()?.toInt()) {
                1 -> Greeting(json.decodeFromString(String(b, 1, b.size - 1)))
                2 -> {
                    val len = ByteBuffer.wrap(b).getInt(1)
                    if (len < 0 || len > b.size - 5) null
                    else {
                        val h = json.decodeFromString<Header>(String(b, 5, len))
                        val data = b.copyOfRange(5 + len, b.size)
                        if (h.size == data.size.toLong()) Clip(h, data) else null
                    }
                }
                3 -> Begin(json.decodeFromString(String(b, 1, b.size - 1)))
                4 -> if (b.size < 21) null
                    else Chunk(b.copyOfRange(1, 17).hex(), ByteBuffer.wrap(b).getInt(17), b.copyOfRange(21, b.size))
                5 -> if (b.size == 17) Abort(b.copyOfRange(1, 17).hex()) else null
                6 -> Ping
                7 -> Pong
                8 -> if (b.size == 17) Ack(b.copyOfRange(1, 17).hex()) else null
                else -> null
            }
        } catch (_: SerializationException) {
            null
        } catch (_: IllegalArgumentException) {
            null
        } catch (_: IndexOutOfBoundsException) {
            null
        }
    }
}

/** 探索パケット（47 バイト） */
data class Discovery(val reply: Boolean, val id: String, val port: Int) {
    fun encode(keys: Keys, nonce: ByteArray = randomBytes(8)): ByteArray {
        val head = ByteBuffer.allocate(31)
            .put("CFD1".toByteArray()).put(if (reply) 2 else 1).put(id.unhex(16)!!)
            .putShort(port.toShort()).put(nonce).array()
        return head + keys.discoveryMac(head)
    }

    companion object {
        const val LEN = 47

        fun decode(b: ByteArray, keys: Keys): Discovery? {
            if (b.size != LEN || String(b, 0, 4, Charsets.ISO_8859_1) != "CFD1" || b[4] !in 1..2) return null
            if (!java.security.MessageDigest.isEqual(keys.discoveryMac(b.copyOf(31)), b.copyOfRange(31, LEN))) return null
            return Discovery(b[4].toInt() == 2, b.copyOfRange(5, 21).hex(), ByteBuffer.wrap(b).getShort(21).toInt() and 0xffff)
        }
    }
}
