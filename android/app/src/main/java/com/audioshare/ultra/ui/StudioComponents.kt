package com.audioshare.ultra.ui

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

private val VU_SCALE_TICKS = arrayOf("-48", "-24", "-12", "-6", "0 dB")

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
            VU_SCALE_TICKS.forEach { tick ->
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
    val glowBrush = remember(color) {
        Brush.radialGradient(
            colors = listOf(
                color.copy(alpha = 0.55f),
                Color.Transparent
            )
        )
    }
    Canvas(modifier = Modifier.size(12.dp)) {
        val alpha = alphaState?.value ?: 1.0f
        drawCircle(
            brush = glowBrush,
            radius = size.minDimension / 2f,
            alpha = alpha
        )
        drawCircle(
            color = color.copy(alpha = alpha),
            radius = 3.75.dp.toPx()
        )
    }
}
