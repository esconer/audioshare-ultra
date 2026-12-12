package com.audioshare.ultra.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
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
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.roundToInt

private data class EqPreset(
    val label: String,
    val preamp: Float,
    val bass: Float,
    val vocal: Float,
    val treble: Float
)

private val EQ_PRESETS = listOf(
    EqPreset("Flat Studio", preamp = 0f, bass = 0f, vocal = 0f, treble = 0f),
    EqPreset("Bass Boost", preamp = -1.5f, bass = 7.5f, vocal = -1.0f, treble = 1.5f),
    EqPreset("Vocal Clarity", preamp = 0.5f, bass = -2.5f, vocal = 5.5f, treble = 2.0f),
    EqPreset("FPS Steps", preamp = 1.0f, bass = -3.5f, vocal = 4.5f, treble = 6.0f)
)

private val EQ_NODE_X = floatArrayOf(0.18f, 0.58f, 0.86f) // 90Hz, 2.5kHz, 10kHz
private val EQ_NODE_LABELS = arrayOf("90Hz", "2.5kHz", "10kHz")
private val EQ_GRID_Y = floatArrayOf(0.10f, 0.50f, 0.90f)
private const val EQ_CURVE_STEPS = 64
private val EQ_BASS_W = FloatArray(EQ_CURVE_STEPS + 1) { i ->
    val t = i.toFloat() / EQ_CURVE_STEPS
    1f / (1f + exp(((t - 0.28f) * 14f).toDouble()).toFloat())
}
private val EQ_VOCAL_W = FloatArray(EQ_CURVE_STEPS + 1) { i ->
    val t = i.toFloat() / EQ_CURVE_STEPS
    val d = (t - 0.58f) / 0.15f
    exp((-d * d).toDouble()).toFloat()
}
private val EQ_TREBLE_W = FloatArray(EQ_CURVE_STEPS + 1) { i ->
    val t = i.toFloat() / EQ_CURVE_STEPS
    1f / (1f + exp((-(t - 0.76f) * 14f).toDouble()).toFloat())
}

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
    val density = LocalDensity.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var activeDragBand by remember { mutableIntStateOf(-1) }
    var canvasWidthPx by remember { mutableIntStateOf(0) }
    var canvasHeightPx by remember { mutableIntStateOf(0) }

    val latestOnBassChanged by rememberUpdatedState(onBassChanged)
    val latestOnVocalChanged by rememberUpdatedState(onVocalChanged)
    val latestOnTrebleChanged by rememberUpdatedState(onTrebleChanged)
    val latestOnBandFinished by rememberUpdatedState(onBandFinished)

    val strokePath = remember { Path() }
    val fillPath = remember { Path() }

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
            // Sheet Header
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Tune & Direct-Drag EQ",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Drag nodes directly on curve · ±12 dB",
                        style = MaterialTheme.typography.bodySmall,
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
                            color = tokens.textSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f)
                        )
                        Text(
                            text = "90Hz · 2.5kHz · 10kHz",
                            style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                            fontFamily = FontFamily.Monospace,
                            color = tokens.accent
                        )
                    }

                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(118.dp)
                    ) {
                        Canvas(
                            modifier = Modifier
                                .matchParentSize()
                                .onSizeChanged { sz ->
                                    canvasWidthPx = sz.width
                                    canvasHeightPx = sz.height
                                }
                                .clip(RoundedCornerShape(12.dp))
                                .background(tokens.phoneBg.copy(alpha = 0.72f))
                                .pointerInput(Unit) {
                                    awaitEachGesture {
                                        val down = awaitFirstDown(requireUnconsumed = false)
                                        down.consume()
                                        val w = size.width.toFloat().coerceAtLeast(1f)
                                        val h = size.height.toFloat().coerceAtLeast(1f)
                                        val normX = (down.position.x / w).coerceIn(0f, 1f)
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

                                        fun applyY(posY: Float) {
                                            val midY = h / 2f
                                            val span = h * 0.40f
                                            val rawDb = ((midY - posY) / span) * 12f
                                            val snapped = if (abs(rawDb) < 0.35f) 0f else rawDb.coerceIn(-12f, 12f)
                                            when (nearest) {
                                                0 -> latestOnBassChanged(snapped)
                                                1 -> latestOnVocalChanged(snapped)
                                                2 -> latestOnTrebleChanged(snapped)
                                            }
                                        }
                                        try {
                                            applyY(down.position.y)

                                            while (true) {
                                                val event = awaitPointerEvent()
                                                val change = event.changes.firstOrNull { it.id == down.id }
                                                    ?: event.changes.firstOrNull()
                                                    ?: break
                                                if (!change.pressed) {
                                                    change.consume()
                                                    break
                                                }
                                                change.consume()
                                                applyY(change.position.y)
                                            }
                                        } finally {
                                            activeDragBand = -1
                                            latestOnBandFinished()
                                        }
                                    }
                                }
                        ) {
                            val w = size.width
                            val h = size.height
                            val midY = h / 2f
                            val span = h * 0.40f

                            // Horizontal dB reference gridlines (+12, 0, -12)
                            for (frac in EQ_GRID_Y) {
                                drawLine(
                                    color = tokens.textPrimary.copy(alpha = if (frac == 0.50f) 0.16f else 0.06f),
                                    start = Offset(0f, h * frac),
                                    end = Offset(w, h * frac),
                                    strokeWidth = 1.dp.toPx()
                                )
                            }

                            // Vertical frequency gridlines (90Hz, 2.5kHz, 10kHz)
                            for (nxFrac in EQ_NODE_X) {
                                val gx = nxFrac * w
                                drawLine(
                                    color = tokens.textPrimary.copy(alpha = 0.06f),
                                    start = Offset(gx, 0f),
                                    end = Offset(gx, h),
                                    strokeWidth = 1.dp.toPx()
                                )
                            }

                            // Unified ±12 dB curve decoupled from preamp so finger tracks handle 1:1
                            strokePath.reset()
                            fillPath.reset()
                            for (i in 0..EQ_CURVE_STEPS) {
                                val t = i.toFloat() / EQ_CURVE_STEPS
                                val x = t * w
                                val bandDb = (bassDb * EQ_BASS_W[i] + vocalDb * EQ_VOCAL_W[i] + trebleDb * EQ_TREBLE_W[i])
                                    .coerceIn(-12f, 12f)
                                val y = midY - (bandDb / 12f) * span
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
                                color = tokens.accent.copy(alpha = 0.16f)
                            )
                            drawPath(
                                path = strokePath,
                                color = tokens.accent,
                                style = Stroke(width = 2.5.dp.toPx(), cap = StrokeCap.Round)
                            )

                            for (i in EQ_NODE_X.indices) {
                                val bandVal = when (i) {
                                    0 -> bassDb
                                    1 -> vocalDb
                                    else -> trebleDb
                                }
                                val nx = EQ_NODE_X[i] * w
                                val ny = midY - (bandVal.coerceIn(-12f, 12f) / 12f) * span
                                val dragging = activeDragBand == i
                                val r = if (dragging) 8.dp.toPx() else 6.dp.toPx()

                                // Vertical stem from 0 dB centerline to handle
                                drawLine(
                                    color = tokens.accent.copy(alpha = if (dragging) 0.70f else 0.35f),
                                    start = Offset(nx, midY),
                                    end = Offset(nx, ny),
                                    strokeWidth = 1.5.dp.toPx()
                                )
                                drawCircle(
                                    color = tokens.accentGlow,
                                    radius = r + 4.dp.toPx(),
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
                                    style = Stroke(width = 2.dp.toPx())
                                )
                            }
                        }

                        // Floating dB readout pill above the actively dragged node
                        if (activeDragBand in 0..2 && canvasWidthPx > 0 && canvasHeightPx > 0) {
                            val bandDb = when (activeDragBand) {
                                0 -> bassDb
                                1 -> vocalDb
                                else -> trebleDb
                            }
                            val pillW = with(density) { 86.dp.toPx() }
                            val pillH = with(density) { 26.dp.toPx() }
                            val nodeX = EQ_NODE_X[activeDragBand] * canvasWidthPx
                            val midY = canvasHeightPx / 2f
                            val span = canvasHeightPx * 0.40f
                            val nodeY = midY - (bandDb.coerceIn(-12f, 12f) / 12f) * span
                            val offsetX = (nodeX - pillW / 2f).coerceIn(4f, (canvasWidthPx - pillW - 4f).coerceAtLeast(4f))
                            val preferredY = nodeY - pillH - with(density) { 14.dp.toPx() }
                            val offsetY = if (preferredY >= 4f) preferredY else (nodeY + with(density) { 14.dp.toPx() }).coerceAtMost((canvasHeightPx - pillH - 4f).coerceAtLeast(4f))

                            Surface(
                                shape = RoundedCornerShape(999.dp),
                                color = tokens.surface3,
                                border = BorderStroke(1.dp, tokens.accent),
                                modifier = Modifier.offset { IntOffset(offsetX.roundToInt(), offsetY.roundToInt()) }
                            ) {
                                Text(
                                    text = "${EQ_NODE_LABELS[activeDragBand]} %+.1f dB".format(bandDb),
                                    style = MaterialTheme.typography.labelSmall.copy(
                                        fontSize = 10.sp,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.Bold,
                                        fontFeatureSettings = "tnum"
                                    ),
                                    color = tokens.accent,
                                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                )
                            }
                        }
                    }
                }

                // Sound Profile Presets + Reset All (48dp touch target)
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
                    Box(
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .clip(RoundedCornerShape(10.dp))
                            .clickable {
                                haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                onResetAll()
                            }
                            .padding(horizontal = 10.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = "Reset All",
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent
                        )
                    }
                }

                // 2x2 Preset Grid so labels like "Vocal Clarity" never truncate on 360dp / 1.3x
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    EQ_PRESETS.chunked(2).forEach { rowPresets ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            rowPresets.forEach { preset ->
                                val selected = abs(preampGainDb - preset.preamp) < 0.05f &&
                                    abs(bassDb - preset.bass) < 0.05f &&
                                    abs(vocalDb - preset.vocal) < 0.05f &&
                                    abs(trebleDb - preset.treble) < 0.05f
                                Surface(
                                    modifier = Modifier
                                        .weight(1f)
                                        .heightIn(min = 48.dp)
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
                                        modifier = Modifier.padding(vertical = 10.dp, horizontal = 8.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = preset.label,
                                            fontSize = 12.sp,
                                            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
                                            color = if (selected) tokens.accent else tokens.textSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                // All 4 Precision Bipolar Sliders grouped into 1 unified FlagshipSubCard with hairline dividers
                FlagshipSubCard(contentPadding = 12.dp, contentSpacing = 4.dp) {
                    EqBandSliderRow(
                        label = "Studio Pre-Amp (True-Peak Limited)",
                        valueDb = preampGainDb,
                        range = -12f..24f,
                        onValueChange = onPreampChanged,
                        onValueChangeFinished = onPreampFinished
                    )
                    HorizontalDivider(color = tokens.borderHair)
                    EqBandSliderRow(
                        label = "Sub-Bass · 90 Hz",
                        valueDb = bassDb,
                        range = -12f..12f,
                        onValueChange = onBassChanged,
                        onValueChangeFinished = onBandFinished
                    )
                    HorizontalDivider(color = tokens.borderHair)
                    EqBandSliderRow(
                        label = "Vocal Presence · 2.5 kHz",
                        valueDb = vocalDb,
                        range = -12f..12f,
                        onValueChange = onVocalChanged,
                        onValueChangeFinished = onBandFinished
                    )
                    HorizontalDivider(color = tokens.borderHair)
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
    Column(verticalArrangement = Arrangement.spacedBy(0.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = label,
                style = MaterialTheme.typography.labelMedium,
                color = tokens.textPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 8.dp)
            )
            Box(
                modifier = Modifier
                    .heightIn(min = 36.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable {
                        onValueChange(0f)
                        onValueChangeFinished()
                    }
                    .padding(horizontal = 6.dp),
                contentAlignment = Alignment.Center
            ) {
                Text(
                    text = "%+.1f dB".format(valueDb),
                    style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    color = if (abs(valueDb) >= 0.05f) tokens.accent else tokens.textSecondary
                )
            }
        }
        StudioSlider(
            value = valueDb,
            onValueChange = onValueChange,
            onValueChangeFinished = onValueChangeFinished,
            valueRange = range,
            centerZero = true,
            defaultValue = 0f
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
                .padding(horizontal = 10.dp, vertical = 4.dp),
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
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 4.dp)
            )
            StudioToggleSwitch(
                checked = checked,
                onCheckedChange = onCheckedChange
            )
        }
    }
}
