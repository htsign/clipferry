package jp.htsign.clipferry.protocol

import java.net.URI
import java.net.URISyntaxException
import java.net.URLDecoder
import java.net.URLEncoder
import java.util.Base64

/** 端末間で共有する情報。リンクの文字列または QR コードで受け渡す */
class Pairing(val secret: ByteArray, val relayUrl: String = "", val relayKey: String = "") {
    fun toLink(): String = buildString {
        append("clipferry://pair?v=1&s=")
        append(Base64.getUrlEncoder().withoutPadding().encodeToString(secret))
        if (relayUrl.isNotEmpty()) {
            append("&r=").append(URLEncoder.encode(relayUrl, "UTF-8"))
            append("&k=").append(URLEncoder.encode(relayKey, "UTF-8"))
        }
    }

    companion object {
        const val PREFIX = "clipferry://pair"

        /** 失敗したら IllegalArgumentException。message は画面に出せる文 */
        fun fromLink(link: String): Pairing {
            val s = link.trim()
            require(s.startsWith("$PREFIX?")) { "ペアリングリンクの形式ではありません" }
            val q = s.substringAfter('?').split('&').associate {
                it.substringBefore('=') to URLDecoder.decode(it.substringAfter('=', ""), "UTF-8")
            }
            require(q["v"] == "1") { "このリンクの形式には対応していません。アプリを更新してください" }
            val secret = runCatching { Base64.getUrlDecoder().decode(q["s"].orEmpty()) }.getOrNull()
            require(secret?.size == 32) { "ペアリングリンクが途中で切れています" }
            return Pairing(secret, q["r"].orEmpty(), q["k"].orEmpty())
        }
    }
}

/** 中継の URL を接続用に直す。暗号化しない接続はテスト用に localhost だけ認める */
fun relayBase(url: String): String {
    val s = url.trim().let { if ("://" in it) it else "https://$it" }
    val u = try {
        URI(s)
    } catch (_: URISyntaxException) {
        throw IllegalArgumentException("中継の URL が正しくありません")
    }
    require(!u.host.isNullOrEmpty()) { "中継の URL が正しくありません" }
    val local = u.host == "localhost" || u.host == "127.0.0.1"
    val scheme = when (u.scheme) {
        "https", "wss" -> "https"
        "http", "ws" -> if (local) "http" else null
        else -> null
    }
    requireNotNull(scheme) { "中継の URL は https で始めてください" }
    val port = if (u.port > 0) ":${u.port}" else ""
    return "$scheme://${u.host}$port${u.path.orEmpty().trimEnd('/')}"
}

/**
 * 中継の URL が指す接続先を、認証情報、クエリ、フラグメントを除いて返す。読めなければ前後の空白だけを除いて返す
 * `https` と `wss` のように同じ相手に繋がる組でも、スキームが違えば別の文字列を返す
 */
internal fun relayDestination(url: String): String {
    val s = url.trim()
    val u = try {
        URI(if ("://" in s) s else "https://$s")
    } catch (_: URISyntaxException) {
        return s
    }
    val scheme = u.scheme?.lowercase() ?: return s
    val host = u.host?.lowercase() ?: return s
    val defaultPort = when (scheme) {
        "https", "wss" -> 443
        "http", "ws" -> 80
        else -> -1
    }
    val port = if (u.port == -1 || u.port == defaultPort) "" else ":${u.port}"
    return "$scheme://$host$port${u.rawPath.trimEnd('/')}"
}
