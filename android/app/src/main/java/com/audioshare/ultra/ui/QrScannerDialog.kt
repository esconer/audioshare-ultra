package com.audioshare.ultra.ui

import android.net.Uri
import android.util.Size
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.core.content.ContextCompat
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Fully open-source embedded QR scanner: CameraX + ZXing Core, with no Google
 * Play Services dependency (F-Droid / GPL friendly).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QrScannerDialog(
    onDismiss: () -> Unit,
    onScanned: (host: String, pin: String) -> Unit
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val handled = remember { AtomicBoolean(false) }
    val disposed = remember { AtomicBoolean(false) }
    var boundProvider by remember { mutableStateOf<ProcessCameraProvider?>(null) }
    var boundPreview by remember { mutableStateOf<Preview?>(null) }
    var boundAnalysis by remember { mutableStateOf<ImageAnalysis?>(null) }
    var cameraError by remember { mutableStateOf<String?>(null) }
    val executor = remember { Executors.newSingleThreadExecutor() }

    DisposableEffect(Unit) {
        onDispose {
            disposed.set(true)
            runCatching { boundAnalysis?.clearAnalyzer() }
            runCatching {
                val preview = boundPreview
                val analysis = boundAnalysis
                if (preview != null && analysis != null) {
                    boundProvider?.unbind(preview, analysis)
                } else {
                    boundProvider?.unbindAll()
                }
            }
            boundPreview = null
            boundAnalysis = null
            boundProvider = null
            executor.shutdown()
        }
    }

    Dialog(onDismissRequest = onDismiss) {
        StudioCard {
            Text("Scan PC Pairing QR", style = MaterialTheme.typography.titleMedium)
            Text(
                "Point at the QR code in AudioShare Ultra on your PC.",
                style = MaterialTheme.typography.bodySmall,
                color = StudioColors.Muted
            )
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(260.dp)
                    .clip(RoundedCornerShape(12.dp)),
                contentAlignment = Alignment.Center
            ) {
                if (cameraError != null) {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(16.dp),
                        verticalArrangement = Arrangement.Center,
                        horizontalAlignment = Alignment.CenterHorizontally
                    ) {
                        Text(
                            text = "Camera unavailable",
                            style = MaterialTheme.typography.titleSmall,
                            color = StudioColors.DangerSoft,
                            textAlign = TextAlign.Center
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                        Text(
                            text = cameraError.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = StudioColors.Muted,
                            textAlign = TextAlign.Center
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                        Text(
                            text = "You can close this dialog and enter the host IP manually.",
                            style = MaterialTheme.typography.labelSmall,
                            color = StudioColors.Muted,
                            textAlign = TextAlign.Center
                        )
                    }
                } else {
                    AndroidView(
                        modifier = Modifier.fillMaxSize(),
                        factory = { ctx ->
                            val previewView = PreviewView(ctx)
                            val reader = MultiFormatReader().apply {
                                setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE)))
                            }
                            val providerFuture = ProcessCameraProvider.getInstance(ctx)
                            providerFuture.addListener({
                                runCatching {
                                    val provider = providerFuture.get()
                                    if (disposed.get()) return@addListener
                                    boundProvider = provider
                                    val preview = Preview.Builder().build().also {
                                        it.setSurfaceProvider(previewView.surfaceProvider)
                                    }
                                    val resSelector = ResolutionSelector.Builder()
                                        .setResolutionStrategy(
                                            ResolutionStrategy(
                                                Size(960, 720),
                                                ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER
                                            )
                                        )
                                        .build()
                                    val analysis = ImageAnalysis.Builder()
                                        .setResolutionSelector(resSelector)
                                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                                        .build()
                                    boundPreview = preview
                                    boundAnalysis = analysis
                                    // Reused across frames; the analyzer executor is single-threaded.
                                    var tightlyPacked = ByteArray(0)
                                    var rawPlane = ByteArray(0)
                                    analysis.setAnalyzer(executor) { proxy ->
                                        try {
                                            if (handled.get()) return@setAnalyzer
                                            val yPlane = proxy.planes[0]
                                            val yBuf = yPlane.buffer
                                            val w = proxy.width
                                            val h = proxy.height
                                            val rowStride = yPlane.rowStride
                                            // CameraX may pad each scanline (rowStride > width) on
                                            // Qualcomm/Samsung/MediaTek sensors. Strip padding into a
                                            // tight width*height buffer so ZXing never skews a scanline.
                                            // Scratch buffers are reused and only resized when needed.
                                            val tightLen = w * h
                                            if (tightlyPacked.size != tightLen) tightlyPacked = ByteArray(tightLen)
                                            val dst = tightlyPacked
                                            val bytes = if (rowStride == w) {
                                                yBuf.get(dst, 0, minOf(dst.size, yBuf.remaining()))
                                                dst
                                            } else {
                                                val rawLen = yBuf.remaining()
                                                if (rawPlane.size != rawLen) rawPlane = ByteArray(rawLen)
                                                yBuf.get(rawPlane)
                                                for (row in 0 until h) {
                                                    val srcOff = row * rowStride
                                                    if (srcOff + w <= rawPlane.size) {
                                                        System.arraycopy(rawPlane, srcOff, dst, row * w, w)
                                                    }
                                                }
                                                dst
                                            }
                                            val src = PlanarYUVLuminanceSource(
                                                bytes, w, h,
                                                0, 0, w, h, false
                                            )
                                            val text = reader.decodeWithState(
                                                BinaryBitmap(HybridBinarizer(src))
                                            ).text
                                            val uri = Uri.parse(text)
                                            if (uri.scheme == "asultra" && uri.host == "connect") {
                                                val host = uri.getQueryParameter("host").orEmpty().trim()
                                                val pin = uri.getQueryParameter("pin").orEmpty().trim()
                                                if (host.isNotBlank() &&
                                                    host.length <= 64 &&
                                                    host.matches(Regex("^[0-9a-fA-F.:\\[\\]]+$")) &&
                                                    handled.compareAndSet(false, true)
                                                ) {
                                                    ContextCompat.getMainExecutor(ctx).execute {
                                                        if (!disposed.get()) {
                                                            onScanned(host, pin)
                                                        }
                                                    }
                                                }
                                            }
                                        } catch (_: Exception) {
                                            // Frame without a decodable QR code; ignore.
                                        } finally {
                                            reader.reset()
                                            proxy.close()
                                        }
                                    }
                                    provider.unbindAll()
                                    provider.bindToLifecycle(
                                        lifecycleOwner,
                                        CameraSelector.DEFAULT_BACK_CAMERA,
                                        preview,
                                        analysis
                                    )
                                }.onFailure { err ->
                                    if (!disposed.get()) {
                                        cameraError = err.localizedMessage?.takeIf { it.isNotBlank() }
                                            ?: "Could not initialize camera for QR scanning."
                                    }
                                }
                            }, ContextCompat.getMainExecutor(ctx))
                            previewView
                        }
                    )
                    // Minimal viewfinder corner frame.
                    Canvas(modifier = Modifier.size(180.dp)) {
                        val len = 26.dp.toPx()
                        val stroke = 3.dp.toPx()
                        val c = StudioColors.AccentSoft
                        listOf(
                            Offset(0f, 0f) to Offset(len, 0f),
                            Offset(0f, 0f) to Offset(0f, len),
                            Offset(size.width, 0f) to Offset(size.width - len, 0f),
                            Offset(size.width, 0f) to Offset(size.width, len),
                            Offset(0f, size.height) to Offset(len, size.height),
                            Offset(0f, size.height) to Offset(0f, size.height - len),
                            Offset(size.width, size.height) to Offset(size.width - len, size.height),
                            Offset(size.width, size.height) to Offset(size.width, size.height - len)
                        ).forEach { (a, b) -> drawLine(c, a, b, stroke, StrokeCap.Round) }
                    }
                }
            }
            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss) { Text("Cancel") }
            }
        }
    }
}
