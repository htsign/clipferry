package jp.htsign.clipferry

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.provider.Settings
import android.util.Size
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContract
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.core.net.toUri
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executors
import jp.htsign.clipferry.protocol.Pairing
import jp.htsign.clipferry.protocol.decodeQr

/** 読み取ったペアリングリンクを返す。やめたときは null */
object ScanQr : ActivityResultContract<Unit, String?>() {
    override fun createIntent(context: Context, input: Unit) = Intent(context, ScanActivity::class.java)
    override fun parseResult(resultCode: Int, intent: Intent?): String? =
        intent?.takeIf { resultCode == Activity.RESULT_OK }?.dataString
}

/** ペアリング用の QR コードを読む画面。画像はその場で解析するだけで、保存も送信もしない */
class ScanActivity : ComponentActivity() {
    private enum class Step { ASKING, SCANNING, DENIED, FAILED }

    private val step = mutableStateOf(Step.ASKING)
    private val hint = mutableStateOf(GUIDE)
    private val analyzer = Executors.newSingleThreadExecutor()
    private lateinit var preview: PreviewView
    private var bound = false

    private val ask = registerForActivityResult(ActivityResultContracts.RequestPermission()) { ok ->
        if (ok) startCamera() else step.value = Step.DENIED
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        preview = PreviewView(this)
        setContent {
            MaterialTheme(darkColorScheme()) {
                Box(Modifier.fillMaxSize().background(Color.Black)) {
                    if (step.value == Step.SCANNING) AndroidView({ preview }, Modifier.fillMaxSize())
                    Column(
                        Modifier.align(if (step.value == Step.SCANNING) Alignment.BottomCenter else Alignment.Center)
                            .fillMaxWidth()
                            .background(Color.Black.copy(alpha = 0.65f))
                            .safeDrawingPadding()
                            .padding(20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        val text = when (step.value) {
                            Step.ASKING -> "カメラの使用を許可してください"
                            Step.SCANNING -> hint.value
                            Step.DENIED -> "カメラの権限がないため読み取れません。アプリ情報の「権限」で許可してください"
                            Step.FAILED -> "カメラを開始できません。リンクを貼り付けて参加してください"
                        }
                        Text(text, color = Color.White, textAlign = TextAlign.Center)
                        if (step.value == Step.DENIED) {
                            Button({
                                startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:$packageName".toUri()))
                            }) { Text("アプリ情報を開く") }
                        }
                        TextButton(::finish) { Text("閉じる", color = Color.White) }
                    }
                }
            }
        }
        if (!allowed()) ask.launch(Manifest.permission.CAMERA)
    }

    override fun onResume() {
        super.onResume()
        // アプリ情報で許可して戻ってきたときも、ここから始まる
        if (allowed()) startCamera()
    }

    override fun onDestroy() {
        analyzer.shutdown()
        super.onDestroy()
    }

    private fun allowed() = checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun startCamera() {
        if (bound) return
        bound = true
        step.value = Step.SCANNING
        val future = ProcessCameraProvider.getInstance(this)
        future.addListener({
            if (isDestroyed) return@addListener
            try {
                bind(future.get())
            } catch (e: ExecutionException) {
                fail(e)
            } catch (e: IllegalArgumentException) {
                fail(e)
            } catch (e: IllegalStateException) {
                fail(e)
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun fail(e: Exception) {
        bound = false
        step.value = Step.FAILED
        app.engine.log("カメラを開始できません: ${e.message}")
    }

    private fun bind(provider: ProcessCameraProvider) {
        // 中継の情報も入ると QR コードが細かくなるので、既定（640x480）より高い解像度で読む
        val size = ResolutionSelector.Builder()
            .setResolutionStrategy(
                ResolutionStrategy(Size(1280, 960), ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER),
            ).build()
        val analysis = ImageAnalysis.Builder()
            .setResolutionSelector(size)
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .build()
        analysis.setAnalyzer(analyzer) { image -> image.use(::read)?.let { runOnUiThread { found(it) } } }
        val view = Preview.Builder().build().apply { surfaceProvider = preview.surfaceProvider }
        val camera =
            if (provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) CameraSelector.DEFAULT_BACK_CAMERA
            else CameraSelector.DEFAULT_FRONT_CAMERA
        provider.unbindAll()
        provider.bindToLifecycle(this, camera, view, analysis)
    }

    private fun read(image: ImageProxy): String? {
        val y = image.planes[0]
        val data = ByteArray(y.rowStride * image.height)
        // 最後の行は、余白の分が入っていないことがある
        y.buffer.get(data, 0, minOf(y.buffer.remaining(), data.size))
        return decodeQr(data, y.rowStride, image.width, image.height)
    }

    private fun found(text: String) {
        if (isFinishing) return
        if (!text.startsWith(Pairing.PREFIX)) {
            hint.value = "これは clipferry の QR コードではありません"
            return
        }
        setResult(RESULT_OK, Intent().setData(text.toUri()))
        finish()
    }

    private companion object {
        const val GUIDE = "PC の clipferry で「端末」→「QR コードを表示」を開き、画面に向けてください"
    }
}
