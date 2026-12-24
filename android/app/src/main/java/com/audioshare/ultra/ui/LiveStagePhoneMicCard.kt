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
internal fun TargetPcSelectorBar(
    hostLabel: String,
    hostAddress: String,
    onChangeTarget: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val isDefaultPlaceholder = hostAddress == "192.168.42.129:65530" || hostAddress.isBlank()
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = tokens.surface1,
        border = BorderStroke(1.dp, tokens.borderHair),
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 52.dp)
            .clickable { onChangeTarget() }
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 14.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Row(
                modifier = Modifier.weight(1f),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.Computer,
                    contentDescription = null,
                    tint = tokens.accent,
                    modifier = Modifier.size(18.dp)
                )
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "TARGET PC",
                        fontSize = 9.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 1.sp,
                        color = tokens.textMuted
                    )
                    Text(
                        text = if (isDefaultPlaceholder) "Tap to select a PC" else "$hostLabel · $hostAddress",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
            Spacer(Modifier.width(8.dp))
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.accentSoft,
                border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
            ) {
                Text(
                    text = "Change",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = tokens.accent,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                )
            }
        }
    }
}

@Composable
private fun WirelessMicVuBar(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    sharePhoneMic: Boolean,
    isMicMuted: Boolean,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val micVu = if (sharePhoneMic && !isMicMuted) {
        val vu by remember(telemetryFlow) {
            telemetryFlow
                .map { ((it.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100) }
                .distinctUntilChanged()
        }.collectAsState(
            initial = ((telemetryFlow.value.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100)
        )
        vu
    } else {
        0
    }
    // Deferred State<Float> read inside Canvas so only this tiny leaf collects 16 Hz telemetry
    val smoothMicState: State<Float> = animateFloatAsState(
        targetValue = if (sharePhoneMic && !isMicMuted) micVu / 100f else 0f,
        animationSpec = spring(stiffness = Spring.StiffnessMedium),
        label = "micVu"
    )
    val barFillColor = if (isMicMuted) tokens.warn else tokens.accent
    Canvas(
        modifier = modifier
            .fillMaxWidth()
            .height(8.dp)
    ) {
        val r = CornerRadius(size.height / 2f, size.height / 2f)
        drawRoundRect(color = tokens.surface3, size = size, cornerRadius = r)
        val w = (size.width * smoothMicState.value.coerceIn(0f, 1f)).coerceAtLeast(0f)
        if (w > 0.5f) {
            drawRoundRect(color = barFillColor, size = Size(w, size.height), cornerRadius = r)
        }
    }
}

@Composable
internal fun WirelessMicCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostLabel: String,
    hostAddress: String,
    isConnected: Boolean,
    sharePhoneMic: Boolean,
    isMicMuted: Boolean,
    enabled: Boolean,
    onTogglePhoneMic: (Boolean) -> Unit,
    onToggleMicMute: () -> Unit,
    onSetMicMuted: (Boolean) -> Unit,
    onDjDuckStart: () -> Unit,
    onDjDuckEnd: () -> Unit,
    modifier: Modifier = Modifier,
    sidetoneEnabled: Boolean = false,
    sidetoneGainPct: Int = 50,
    headsetConnected: Boolean = false,
    onSetSidetoneEnabled: (Boolean) -> Unit = {},
    onSetSidetoneGainPct: (Int) -> Unit = {},
    micPickupMode: Int = 0,
    micGateThresholdDb: Int = -45,
    micRnnoiseEnabled: Boolean = false,
    onSelectMicPickupMode: (Int) -> Unit = {},
    onMicGateThresholdChange: (Int) -> Unit = {},
    onMicGateThresholdCommit: (Int) -> Unit = {},
    onToggleMicRnnoise: (Boolean) -> Unit = {}
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    // null when idle; true = Hold PTT (temporarily unmuted, restore mute on release);
    // false = Hold Mute (temporarily muted, restore live mic on release).
    var pttRestoreMuteState by remember { mutableStateOf<Boolean?>(null) }
    var isDjDucking by remember { mutableStateOf(false) }
    var advancedMicOpen by rememberSaveable { mutableStateOf(false) }
    val latestIsMicMuted by rememberUpdatedState(isMicMuted)
    val latestOnSetMicMuted by rememberUpdatedState(onSetMicMuted)
    val latestOnDjDuckStart by rememberUpdatedState(onDjDuckStart)
    val latestOnDjDuckEnd by rememberUpdatedState(onDjDuckEnd)

    LaunchedEffect(sharePhoneMic, isConnected) {
        if ((!sharePhoneMic || !isConnected) && isDjDucking) {
            isDjDucking = false
            latestOnDjDuckEnd()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            pttRestoreMuteState?.let { restoreMute ->
                pttRestoreMuteState = null
                latestOnSetMicMuted(restoreMute)
            }
            if (isDjDucking) {
                isDjDucking = false
                latestOnDjDuckEnd()
            }
        }
    }

    FlagshipCard(modifier = modifier, contentPadding = 14.dp, contentSpacing = 10.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Row(
                modifier = Modifier.weight(1f),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Box(
                    modifier = Modifier
                        .size(36.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .background(tokens.accentSoft),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Mic,
                        contentDescription = null,
                        tint = tokens.accent,
                        modifier = Modifier.size(18.dp)
                    )
                }
                Column {
                    Text(
                        text = "Wireless PC Mic",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "48 kHz AAudio · $hostLabel",
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        color = tokens.textSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
            StudioToggleSwitch(
                checked = sharePhoneMic,
                enabled = enabled,
                onCheckedChange = onTogglePhoneMic,
                modifier = Modifier.semantics {
                    contentDescription = if (sharePhoneMic) {
                        "Disable wireless PC microphone"
                    } else {
                        "Enable wireless PC microphone"
                    }
                }
            )
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .alpha(if (sharePhoneMic) 1f else 0.45f),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            // Scoped 16 Hz leaf composable so card chrome & buttons skip 16 Hz recomposition
            WirelessMicVuBar(
                telemetryFlow = telemetryFlow,
                sharePhoneMic = sharePhoneMic,
                isMicMuted = isMicMuted
            )

            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = if (isMicMuted) tokens.warnSoft else tokens.surface2,
                    border = BorderStroke(1.dp, if (isMicMuted) tokens.warn else tokens.borderHair),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                        .semantics(mergeDescendants = true) {
                            role = Role.Button
                            stateDescription = if (isMicMuted) "Microphone muted" else "Microphone live"
                            contentDescription = if (isMicMuted) {
                                "Unmute wireless microphone"
                            } else {
                                "Mute wireless microphone"
                            }
                        }
                        .clickable(enabled = sharePhoneMic) { onToggleMicMute() }
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = if (isMicMuted) "Unmute" else "Mute",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (isMicMuted) tokens.warn else tokens.textPrimary,
                            maxLines = 1
                        )
                    }
                }
                val isPttTalking = pttRestoreMuteState == true
                val isHoldMuting = pttRestoreMuteState == false
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = when {
                        isPttTalking -> tokens.accent
                        isHoldMuting -> tokens.warn
                        else -> tokens.surface2
                    },
                    border = BorderStroke(
                        1.dp,
                        when {
                            isPttTalking -> tokens.accent
                            isHoldMuting -> tokens.warn
                            else -> tokens.borderHair
                        }
                    ),
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp)
                        .semantics(mergeDescendants = true) {
                            role = Role.Button
                            stateDescription = when {
                                !sharePhoneMic -> "Unavailable while wireless microphone is off"
                                isPttTalking -> "Push to talk active"
                                isHoldMuting -> "Temporarily muted"
                                isMicMuted -> "Ready for push to talk"
                                else -> "Ready for hold to mute"
                            }
                            contentDescription = if (isMicMuted) {
                                "Hold for push to talk"
                            } else {
                                "Hold to mute microphone"
                            }
                        }
                        .pointerInput(sharePhoneMic) {
                            if (!sharePhoneMic) return@pointerInput
                            detectTapGestures(
                                onPress = {
                                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                    val wasMuted = latestIsMicMuted
                                    pttRestoreMuteState = wasMuted
                                    latestOnSetMicMuted(!wasMuted)
                                    try {
                                        tryAwaitRelease()
                                    } finally {
                                        val restoreMute = pttRestoreMuteState
                                        pttRestoreMuteState = null
                                        if (restoreMute != null) {
                                            latestOnSetMicMuted(restoreMute)
                                        }
                                    }
                                }
                            )
                        }
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = when {
                                isPttTalking -> "PTT LIVE"
                                isHoldMuting -> "MUTED"
                                isMicMuted -> "Hold PTT"
                                else -> "Hold Mute"
                            },
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Bold,
                            color = when {
                                isPttTalking -> tokens.onAccent
                                isHoldMuting -> tokens.onWarn
                                else -> tokens.textPrimary
                            },
                            maxLines = 1
                        )
                    }
                }
            }

            // Tier 1: Compact 1-line Pickup Mode strip (Auto | Close | Far | Raw)
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                Text(
                    text = "Pickup",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textSecondary
                )
                val pickupModes = remember {
                    listOf(
                        0 to "Auto",
                        1 to "Close",
                        2 to "Far",
                        3 to "Raw"
                    )
                }
                pickupModes.forEach { (modeId, label) ->
                    val isSelected = micPickupMode == modeId
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = if (isSelected) tokens.accentSoft else tokens.surface2,
                        border = BorderStroke(
                            1.dp,
                            if (isSelected) tokens.accent else tokens.borderHair
                        ),
                        modifier = Modifier
                            .weight(1f)
                            .heightIn(min = 48.dp)
                            .semantics(mergeDescendants = true) {
                                role = Role.RadioButton
                                selected = isSelected
                                contentDescription = "Mic pickup mode $label"
                            }
                            .clickable(enabled = sharePhoneMic) {
                                if (!isSelected) {
                                    haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                    onSelectMicPickupMode(modeId)
                                }
                            }
                    ) {
                        Box(
                            modifier = Modifier.padding(horizontal = 4.dp, vertical = 6.dp),
                            contentAlignment = Alignment.Center
                        ) {
                            Text(
                                text = label,
                                fontSize = 11.sp,
                                fontWeight = if (isSelected) FontWeight.Bold else FontWeight.Medium,
                                color = if (isSelected) tokens.accent else tokens.textSecondary,
                                maxLines = 1,
                                softWrap = false,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }
                }
            }

            // Tier 2: Collapsible Advanced Mic Processing drawer (collapsed by default)
            val advSummary = remember(micRnnoiseEnabled, micPickupMode, micGateThresholdDb) {
                val parts = mutableListOf<String>()
                if (micRnnoiseEnabled) parts.add("RNNoise")
                if (micPickupMode == 1) parts.add("Gate ${micGateThresholdDb.coerceIn(-65, -30)} dB")
                if (parts.isEmpty()) "Default" else parts.joinToString(" · ")
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable { advancedMicOpen = !advancedMicOpen }
                    .padding(vertical = 4.dp),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Icon(
                        imageVector = if (advancedMicOpen) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                        contentDescription = null,
                        tint = tokens.textSecondary,
                        modifier = Modifier.size(16.dp)
                    )
                    Text(
                        text = "Advanced Mic Processing",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.surface2,
                    border = BorderStroke(1.dp, tokens.borderHair)
                ) {
                    Text(
                        text = advSummary,
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Medium,
                        color = tokens.textMuted,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                        maxLines = 1
                    )
                }
            }

            AnimatedVisibility(visible = advancedMicOpen) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = tokens.surface1,
                    border = BorderStroke(1.dp, tokens.borderHair),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 10.dp, vertical = 8.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        val modeHint = when (micPickupMode) {
                            1 -> "Close: strict desk gate to block nearby voices; tune threshold below."
                            2 -> "Far: relaxed -62 dBFS gate + speech-only AGC (+15 dB max) for leaning back."
                            3 -> "Raw: gate & AGC bypassed (80 Hz rumble filter only) for Discord/OBS."
                            else -> "Auto: adapts gate to room noise floor (+8 dB) with gentle speech AGC (+12 dB)."
                        }
                        Text(
                            text = modeHint,
                            fontSize = 10.sp,
                            color = tokens.textMuted
                        )

                        if (micPickupMode == 1) {
                            val gateThresholdDb = micGateThresholdDb.coerceIn(-65, -30)
                            var latestGateDb by remember(gateThresholdDb) { mutableIntStateOf(gateThresholdDb) }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                Text(
                                    text = "Gate",
                                    fontSize = 10.sp,
                                    color = tokens.textSecondary
                                )
                                StudioSlider(
                                    value = gateThresholdDb.toFloat(),
                                    onValueChange = {
                                        val next = it.roundToInt().coerceIn(-65, -30)
                                        latestGateDb = next
                                        onMicGateThresholdChange(next)
                                    },
                                    onValueChangeFinished = {
                                        onMicGateThresholdCommit(latestGateDb)
                                    },
                                    enabled = sharePhoneMic,
                                    valueRange = -65f..-30f,
                                    accentColor = tokens.accent,
                                    modifier = Modifier
                                        .weight(1f)
                                        .semantics { contentDescription = "Manual noise gate threshold" }
                                )
                                Text(
                                    text = "${micGateThresholdDb.coerceIn(-65, -30)} dB",
                                    fontSize = 10.sp,
                                    fontFamily = FontFamily.Monospace,
                                    color = tokens.textPrimary
                                )
                            }
                        }

                        HorizontalDivider(color = tokens.borderHair)

                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "RNNoise AI Voice Denoiser",
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    color = tokens.textPrimary
                                )
                                Text(
                                    text = "Runs on PC to suppress fan, keyboard & room noise",
                                    fontSize = 10.sp,
                                    color = tokens.textMuted
                                )
                            }
                            StudioToggleSwitch(
                                checked = micRnnoiseEnabled,
                                enabled = sharePhoneMic,
                                onCheckedChange = onToggleMicRnnoise,
                                modifier = Modifier.semantics {
                                    contentDescription = if (micRnnoiseEnabled) {
                                        "Disable RNNoise AI voice denoiser"
                                    } else {
                                        "Enable RNNoise AI voice denoiser"
                                    }
                                }
                            )
                        }
                    }
                }
            }

            // Hold DJ (-12 dB) ducking: only active & meaningful when BOTH listening & mic are live
            if (isConnected && sharePhoneMic) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = if (isDjDucking) tokens.warn else tokens.accentSoft,
                    border = BorderStroke(
                        1.dp,
                        if (isDjDucking) tokens.warn else tokens.accent.copy(alpha = 0.45f)
                    ),
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp)
                        .semantics(mergeDescendants = true) {
                            role = Role.Button
                            stateDescription = if (isDjDucking) {
                                "DJ ducking active, minus 12 decibels"
                            } else {
                                "Inactive"
                            }
                            contentDescription = "Hold for DJ announce talk-over, ducks PC audio by 12 decibels"
                        }
                        .pointerInput(Unit) {
                            detectTapGestures(
                                onPress = {
                                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                    isDjDucking = true
                                    latestOnDjDuckStart()
                                    try {
                                        tryAwaitRelease()
                                    } finally {
                                        isDjDucking = false
                                        latestOnDjDuckEnd()
                                    }
                                }
                            )
                        }
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                        horizontalArrangement = Arrangement.Center,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Mic,
                            contentDescription = null,
                            tint = if (isDjDucking) tokens.onWarn else tokens.accent,
                            modifier = Modifier.size(16.dp)
                        )
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = if (isDjDucking) "DJ Ducking Active (-12 dB)" else "Hold DJ Talk-Over (-12 dB)",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Bold,
                            color = if (isDjDucking) tokens.onWarn else tokens.accent,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }

            HorizontalDivider(color = tokens.borderHair)

            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "Mic Sidetone (<10 ms)",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary
                        )
                        Text(
                            text = if (headsetConnected) {
                                "Headset detected · feedback guard ready"
                            } else {
                                "Connect wired/USB/BT headset to prevent feedback"
                            },
                            fontSize = 10.sp,
                            color = if (headsetConnected) tokens.textMuted else tokens.warn
                        )
                    }
                    StudioToggleSwitch(
                        checked = sidetoneEnabled && headsetConnected,
                        enabled = sharePhoneMic && headsetConnected,
                        onCheckedChange = onSetSidetoneEnabled,
                        modifier = Modifier.semantics {
                            contentDescription = if (!headsetConnected) {
                                "Mic sidetone disabled, headset required to prevent feedback"
                            } else if (sidetoneEnabled) {
                                "Disable microphone sidetone"
                            } else {
                                "Enable microphone sidetone"
                            }
                        }
                    )
                }
                if (sidetoneEnabled && headsetConnected) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text(
                            text = "Level",
                            fontSize = 10.sp,
                            color = tokens.textSecondary
                        )
                        StudioSlider(
                            value = sidetoneGainPct.coerceIn(0, 100).toFloat(),
                            onValueChange = { onSetSidetoneGainPct(it.roundToInt().coerceIn(0, 100)) },
                            valueRange = 0f..100f,
                            accentColor = tokens.party,
                            modifier = Modifier
                                .weight(1f)
                                .semantics { contentDescription = "Microphone sidetone level" }
                        )
                        Text(
                            text = "${sidetoneGainPct.coerceIn(0, 100)}%",
                            fontSize = 10.sp,
                            fontFamily = FontFamily.Monospace,
                            color = tokens.textPrimary
                        )
                    }
                }
            }

            Text(
                text = "On PC ($hostAddress): start Phone Receiver and select Virtual Cable as your mic.",
                fontSize = 10.sp,
                color = tokens.textMuted
            )
        }
    }
}

