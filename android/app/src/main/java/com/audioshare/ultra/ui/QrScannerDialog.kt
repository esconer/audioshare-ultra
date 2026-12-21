package com.audioshare.ultra.ui

import android.net.Uri
import android.util.Size
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.FlashOff
import androidx.compose.material.icons.rounded.FlashOn
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontWeight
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

private val QR_HOST_REGEX = Regex("^[0-9a-fA-F.:\\[\\]]+$")

/**
 * Fully open-source embedded QR scanner: CameraX + ZXing Core, with no Google
 * Play Services dependency (F-Droid / GPL friendly).
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun QrScannerDialog(
    onDismiss: () -> Unit,
    onScanned: (host: String, pin: String?) -> Unit,
    onEnterManually: () -> Unit = {}
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val handled = remember { AtomicBoolean(false) }
    val disposed = remember { AtomicBoolean(false) }
    val unrecognizedHintPosted = remember { AtomicBoolean(false) }
    var boundProvider by remember { mutableStateOf<ProcessCameraProvider?>(null) }
    var boundCamera by remember { mutableStateOf<Camera?>(null) }
    var boundPreview by remember { mutableStateOf<Preview?>(null) }
    var boundAnalysis by remember { mutableStateOf<ImageAnalysis?>(null) }
    var cameraError by remember { mutableStateOf<String?>(null) }
    var torchEnabled by remember { mutableStateOf(false) }
    var unrecognizedHint by remember { mutableStateOf(false) }
    val executor = remember { Executors.newSingleThreadExecutor() }

    DisposableEffect(Unit) {
        onDispose {
            disposed.set(true)
            runCatching { boundCamera?.cameraControl?.enableTorch(false) }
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
            boundCamera = null
            boundPreview = null
            boundAnalysis = null
            boundProvider = null
            executor.shutdown()
        }
    }

    val latestOnScanned by rememberUpdatedState(onScanned)
    val tokens = LocalStudioTokens.current
    val laserProgressState: State<Float>? = if (cameraError == null) {
        val scanTransition = rememberInfiniteTransition(label = "qrLaser")
        scanTransition.animateFloat(
            initialValue = 0.08f,
            targetValue = 0.92f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 1900, easing = LinearEasing),
                repeatMode = RepeatMode.Reverse
            ),
            label = "qrLaserY"
        )
    } else {
        null
    }
    val laserBrush = remember(tokens.accent) {
        Brush.horizontalGradient(
            listOf(Color.Transparent, tokens.accent.copy(alpha = 0.85f), Color.Transparent)
        )
    }

    Dialog(onDismissRequest = onDismiss) {
        FlagshipCard(contentPadding = 18.dp, contentSpacing = 12.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Scan PC Pairing QR",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Point at the QR code in AudioShare Ultra on your PC.",
                        style = MaterialTheme.typography.bodySmall,
                        color = tokens.textSecondary
                    )
                }
                val hasFlash = boundCamera?.cameraInfo?.hasFlashUnit() == true
                if (cameraError == null && hasFlash) {
                    Box(
                        modifier = Modifier
                            .size(48.dp)
                            .clip(CircleShape)
                            .clickable {
                                val next = !torchEnabled
                                torchEnabled = next
                                runCatching { boundCamera?.cameraControl?.enableTorch(next) }
                            },
                        contentAlignment = Alignment.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .size(36.dp)
                                .clip(CircleShape)
                                .background(if (torchEnabled) tokens.accentSoft else tokens.surface2)
                                .border(
                                    1.dp,
                                    if (torchEnabled) tokens.accent else tokens.borderHair,
                                    CircleShape
                                ),
                            contentAlignment = Alignment.Center
                        ) {
                            Icon(
                                imageVector = if (torchEnabled) Icons.Rounded.FlashOn else Icons.Rounded.FlashOff,
                                contentDescription = if (torchEnabled) "Turn off flashlight" else "Turn on flashlight",
                                tint = if (torchEnabled) tokens.accent else tokens.textSecondary,
                                modifier = Modifier.size(18.dp)
                            )
                        }
                    }
                }
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(260.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .border(1.dp, tokens.borderStrong, RoundedCornerShape(16.dp)),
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
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.dangerText,
                            textAlign = TextAlign.Center
                        )
                        Spacer(modifier = Modifier.height(6.dp))
                        Text(
                            text = cameraError.orEmpty(),
                            style = MaterialTheme.typography.bodySmall,
                            color = tokens.textSecondary,
                            textAlign = TextAlign.Center
                        )
                        Spacer(modifier = Modifier.height(12.dp))
                        FlagshipPrimaryButton(
                            onClick = {
                                onDismiss()
                                onEnterManually()
                            },
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Text("Enter Manually", fontWeight = FontWeight.Bold)
                        }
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
                                            if (uri.scheme.equals("asultra", ignoreCase = true) &&
                                                uri.host.equals("connect", ignoreCase = true)
                                            ) {
                                                val host = uri.getQueryParameter("host").orEmpty().trim()
                                                val pin: String? = uri.getQueryParameter("pin")?.trim()?.takeIf { it.isNotEmpty() }
                                                if (host.isNotBlank() &&
                                                    host.length <= 64 &&
                                                    host.matches(QR_HOST_REGEX) &&
                                                    handled.compareAndSet(false, true)
                                                ) {
                                                    ContextCompat.getMainExecutor(ctx).execute {
                                                        if (!disposed.get()) {
                                                            latestOnScanned(host, pin)
                                                        }
                                                    }
                                                }
                                            } else {
                                                if (!unrecognizedHintPosted.getAndSet(true)) {
                                                    ContextCompat.getMainExecutor(ctx).execute {
                                                        if (!disposed.get()) unrecognizedHint = true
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
                                    val cameraSelector = when {
                                        provider.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA) ->
                                            CameraSelector.DEFAULT_BACK_CAMERA
                                        provider.hasCamera(CameraSelector.DEFAULT_FRONT_CAMERA) ->
                                            CameraSelector.DEFAULT_FRONT_CAMERA
                                        else -> throw IllegalStateException("No available camera found on this device.")
                                    }
                                    provider.unbindAll()
                                    boundCamera = provider.bindToLifecycle(
                                        lifecycleOwner,
                                        cameraSelector,
                                        preview,
                                        analysis
                                    )
                                }.onFailure { err ->
                                    runCatching { boundAnalysis?.clearAnalyzer() }
                                    boundCamera = null
                                    boundPreview = null
                                    boundAnalysis = null
                                    if (!disposed.get()) {
                                        cameraError = err.localizedMessage?.takeIf { it.isNotBlank() }
                                            ?: "Could not initialize camera for QR scanning."
                                    }
                                }
                            }, ContextCompat.getMainExecutor(ctx))
                            previewView
                        }
                    )
                    // Viewfinder corner brackets + smooth accent laser sweep
                    Canvas(modifier = Modifier.size(188.dp)) {
                        val len = 26.dp.toPx()
                        val stroke = 3.dp.toPx()
                        val c = tokens.accent
                        val laserY = size.height * (laserProgressState?.value ?: 0.5f)
                        drawLine(
                            brush = laserBrush,
                            start = Offset(8.dp.toPx(), laserY),
                            end = Offset(size.width - 8.dp.toPx(), laserY),
                            strokeWidth = 2.dp.toPx(),
                            cap = StrokeCap.Round
                        )
                        drawLine(c, Offset(0f, 0f), Offset(len, 0f), stroke, StrokeCap.Round)
                        drawLine(c, Offset(0f, 0f), Offset(0f, len), stroke, StrokeCap.Round)
                        drawLine(c, Offset(size.width, 0f), Offset(size.width - len, 0f), stroke, StrokeCap.Round)
                        drawLine(c, Offset(size.width, 0f), Offset(size.width, len), stroke, StrokeCap.Round)
                        drawLine(c, Offset(0f, size.height), Offset(len, size.height), stroke, StrokeCap.Round)
                        drawLine(c, Offset(0f, size.height), Offset(0f, size.height - len), stroke, StrokeCap.Round)
                        drawLine(c, Offset(size.width, size.height), Offset(size.width - len, size.height), stroke, StrokeCap.Round)
                        drawLine(c, Offset(size.width, size.height), Offset(size.width, size.height - len), stroke, StrokeCap.Round)
                    }
                }
            }

            if (unrecognizedHint && cameraError == null) {
                Text(
                    text = "Not an AudioShare Ultra pairing QR — point at the PC app's QR code.",
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.warn,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth()
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                FlagshipSecondaryButton(
                    onClick = {
                        onDismiss()
                        onEnterManually()
                    },
                    modifier = Modifier.weight(1f)
                ) {
                    Text("Enter Manually", fontWeight = FontWeight.SemiBold)
                }
                FlagshipSecondaryButton(
                    onClick = onDismiss,
                    modifier = Modifier.weight(0.8f)
                ) {
                    Text("Cancel", fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}
