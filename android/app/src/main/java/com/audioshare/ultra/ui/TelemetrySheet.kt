package com.audioshare.ultra.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Share
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.audioshare.ultra.service.AudioEngineService
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlin.math.roundToInt

private val SPARKLINE_GRID_FRACS = floatArrayOf(0.25f, 0.5f, 0.75f)

private fun usToMsText(us: Long): String = "%.1f".format(us / 1000.0)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TelemetrySheet(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    latencyHistoryFlow: StateFlow<List<Float>>,
    btDelayOverrideMs: Int,
    isBtActive: Boolean,
    activeOutputRoute: String,
    onBtOverrideChanged: (Int) -> Unit,
    onBtOverrideFinished: () -> Unit,
    onBtAuto: () -> Unit,
    onExportTraceCsv: () -> Unit,
    onCopyDiagnostics: () -> Unit,
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    FlagshipModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState())
        ) {
            // Static Header (never recomposes on 3 Hz telemetry ticks)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Telemetry & Lip-Sync",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Live latency, jitter buffer & Bluetooth sync",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.textSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Box(
                    modifier = Modifier
                        .size(48.dp)
                        .clip(CircleShape)
                        .clickable { onDismiss() },
                    contentAlignment = Alignment.Center
                ) {
                    Box(
                        modifier = Modifier
                            .size(34.dp)
                            .clip(CircleShape)
                            .background(tokens.surface2)
                            .border(1.dp, tokens.borderHair, CircleShape),
                        contentAlignment = Alignment.Center
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "Close",
                            tint = tokens.textSecondary,
                            modifier = Modifier.size(16.dp)
                        )
                    }
                }
            }

            HorizontalDivider(color = tokens.borderHair, modifier = Modifier.padding(top = 4.dp))

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                // Leaf consumer 1: Latency Sparkline
                LatencySparklineCard(
                    telemetryFlow = telemetryFlow,
                    latencyHistoryFlow = latencyHistoryFlow
                )

                // Static chrome + small leaf BT readout so StudioSlider never recomposes on telemetry ticks
                BtCalibrationCard(
                    telemetryFlow = telemetryFlow,
                    btDelayOverrideMs = btDelayOverrideMs,
                    isBtActive = isBtActive,
                    activeOutputRoute = activeOutputRoute,
                    onBtOverrideChanged = onBtOverrideChanged,
                    onBtOverrideFinished = onBtOverrideFinished,
                    onBtAuto = onBtAuto
                )

                // Leaf consumer 2: Stage-by-stage breakdown
                TelemetryBreakdownCard(telemetryFlow = telemetryFlow)

                // Leaf consumer 3: 4-Tile Hardware Counters
                HardwareCountersRow(telemetryFlow = telemetryFlow)

                // Static Action Buttons
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    FlagshipPrimaryButton(
                        onClick = onExportTraceCsv,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 48.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 10.dp)
                    ) {
                        Icon(Icons.Rounded.Download, contentDescription = null, modifier = Modifier.size(15.dp))
                        Spacer(Modifier.width(5.dp))
                        Text(
                            text = "Export Trace (.csv)",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Bold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                    FlagshipSecondaryButton(
                        onClick = onCopyDiagnostics,
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 48.dp),
                        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 10.dp)
                    ) {
                        Icon(Icons.Rounded.Share, contentDescription = null, modifier = Modifier.size(15.dp))
                        Spacer(Modifier.width(5.dp))
                        Text(
                            text = "Copy / Share Diag",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun LatencySparklineCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    latencyHistoryFlow: StateFlow<List<Float>>
) {
    val tokens = LocalStudioTokens.current
    val history by latencyHistoryFlow.collectAsState()
    val hasHistory = history.size >= 2
    val estMs = if (!hasHistory) {
        val estTenths by remember(telemetryFlow) {
            telemetryFlow.map { it.estimatedLatencyTenthsMs }.distinctUntilChanged()
        }.collectAsState(initial = telemetryFlow.value.estimatedLatencyTenthsMs)
        estTenths / 10.0
    } else {
        0.0
    }
    val p95Ms = remember(history, if (hasHistory) 0.0 else estMs) {
        if (history.isNotEmpty()) {
            val sorted = history.sorted()
            sorted[((sorted.size - 1) * 95) / 100]
        } else {
            estMs.toFloat()
        }
    }
    val rangeBounds = remember(history, if (hasHistory) 0.0 else estMs) {
        val pts = if (hasHistory) history else listOf(estMs.toFloat(), estMs.toFloat())
        val minVal = (pts.minOrNull() ?: 0f).coerceAtMost(10f)
        val maxVal = ((pts.maxOrNull() ?: 30f) + 5f).coerceAtLeast(minVal + 10f)
        Triple(pts, minVal, maxVal)
    }
    val fillBrush = remember(tokens.accent) {
        Brush.verticalGradient(
            listOf(tokens.accent.copy(alpha = 0.30f), Color.Transparent)
        )
    }
    val linePath = remember { Path() }
    val fillPath = remember { Path() }

    FlagshipSubCard {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "Live Latency & OWD Jitter",
                style = MaterialTheme.typography.labelMedium,
                color = tokens.textSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f)
            )
            Text(
                text = "p95: ${"%.1f".format(p95Ms)} ms",
                style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                color = tokens.accent
            )
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(78.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(tokens.phoneBg.copy(alpha = 0.7f))
        ) {
            val (pts, minVal, maxVal) = rangeBounds
            Canvas(modifier = Modifier.matchParentSize()) {
                val span = (maxVal - minVal).coerceAtLeast(1f)

                for (frac in SPARKLINE_GRID_FRACS) {
                    drawLine(
                        color = tokens.textPrimary.copy(alpha = 0.06f),
                        start = Offset(0f, size.height * frac),
                        end = Offset(size.width, size.height * frac),
                        strokeWidth = 1.dp.toPx()
                    )
                }

                linePath.reset()
                fillPath.reset()
                val stepX = size.width / (pts.size - 1).coerceAtLeast(1)
                var lastX = 0f
                var lastY = size.height * 0.5f
                pts.forEachIndexed { idx, v ->
                    val x = idx * stepX
                    val norm = ((v - minVal) / span).coerceIn(0f, 1f)
                    val y = size.height * (0.88f - norm * 0.76f)
                    if (idx == 0) {
                        linePath.moveTo(x, y)
                        fillPath.moveTo(x, size.height)
                        fillPath.lineTo(x, y)
                    } else {
                        linePath.lineTo(x, y)
                        fillPath.lineTo(x, y)
                    }
                    lastX = x
                    lastY = y
                }
                fillPath.lineTo(size.width, size.height)
                fillPath.close()

                drawPath(
                    path = fillPath,
                    brush = fillBrush
                )
                drawPath(
                    path = linePath,
                    color = tokens.accent,
                    style = Stroke(width = 2.dp.toPx(), cap = StrokeCap.Round)
                )
                // Live endpoint dot
                drawCircle(
                    color = tokens.accentGlow,
                    radius = 6.dp.toPx(),
                    center = Offset(lastX, lastY)
                )
                drawCircle(
                    color = tokens.accent,
                    radius = 3.dp.toPx(),
                    center = Offset(lastX, lastY)
                )
            }
            // Y-axis min/max ms scale labels
            Text(
                text = "${maxVal.roundToInt()} ms",
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFeatureSettings = "tnum"
                ),
                fontFamily = FontFamily.Monospace,
                color = tokens.textMuted,
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .padding(horizontal = 6.dp, vertical = 3.dp)
            )
            Text(
                text = "${minVal.roundToInt()} ms",
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFeatureSettings = "tnum"
                ),
                fontFamily = FontFamily.Monospace,
                color = tokens.textMuted,
                modifier = Modifier
                    .align(Alignment.BottomStart)
                    .padding(horizontal = 6.dp, vertical = 3.dp)
            )
        }
    }
}

@Composable
private fun BtCalibrationCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    btDelayOverrideMs: Int,
    isBtActive: Boolean,
    activeOutputRoute: String,
    onBtOverrideChanged: (Int) -> Unit,
    onBtOverrideFinished: () -> Unit,
    onBtAuto: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    FlagshipSubCard(contentSpacing = 4.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "BT A2DP Lip-Sync",
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f)
            )
            Row(verticalAlignment = Alignment.CenterVertically) {
                BtCalibrationValueLabel(
                    telemetryFlow = telemetryFlow,
                    btDelayOverrideMs = btDelayOverrideMs,
                    isBtActive = isBtActive,
                    activeOutputRoute = activeOutputRoute
                )
                if (btDelayOverrideMs > 0) {
                    TextButton(onClick = onBtAuto) {
                        Text("Auto", fontSize = 11.sp)
                    }
                }
            }
        }
        StudioSlider(
            value = AudioEngineService.sanitizeBtDelayOverrideMs(btDelayOverrideMs).toFloat(),
            onValueChange = { raw ->
                val snapped = (raw / 5f).roundToInt() * 5
                onBtOverrideChanged(AudioEngineService.sanitizeBtDelayOverrideMs(snapped))
            },
            onValueChangeFinished = onBtOverrideFinished,
            valueRange = 0f..AudioEngineService.BT_DELAY_OVERRIDE_MAX_MS.toFloat(),
            defaultValue = 0f
        )
        Text(
            text = if (isBtActive) {
                "Compensates physical Bluetooth codec latency (not Wi-Fi lag). Increase if audio lags behind video."
            } else {
                "Saved for Bluetooth · inactive while outputting to $activeOutputRoute."
            },
            style = MaterialTheme.typography.labelSmall,
            color = tokens.textMuted
        )
    }
}

@Composable
private fun BtCalibrationValueLabel(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    btDelayOverrideMs: Int,
    isBtActive: Boolean,
    activeOutputRoute: String
) {
    val tokens = LocalStudioTokens.current
    val activeBtMs = if (isBtActive && btDelayOverrideMs == 0) {
        val btMs by remember(telemetryFlow) {
            telemetryFlow.map { it.btMs }.distinctUntilChanged()
        }.collectAsState(initial = telemetryFlow.value.btMs)
        btMs.toInt().coerceIn(0, AudioEngineService.BT_DELAY_OVERRIDE_MAX_MS)
    } else {
        0
    }
    val label = when {
        !isBtActive && btDelayOverrideMs > 0 -> "Saved (${btDelayOverrideMs} ms · $activeOutputRoute)"
        !isBtActive -> "Inactive ($activeOutputRoute)"
        btDelayOverrideMs == 0 -> "Auto (${activeBtMs} ms)"
        else -> "${btDelayOverrideMs} ms"
    }
    Text(
        text = label,
        style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Bold,
        color = if (isBtActive) tokens.accent else tokens.textSecondary,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis
    )
}

@Composable
private fun TelemetryBreakdownCard(telemetryFlow: StateFlow<TelemetrySnapshot>) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()
    val lookaheadMs = t.codecLookaheadTenthsMs / 10.0
    val fillPct = if (t.targetFifoUs > 0L) {
        ((t.bufferedUs.toDouble() / t.targetFifoUs) * 100.0).coerceIn(0.0, 100.0)
    } else 0.0

    FlagshipSubCard(contentSpacing = 6.dp) {
        // Visual FIFO Fill Gauge
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = "FIFO Buffer Fill",
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.textSecondary
                )
                Text(
                    text = usToMsText(t.bufferedUs) + " / " + usToMsText(t.targetFifoUs) + " ms (" + fillPct.toInt() + "%)",
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        fontFeatureSettings = "tnum"
                    ),
                    color = if (fillPct > 90.0) tokens.warn else tokens.accent
                )
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(8.dp)
                    .clip(RoundedCornerShape(4.dp))
                    .background(tokens.phoneBg)
                    .border(1.dp, tokens.borderHair, RoundedCornerShape(4.dp))
            ) {
                val frac = (fillPct / 100.0).toFloat().coerceIn(0.02f, 1f)
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .fillMaxWidth(frac)
                        .clip(RoundedCornerShape(4.dp))
                        .background(if (fillPct > 90.0) tokens.warn else tokens.accent)
                )
            }
        }
        TelemetryRow(
            "Packetization + Jitter",
            "${usToMsText(t.packetizationUs)} + ${usToMsText(t.jitterUs)} ms"
        )
        TelemetryRow(
            "Adaptive Cushion / Target FIFO",
            "${usToMsText(t.adaptiveUs)} / ${usToMsText(t.targetFifoUs)} ms"
        )
        TelemetryRow(
            "Buffered Now",
            "${usToMsText(t.bufferedUs)} ms (${"%.0f".format(fillPct)}%)"
        )
        TelemetryRow(
            "DAC Queue + Lookahead",
            "${t.dacMs} + ${"%.1f".format(lookaheadMs)} ms"
        )
        TelemetryRow(
            "FEC Healed / WSOLA PLC",
            "${t.fecHealed} / ${t.wsolaPlc}",
            valueColor = tokens.accent
        )
        TelemetryRow(
            "ASRC Drift / Group Sync",
            "${if (t.clockDriftPpm >= 0) "+" else ""}${t.clockDriftPpm} ppm · +${usToMsText(t.groupSyncUs)} ms"
        )
        val prebufferLabel = if (t.prebufferReady != 0L) "READY" else "FILLING"
        val hostVolClamped = t.hostVolumePct.coerceIn(0L, 100L)
        TelemetryRow(
            "Prebuffer / Host Vol",
            "$prebufferLabel · Vol ${hostVolClamped}%",
            valueColor = if (t.prebufferReady != 0L) tokens.accent else tokens.warn
        )
    }
}

@Composable
private fun HardwareCountersRow(telemetryFlow: StateFlow<TelemetrySnapshot>) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        CompactKpiTile("RX Pkts", "${t.rxPackets}", Modifier.weight(1f))
        CompactKpiTile("Lossless", "${t.losslessFrames}", Modifier.weight(1f))
        CompactKpiTile(
            "Silence",
            "${t.hostSilenceSec} s",
            Modifier.weight(1f),
            valueColor = if (t.hostSilenceSec >= 3L) tokens.warn else null
        )
        CompactKpiTile(
            "Auth Err",
            "${t.authErrors}",
            Modifier.weight(1f),
            // Highlight raw diagnostic counter on first rejection (top-level alerts use AUTH_ERROR_WARNING_THRESHOLD).
            valueColor = if (t.authErrors > 0L) tokens.dangerText else null
        )
    }
}

@Composable
private fun TelemetryRow(
    label: String,
    value: String,
    valueColor: Color? = null
) {
    val tokens = LocalStudioTokens.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = tokens.textSecondary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier
                .weight(1f)
                .padding(end = 8.dp)
        )
        Text(
            text = value,
            style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.SemiBold,
            color = valueColor ?: tokens.textPrimary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
    }
}

@Composable
private fun CompactKpiTile(
    label: String,
    value: String,
    modifier: Modifier = Modifier,
    valueColor: Color? = null
) {
    val tokens = LocalStudioTokens.current
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(12.dp))
            .background(tokens.surface2)
            .border(1.dp, tokens.borderHair, RoundedCornerShape(12.dp))
            .padding(vertical = 8.dp, horizontal = 6.dp),
        contentAlignment = Alignment.Center
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            Text(
                text = label,
                fontSize = 10.sp,
                color = tokens.textMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
            Text(
                text = value,
                style = MaterialTheme.typography.labelMedium.copy(
                    fontSize = 12.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    fontFeatureSettings = "tnum"
                ),
                color = valueColor ?: tokens.textPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}
