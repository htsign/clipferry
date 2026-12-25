package jp.htsign.clipferry.protocol

import java.nio.ByteBuffer
import java.security.GeneralSecurityException
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

private val rng = SecureRandom()

fun randomBytes(n: Int): ByteArray = ByteArray(n).also(rng::nextBytes)

fun ByteArray.hex(): String = joinToString("") { "%02x".format(it) }

fun String.unhex(bytes: Int): ByteArray? {
    if (length != bytes * 2 || any { it !in '0'..'9' && it !in 'a'..'f' && it !in 'A'..'F' }) return null
    return ByteArray(bytes) { substring(it * 2, it * 2 + 2).toInt(16).toByte() }
}

fun sha256(vararg parts: ByteArray): ByteArray =
    MessageDigest.getInstance("SHA-256").apply { parts.forEach(::update) }.digest()

private fun hmac(key: ByteArray, vararg parts: ByteArray): ByteArray =
    Mac.getInstance("HmacSHA256").apply {
        init(SecretKeySpec(key, "HmacSHA256"))
        parts.forEach(::update)
    }.doFinal()

private fun hkdf(ikm: ByteArray, salt: ByteArray?, info: String, len: Int = 32): ByteArray {
    val prk = hmac(salt ?: ByteArray(32), ikm)
    // 出力は 32 バイト以下しか使わないので、1 回で足りる
    require(len <= 32)
    return hmac(prk, info.toByteArray(), byteArrayOf(1)).copyOf(len)
}

/** ペアリングキーから導出した鍵一式（docs/PROTOCOL.md の 2 章） */
class Keys(secret: ByteArray) {
    val room = hkdf(secret, null, "clipferry/1 room", 16)
    val relayToken = hkdf(secret, null, "clipferry/1 relay-token")
    val e2e = hkdf(secret, null, "clipferry/1 e2e")
    private val lan = hkdf(secret, null, "clipferry/1 lan")
    private val discovery = hkdf(secret, null, "clipferry/1 discovery")

    fun discoveryMac(data: ByteArray): ByteArray = hmac(discovery, data).copyOf(16)

    /** (接続側→受け側, 受け側→接続側) */
    fun lanSession(client: ByteArray, server: ByteArray): Pair<ByteArray, ByteArray> {
        val salt = client + server
        return hkdf(lan, salt, "clipferry/1 c2s") to hkdf(lan, salt, "clipferry/1 s2c")
    }
}

private fun gcm(mode: Int, key: ByteArray, nonce: ByteArray, aad: ByteArray, data: ByteArray): ByteArray =
    Cipher.getInstance("AES/GCM/NoPadding").apply {
        init(mode, SecretKeySpec(key, "AES"), GCMParameterSpec(128, nonce))
        updateAAD(aad)
    }.doFinal(data)

/** nonce を毎回乱数で作り、先頭に付ける形式（中継・ディスク保存用） */
class Sealer(private val key: ByteArray, aad: String) {
    private val aad = aad.toByteArray()

    fun seal(plain: ByteArray, nonce: ByteArray = randomBytes(12)): ByteArray =
        nonce + gcm(Cipher.ENCRYPT_MODE, key, nonce, aad, plain)

    /** 鍵が違うか壊れていれば null */
    fun open(sealed: ByteArray): ByteArray? {
        if (sealed.size < 28) return null
        return try {
            gcm(Cipher.DECRYPT_MODE, key, sealed.copyOf(12), aad, sealed.copyOfRange(12, sealed.size))
        } catch (_: GeneralSecurityException) {
            null
        }
    }

    companion object {
        fun relay(keys: Keys) = Sealer(keys.e2e, "clipferry/1 relay ${keys.room.hex()}")
    }
}

/** nonce をカウンターで進める形式（LAN のセッション用）。並べ替えと再送を検出できる */
class StreamCipher(private val key: ByteArray) {
    private var counter = 0L

    private fun nonce() = ByteBuffer.allocate(12).putInt(0).putLong(counter++).array()

    fun seal(plain: ByteArray): ByteArray = gcm(Cipher.ENCRYPT_MODE, key, nonce(), ByteArray(0), plain)

    fun open(sealed: ByteArray): ByteArray = gcm(Cipher.DECRYPT_MODE, key, nonce(), ByteArray(0), sealed)
}
