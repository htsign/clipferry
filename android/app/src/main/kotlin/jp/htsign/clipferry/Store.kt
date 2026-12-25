package jp.htsign.clipferry

import android.content.Context
import android.os.Build
import android.provider.Settings.Global
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import androidx.core.content.edit
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import jp.htsign.clipferry.protocol.Settings
import jp.htsign.clipferry.protocol.randomBytes
import kotlinx.serialization.json.Json

/** 画面とアプリの動作だけに関わる設定 */
data class AppPrefs(val notifyReceived: Boolean = false, val autoSend: Boolean = true)

/** 設定の保存。鍵類は Android Keystore の鍵で暗号化してから書く */
class Store(private val context: Context) {
    private val prefs = context.getSharedPreferences("clipferry", Context.MODE_PRIVATE)
    private val json = Json { ignoreUnknownKeys = true; encodeDefaults = true }

    fun settings(): Settings {
        prefs.getString("settings", null)?.let { s ->
            runCatching { json.decodeFromString<Settings>(s) }.getOrNull()?.let { return it.normalized() }
        }
        val name = Global.getString(context.contentResolver, Global.DEVICE_NAME) ?: Build.MODEL
        return Settings(deviceName = name).normalized().also(::save)
    }

    fun save(s: Settings) = prefs.edit { putString("settings", json.encodeToString(s)) }

    var app: AppPrefs
        get() = AppPrefs(prefs.getBoolean("notify", false), prefs.getBoolean("autoSend", true))
        set(v) = prefs.edit { putBoolean("notify", v.notifyReceived); putBoolean("autoSend", v.autoSend) }

    var relaySeq: Long
        get() = prefs.getLong("relaySeq", -1)
        set(v) = prefs.edit { putLong("relaySeq", v) }

    var secret: ByteArray?
        get() = open("secret")?.takeIf { it.size == 32 }
        set(v) = seal("secret", v)

    var relayKey: String
        get() = open("relayKey")?.decodeToString().orEmpty()
        set(v) = seal("relayKey", v.toByteArray().takeIf { it.isNotEmpty() })

    fun historyKey(): ByteArray =
        open("historyKey")?.takeIf { it.size == 32 } ?: randomBytes(32).also { seal("historyKey", it) }

    private fun seal(name: String, plain: ByteArray?) = prefs.edit {
        if (plain == null) {
            remove(name)
        } else {
            val c = Cipher.getInstance(ALGORITHM).apply { init(Cipher.ENCRYPT_MODE, masterKey()) }
            putString(name, Base64.encodeToString(c.iv + c.doFinal(plain), Base64.NO_WRAP))
        }
    }

    private fun open(name: String): ByteArray? {
        val b = prefs.getString(name, null)?.let { Base64.decode(it, Base64.NO_WRAP) } ?: return null
        return try {
            Cipher.getInstance(ALGORITHM)
                .apply { init(Cipher.DECRYPT_MODE, masterKey(), GCMParameterSpec(128, b, 0, 12)) }
                .doFinal(b, 12, b.size - 12)
        } catch (_: GeneralSecurityException) {
            // Keystore の鍵が失われた場合。もう一度ペアリングしてもらう
            null
        }
    }

    private fun masterKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
        }.generateKey()
    }

    private companion object {
        const val ALIAS = "clipferry"
        const val ALGORITHM = "AES/GCM/NoPadding"
    }
}
