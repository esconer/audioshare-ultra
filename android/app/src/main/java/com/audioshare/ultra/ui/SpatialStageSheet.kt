package com.audioshare.ultra.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.material.icons.rounded.GraphicEq
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.sin

/**
 * The 5 native ChannelRole modes backed by the Rust DSP engine.
 * Positions are defined in polar coordinates (`angleDeg`, `radiusFrac` of `minDim`)
 * relative to the radar center `(cx, cy)` so speaker nodes stay inside the circular
 * radar rings on every phone, foldable, and tablet aspect ratio.
 */
internal data class SpatialRoleNode(
    val roleIdx: Int,
    val code: String,
    val label: String,
    val angleDeg: Float,
    val radiusFrac: Float
)

internal val SPATIAL_ROLE_NODES = listOf(
    SpatialRoleNode(roleIdx = 0, code = "ST", label = "Stereo", angleDeg = -90f, radiusFrac = 0.14f),
    SpatialRoleNode(roleIdx = 1, code = "L", label = "Left Speaker", angleDeg = -142f, radiusFrac = 0.37f),
    SpatialRoleNode(roleIdx = 2, code = "R", label = "Right Speaker", angleDeg = -38f, radiusFrac = 0.37f),
    SpatialRoleNode(roleIdx = 3, code = "CTR", label = "Center Vocal", angleDeg = -90f, radiusFrac = 0.37f),
    SpatialRoleNode(roleIdx = 4, code = "REAR", label = "Rear Surround", angleDeg = 90f, radiusFrac = 0.37f)
)

private fun nodeCenter(node: SpatialRoleNode, width: Float, height: Float): Offset {
    val cx = width * 0.5f
    val cy = height * 0.5f
    val minDim = minOf(width, height)
    val rad = node.angleDeg * (PI / 180.0)
    val r = minDim * node.radiusFrac
    return Offset(
        x = cx + (cos(rad) * r).toFloat(),
        y = cy + (sin(rad) * r).toFloat()
    )
}

internal fun channelRoleCode(roleIdx: Int): String =
    SPATIAL_ROLE_NODES.firstOrNull { it.roleIdx == roleIdx }?.code ?: "ST"

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SpatialStageSheet(
    channelRole: Int,
    onSelectRole: (Int) -> Unit,
    onPingSpeaker: () -> Unit,
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    val density = LocalDensity.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val latestOnSelectRole by rememberUpdatedState(onSelectRole)

    val labelTextSizePx = with(density) { 10.sp.toPx() }
    val labelPaint = remember(labelTextSizePx) {
        android.graphics.Paint().apply {
            isAntiAlias = true
            textAlign = android.graphics.Paint.Align.CENTER
            typeface = android.graphics.Typeface.MONOSPACE
            isFakeBoldText = true
            textSize = labelTextSizePx
        }
    }
    val activeLabelArgb = tokens.onAccent.toArgb()
    val inactiveLabelArgb = tokens.textPrimary.toArgb()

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
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = 20.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "2D Spatial Room Stage",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Tap a speaker node to assign channel role",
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
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                // Interactive 2D Room Stage Canvas
                FlagshipSubCard(contentPadding = 10.dp) {
                    Canvas(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(216.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(tokens.phoneBg.copy(alpha = 0.7f))
                            .pointerInput(channelRole) {
                                detectTapGestures { offset ->
                                    val w = size.width.toFloat()
                                    val h = size.height.toFloat()
                                    var best: SpatialRoleNode? = null
                                    var bestDist = Float.MAX_VALUE
                                    for (node in SPATIAL_ROLE_NODES) {
                                        val c = nodeCenter(node, w, h)
                                        val d = hypot(offset.x - c.x, offset.y - c.y)
                                        if (d < bestDist) {
                                            bestDist = d
                                            best = node
                                        }
                                    }
                                    if (best != null && bestDist <= 44.dp.toPx()) {
                                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                        latestOnSelectRole(best.roleIdx)
                                    }
                                }
                            }
                    ) {
                        val cx = size.width * 0.5f
                        val cy = size.height * 0.5f
                        val minDim = minOf(size.width, size.height)

                        // 3 crisp concentric radar rings
                        listOf(0.18f, 0.32f, 0.45f).forEach { frac ->
                            drawCircle(
                                color = tokens.borderHair,
                                radius = minDim * frac,
                                center = Offset(cx, cy),
                                style = Stroke(width = 1.dp.toPx())
                            )
                        }

                        // Listener position marker offset slightly below ST so neither occludes the other
                        val listenerCenter = Offset(cx, cy + minDim * 0.08f)
                        drawCircle(
                            color = tokens.textSecondary.copy(alpha = 0.16f),
                            radius = 10.dp.toPx(),
                            center = listenerCenter
                        )
                        drawCircle(
                            color = tokens.textSecondary.copy(alpha = 0.55f),
                            radius = 4.dp.toPx(),
                            center = listenerCenter
                        )

                        // Double-ring emerald glow around active speaker node
                        val activeNode = SPATIAL_ROLE_NODES.firstOrNull { it.roleIdx == channelRole }
                            ?: SPATIAL_ROLE_NODES.first()
                        val activeCenter = nodeCenter(activeNode, size.width, size.height)
                        drawCircle(
                            color = tokens.accentGlow.copy(alpha = 0.30f),
                            radius = 25.dp.toPx(),
                            center = activeCenter
                        )
                        drawCircle(
                            color = tokens.accent.copy(alpha = 0.38f),
                            radius = 22.dp.toPx(),
                            center = activeCenter,
                            style = Stroke(width = 1.5.dp.toPx())
                        )
                        drawCircle(
                            color = tokens.accent.copy(alpha = 0.72f),
                            radius = 19.dp.toPx(),
                            center = activeCenter,
                            style = Stroke(width = 1.5.dp.toPx())
                        )

                        SPATIAL_ROLE_NODES.forEach { node ->
                            val centerPt = nodeCenter(node, size.width, size.height)
                            val isActive = node.roleIdx == channelRole
                            val r = if (isActive) 16.dp.toPx() else 13.dp.toPx()

                            drawCircle(
                                color = if (isActive) tokens.accent else tokens.surface3,
                                radius = r,
                                center = centerPt
                            )
                            drawCircle(
                                color = if (isActive) Color.White else tokens.borderStrong,
                                radius = r,
                                center = centerPt,
                                style = Stroke(width = if (isActive) 2.dp.toPx() else 1.dp.toPx())
                            )

                            labelPaint.color = if (isActive) activeLabelArgb else inactiveLabelArgb
                            val textOffsetY = (labelPaint.descent() + labelPaint.ascent()) / 2f
                            drawContext.canvas.nativeCanvas.drawText(
                                node.code,
                                centerPt.x,
                                centerPt.y - textOffsetY,
                                labelPaint
                            )
                        }
                    }
                }

                // Aligned 3-Column Grid for the 5 native ChannelRole modes
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    SPATIAL_ROLE_NODES.chunked(3).forEach { rowNodes ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            rowNodes.forEach { node ->
                                val selected = channelRole == node.roleIdx
                                Surface(
                                    modifier = Modifier
                                        .weight(1f)
                                        .heightIn(min = 48.dp)
                                        .clickable {
                                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                            onSelectRole(node.roleIdx)
                                        },
                                    shape = RoundedCornerShape(12.dp),
                                    color = if (selected) tokens.accentSoft else tokens.surface2,
                                    border = BorderStroke(
                                        1.dp,
                                        if (selected) tokens.accent.copy(alpha = 0.55f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 10.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = node.label,
                                            fontSize = 11.sp,
                                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                            color = if (selected) tokens.accent else tokens.textSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                    }
                                }
                            }
                            repeat(3 - rowNodes.size) {
                                Spacer(modifier = Modifier.weight(1f))
                            }
                        }
                    }
                }

                // 1 kHz Ping Speaker Button
                FlagshipPrimaryButton(
                    onClick = {
                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                        onPingSpeaker()
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.GraphicEq,
                        contentDescription = null,
                        modifier = Modifier.size(18.dp)
                    )
                    Spacer(Modifier.width(8.dp))
                    Text(
                        text = "Ping Speaker (1 kHz)",
                        fontWeight = FontWeight.Bold
                    )
                }
            }
        }
    }
}
