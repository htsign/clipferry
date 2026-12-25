package jp.htsign.clipferry.protocol

import kotlinx.serialization.Serializable

const val HISTORY_MAX = 100

@Serializable
data class Settings(
    val deviceId: String = randomBytes(16).hex(),
    val deviceName: String = "Android",
    val lanEnabled: Boolean = true,
    val lanPort: Int = DEFAULT_PORT,
    /** 探索が届かない相手の `ホスト[:ポート]` */
    val lanPeers: List<String> = emptyList(),
    val relayEnabled: Boolean = false,
    val relayUrl: String = "",
    val relayDeposit: Boolean = true,
    val historyLimit: Int = 20,
    val historyPersist: Boolean = false,
    val send: Boolean = true,
    val receive: Boolean = true,
    val shareText: Boolean = true,
    val shareImages: Boolean = true,
    val shareFiles: Boolean = true,
    val maxMb: Int = 100,
    val relayMaxMb: Int = 10,
) {
    fun normalized() = copy(
        historyLimit = historyLimit.coerceIn(1, HISTORY_MAX),
        maxMb = maxMb.coerceIn(1, 2048),
        relayMaxMb = relayMaxMb.coerceIn(1, 100),
        lanPort = if (lanPort in 1024..65535) lanPort else DEFAULT_PORT,
        lanPeers = lanPeers.map { it.trim() }.filter { it.isNotEmpty() },
        deviceName = deviceName.trim().ifEmpty { "Android" },
    )

    fun shares(k: Kind) = when (k) {
        Kind.TEXT -> shareText
        Kind.IMAGE -> shareImages
        Kind.FILES -> shareFiles
    }

    val maxBytes get() = maxMb * 1024L * 1024
    val relayMaxBytes get() = minOf(relayMaxMb, maxMb) * 1024L * 1024

    /** 変わったら通信を繋ぎ直す必要がある項目が同じか */
    fun sameNetwork(o: Settings) = deviceId == o.deviceId && deviceName == o.deviceName &&
        lanEnabled == o.lanEnabled && lanPort == o.lanPort && lanPeers == o.lanPeers &&
        relayEnabled == o.relayEnabled && relayUrl == o.relayUrl
}
