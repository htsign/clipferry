package jp.htsign.clipferry.protocol

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class QrTest {
    @Test
    fun `余白のある行と回転した画像から読める`() {
        val link = Pairing(randomBytes(32), "https://clipferry-relay.example.workers.dev", "k".repeat(43)).toLink()
        val m = QRCodeWriter().encode(link, BarcodeFormat.QR_CODE, 600, 600)
        val (w, h, stride) = Triple(1280, 720, 1344)
        for (turn in listOf(false, true)) {
            val luma = ByteArray(stride * h) { 120 }
            for (y in 0 until 600) for (x in 0 until 600) {
                val dark = if (turn) m[y, 599 - x] else m[x, y]
                luma[(y + 60) * stride + x + 300] = if (dark) 30 else 210.toByte()
            }
            assertEquals(link, decodeQr(luma, stride, w, h))
        }
        assertNull(decodeQr(ByteArray(stride * h) { 120 }, stride, w, h))
    }
}
