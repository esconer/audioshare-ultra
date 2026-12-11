package com.audioshare.ultra.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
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
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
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
import kotlin.math.roundToInt

private fun usToMsText(us: Long): String = "%.1f".format(us / 1000.0)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TelemetrySheet(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    latencyHistoryFlow: StateFlow<List<Float>>,
    btDelayOverrideMs: Int,
    onBtOverrideChanged: (Int) -> Unit,
    onBtOverrideFinished: () -> Unit,
    onBtAuto: () -> Unit,
    onExportTraceCsv: () -> Unit,
    onCopyDiagnostics: () -> Unit,
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()
    val history by latencyHistoryFlow.collectAsState()
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    val estMs = t.estimatedLatencyTenthsMs / 10.0
    val lookaheadMs = t.codecLookaheadTenthsMs / 10.0
    val p95Ms = if (history.isNotEmpty()) {
        val sorted = history.sorted()
        sorted[((sorted.size - 1) * 95) / 100]
    } else {
        estMs.toFloat()
    }
    val activeBtMs = t.btMs.toInt().coerceIn(0, AudioEngineService.BT_DELAY_OVERRIDE_MAX_MS)
    val fillPct = if (t.targetFifoUs > 0L) {
        ((t.bufferedUs.toDouble() / t.targetFifoUs) * 100.0).coerceIn(0.0, 100.0)
    } else 0.0

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = tokens.surface1,
        dragHandle = {
            Box(
                modifier = Modifier
                    .padding(top = 12.dp, bottom = 8.dp)
                    .width(40.dp)
                    .height(4.dp)
                    .clip(CircleShape)
                    .background(tokens.borderStrong)
            )
        }
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState())
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Telemetry & Lip-Sync",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "wire v3 (0xA5) · ASULCTR3 48B HMAC",
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                        color = tokens.accent
                    )
                }
                Box(
                    modifier = Modifier
                        .size(34.dp)
                        .clip(CircleShape)
                        .background(tokens.surface2)
                        .border(1.dp, tokens.borderHair, CircleShape)
                        .clickable { onDismiss() },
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

            HorizontalDivider(color = tokens.borderHair, modifier = Modifier.padding(top = 8.dp))

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                // Live Latency & OWD Sparkline
                FlagshipSubCard {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Live Latency & OWD Jitter",
                            style = MaterialTheme.typography.labelMedium,
                            color = tokens.textSecondary
                        )
                        Text(
                            text = "p95: ${"%.1f".format(p95Ms)} ms",
                            style = MaterialTheme.typography.labelMedium,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent
                        )
                    }
                    Canvas(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(74.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .background(tokens.phoneBg.copy(alpha = 0.7f))
                    ) {
                        val pts = if (history.size >= 2) history else listOf(estMs.toFloat(), estMs.toFloat())
                        val minVal = (pts.minOrNull() ?: 0f).coerceAtMost(10f)
                        val maxVal = ((pts.maxOrNull() ?: 30f) + 5f).coerceAtLeast(minVal + 10f)
                        val span = (maxVal - minVal).coerceAtLeast(1f)

                        // Horizontal reference grid lines
                        listOf(0.25f, 0.5f, 0.75f).forEach { frac ->
                            drawLine(
                                color = Color.White.copy(alpha = 0.06f),
                                start = Offset(0f, size.height * frac),
                                end = Offset(size.width, size.height * frac),
                                strokeWidth = 1.dp.toPx()
                            )
                        }

                        val linePath = Path()
                        val fillPath = Path()
                        val stepX = size.width / (pts.size - 1).coerceAtLeast(1)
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
                        }
                        fillPath.lineTo(size.width, size.height)
                        fillPath.close()

                        drawPath(
                            path = fillPath,
                            brush = Brush.verticalGradient(
                                listOf(tokens.accent.copy(alpha = 0.30f), Color.Transparent)
                            )
                        )
                        drawPath(
                            path = linePath,
                            color = tokens.accent,
                            style = Stroke(width = 2.dp.toPx(), cap = StrokeCap.Round)
                        )
                    }
                }

                // BT A2DP Lip-Sync Calibration Slider
                FlagshipSubCard(contentSpacing = 4.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "BT A2DP Lip-Sync Calibration",
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary
                        )
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Text(
                                text = if (btDelayOverrideMs == 0) {
                                    "Auto (${activeBtMs} ms)"
                                } else {
                                    "${btDelayOverrideMs} ms"
                                },
                                style = MaterialTheme.typography.labelMedium,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold,
                                color = tokens.accent
                            )
                            if (btDelayOverrideMs > 0) {
                                TextButton(onClick = onBtAuto) {
                                    Text("Auto", fontSize = 11.sp)
                                }
                            }
                        }
                    }
                    Slider(
                        value = AudioEngineService.sanitizeBtDelayOverrideMs(btDelayOverrideMs).toFloat(),
                        onValueChange = { raw ->
                            val snapped = (raw / 5f).roundToInt() * 5
                            onBtOverrideChanged(AudioEngineService.sanitizeBtDelayOverrideMs(snapped))
                        },
                        onValueChangeFinished = onBtOverrideFinished,
                        valueRange = 0f..AudioEngineService.BT_DELAY_OVERRIDE_MAX_MS.toFloat(),
                        colors = SliderDefaults.colors(
                            thumbColor = tokens.textPrimary,
                            activeTrackColor = tokens.accent,
                            inactiveTrackColor = tokens.surface3
                        )
                    )
                }

                // Stage-by-stage breakdown
                FlagshipSubCard(contentSpacing = 6.dp) {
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
                }

                // 4-Tile Hardware Counter Row
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    CompactKpiTile("RX Pkts", "${t.rxPackets}", Modifier.weight(1f))
                    CompactKpiTile("Lossless", "${t.losslessFrames}", Modifier.weight(1f))
                    CompactKpiTile("Silence", "${t.hostSilenceSec} s", Modifier.weight(1f))
                    CompactKpiTile("Auth Err", "${t.authErrors}", Modifier.weight(1f))
                }

                // Export Trace (.csv) + Copy / Share Diag
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Button(
                        onClick = onExportTraceCsv,
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp),
                        shape = RoundedCornerShape(14.dp),
                        colors = ButtonDefaults.buttonColors(
                            containerColor = tokens.accent,
                            contentColor = tokens.onAccent
                        )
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
                    OutlinedButton(
                        onClick = onCopyDiagnostics,
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp),
                        shape = RoundedCornerShape(14.dp)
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
            color = tokens.textSecondary
        )
        Text(
            text = value,
            style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.SemiBold,
            color = valueColor ?: tokens.textPrimary
        )
    }
}

@Composable
private fun CompactKpiTile(label: String, value: String, modifier: Modifier = Modifier) {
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
                maxLines = 1
            )
            Text(
                text = value,
                fontSize = 12.sp,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                color = tokens.textPrimary,
                maxLines = 1
            )
        }
    }
}
