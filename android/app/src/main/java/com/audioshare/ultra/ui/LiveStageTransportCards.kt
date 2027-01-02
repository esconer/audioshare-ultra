package com.audioshare.ultra.ui

import android.content.pm.PackageManager
import android.os.Build
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.ShowChart
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Adjust
import androidx.compose.material.icons.rounded.Bedtime
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.FiberManualRecord
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Podcasts
import androidx.compose.material.icons.rounded.QrCode
import androidx.compose.material.icons.rounded.Refresh
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.withContext
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.ln
import kotlin.math.pow
import kotlin.math.roundToInt
import com.audioshare.ultra.service.AudioEngineService
import kotlin.math.sin

@Composable
internal fun StreamFeelCard(
    streamPreset: Int,
    qualityMode: Int,
    onSelectStreamPreset: (Int) -> Unit,
    onSelectQuickQuality: (mode: Int, mediaCmd: Int) -> Unit,
    onOpenPro: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current

    FlagshipCard(contentPadding = 12.dp, contentSpacing = 8.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "STREAM FEEL",
                fontSize = 10.sp,
                fontWeight = FontWeight.Bold,
                letterSpacing = 1.2.sp,
                color = tokens.textMuted
            )
            Box(
                modifier = Modifier
                    .heightIn(min = 36.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .clickable { onOpenPro() }
                    .padding(horizontal = 6.dp, vertical = 4.dp),
                contentAlignment = Alignment.Center
            ) {
                Text(
                    text = "24-Bit / Bitrate ▾",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.accent
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            val presetPills = listOf(
                0 to "Balanced",
                1 to "Gaming",
                2 to "Audiophile"
            )
            presetPills.forEach { (presetIdx, label) ->
                val selected = streamPreset == presetIdx
                Surface(
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 40.dp)
                        .clickable {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelectStreamPreset(presetIdx)
                        },
                    shape = RoundedCornerShape(12.dp),
                    color = if (selected) tokens.accentSoft else tokens.unselectedPill,
                    border = BorderStroke(
                        1.dp,
                        if (selected) tokens.accent.copy(alpha = 0.55f) else tokens.borderHair
                    )
                ) {
                    Box(
                        modifier = Modifier.padding(vertical = 8.dp, horizontal = 4.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = label,
                            fontSize = 11.sp,
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
                            color = if (selected) tokens.accent else tokens.textSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            val pills = listOf(
                Triple("Auto", 0, 1),
                Triple("Lossless", 1, 2),
                Triple("Smooth Wi-Fi", 2, 3),
                Triple("Max Range", 3, 4)
            )
            pills.forEach { (label, modeIdx, cmd) ->
                val selected = when (modeIdx) {
                    1 -> qualityMode == 1 || qualityMode == 4
                    else -> qualityMode == modeIdx
                }
                Surface(
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 44.dp)
                        .clickable {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            if (modeIdx == 1 && qualityMode == 4) {
                                onSelectQuickQuality(4, 5)
                            } else {
                                onSelectQuickQuality(modeIdx, cmd)
                            }
                        },
                    shape = RoundedCornerShape(12.dp),
                    color = if (selected) tokens.accentSoft else tokens.unselectedPill,
                    border = BorderStroke(
                        1.dp,
                        if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                    )
                ) {
                    Box(
                        modifier = Modifier.padding(vertical = 10.dp, horizontal = 4.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = label,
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
    }
}

@Composable
internal fun MasterVolumeTransportCard(
    preampGainDb: Float,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    isRemotePlaying: Boolean,
    onPreampChanged: (Float) -> Unit,
    onPreampFinished: () -> Unit,
    onToggleMute: () -> Unit,
    onPrev: () -> Unit,
    onPlayPause: () -> Unit,
    onNext: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    FlagshipCard(contentPadding = 12.dp, contentSpacing = 6.dp) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .clickable {
                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                    onPreampChanged(0f)
                    onPreampFinished()
                }
                .padding(vertical = 2.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            val safePreamp = if (preampGainDb.isFinite()) preampGainDb.coerceIn(-12f, 24f) else 0f
            val gainPct = (10.0.pow(safePreamp / 20.0) * 100.0).roundToInt().coerceIn(0, 1600)
            Text(
                text = "Gain / Pre-Amp",
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textSecondary
            )
            Text(
                text = if (isLocallyMuted) "MUTED" else "$gainPct% · ${"%+.1f".format(safePreamp)} dB",
                style = MaterialTheme.typography.labelLarge.copy(
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    fontFeatureSettings = "tnum"
                ),
                color = when {
                    isLocallyMuted -> tokens.dangerText
                    safePreamp > 12f -> tokens.warn
                    else -> tokens.textPrimary
                }
            )
        }

        val safeSliderPreamp = if (preampGainDb.isFinite()) preampGainDb.coerceIn(-12f, 24f) else 0f
        StudioSlider(
            value = safeSliderPreamp,
            onValueChange = onPreampChanged,
            onValueChangeFinished = onPreampFinished,
            valueRange = -12f..24f,
            centerZero = true,
            defaultValue = 0f
        )

        HorizontalDivider(color = tokens.borderHair)

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = 4.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = if (isLocallyMuted) tokens.dangerSoft else tokens.surface2,
                border = BorderStroke(
                    1.dp,
                    if (isLocallyMuted) tokens.danger.copy(alpha = 0.4f) else tokens.borderHair
                ),
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .semantics(mergeDescendants = true) {
                        role = Role.Button
                        stateDescription = if (isLocallyMuted) "Muted" else "Unmuted"
                        contentDescription = if (isLocallyMuted) "Unmute local audio" else "Mute local audio"
                    }
                    .clickable { onToggleMute() }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    Icon(
                        imageVector = if (isLocallyMuted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                        contentDescription = null,
                        tint = if (isLocallyMuted) tokens.dangerText else tokens.textSecondary,
                        modifier = Modifier.size(18.dp)
                    )
                    Text(
                        text = if (isLocallyMuted) "Unmute" else "Mute",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (isLocallyMuted) tokens.dangerText else tokens.textSecondary
                    )
                }
            }

            Row(
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                TransportIconButton(
                    icon = Icons.Rounded.SkipPrevious,
                    contentDescription = "Previous track",
                    primary = false,
                    enabled = isConnected,
                    onClick = onPrev
                )
                TransportIconButton(
                    icon = if (isRemotePlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                    contentDescription = if (isRemotePlaying) "Pause" else "Play",
                    primary = true,
                    enabled = isConnected,
                    onClick = onPlayPause
                )
                TransportIconButton(
                    icon = Icons.Rounded.SkipNext,
                    contentDescription = "Next track",
                    primary = false,
                    enabled = isConnected,
                    onClick = onNext
                )
            }
        }
    }
}

@Composable
private fun TransportIconButton(
    icon: ImageVector,
    contentDescription: String,
    primary: Boolean,
    enabled: Boolean,
    onClick: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val btnShape = RoundedCornerShape(14.dp)
    Box(
        modifier = Modifier
            .size(width = if (primary) 52.dp else 48.dp, height = 48.dp)
            .alpha(if (enabled) 1f else 0.38f)
            .then(
                if (primary && enabled) {
                    Modifier.shadow(
                        elevation = 8.dp,
                        shape = btnShape,
                        ambientColor = tokens.accentGlow,
                        spotColor = tokens.accentGlow
                    )
                } else {
                    Modifier
                }
            )
            .clip(btnShape)
            .background(if (primary) tokens.accent else tokens.surface2)
            .border(
                1.dp,
                if (primary) tokens.accent else tokens.borderHair,
                btnShape
            )
            .semantics(mergeDescendants = true) {
                role = Role.Button
                this.contentDescription = contentDescription
            }
            .clickable(enabled = enabled) { onClick() },
        contentAlignment = Alignment.Center
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = if (primary) tokens.onAccent else tokens.textPrimary,
            modifier = Modifier.size(20.dp)
        )
    }
}

