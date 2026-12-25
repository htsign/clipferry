package jp.htsign.clipferry.protocol

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader

private val hints = mapOf(DecodeHintType.TRY_HARDER to true, DecodeHintType.CHARACTER_SET to "UTF-8")

/** カメラ画像の輝度から QR コードを読む。`stride` は 1 行のバイト数で、幅より大きいことがある。なければ null */
fun decodeQr(luma: ByteArray, stride: Int, width: Int, height: Int): String? = try {
    val source = PlanarYUVLuminanceSource(luma, stride, height, 0, 0, width, height, false)
    QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source)), hints).text
} catch (_: ReaderException) {
    null
}
