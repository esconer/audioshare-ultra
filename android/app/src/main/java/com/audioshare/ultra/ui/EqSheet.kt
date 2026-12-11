package com.audioshare.ultra.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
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
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs
import kotlin.math.exp

private data class EqPreset(
    val label: String,
    val preamp: Float,
    val bass: Float,
    val vocal: Float,
    val treble: Float
)

// Exact preset values from flagship prototype EQ_PRESETS:
// flat: [0, 0, 0, 0], bass: [-1.5, 7.5, -1.0, 1.5],
// vocal: [0.5, -2.5, 5.5, 2.0], fps: [1.0, -3.5, 4.5, 6.0]
private val EQ_PRESETS = listOf(
    EqPreset("Flat Studio", preamp = 0f, bass = 0f, vocal = 0f, treble = 0f),
    EqPreset("Bass Boost", preamp = -1.5f, bass = 7.5f, vocal = -1.0f, treble = 1.5f),
    EqPreset("Vocal Clarity", preamp = 0.5f, bass = -2.5f, vocal = 5.5f, treble = 2.0f),
    EqPreset("FPS Steps", preamp = 1.0f, bass = -3.5f, vocal = 4.5f, treble = 6.0f)
)

private val EQ_NODE_X = floatArrayOf(0.18f, 0.62f, 0.88f) // 90Hz, 2.5kHz, 10kHz

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EqSheet(
    preampGainDb: Float,
    bassDb: Float,
    vocalDb: Float,
    trebleDb: Float,
    nightMode: Boolean,
    crossfeed: Boolean,
    gamingLock: Boolean,
    dolbyEffects: Boolean,
    onPreampChanged: (Float) -> Unit,
    onPreampFinished: () -> Unit,
    onBassChanged: (Float) -> Unit,
    onVocalChanged: (Float) -> Unit,
    onTrebleChanged: (Float) -> Unit,
    onBandFinished: () -> Unit,
    onApplyPreset: (preamp: Float, bass: Float, vocal: Float, treble: Float) -> Unit,
    onResetAll: () -> Unit,
    onNightModeChanged: (Boolean) -> Unit,
    onCrossfeedChanged: (Boolean) -> Unit,
    onGamingLockChanged: (Boolean) -> Unit,
    onDolbyEffectsChanged: (Boolean) -> Unit,
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var activeDragBand by remember { mutableIntStateOf(-1) }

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
            // Sheet Header
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Tune & Direct-Drag EQ",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Drag nodes directly on curve · ±12 dB",
                        style = MaterialTheme.typography.bodySmall,
                        color = tokens.textSecondary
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
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                // Interactive Direct-Drag 3-Band EQ Canvas
                FlagshipSubCard(contentPadding = 10.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Interactive Curve (Drag Nodes)",
                            style = MaterialTheme.typography.labelSmall,
                            color = tokens.textSecondary
                        )
                        Text(
                            text = "90Hz · 2.5kHz · 10kHz",
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = tokens.accent
                        )
                    }

                    Canvas(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(104.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(tokens.phoneBg.copy(alpha = 0.72f))
                            .pointerInput(Unit) {
                                detectDragGestures(
                                    onDragStart = { start ->
                                        val normX = (start.x / size.width.toFloat()).coerceIn(0f, 1f)
                                        var nearest = 0
                                        var bestDist = Float.MAX_VALUE
                                        for (i in EQ_NODE_X.indices) {
                                            val d = abs(normX - EQ_NODE_X[i])
                                            if (d < bestDist) {
                                                bestDist = d
                                                nearest = i
                                            }
                                        }
                                        activeDragBand = nearest
                                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    },
                                    onDragEnd = {
                                        activeDragBand = -1
                                        onBandFinished()
                                    },
                                    onDragCancel = {
                                        activeDragBand = -1
                                        onBandFinished()
                                    },
                                    onDrag = { change, _ ->
                                        change.consume()
                                        val band = activeDragBand
                                        if (band in 0..2) {
                                            val midY = size.height / 2f
                                            val span = size.height * 0.42f
                                            val rawDb = ((midY - change.position.y) / span) * 12f
                                            val clamped = rawDb.coerceIn(-12f, 12f)
                                            when (band) {
                                                0 -> onBassChanged(clamped)
                                                1 -> onVocalChanged(clamped)
                                                2 -> onTrebleChanged(clamped)
                                            }
                                        }
                                    }
                                )
                            }
                    ) {
                        val w = size.width
                        val h = size.height
                        val midY = h / 2f

                        listOf(0.2f, 0.5f, 0.8f).forEach { frac ->
                            drawLine(
                                color = Color.White.copy(alpha = if (frac == 0.5f) 0.14f else 0.06f),
                                start = Offset(0f, h * frac),
                                end = Offset(w, h * frac),
                                strokeWidth = 1.dp.toPx()
                            )
                        }

                        fun evalDb(t: Float): Float {
                            val bassW = 1f / (1f + exp(((t - 0.24f) * 14f).toDouble()).toFloat())
                            val vocalD = (t - 0.62f) / 0.16f
                            val vocalW = exp((-vocalD * vocalD).toDouble()).toFloat()
                            val trebleW = 1f / (1f + exp((-(t - 0.78f) * 14f).toDouble()).toFloat())
                            return (preampGainDb * 0.55f + bassDb * bassW + vocalDb * vocalW + trebleDb * trebleW)
                                .coerceIn(-14f, 14f)
                        }

                        val steps = 64
                        val strokePath = Path()
                        val fillPath = Path()
                        for (i in 0..steps) {
                            val t = i.toFloat() / steps
                            val x = t * w
                            val y = midY - (evalDb(t) / 15f) * (h * 0.42f)
                            if (i == 0) {
                                strokePath.moveTo(x, y)
                                fillPath.moveTo(x, midY)
                                fillPath.lineTo(x, y)
                            } else {
                                strokePath.lineTo(x, y)
                                fillPath.lineTo(x, y)
                            }
                        }
                        fillPath.lineTo(w, midY)
                        fillPath.close()

                        drawPath(
                            path = fillPath,
                            brush = Brush.verticalGradient(
                                listOf(tokens.accent.copy(alpha = 0.28f), Color.Transparent)
                            )
                        )
                        drawPath(
                            path = strokePath,
                            color = tokens.accent,
                            style = Stroke(width = 2.5.dp.toPx(), cap = StrokeCap.Round)
                        )

                        // Draw the 3 draggable band handles directly on the composite curve
                        for (i in EQ_NODE_X.indices) {
                            val nx = EQ_NODE_X[i] * w
                            val ny = midY - (evalDb(EQ_NODE_X[i]) / 15f) * (h * 0.42f)
                            val dragging = activeDragBand == i
                            val r = if (dragging) 9.dp.toPx() else 7.dp.toPx()
                            drawCircle(
                                color = tokens.accentGlow,
                                radius = r + 5.dp.toPx(),
                                center = Offset(nx, ny)
                            )
                            drawCircle(
                                color = Color.White,
                                radius = r,
                                center = Offset(nx, ny)
                            )
                            drawCircle(
                                color = tokens.accent,
                                radius = r,
                                center = Offset(nx, ny),
                                style = Stroke(width = 2.5.dp.toPx())
                            )
                        }
                    }
                }

                // Sound Profile Presets + Reset All
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Sound Profile",
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textSecondary
                    )
                    Text(
                        text = "Reset All",
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.accent,
                        modifier = Modifier.clickable {
                            haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                            onResetAll()
                        }
                    )
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    EQ_PRESETS.forEach { preset ->
                        val selected = abs(preampGainDb - preset.preamp) < 0.05f &&
                            abs(bassDb - preset.bass) < 0.05f &&
                            abs(vocalDb - preset.vocal) < 0.05f &&
                            abs(trebleDb - preset.treble) < 0.05f
                        Surface(
                            modifier = Modifier
                                .weight(1f)
                                .clickable {
                                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    onApplyPreset(preset.preamp, preset.bass, preset.vocal, preset.treble)
                                },
                            shape = RoundedCornerShape(12.dp),
                            color = if (selected) tokens.accentSoft else tokens.surface2,
                            border = BorderStroke(
                                1.dp,
                                if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                            )
                        ) {
                            Box(
                                modifier = Modifier.padding(vertical = 8.dp, horizontal = 4.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = preset.label,
                                    fontSize = 10.sp,
                                    fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
                                    color = if (selected) tokens.accent else tokens.textSecondary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }
                    }
                }

                // Precision Sliders — each in its own FlagshipSubCard matching prototype
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 2.dp) {
                    EqBandSliderRow(
                        label = "Studio Pre-Amp (True-Peak Limited)",
                        valueDb = preampGainDb,
                        range = -12f..24f,
                        onValueChange = onPreampChanged,
                        onValueChangeFinished = onPreampFinished
                    )
                }
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 2.dp) {
                    EqBandSliderRow(
                        label = "Sub-Bass · 90 Hz",
                        valueDb = bassDb,
                        range = -12f..12f,
                        onValueChange = onBassChanged,
                        onValueChangeFinished = onBandFinished
                    )
                }
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 2.dp) {
                    EqBandSliderRow(
                        label = "Vocal Presence · 2.5 kHz",
                        valueDb = vocalDb,
                        range = -12f..12f,
                        onValueChange = onVocalChanged,
                        onValueChangeFinished = onBandFinished
                    )
                }
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 2.dp) {
                    EqBandSliderRow(
                        label = "Treble Air · 10 kHz",
                        valueDb = trebleDb,
                        range = -12f..12f,
                        onValueChange = onTrebleChanged,
                        onValueChangeFinished = onBandFinished
                    )
                }

                // 2x2 DSP Switch Grid (4 real backed DSP controls)
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    CompactDspToggleCard(
                        label = "Night Mode DRC",
                        checked = nightMode,
                        onCheckedChange = onNightModeChanged,
                        modifier = Modifier.weight(1f)
                    )
                    CompactDspToggleCard(
                        label = "3D Crossfeed",
                        checked = crossfeed,
                        onCheckedChange = onCrossfeedChanged,
                        modifier = Modifier.weight(1f)
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    CompactDspToggleCard(
                        label = "5 ms Game Lock",
                        checked = gamingLock,
                        onCheckedChange = onGamingLockChanged,
                        modifier = Modifier.weight(1f)
                    )
                    CompactDspToggleCard(
                        label = "Dolby / Shared",
                        checked = dolbyEffects,
                        onCheckedChange = onDolbyEffectsChanged,
                        modifier = Modifier.weight(1f)
                    )
                }
            }
        }
    }
}

@Composable
private fun EqBandSliderRow(
    label: String,
    valueDb: Float,
    range: ClosedFloatingPointRange<Float>,
    onValueChange: (Float) -> Unit,
    onValueChangeFinished: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    Column {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelMedium,
                color = tokens.textPrimary
            )
            Text(
                text = "%+.1f dB".format(valueDb),
                style = MaterialTheme.typography.labelMedium,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                color = if (abs(valueDb) >= 0.05f) tokens.accent else tokens.textSecondary,
                modifier = Modifier.clickable {
                    onValueChange(0f)
                    onValueChangeFinished()
                }
            )
        }
        Slider(
            value = valueDb,
            onValueChange = onValueChange,
            onValueChangeFinished = onValueChangeFinished,
            valueRange = range,
            colors = SliderDefaults.colors(
                thumbColor = tokens.textPrimary,
                activeTrackColor = tokens.accent,
                inactiveTrackColor = tokens.surface3
            )
        )
    }
}

@Composable
private fun CompactDspToggleCard(
    label: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(tokens.innerRadius),
        color = tokens.surface2,
        border = BorderStroke(
            1.dp,
            if (checked) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
        )
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f)
            )
            Switch(
                checked = checked,
                onCheckedChange = onCheckedChange,
                colors = SwitchDefaults.colors(
                    checkedThumbColor = tokens.onAccent,
                    checkedTrackColor = tokens.accent
                )
            )
        }
    }
}
