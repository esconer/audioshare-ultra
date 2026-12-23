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
import androidx.compose.foundation.layout.fillMaxHeight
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
import androidx.compose.runtime.Immutable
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

private const val HALO_BAR_COUNT = 52
private val HALO_COS = FloatArray(HALO_BAR_COUNT) { i ->
    cos(((i.toFloat() / HALO_BAR_COUNT) * (2.0 * PI) - (PI / 2.0)).toFloat())
}
private val HALO_SIN = FloatArray(HALO_BAR_COUNT) { i ->
    sin(((i.toFloat() / HALO_BAR_COUNT) * (2.0 * PI) - (PI / 2.0)).toFloat())
}

private data class HeroCardTelemetrySlice(
    val isDtxSilent: Boolean,
    val codecMode: Long,
    val hasRxPackets: Boolean,
    val estimatedLatencyTenthsMs: Long,
    val btMs: Long,
    val groupDelayMs: Long,
    val hostVolumePct: Long,
    val prebufferReady: Boolean,
    val authRejected: Boolean,
    val hostSilenceSecShown: Long,
    val lossTenthsPct: Int
)

@Immutable
private data class HeroLatencyBudgetSlice(
    val packetMs: Int,
    val bufferMs: Int,
    val dacMs: Int,
    val btMs: Int
)

private fun TelemetrySnapshot.toLatencyBudgetSlice(): HeroLatencyBudgetSlice =
    HeroLatencyBudgetSlice(
        packetMs = (packetizationUs.coerceAtLeast(0L) / 1000f).roundToInt(),
        bufferMs = (bufferedUs.coerceAtLeast(0L) / 1000f).roundToInt(),
        dacMs = dacMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt(),
        btMs = btMs.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt()
    )

@Composable
private fun HeroLatencyBudgetBar(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    tokens: StudioThemeTokens
) {
    val budget by remember(telemetryFlow) {
        telemetryFlow
            .map { it.toLatencyBudgetSlice() }
            .distinctUntilChanged()
    }.collectAsState(initial = telemetryFlow.value.toLatencyBudgetSlice())

    val pktMs = budget.packetMs.toFloat().coerceAtLeast(0.5f)
    val bufMs = budget.bufferMs.toFloat().coerceAtLeast(0.5f)
    val dacMs = budget.dacMs.toFloat().coerceAtLeast(0.5f)
    val btMs = budget.btMs.toFloat().coerceAtLeast(0f)
    val sumMs = (pktMs + bufMs + dacMs + btMs).coerceAtLeast(1f)
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(7.dp)
                .clip(RoundedCornerShape(4.dp))
                .background(tokens.phoneBg)
                .border(1.dp, tokens.borderHair, RoundedCornerShape(4.dp))
        ) {
            Box(
                modifier = Modifier
                    .fillMaxHeight()
                    .weight((pktMs / sumMs).coerceAtLeast(0.04f))
                    .background(tokens.accent2)
            )
            Box(
                modifier = Modifier
                    .fillMaxHeight()
                    .weight((bufMs / sumMs).coerceAtLeast(0.06f))
                    .background(tokens.accent)
            )
            Box(
                modifier = Modifier
                    .fillMaxHeight()
                    .weight((dacMs / sumMs).coerceAtLeast(0.05f))
                    .background(tokens.party)
            )
            if (btMs > 0f) {
                Box(
                    modifier = Modifier
                        .fillMaxHeight()
                        .weight((btMs / sumMs).coerceAtLeast(0.08f))
                        .background(tokens.warn)
                )
            }
        }
        val budgetText = buildString {
            append("PKT ").append(budget.packetMs).append("ms")
            append(" · BUF ").append(budget.bufferMs).append("ms")
            append(" · DAC ").append(budget.dacMs).append("ms")
            if (budget.btMs > 0) append(" · BT ").append(budget.btMs).append("ms")
        }
        Text(
            text = budgetText,
            style = MaterialTheme.typography.labelSmall.copy(
                fontSize = 10.sp,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = "tnum"
            ),
            color = tokens.textMuted,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
    }
}

private fun TelemetrySnapshot.toHeroCardSlice(): HeroCardTelemetrySlice {
    val totalFrames = (rxPackets + wsolaPlc).coerceAtLeast(1L)
    val lossPct = if (rxPackets == 0L) 0.0 else (wsolaPlc.toDouble() / totalFrames.toDouble()) * 100.0
    val lossTenths = if (lossPct < 0.05) 0 else (lossPct * 10.0).roundToInt()
    return HeroCardTelemetrySlice(
        isDtxSilent = dtxSilent != 0L,
        codecMode = codecMode,
        hasRxPackets = rxPackets > 0L,
        estimatedLatencyTenthsMs = estimatedLatencyTenthsMs,
        btMs = btMs,
        groupDelayMs = groupDelayMs,
        hostVolumePct = hostVolumePct.coerceIn(0L, 100L),
        prebufferReady = prebufferReady != 0L,
        authRejected = authErrors > 5L,
        hostSilenceSecShown = if (hostSilenceSec >= 3L) hostSilenceSec else 0L,
        lossTenthsPct = lossTenths
    )
}

@Composable
private fun HeroHaloVisualizerLayer(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    haloColor: Color,
    accent2: Color,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    isDtxSilent: Boolean,
    codecMode: Long
) {
    val vuPair = if (isConnected && !isLocallyMuted && !isDtxSilent) {
        val pair by remember(telemetryFlow) {
            telemetryFlow
                .map {
                    it.stereoVuLeft.toInt().coerceIn(0, 100) to
                        it.stereoVuRight.toInt().coerceIn(0, 100)
                }
                .distinctUntilChanged()
        }.collectAsState(
            initial = telemetryFlow.value.let {
                it.stereoVuLeft.toInt().coerceIn(0, 100) to
                    it.stereoVuRight.toInt().coerceIn(0, 100)
            }
        )
        pair
    } else {
        0 to 0
    }
    val vuLeftRaw = vuPair.first
    val vuRightRaw = vuPair.second
    val vuAvg = ((vuLeftRaw + vuRightRaw) / 2f) / 100f

    val smoothEnergyState: State<Float> = animateFloatAsState(
        targetValue = vuAvg.coerceIn(0f, 1f),
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "haloEnergy"
    )
    val smoothLState: State<Float> = animateFloatAsState(
        targetValue = vuLeftRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuL"
    )
    val smoothRState: State<Float> = animateFloatAsState(
        targetValue = vuRightRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuR"
    )

    val haloPhaseState: State<Float> = if (isConnected && !isLocallyMuted && !isDtxSilent && codecMode != 3L) {
        val phaseTransition = rememberInfiniteTransition(label = "haloPhase")
        phaseTransition.animateFloat(
            initialValue = 0f,
            targetValue = (2.0 * PI).toFloat(),
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 3600, easing = LinearEasing),
                repeatMode = RepeatMode.Restart
            ),
            label = "haloPhaseAngle"
        )
    } else {
        remember { mutableFloatStateOf(0f) }
    }

    HeroHaloCanvas(
        haloColor = haloColor,
        accent2 = accent2,
        isConnected = isConnected,
        isLocallyMuted = isLocallyMuted,
        phaseProvider = { haloPhaseState.value },
        energyProvider = { smoothEnergyState.value },
        leftProvider = { smoothLState.value },
        rightProvider = { smoothRState.value }
    )
}

@Composable
private fun HeroStereoVuStrip(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    isDtxSilent: Boolean
) {
    val vuPair = if (isConnected && !isLocallyMuted && !isDtxSilent) {
        val pair by remember(telemetryFlow) {
            telemetryFlow
                .map {
                    it.stereoVuLeft.toInt().coerceIn(0, 100) to
                        it.stereoVuRight.toInt().coerceIn(0, 100)
                }
                .distinctUntilChanged()
        }.collectAsState(
            initial = telemetryFlow.value.let {
                it.stereoVuLeft.toInt().coerceIn(0, 100) to
                    it.stereoVuRight.toInt().coerceIn(0, 100)
            }
        )
        pair
    } else {
        0 to 0
    }
    val vuLeftRaw = vuPair.first
    val vuRightRaw = vuPair.second
    val smoothLState: State<Float> = animateFloatAsState(
        targetValue = vuLeftRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuStripL"
    )
    val smoothRState: State<Float> = animateFloatAsState(
        targetValue = vuRightRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuStripR"
    )
    Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
        StereoVuBarRow(label = "L", levelProvider = { smoothLState.value }, rawPct = vuLeftRaw)
        StereoVuBarRow(label = "R", levelProvider = { smoothRState.value }, rawPct = vuRightRaw)
    }
}

@Composable
internal fun HeroAudioHaloCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    gamingLock: Boolean,
    dolbyEffects: Boolean,
    activeOutputRoute: String,
    channelRole: Int,
    onDoubleTapMute: () -> Unit,
    onOpenRouteProfile: () -> Unit,
    onOpenSpatial: () -> Unit,
    onClearLocalMute: () -> Unit,
    onSwitchToUsbDirect: () -> Unit,
    onOpenManualPin: () -> Unit,
    auraRgb: Int? = null
) {
    val tokens = LocalStudioTokens.current
    val slice by remember(telemetryFlow) {
        telemetryFlow.map { it.toHeroCardSlice() }.distinctUntilChanged()
    }.collectAsState(initial = telemetryFlow.value.toHeroCardSlice())

    // 5-second No-Audio Watchdog when connected with 0 received packets
    var noAudioWatchdog by remember { mutableStateOf(false) }
    LaunchedEffect(isConnected, !slice.hasRxPackets) {
        if (isConnected && !slice.hasRxPackets) {
            delay(5000)
            noAudioWatchdog = true
        } else {
            noAudioWatchdog = false
        }
    }

    val estMs = slice.estimatedLatencyTenthsMs / 10.0
    val routeLabel = when {
        activeOutputRoute == "Bluetooth" && slice.btMs > 0L -> "BT A2DP (+${slice.btMs}ms)"
        activeOutputRoute == "Bluetooth" -> "BT A2DP"
        dolbyEffects -> "$activeOutputRoute · Dolby"
        activeOutputRoute == "USB" -> "USB DAC"
        else -> activeOutputRoute
    }
    val lossText = if (slice.lossTenthsPct == 0) "0%" else "${"%.1f".format(slice.lossTenthsPct / 10.0)}%"
    val codecTag = when (slice.codecMode.toInt()) {
        0, 1 -> "BIT-PERFECT"
        2, 4 -> "OPUS"
        3 -> "DTX STANDBY"
        else -> "WIRE V3"
    }
    val subStatus = when {
        !isConnected -> "STANDBY"
        isLocallyMuted -> "LOCAL MUTED"
        slice.authRejected -> "PIN REJECTED"
        slice.isDtxSilent || slice.codecMode == 3L -> "DTX STANDBY"
        else -> "$codecTag · $lossText"
    }
    val haloColor = when {
        !isConnected -> tokens.textMuted
        isLocallyMuted -> tokens.warn
        slice.authRejected -> tokens.danger
        auraRgb != null -> Color(auraRgb or (0xFF shl 24))
        else -> tokens.accent
    }
    val useSecondaryHaloColor = isConnected && !isLocallyMuted && !slice.authRejected
    val latestOnDoubleTapMute by rememberUpdatedState(onDoubleTapMute)

    FlagshipCard(
        modifier = Modifier.pointerInput(Unit) {
            detectTapGestures(onDoubleTap = { latestOnDoubleTapMute() })
        },
        contentPadding = 14.dp,
        contentSpacing = 10.dp
    ) {
        // Top Route Chip (clickable) + Spatial Pill + Codec Badge
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.surface2,
                border = BorderStroke(1.dp, tokens.borderHair),
                modifier = Modifier
                    .weight(1f, fill = false)
                    .heightIn(min = 36.dp)
                    .semantics(mergeDescendants = true) {
                        role = Role.Button
                        contentDescription = "Audio output route: $routeLabel. Open route profile"
                    }
                    .clickable { onOpenRouteProfile() }
            ) {
                Box(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        text = "$routeLabel ▾",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }

            Spacer(Modifier.width(6.dp))

            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.accentSoft,
                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f)),
                    modifier = Modifier
                        .heightIn(min = 36.dp)
                        .semantics(mergeDescendants = true) {
                            role = Role.Button
                            contentDescription = "Spatial channel ${channelRoleCode(channelRole)}, group delay ${slice.groupDelayMs} milliseconds. Open 2D Room Stage"
                        }
                        .clickable { onOpenSpatial() }
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = "${channelRoleCode(channelRole)} · ${slice.groupDelayMs}ms",
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold,
                                fontFeatureSettings = "tnum"
                            ),
                            color = tokens.accent,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.surface2,
                    border = BorderStroke(1.dp, tokens.borderHair),
                    modifier = Modifier.heightIn(min = 36.dp)
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 9.dp, vertical = 6.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = liveCodecModeName(slice.codecMode),
                            fontSize = 10.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
            }
        }

        // Reactive 52-Bar Radial Spectrum Halo (draw-phase deferred reads)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(162.dp),
            contentAlignment = Alignment.Center
        ) {
            HeroHaloVisualizerLayer(
                telemetryFlow = telemetryFlow,
                haloColor = haloColor,
                accent2 = if (useSecondaryHaloColor) tokens.accent2 else haloColor,
                isConnected = isConnected,
                isLocallyMuted = isLocallyMuted,
                isDtxSilent = slice.isDtxSilent,
                codecMode = slice.codecMode
            )

            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                modifier = Modifier.padding(horizontal = 16.dp)
            ) {
                Text(
                    text = if (isConnected) "%.1f".format(estMs) else "--.-",
                    style = MaterialTheme.typography.headlineMedium.copy(
                        fontSize = 26.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.ExtraBold,
                        fontFeatureSettings = "tnum"
                    ),
                    color = tokens.textPrimary,
                    maxLines = 1
                )
                Text(
                    text = "MS TOTAL",
                    fontSize = 9.sp,
                    fontWeight = FontWeight.Bold,
                    letterSpacing = 1.4.sp,
                    color = tokens.textSecondary,
                    maxLines = 1
                )
                Spacer(Modifier.height(3.dp))
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.surface2
                ) {
                    Text(
                        text = subStatus,
                        fontSize = 9.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        color = haloColor,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp)
                    )
                }
            }
        }

        // Compact live status badges: Host Volume, Prebuffer readiness, and 5ms Gaming Lock
        if (isConnected || gamingLock) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
                verticalAlignment = Alignment.CenterVertically
            ) {
                if (isConnected) {
                    val hostVolClamped = slice.hostVolumePct
                    val prebufReady = slice.prebufferReady
                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = tokens.surface2,
                        border = BorderStroke(1.dp, tokens.borderHair)
                    ) {
                        Text(
                            text = "Vol ${hostVolClamped}%",
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.SemiBold,
                                fontFeatureSettings = "tnum"
                            ),
                            color = tokens.textSecondary,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                        )
                    }
                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = if (prebufReady) tokens.accentSoft else tokens.warnSoft,
                        border = BorderStroke(
                            1.dp,
                            (if (prebufReady) tokens.accent else tokens.warn).copy(alpha = 0.40f)
                        )
                    ) {
                        Text(
                            text = if (prebufReady) "READY" else "FILLING",
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold
                            ),
                            color = if (prebufReady) tokens.accent else tokens.warn,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                        )
                    }
                }
                if (gamingLock) {
                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = tokens.accentSoft,
                        border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.45f))
                    ) {
                        Text(
                            text = "GAMING",
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold
                            ),
                            color = tokens.accent,
                            maxLines = 1,
                            modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                        )
                    }
                }
            }
        }

        // Stacked Latency Budget Bar (PKT · BUF · DAC · BT) — isolated leaf collector
        if (isConnected) {
            HeroLatencyBudgetBar(
                telemetryFlow = telemetryFlow,
                tokens = tokens
            )
        }

        // Dual Stereo Precision VU Strip (isolated 16.6 Hz leaf collector)
        HeroStereoVuStrip(
            telemetryFlow = telemetryFlow,
            isConnected = isConnected,
            isLocallyMuted = isLocallyMuted,
            isDtxSilent = slice.isDtxSilent
        )

        // 5-second No-Audio Watchdog Banner
        AnimatedVisibility(visible = noAudioWatchdog && isConnected) {
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = tokens.warnSoft,
                border = BorderStroke(1.dp, tokens.warn.copy(alpha = 0.45f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(
                    modifier = Modifier.padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text(
                        text = "No audio received yet — check PC firewall, PIN, or switch to USB ADB.",
                        fontSize = 11.sp,
                        color = tokens.warn
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Surface(
                            shape = RoundedCornerShape(10.dp),
                            color = tokens.surface2,
                            border = BorderStroke(1.dp, tokens.borderHair),
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clickable { onSwitchToUsbDirect() }
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Usb,
                                    contentDescription = null,
                                    tint = tokens.accent,
                                    modifier = Modifier.size(14.dp)
                                )
                                Spacer(Modifier.width(4.dp))
                                Text(
                                    text = "USB ADB",
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.textPrimary,
                                    maxLines = 1
                                )
                            }
                        }
                        Surface(
                            shape = RoundedCornerShape(10.dp),
                            color = tokens.warn,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 44.dp)
                                .clickable { onOpenManualPin() }
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 8.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = "Enter PIN",
                                    fontSize = 11.sp,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.onWarn,
                                    maxLines = 1
                                )
                            }
                        }
                    }
                }
            }
        }

        // Link Lost Banner (packets previously arrived, now stalled >= 3s outside DTX)
        AnimatedVisibility(visible = isConnected && slice.hasRxPackets && slice.hostSilenceSecShown >= 3L && !slice.isDtxSilent) {
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = tokens.warnSoft,
                border = BorderStroke(1.dp, tokens.warn.copy(alpha = 0.4f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Text(
                    text = "Host link silent for ${slice.hostSilenceSecShown}s — waiting for audio packets…",
                    fontSize = 11.sp,
                    color = tokens.warn,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 8.dp)
                )
            }
        }

        // Inline Local Mute Recovery Banner
        if (isConnected && isLocallyMuted) {
            Surface(
                shape = RoundedCornerShape(12.dp),
                color = tokens.warnSoft,
                border = BorderStroke(1.dp, tokens.warn.copy(alpha = 0.45f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Audio muted locally (double-tap halo or tap Unmute)",
                        fontSize = 11.sp,
                        color = tokens.warn,
                        modifier = Modifier.weight(1f)
                    )
                    Spacer(Modifier.width(8.dp))
                    Button(
                        onClick = onClearLocalMute,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = tokens.warn,
                            contentColor = tokens.onWarn
                        ),
                        shape = RoundedCornerShape(10.dp),
                        modifier = Modifier
                            .heightIn(min = 44.dp)
                            .semantics {
                                contentDescription = "Unmute local audio output"
                            }
                    ) {
                        Text("Unmute", fontSize = 11.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
        }
    }
}

@Composable
private fun HeroHaloCanvas(
    haloColor: Color,
    accent2: Color,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    phaseProvider: () -> Float,
    energyProvider: () -> Float,
    leftProvider: () -> Float,
    rightProvider: () -> Float
) {
    Spacer(
        modifier = Modifier
            .size(160.dp)
            .drawWithCache {
                if (size.minDimension <= 0f) {
                    return@drawWithCache onDrawBehind {}
                }
                val center = Offset(size.width / 2f, size.height / 2f)
                val innerOrbRadius = size.minDimension * 0.29f
                val barStartRadius = size.minDimension * 0.325f
                val outerGuideRadius = size.minDimension * 0.40f
                val maxBarLen = size.minDimension * 0.145f
                val glowRadius = (size.minDimension * 0.68f).coerceAtLeast(1f)
                val glowBrush = Brush.radialGradient(
                    0.0f to haloColor,
                    0.50f to haloColor.copy(alpha = haloColor.alpha * 0.45f),
                    1.0f to Color.Transparent,
                    center = center,
                    radius = glowRadius
                )
                val outerGuideStroke = Stroke(width = 1.dp.toPx())
                val innerOrbStroke = Stroke(width = 2.dp.toPx())
                val minBarPx = 2.5.dp.toPx()
                val barStrokePx = 2.2.dp.toPx()

                onDrawBehind {
                    val activePhase = if (isConnected && !isLocallyMuted) phaseProvider() else 0f
                    val smoothEnergy = energyProvider()
                    val smoothL = leftProvider()
                    val smoothR = rightProvider()
                    val glowAlpha = (0.32f + 0.38f * smoothEnergy).coerceIn(0f, 0.85f)

                    // Ambient glow
                    drawCircle(
                        brush = glowBrush,
                        radius = glowRadius,
                        center = center,
                        alpha = glowAlpha
                    )

                    // Subtle outer guide ring
                    drawCircle(
                        color = Color.White.copy(alpha = 0.06f),
                        radius = outerGuideRadius,
                        center = center,
                        style = outerGuideStroke
                    )

                    // 52 radial spectrum bars driven by real L/R VU
                    for (i in 0 until HALO_BAR_COUNT) {
                        val cosA = HALO_COS[i]
                        val sinA = HALO_SIN[i]
                        val channelEnergy = if (cosA < 0f) {
                            (smoothL * 0.8f + smoothEnergy * 0.2f).coerceIn(0.04f, 1f)
                        } else {
                            (smoothR * 0.8f + smoothEnergy * 0.2f).coerceIn(0.04f, 1f)
                        }
                        val wave = 0.5f + 0.5f *
                            sin(activePhase * 2.5f + i * 0.42f) *
                            cos(activePhase * 1.4f - i * 0.19f)
                        val mag = minBarPx + wave * maxBarLen * if (isConnected && !isLocallyMuted) channelEnergy else 0.08f
                        val r0 = barStartRadius
                        val r1 = barStartRadius + mag
                        val barColor = if (i % 2 == 0) haloColor else accent2
                        drawLine(
                            color = barColor.copy(alpha = (0.28f + 0.72f * wave).coerceIn(0f, 1f)),
                            start = Offset(center.x + cosA * r0, center.y + sinA * r0),
                            end = Offset(center.x + cosA * r1, center.y + sinA * r1),
                            strokeWidth = barStrokePx,
                            cap = StrokeCap.Round
                        )
                    }

                    // Inner accent ring pulsing with VU level
                    drawCircle(
                        color = haloColor.copy(alpha = (0.28f + 0.35f * smoothL).coerceIn(0f, 1f)),
                        radius = innerOrbRadius,
                        center = center,
                        style = innerOrbStroke
                    )
                }
            }
    )
}

@Composable
private fun StereoVuBarRow(
    label: String,
    levelProvider: () -> Float,
    rawPct: Int
) {
    val tokens = LocalStudioTokens.current
    val barBrush = remember(tokens.accent, tokens.accent2) {
        Brush.horizontalGradient(listOf(tokens.accent, tokens.accent2))
    }
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        Text(
            text = label,
            fontSize = 10.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.Bold,
            color = tokens.textMuted,
            modifier = Modifier.width(12.dp)
        )
        Canvas(
            modifier = Modifier
                .weight(1f)
                .height(6.dp)
        ) {
            val radius = CornerRadius(size.height / 2f, size.height / 2f)
            drawRoundRect(
                color = tokens.surface3,
                size = size,
                cornerRadius = radius
            )
            val fillW = (size.width * levelProvider().coerceIn(0f, 1f)).coerceAtLeast(0f)
            if (fillW > 0.5f) {
                drawRoundRect(
                    brush = barBrush,
                    size = Size(fillW, size.height),
                    cornerRadius = radius
                )
            }
        }
        Text(
            text = vuPctToDbLabel(rawPct),
            style = MaterialTheme.typography.labelSmall.copy(
                fontSize = 10.sp,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = "tnum"
            ),
            color = tokens.textSecondary,
            maxLines = 1,
            modifier = Modifier.width(50.dp)
        )
    }
}

