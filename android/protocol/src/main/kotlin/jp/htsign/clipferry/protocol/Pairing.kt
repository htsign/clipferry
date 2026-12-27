package jp.htsign.clipferry.protocol

import java.net.URLDecoder
import java.net.URLEncoder
import java.util.Base64
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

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
    val (scheme, u) = requireNotNull(parseRelayUrl(url)) { "中継の URL が正しくありません" }
    val local = u.host == "localhost" || u.host == "127.0.0.1"
    require(scheme == "https" || (local && scheme == "http")) {
        "中継の URL は https で始めてください"
    }
    return u.withoutCredentials(u.scheme)
}

/**
 * 中継の URL が指す接続先を、認証情報、クエリ、フラグメントを除いて返す。読めなければ前後の空白だけを除いて返す
 * `wss` は `https` に、`ws` は `http` に揃える。どちらも繋がる相手は同じになる
 */
internal fun relayDestination(url: String): String =
    parseRelayUrl(url)?.let { (scheme, u) -> u.withoutCredentials(scheme) } ?: url.trim()

/**
 * スキーム（小文字にし、`wss` は `https`、`ws` は `http` に揃える）と、読んだ URL を返す
 * `HttpUrl` は `http` と `https` しか読めないため、`http` 以外のスキームは `https` に置き換えて読む
 * スキームが無ければ `https` を補い、読めなければ null
 */
private fun parseRelayUrl(url: String): Pair<String, HttpUrl>? {
    val s = url.trim().let { if ("://" in it) it else "https://$it" }
    val written = s.substringBefore("://").lowercase()
    // クエリ等の中の `://` は、スキームの区切りではない
    if (!written.matches(Regex("[a-z][a-z0-9+.-]*"))) return null
    val scheme = when (written) {
        "wss" -> "https"
        "ws" -> "http"
        else -> written
    }
    val http = if (scheme == "http") "http" else "https"
    return "$http://${s.substringAfter("://")}".toHttpUrlOrNull()?.let { scheme to it }
}

private fun HttpUrl.withoutCredentials(scheme: String): String {
    val u = newBuilder().username("").password("").query(null).fragment(null).build()
    return "$scheme://${u.toString().substringAfter("://").trimEnd('/')}"
}
