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
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.hypot

/** The 5 native ChannelRole modes backed by the Rust DSP engine. */
internal data class SpatialRoleNode(
    val roleIdx: Int,
    val code: String,
    val label: String,
    val normX: Float,
    val normY: Float
)

internal val SPATIAL_ROLE_NODES = listOf(
    SpatialRoleNode(roleIdx = 0, code = "ST", label = "Stereo", normX = 0.50f, normY = 0.50f),
    SpatialRoleNode(roleIdx = 1, code = "L", label = "Left Speaker", normX = 0.20f, normY = 0.26f),
    SpatialRoleNode(roleIdx = 2, code = "R", label = "Right Speaker", normX = 0.80f, normY = 0.26f),
    SpatialRoleNode(roleIdx = 3, code = "CTR", label = "Center Vocal", normX = 0.50f, normY = 0.16f),
    SpatialRoleNode(roleIdx = 4, code = "REAR", label = "Rear Surround", normX = 0.50f, normY = 0.82f)
)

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
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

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
                        text = "2D Spatial Room Stage",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Tap a speaker node to assign channel role",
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
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                // Interactive 2D Room Stage Canvas
                FlagshipSubCard(contentPadding = 10.dp) {
                    Canvas(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(190.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(tokens.phoneBg.copy(alpha = 0.7f))
                            .pointerInput(channelRole) {
                                detectTapGestures { offset ->
                                    val w = size.width.toFloat()
                                    val h = size.height.toFloat()
                                    var best: SpatialRoleNode? = null
                                    var bestDist = Float.MAX_VALUE
                                    for (node in SPATIAL_ROLE_NODES) {
                                        val d = hypot(offset.x - node.normX * w, offset.y - node.normY * h)
                                        if (d < bestDist) {
                                            bestDist = d
                                            best = node
                                        }
                                    }
                                    if (best != null && bestDist <= 72.dp.toPx()) {
                                        haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                        onSelectRole(best.roleIdx)
                                    }
                                }
                            }
                    ) {
                        val cx = size.width * 0.5f
                        val cy = size.height * 0.5f
                        val minDim = minOf(size.width, size.height)

                        // 3 crisp concentric radar rings
                        listOf(0.20f, 0.36f, 0.50f).forEach { frac ->
                            drawCircle(
                                color = tokens.borderHair,
                                radius = minDim * frac,
                                center = Offset(cx, cy),
                                style = Stroke(width = 1.dp.toPx())
                            )
                        }

                        // Listener center marker
                        drawCircle(
                            color = Color.White.copy(alpha = 0.14f),
                            radius = 9.dp.toPx(),
                            center = Offset(cx, cy)
                        )

                        // Double-ring emerald glow around active speaker node
                        val activeNode = SPATIAL_ROLE_NODES.firstOrNull { it.roleIdx == channelRole }
                            ?: SPATIAL_ROLE_NODES.first()
                        val activeCenter = Offset(activeNode.normX * size.width, activeNode.normY * size.height)
                        drawCircle(
                            color = tokens.accentGlow.copy(alpha = 0.32f),
                            radius = 28.dp.toPx(),
                            center = activeCenter
                        )
                        drawCircle(
                            color = tokens.accent.copy(alpha = 0.38f),
                            radius = 25.dp.toPx(),
                            center = activeCenter,
                            style = Stroke(width = 1.5.dp.toPx())
                        )
                        drawCircle(
                            color = tokens.accent.copy(alpha = 0.72f),
                            radius = 21.dp.toPx(),
                            center = activeCenter,
                            style = Stroke(width = 1.5.dp.toPx())
                        )

                        val labelPaint = android.graphics.Paint().apply {
                            isAntiAlias = true
                            textAlign = android.graphics.Paint.Align.CENTER
                            typeface = android.graphics.Typeface.MONOSPACE
                            isFakeBoldText = true
                            textSize = 10.sp.toPx()
                        }

                        SPATIAL_ROLE_NODES.forEach { node ->
                            val nx = node.normX * size.width
                            val ny = node.normY * size.height
                            val isActive = node.roleIdx == channelRole
                            val r = if (isActive) 17.dp.toPx() else 13.dp.toPx()

                            drawCircle(
                                color = if (isActive) tokens.accent else Color.White.copy(alpha = 0.09f),
                                radius = r,
                                center = Offset(nx, ny)
                            )
                            drawCircle(
                                color = if (isActive) Color.White else Color.White.copy(alpha = 0.22f),
                                radius = r,
                                center = Offset(nx, ny),
                                style = Stroke(width = if (isActive) 2.dp.toPx() else 1.dp.toPx())
                            )

                            labelPaint.color = if (isActive) {
                                android.graphics.Color.rgb(5, 16, 11)
                            } else {
                                android.graphics.Color.rgb(203, 213, 225)
                            }
                            val textOffsetY = (labelPaint.descent() + labelPaint.ascent()) / 2f
                            drawContext.canvas.nativeCanvas.drawText(
                                node.code,
                                nx,
                                ny - textOffsetY,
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
                                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 9.dp),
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
                Button(
                    onClick = {
                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                        onPingSpeaker()
                    },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(46.dp),
                    shape = RoundedCornerShape(16.dp),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = tokens.accent,
                        contentColor = tokens.onAccent
                    )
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
