package jp.htsign.clipferry

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.graphics.Color

private val light = lightColorScheme(
    primary = Color(0xFF0D747C), onPrimary = Color.White,
    primaryContainer = Color(0xFFCDE9E7), onPrimaryContainer = Color(0xFF06363B),
    secondaryContainer = Color(0xFFD5ECEA), onSecondaryContainer = Color(0xFF0B3F44),
    background = Color(0xFFF1F5F5), onBackground = Color(0xFF1A2629),
    surface = Color(0xFFF1F5F5), onSurface = Color(0xFF1A2629),
    surfaceContainer = Color.White, surfaceContainerLow = Color.White, surfaceContainerHigh = Color.White,
    surfaceContainerHighest = Color(0xFFE4ECEC), onSurfaceVariant = Color(0xFF55666A),
    outline = Color(0xFF7E9093), outlineVariant = Color(0xFFCBD7D8), error = Color(0xFFB42D22),
)
private val dark = darkColorScheme(
    primary = Color(0xFF4CC3B4), onPrimary = Color(0xFF06252B),
    primaryContainer = Color(0xFF1E5557), onPrimaryContainer = Color(0xFFD8F5F1),
    secondaryContainer = Color(0xFF254548), onSecondaryContainer = Color(0xFFD8F5F1),
    background = Color(0xFF181D1F), onBackground = Color(0xFFE6EEEE),
    surface = Color(0xFF181D1F), onSurface = Color(0xFFE6EEEE),
    surfaceContainer = Color(0xFF242B2E), surfaceContainerLow = Color(0xFF242B2E), surfaceContainerHigh = Color(0xFF2B3337),
    surfaceContainerHighest = Color(0xFF343D41), onSurfaceVariant = Color(0xFF9DADB0),
    outline = Color(0xFF6F8083), outlineVariant = Color(0xFF3B474A), error = Color(0xFFFF8F84),
)

class MainActivity : ComponentActivity() {
    /** 外から開かれたペアリングリンク。確認してから使う */
    private val incoming = mutableStateOf<String?>(null)
    /** 設定アプリから戻ったときに、権限などの表示を更新する */
    private val resumed = mutableIntStateOf(0)

    private val askNotification = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) take(intent)
        SyncService.update(this)
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            askNotification.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) dark else light) {
                MainScreen(app, incoming.value, resumed.intValue) { incoming.value = null }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        take(intent)
    }

    override fun onResume() {
        super.onResume()
        resumed.intValue++
        app.engine.kick()
    }

    private fun take(i: Intent) {
        if (i.action == Intent.ACTION_VIEW) incoming.value = i.dataString
    }
}
