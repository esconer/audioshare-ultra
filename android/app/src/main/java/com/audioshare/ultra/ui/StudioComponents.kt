package com.audioshare.ultra.ui

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ChevronRight
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.ln

@Composable
fun SectionEyebrow(text: String, modifier: Modifier = Modifier) {
    val tokens = LocalStudioTokens.current
    Text(
        text = text.uppercase(),
        style = MaterialTheme.typography.labelSmall.copy(
            letterSpacing = 1.4.sp,
            fontWeight = FontWeight.SemiBold
        ),
        color = tokens.textMuted,
        modifier = modifier.padding(start = 4.dp, top = 4.dp)
    )
}

@Composable
fun StudioCard(
    modifier: Modifier = Modifier,
    borderColor: Color? = null,
    content: @Composable ColumnScope.() -> Unit
) {
    FlagshipCard(
        modifier = modifier,
        borderColor = borderColor,
        contentPadding = 16.dp,
        contentSpacing = 12.dp,
        content = content
    )
}

/**
 * Atmospheric Hero Audio Stage with a subtle audio-reactive radial glow
 * backed by [LocalStudioTokens].
 */
@Composable
fun HeroAudioStage(
    glowColor: Color,
    energyFraction: Float,
    modifier: Modifier = Modifier,
    content: @Composable ColumnScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    val smoothEnergyState = animateFloatAsState(
        targetValue = energyFraction.coerceIn(0f, 1f),
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "heroGlow"
    )
    val shape = RoundedCornerShape(tokens.cardRadius)
    Box(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(
                Brush.verticalGradient(listOf(tokens.surface2, tokens.surface1))
            )
            .drawBehind {
                val energy = smoothEnergyState.value
                drawRect(
                    brush = Brush.radialGradient(
                        colors = listOf(
                            glowColor.copy(alpha = 0.16f + 0.18f * energy),
                            glowColor.copy(alpha = 0.04f),
                            Color.Transparent
                        ),
                        center = Offset(size.width * 0.22f, size.height * 0.18f),
                        radius = (size.width * 0.85f).coerceAtLeast(1f)
                    )
                )
            }
            .border(
                1.dp,
                Brush.verticalGradient(
                    listOf(glowColor.copy(alpha = 0.40f), tokens.borderHair)
                ),
                shape
            )
    ) {
        Column(
            modifier = Modifier.padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
            content = content
        )
    }
}

/** Precision studio LED bar visualizer with calibrated headroom zones and scale. */
@Composable
fun FluidAudioVisualizer(vuPct: Int, isLive: Boolean, modifier: Modifier = Modifier) {
    val tokens = LocalStudioTokens.current
    val smoothLevelState = animateFloatAsState(
        targetValue = if (isLive) (vuPct / 100f).coerceIn(0.02f, 1f) else 0.0f,
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMedium),
        label = "vuSmooth"
    )
    Column(modifier = modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(tokens.phoneBg.copy(alpha = 0.72f))
                .border(1.dp, tokens.borderHair, RoundedCornerShape(10.dp))
                .padding(horizontal = 8.dp, vertical = 7.dp)
        ) {
            Canvas(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(18.dp)
            ) {
                val segments = 32
                val gap = 3.dp.toPx()
                val segW = ((size.width - gap * (segments - 1)) / segments).coerceAtLeast(2f)
                val level = smoothLevelState.value
                val active = (level * segments).toInt().coerceIn(0, segments)
                val segH = size.height
                for (i in 0 until segments) {
                    val lit = isLive && i < active
                    val frac = i.toFloat() / (segments - 1).coerceAtLeast(1)
                    val color = when {
                        !lit -> tokens.surface3
                        frac >= 0.88f -> tokens.danger
                        frac >= 0.70f -> tokens.warn
                        else -> tokens.accent
                    }
                    drawRoundRect(
                        color = color,
                        topLeft = Offset(i * (segW + gap), 0f),
                        size = Size(segW, segH),
                        cornerRadius = CornerRadius(segW / 2f, segW / 2f)
                    )
                }
            }
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 4.dp),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            listOf("-48", "-24", "-12", "-6", "0 dB").forEach { tick ->
                Text(
                    text = tick,
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontSize = 10.sp,
                        fontFeatureSettings = "tnum"
                    ),
                    fontFamily = FontFamily.Monospace,
                    color = tokens.textMuted
                )
            }
        }
    }
}

/** Live log-frequency 3-band parametric EQ response preview (90 Hz / 2.5 kHz / 10 kHz). */
@Composable
fun ParametricEqCurveCanvas(
    bassDb: Float,
    vocalDb: Float,
    trebleDb: Float,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val shape = RoundedCornerShape(12.dp)
    val strokePath = remember { Path() }
    val fillPath = remember { Path() }
    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(74.dp)
            .clip(shape)
            .background(tokens.phoneBg.copy(alpha = 0.72f))
            .border(1.dp, tokens.borderHair, shape)
            .padding(horizontal = 8.dp, vertical = 6.dp)
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val midY = size.height / 2f
            val gridColor = tokens.borderHair
            drawLine(gridColor, Offset(0f, midY), Offset(size.width, midY), strokeWidth = 1.dp.toPx())
            drawLine(
                gridColor.copy(alpha = 0.55f),
                Offset(0f, size.height * 0.25f),
                Offset(size.width, size.height * 0.25f),
                strokeWidth = 0.75.dp.toPx()
            )
            drawLine(
                gridColor.copy(alpha = 0.55f),
                Offset(0f, size.height * 0.75f),
                Offset(size.width, size.height * 0.75f),
                strokeWidth = 0.75.dp.toPx()
            )

            val logMin = ln(20f)
            val logMax = ln(20000f)
            val log90 = ln(90f)
            val log2500 = ln(2500f)
            val log10k = ln(10000f)

            fun gainAtLogFreq(lf: Float): Float {
                val d1 = (lf - log90) / 0.85f
                val d2 = (lf - log2500) / 0.75f
                val d3 = (lf - log10k) / 0.85f
                return (bassDb * exp(-d1 * d1) + vocalDb * exp(-d2 * d2) + trebleDb * exp(-d3 * d3))
                    .coerceIn(-12f, 12f)
            }

            val steps = 64
            strokePath.reset()
            fillPath.reset()
            for (i in 0..steps) {
                val frac = i.toFloat() / steps
                val x = frac * size.width
                val lf = logMin + frac * (logMax - logMin)
                val db = gainAtLogFreq(lf)
                val y = midY - (db / 12f) * (size.height * 0.42f)
                if (i == 0) {
                    strokePath.moveTo(x, y)
                    fillPath.moveTo(x, midY)
                    fillPath.lineTo(x, y)
                } else {
                    strokePath.lineTo(x, y)
                    fillPath.lineTo(x, y)
                }
            }
            fillPath.lineTo(size.width, midY)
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
                style = Stroke(width = 2.dp.toPx(), cap = StrokeCap.Round)
            )
        }
    }
}

@Composable
fun PulsingStatusDot(active: Boolean, color: Color) {
    val alphaState = if (active) {
        val transition = rememberInfiniteTransition(label = "liveDot")
        transition.animateFloat(
            initialValue = 1.0f,
            targetValue = 0.45f,
            animationSpec = infiniteRepeatable(tween(900), RepeatMode.Reverse),
            label = "dotAlpha"
        )
    } else null
    Canvas(modifier = Modifier.size(12.dp)) {
        val alpha = alphaState?.value ?: 1.0f
        drawCircle(
            brush = Brush.radialGradient(
                colors = listOf(
                    color.copy(alpha = 0.55f * alpha),
                    Color.Transparent
                ),
                center = center,
                radius = size.minDimension / 2f
            ),
            radius = size.minDimension / 2f
        )
        drawCircle(
            color = color.copy(alpha = alpha),
            radius = 3.75.dp.toPx()
        )
    }
}

@Composable
fun StatusBadge(
    text: String,
    icon: ImageVector? = null,
    containerColor: Color? = null,
    contentColor: Color? = null,
    onClick: (() -> Unit)? = null
) {
    val tokens = LocalStudioTokens.current
    Surface(
        shape = RoundedCornerShape(8.dp),
        color = containerColor ?: tokens.surface2,
        contentColor = contentColor ?: tokens.textPrimary,
        border = BorderStroke(1.dp, tokens.borderHair),
        modifier = if (onClick != null) Modifier.clickable { onClick() } else Modifier
    ) {
        Row(
            modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            if (icon != null) {
                Icon(icon, contentDescription = null, modifier = Modifier.size(13.dp))
            }
            Text(
                text = text,
                style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold
            )
        }
    }
}

@Composable
fun MetricTile(label: String, value: String, modifier: Modifier = Modifier) {
    val tokens = LocalStudioTokens.current
    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(10.dp),
        color = tokens.surface2,
        border = BorderStroke(1.dp, tokens.borderHair)
    ) {
        Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp)) {
            Text(label, style = MaterialTheme.typography.labelSmall, color = tokens.textMuted)
            Text(
                value,
                style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum"),
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textPrimary
            )
        }
    }
}

@Composable
fun ModePresetCard(
    title: String,
    subtitle: String,
    badge: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    Surface(
        modifier = modifier.clickable {
            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            onClick()
        },
        shape = RoundedCornerShape(14.dp),
        color = if (selected) tokens.accentSoft else tokens.surface2,
        border = BorderStroke(
            if (selected) 1.5.dp else 1.dp,
            if (selected) tokens.accent else tokens.borderHair
        )
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    title,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Bold,
                    color = if (selected) tokens.textPrimary else tokens.textSecondary
                )
                StatusBadge(
                    text = badge,
                    containerColor = if (selected) tokens.accent else tokens.surface3,
                    contentColor = if (selected) tokens.onAccent else tokens.textMuted
                )
            }
            Text(subtitle, style = MaterialTheme.typography.labelSmall, color = tokens.textMuted)
        }
    }
}

@Composable
fun SettingSwitchRow(
    title: String,
    subtitle: String,
    checked: Boolean,
    enabled: Boolean = true,
    badgeText: String? = null,
    onCheckedChange: (Boolean) -> Unit
) {
    val tokens = LocalStudioTokens.current
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = tokens.surface2,
        border = BorderStroke(1.dp, if (checked) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair),
        modifier = Modifier.fillMaxWidth()
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 10.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp)
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text(
                        title,
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary
                    )
                    if (badgeText != null) {
                        StatusBadge(
                            badgeText,
                            containerColor = tokens.accentSoft,
                            contentColor = tokens.accent
                        )
                    }
                }
                Text(subtitle, style = MaterialTheme.typography.bodySmall, color = tokens.textMuted)
            }
            StudioToggleSwitch(
                checked = checked,
                enabled = enabled,
                onCheckedChange = onCheckedChange
            )
        }
    }
}

@Composable
fun ProDrawerHeader(
    title: String,
    badge: String,
    expanded: Boolean,
    onToggle: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = if (expanded) tokens.accentSoft else tokens.surface1,
        border = BorderStroke(1.dp, if (expanded) tokens.accent else tokens.borderHair),
        modifier = Modifier
            .fillMaxWidth()
            .clickable { onToggle() }
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Row(
                modifier = Modifier.weight(1f),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Icon(
                    imageVector = if (expanded) Icons.Rounded.ExpandMore else Icons.Rounded.ChevronRight,
                    contentDescription = null,
                    tint = tokens.accent,
                    modifier = Modifier.size(20.dp)
                )
                Text(
                    title,
                    style = MaterialTheme.typography.titleSmall,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary
                )
            }
            StatusBadge(badge, containerColor = tokens.surface3, contentColor = tokens.accent)
        }
    }
}

@Composable
fun StudioFaderRow(
    title: String,
    freqLabel: String,
    value: Float,
    valueRange: ClosedFloatingPointRange<Float>,
    onValueChange: (Float) -> Unit,
    onValueChangeFinished: (() -> Unit)? = null
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    title,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Medium,
                    color = tokens.textPrimary
                )
                if (freqLabel.isNotEmpty()) StatusBadge(freqLabel)
            }
            val boosted = abs(value) >= 0.05f
            StatusBadge(
                text = "%+.1f dB".format(value),
                containerColor = if (boosted) tokens.accentSoft else tokens.surface2,
                contentColor = if (boosted) tokens.accent else tokens.textMuted,
                onClick = {
                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                    onValueChange(0f)
                    onValueChangeFinished?.invoke()
                }
            )
        }
        StudioSlider(
            value = value,
            onValueChange = onValueChange,
            onValueChangeFinished = onValueChangeFinished,
            valueRange = valueRange,
            centerZero = valueRange.start < 0f && valueRange.endInclusive > 0f
        )
    }
}
