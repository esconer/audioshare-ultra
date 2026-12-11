package com.audioshare.ultra.ui

import android.content.pm.PackageManager
import android.os.Build
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.animation.core.LinearEasing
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
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ShowChart
import androidx.compose.material.icons.automirrored.rounded.VolumeOff
import androidx.compose.material.icons.automirrored.rounded.VolumeUp
import androidx.compose.material.icons.rounded.Adjust
import androidx.compose.material.icons.rounded.Bedtime
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.Mic
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Podcasts
import androidx.compose.material.icons.rounded.QrCode
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.SkipNext
import androidx.compose.material.icons.rounded.SkipPrevious
import androidx.compose.material.icons.rounded.Tune
import androidx.compose.material.icons.rounded.WarningAmber
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.ln
import kotlin.math.pow
import kotlin.math.roundToInt
import kotlin.math.sin

internal fun liveCodecModeName(mode: Long): String = when (mode.toInt()) {
    0 -> "LOSSLESS LPC"
    1 -> "RAW PCM16"
    2 -> "OPUS VBR"
    3 -> "DTX STANDBY"
    4 -> "OPUS RLD"
    else -> "WIRE V3"
}

private fun vuPctToDbLabel(pct: Int): String {
    if (pct <= 1) return "-∞ dB"
    val db = (20.0 * ln(pct / 100.0) / ln(10.0)).coerceIn(-48.0, 0.0)
    return "${"%.1f".format(db)} dB"
}

@Composable
fun LiveStageScreen(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostLabel: String,
    hostAddress: String,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    isRemotePlaying: Boolean,
    wireProtocolMismatch: Boolean,
    onDismissProtocolMismatch: () -> Unit,
    latencyDebug: Boolean,
    sleepRemainingMins: Int,
    activeSpace: Int, // 0 = Listen, 1 = Broadcast (Camera omitted for v1.1)
    channelRole: Int,
    qualityMode: Int,
    preampGainDb: Float,
    dolbyEffects: Boolean,
    activeOutputRoute: String,
    sharePhoneMic: Boolean,
    isMicMuted: Boolean,
    castPhoneInternalAudio: Boolean,
    partySilenceWarning: Boolean,
    partyCapturePackages: Set<String>,
    partyCodecProfile: Int,
    partyBitrateKbps: Int,
    forwardPartyToPc: Boolean,
    muteHostSpeakerInParty: Boolean,
    onSelectSpace: (Int) -> Unit,
    onExportSnapshotWav: () -> Unit,
    onToggleHud: () -> Unit,
    onCycleSleepTimer: () -> Unit,
    onDisconnect: () -> Unit,
    onToggleMute: () -> Unit,
    onClearLocalMute: () -> Unit,
    onPrevTrack: () -> Unit,
    onPlayPause: () -> Unit,
    onNextTrack: () -> Unit,
    onPreampChanged: (Float) -> Unit,
    onPreampFinished: () -> Unit,
    onSelectQuickQuality: (mode: Int, mediaCmd: Int) -> Unit,
    onOpenRouteProfile: () -> Unit,
    onTogglePhoneMic: (Boolean) -> Unit,
    onToggleMicMute: () -> Unit,
    onSetMicMuted: (Boolean) -> Unit,
    onDjDuckStart: () -> Unit,
    onDjDuckEnd: () -> Unit,
    onTogglePartyCast: (Boolean) -> Unit,
    onPartySilenceWarning: (Boolean) -> Unit,
    onOpenAppPicker: () -> Unit,
    onShowPartyQr: () -> Unit,
    onSelectPartyCodec: (profile: Int) -> Unit,
    onSelectPartyBitrate: (kbps: Int) -> Unit,
    onToggleForwardPartyPc: (Boolean) -> Unit,
    onToggleMuteLocalParty: (Boolean) -> Unit,
    onOpenSpatialSheet: () -> Unit,
    onOpenEqSheet: () -> Unit,
    onOpenTelemetrySheet: () -> Unit,
    onOpenProSheet: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current

    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 14.dp, vertical = 6.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        // v2 -> v3 Protocol Mismatch Banner (dismissible)
        AnimatedVisibility(visible = wireProtocolMismatch) {
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = tokens.dangerSoft,
                border = BorderStroke(1.dp, tokens.danger.copy(alpha = 0.42f)),
                modifier = Modifier.fillMaxWidth()
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 9.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Icon(
                        imageVector = Icons.Rounded.WarningAmber,
                        contentDescription = null,
                        tint = tokens.danger,
                        modifier = Modifier.size(18.dp)
                    )
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "Legacy Wire v2 Host Detected",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Bold,
                            color = tokens.dangerText
                        )
                        Text(
                            text = "Host uses legacy Wire v2 (v1.0, 0xA4) — update PC app to v1.1 (0xA5).",
                            fontSize = 10.sp,
                            color = tokens.dangerText.copy(alpha = 0.85f)
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(26.dp)
                            .clip(CircleShape)
                            .background(tokens.danger.copy(alpha = 0.16f))
                            .border(1.dp, tokens.danger.copy(alpha = 0.35f), CircleShape)
                            .clickable { onDismissProtocolMismatch() },
                        contentAlignment = Alignment.Center
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Close,
                            contentDescription = "Dismiss protocol warning",
                            tint = tokens.dangerText,
                            modifier = Modifier.size(14.dp)
                        )
                    }
                }
            }
        }

        // Compact Top Live Status Bar
        LiveTopStatusBar(
            telemetryFlow = telemetryFlow,
            hostLabel = hostLabel,
            isConnected = isConnected,
            latencyDebug = latencyDebug,
            sleepRemainingMins = sleepRemainingMins,
            onOpenTelemetry = onOpenTelemetrySheet,
            onExportSnapshotWav = onExportSnapshotWav,
            onToggleHud = onToggleHud,
            onCycleSleepTimer = onCycleSleepTimer,
            onDisconnect = onDisconnect
        )

        // Optional Monospace Live HUD Strip
        if (latencyDebug) {
            LiveHudStrip(telemetryFlow = telemetryFlow)
        }

        // 2-Space Directional Rail: Listen + Broadcast ONLY (Camera deferred)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .flagshipSurface(shape = RoundedCornerShape(tokens.cardRadius), elevation = 6.dp)
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(4.dp),
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                SpaceRailTab(
                    label = "Listen",
                    selected = activeSpace == 0,
                    onClick = { onSelectSpace(0) },
                    modifier = Modifier.weight(1f)
                )
                SpaceRailTab(
                    label = "Broadcast",
                    selected = activeSpace == 1,
                    onClick = { onSelectSpace(1) },
                    modifier = Modifier.weight(1f)
                )
            }
        }

        // Adaptive Body: Single column on Phone, 2-Column Split on Tablet / Foldable (>= 600dp)
        BoxWithConstraints(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
        ) {
            val isTablet = maxWidth >= 600.dp

            AnimatedContent(
                targetState = activeSpace,
                transitionSpec = {
                    val dir = if (targetState > initialState) 1 else -1
                    (slideInHorizontally(tween(220)) { it / 8 * dir } + fadeIn(tween(200)))
                        .togetherWith(slideOutHorizontally(tween(180)) { -it / 8 * dir } + fadeOut(tween(150)))
                },
                label = "spaceContentTransition"
            ) { space ->
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                if (space == 0) {
                    if (isTablet) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.Top
                        ) {
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                HeroAudioHaloCard(
                                    telemetryFlow = telemetryFlow,
                                    isConnected = isConnected,
                                    isLocallyMuted = isLocallyMuted,
                                    dolbyEffects = dolbyEffects,
                                    activeOutputRoute = activeOutputRoute,
                                    channelRole = channelRole,
                                    onDoubleTapMute = {
                                        haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                        onToggleMute()
                                    },
                                    onOpenRouteProfile = onOpenRouteProfile,
                                    onOpenSpatial = onOpenSpatialSheet,
                                    onClearLocalMute = onClearLocalMute
                                )
                            }
                            Column(
                                modifier = Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                StreamFeelCard(
                                    qualityMode = qualityMode,
                                    onSelectQuickQuality = onSelectQuickQuality,
                                    onOpenPro = onOpenProSheet
                                )
                                MasterVolumeTransportCard(
                                    preampGainDb = preampGainDb,
                                    isLocallyMuted = isLocallyMuted,
                                    isRemotePlaying = isRemotePlaying,
                                    onPreampChanged = onPreampChanged,
                                    onPreampFinished = onPreampFinished,
                                    onToggleMute = onToggleMute,
                                    onPrev = onPrevTrack,
                                    onPlayPause = onPlayPause,
                                    onNext = onNextTrack
                                )
                            }
                        }
                    } else {
                        HeroAudioHaloCard(
                            telemetryFlow = telemetryFlow,
                            isConnected = isConnected,
                            isLocallyMuted = isLocallyMuted,
                            dolbyEffects = dolbyEffects,
                            activeOutputRoute = activeOutputRoute,
                            channelRole = channelRole,
                            onDoubleTapMute = {
                                haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                onToggleMute()
                            },
                            onOpenRouteProfile = onOpenRouteProfile,
                            onOpenSpatial = onOpenSpatialSheet,
                            onClearLocalMute = onClearLocalMute
                        )
                        StreamFeelCard(
                            qualityMode = qualityMode,
                            onSelectQuickQuality = onSelectQuickQuality,
                            onOpenPro = onOpenProSheet
                        )
                        MasterVolumeTransportCard(
                            preampGainDb = preampGainDb,
                            isLocallyMuted = isLocallyMuted,
                            isRemotePlaying = isRemotePlaying,
                            onPreampChanged = onPreampChanged,
                            onPreampFinished = onPreampFinished,
                            onToggleMute = onToggleMute,
                            onPrev = onPrevTrack,
                            onPlayPause = onPlayPause,
                            onNext = onNextTrack
                        )
                    }
                } else {
                    // SPACE B: BROADCAST (Wireless PC Mic + Party Mode — only real backed controls)
                    if (isTablet) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                            verticalAlignment = Alignment.Top
                        ) {
                            WirelessMicCard(
                                telemetryFlow = telemetryFlow,
                                hostAddress = hostAddress,
                                sharePhoneMic = sharePhoneMic,
                                isMicMuted = isMicMuted,
                                enabled = !castPhoneInternalAudio,
                                onTogglePhoneMic = onTogglePhoneMic,
                                onToggleMicMute = onToggleMicMute,
                                onSetMicMuted = onSetMicMuted,
                                modifier = Modifier.weight(1f)
                            )
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                PartyBroadcastCard(
                                    telemetryFlow = telemetryFlow,
                                    hostAddress = hostAddress,
                                    sharePhoneMic = sharePhoneMic,
                                    castPhoneInternalAudio = castPhoneInternalAudio,
                                    partySilenceWarning = partySilenceWarning,
                                    partyCapturePackages = partyCapturePackages,
                                    partyCodecProfile = partyCodecProfile,
                                    partyBitrateKbps = partyBitrateKbps,
                                    forwardPartyToPc = forwardPartyToPc,
                                    muteHostSpeakerInParty = muteHostSpeakerInParty,
                                    onTogglePartyCast = onTogglePartyCast,
                                    onPartySilenceWarning = onPartySilenceWarning,
                                    onOpenAppPicker = onOpenAppPicker,
                                    onShowPartyQr = onShowPartyQr,
                                    onDjDuckStart = onDjDuckStart,
                                    onDjDuckEnd = onDjDuckEnd,
                                    onSelectPartyCodec = onSelectPartyCodec,
                                    onSelectPartyBitrate = onSelectPartyBitrate,
                                    onToggleForwardPartyPc = onToggleForwardPartyPc,
                                    onToggleMuteLocalParty = onToggleMuteLocalParty,
                                    modifier = Modifier.weight(1f)
                                )
                            }
                        }
                    } else {
                        WirelessMicCard(
                            telemetryFlow = telemetryFlow,
                            hostAddress = hostAddress,
                            sharePhoneMic = sharePhoneMic,
                            isMicMuted = isMicMuted,
                            enabled = !castPhoneInternalAudio,
                            onTogglePhoneMic = onTogglePhoneMic,
                            onToggleMicMute = onToggleMicMute,
                            onSetMicMuted = onSetMicMuted
                        )
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                            PartyBroadcastCard(
                                telemetryFlow = telemetryFlow,
                                hostAddress = hostAddress,
                                sharePhoneMic = sharePhoneMic,
                                castPhoneInternalAudio = castPhoneInternalAudio,
                                partySilenceWarning = partySilenceWarning,
                                partyCapturePackages = partyCapturePackages,
                                partyCodecProfile = partyCodecProfile,
                                partyBitrateKbps = partyBitrateKbps,
                                forwardPartyToPc = forwardPartyToPc,
                                muteHostSpeakerInParty = muteHostSpeakerInParty,
                                onTogglePartyCast = onTogglePartyCast,
                                onPartySilenceWarning = onPartySilenceWarning,
                                onOpenAppPicker = onOpenAppPicker,
                                onShowPartyQr = onShowPartyQr,
                                onDjDuckStart = onDjDuckStart,
                                onDjDuckEnd = onDjDuckEnd,
                                onSelectPartyCodec = onSelectPartyCodec,
                                onSelectPartyBitrate = onSelectPartyBitrate,
                                onToggleForwardPartyPc = onToggleForwardPartyPc,
                                onToggleMuteLocalParty = onToggleMuteLocalParty
                            )
                        }
                    }
                }
                Spacer(Modifier.height(4.dp))
            }
            }
        }

        // 4-Button Quick Action Dock (Room 2D, Tune & EQ, Telemetry, Pro)
        QuickActionDock(
            onOpenSpatial = onOpenSpatialSheet,
            onOpenEq = onOpenEqSheet,
            onOpenTelemetry = onOpenTelemetrySheet,
            onOpenPro = onOpenProSheet
        )
    }
}

@Composable
private fun LiveTopStatusBar(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostLabel: String,
    isConnected: Boolean,
    latencyDebug: Boolean,
    sleepRemainingMins: Int,
    onOpenTelemetry: () -> Unit,
    onExportSnapshotWav: () -> Unit,
    onToggleHud: () -> Unit,
    onCycleSleepTimer: () -> Unit,
    onDisconnect: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()
    val estMs = t.estimatedLatencyTenthsMs / 10.0
    val dotColor = when {
        !isConnected -> tokens.textMuted
        t.authErrors > 5L -> tokens.danger
        t.hostSilenceSec >= 3L -> tokens.warn
        else -> tokens.accent
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        // Host Pill
        Box(
            modifier = Modifier
                .weight(1f, fill = false)
                .flagshipSurface(shape = CircleShape, elevation = 4.dp)
                .clickable { onOpenTelemetry() }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                PulsingStatusDot(active = isConnected, color = dotColor)
                Text(
                    text = hostLabel,
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false)
                )
                if (isConnected) {
                    Text(
                        text = "${"%.1f".format(estMs)}ms",
                        style = MaterialTheme.typography.labelSmall.copy(
                            fontSize = 10.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            fontFeatureSettings = "tnum"
                        ),
                        color = tokens.accent
                    )
                }
            }
        }

        Spacer(Modifier.width(6.dp))

        Row(
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            // 30s Replay Clip Snapshot button
            Box(
                modifier = Modifier
                    .flagshipSurface(shape = CircleShape, elevation = 4.dp)
                    .clickable { onExportSnapshotWav() }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .size(6.dp)
                            .clip(CircleShape)
                            .background(tokens.danger)
                    )
                    Text(
                        text = "30s",
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Bold,
                        color = tokens.dangerText
                    )
                }
            }

            // HUD Toggle
            Box(
                modifier = (
                    if (latencyDebug) {
                        Modifier
                            .clip(CircleShape)
                            .background(tokens.accentSoft)
                            .border(1.dp, tokens.accent.copy(alpha = 0.45f), CircleShape)
                    } else {
                        Modifier.flagshipSurface(shape = CircleShape, elevation = 4.dp)
                    }
                ).clickable { onToggleHud() }
            ) {
                Text(
                    text = "HUD",
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    color = if (latencyDebug) tokens.accent else tokens.textSecondary,
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp)
                )
            }

            // Sleep Timer Cycle Pill
            Box(
                modifier = (
                    if (sleepRemainingMins > 0) {
                        Modifier
                            .clip(CircleShape)
                            .background(tokens.accentSoft)
                            .border(1.dp, tokens.accent.copy(alpha = 0.45f), CircleShape)
                    } else {
                        Modifier.flagshipSurface(shape = CircleShape, elevation = 4.dp)
                    }
                ).clickable { onCycleSleepTimer() }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(3.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Bedtime,
                        contentDescription = "Sleep Timer",
                        tint = if (sleepRemainingMins > 0) tokens.accent else tokens.textSecondary,
                        modifier = Modifier.size(12.dp)
                    )
                    Text(
                        text = if (sleepRemainingMins > 0) "${sleepRemainingMins}m" else "Off",
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        color = if (sleepRemainingMins > 0) tokens.accent else tokens.textSecondary
                    )
                }
            }

            // Stop / Disconnect Pill
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.dangerSoft,
                border = BorderStroke(1.dp, tokens.danger.copy(alpha = 0.35f)),
                modifier = Modifier.clickable { onDisconnect() }
            ) {
                Text(
                    text = "Stop",
                    fontSize = 10.sp,
                    fontWeight = FontWeight.Bold,
                    color = tokens.dangerText,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                )
            }
        }
    }
}

@Composable
private fun LiveHudStrip(telemetryFlow: StateFlow<TelemetrySnapshot>) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()
    val estMs = t.estimatedLatencyTenthsMs / 10.0
    val jitMs = t.jitterUs / 1000.0
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = tokens.phoneBg.copy(alpha = 0.9f),
        border = BorderStroke(1.dp, tokens.borderStrong),
        modifier = Modifier.fillMaxWidth()
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Text(
                text = "LAT ${"%.1f".format(estMs)}ms · JIT ${"%.1f".format(jitMs)}ms",
                fontSize = 10.sp,
                fontFamily = FontFamily.Monospace,
                color = tokens.accent
            )
            Text(
                text = "FEC/PLC ${t.fecHealed}/${t.wsolaPlc} · ${if (t.clockDriftPpm >= 0) "+" else ""}${t.clockDriftPpm} ppm",
                fontSize = 10.sp,
                fontFamily = FontFamily.Monospace,
                color = tokens.accent
            )
        }
    }
}

@Composable
private fun SpaceRailTab(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val tabShape = RoundedCornerShape(16.dp)
    val bgColor by animateColorAsState(
        targetValue = if (selected) tokens.accent else Color.Transparent,
        animationSpec = tween(durationMillis = 220),
        label = "spaceTabBg"
    )
    val fgColor by animateColorAsState(
        targetValue = if (selected) tokens.onAccent else tokens.textSecondary,
        animationSpec = tween(durationMillis = 220),
        label = "spaceTabFg"
    )
    Box(
        modifier = modifier
            .then(
                if (selected) {
                    Modifier.shadow(
                        elevation = 8.dp,
                        shape = tabShape,
                        ambientColor = tokens.accentGlow,
                        spotColor = tokens.accentGlow
                    )
                } else {
                    Modifier
                }
            )
            .clip(tabShape)
            .background(bgColor)
            .clickable { onClick() }
            .padding(vertical = 8.dp),
        contentAlignment = Alignment.Center
    ) {
        Text(
            text = label,
            fontSize = 12.sp,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
            color = fgColor
        )
    }
}

@Composable
private fun HeroAudioHaloCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    dolbyEffects: Boolean,
    activeOutputRoute: String,
    channelRole: Int,
    onDoubleTapMute: () -> Unit,
    onOpenRouteProfile: () -> Unit,
    onOpenSpatial: () -> Unit,
    onClearLocalMute: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val t by telemetryFlow.collectAsState()

    val vuLeftRaw = if (isConnected && !isLocallyMuted && t.dtxSilent == 0L) {
        t.stereoVuLeft.toInt().coerceIn(0, 100)
    } else 0
    val vuRightRaw = if (isConnected && !isLocallyMuted && t.dtxSilent == 0L) {
        t.stereoVuRight.toInt().coerceIn(0, 100)
    } else 0
    val vuAvg = ((vuLeftRaw + vuRightRaw) / 2f) / 100f

    val smoothEnergy by animateFloatAsState(
        targetValue = vuAvg.coerceIn(0f, 1f),
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMediumLow),
        label = "haloEnergy"
    )
    val smoothL by animateFloatAsState(
        targetValue = vuLeftRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuL"
    )
    val smoothR by animateFloatAsState(
        targetValue = vuRightRaw / 100f,
        animationSpec = spring(dampingRatio = 0.78f, stiffness = Spring.StiffnessMedium),
        label = "vuR"
    )

    val phaseTransition = rememberInfiniteTransition(label = "haloPhase")
    val haloPhase by phaseTransition.animateFloat(
        initialValue = 0f,
        targetValue = (2.0 * PI).toFloat(),
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 3600, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "haloPhaseAngle"
    )

    val estMs = t.estimatedLatencyTenthsMs / 10.0
    val routeLabel = when {
        t.btMs > 0L -> "BT A2DP (+${t.btMs}ms)"
        dolbyEffects -> "$activeOutputRoute · Dolby"
        activeOutputRoute == "USB" -> "USB DAC"
        else -> activeOutputRoute
    }
    val totalFrames = (t.rxPackets + t.wsolaPlc).coerceAtLeast(1L)
    val lossPct = if (t.rxPackets == 0L) 0.0 else (t.wsolaPlc.toDouble() / totalFrames.toDouble()) * 100.0
    val lossText = if (lossPct < 0.05) "0%" else "${"%.1f".format(lossPct)}%"
    val codecTag = when (t.codecMode.toInt()) {
        0, 1 -> "BIT-PERFECT"
        2, 4 -> "OPUS"
        3 -> "DTX STANDBY"
        else -> "WIRE V3"
    }
    val subStatus = when {
        !isConnected -> "STANDBY"
        isLocallyMuted -> "LOCAL MUTED"
        t.authErrors > 5L -> "PIN REJECTED"
        t.dtxSilent == 1L || t.codecMode == 3L -> "DTX STANDBY"
        else -> "$codecTag · $lossText"
    }
    val haloColor = when {
        !isConnected -> tokens.textMuted
        isLocallyMuted -> tokens.warn
        t.authErrors > 5L -> tokens.danger
        else -> tokens.accent
    }

    FlagshipCard(
        modifier = Modifier.pointerInput(Unit) {
            detectTapGestures(onDoubleTap = { onDoubleTapMute() })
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
                modifier = Modifier.clickable { onOpenRouteProfile() }
            ) {
                Text(
                    text = "$routeLabel ▾",
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary,
                    modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp)
                )
            }

            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.accentSoft,
                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f)),
                    modifier = Modifier.clickable { onOpenSpatial() }
                ) {
                    Text(
                        text = "${channelRoleCode(channelRole)} · ${t.groupDelayMs}ms",
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Bold,
                        color = tokens.accent,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                    )
                }
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.surface2,
                    border = BorderStroke(1.dp, tokens.borderHair)
                ) {
                    Text(
                        text = liveCodecModeName(t.codecMode),
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textSecondary,
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                    )
                }
            }
        }

        // Reactive 52-Bar Radial Spectrum Halo
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .height(162.dp),
            contentAlignment = Alignment.Center
        ) {
            Canvas(modifier = Modifier.size(160.dp)) {
                if (size.minDimension <= 0f) return@Canvas
                val center = Offset(size.width / 2f, size.height / 2f)
                val innerOrbRadius = size.minDimension * 0.29f
                val barStartRadius = size.minDimension * 0.325f
                val outerGuideRadius = size.minDimension * 0.40f
                val maxBarLen = size.minDimension * 0.145f
                val activePhase = if (isConnected && !isLocallyMuted) haloPhase else 0f
                val glowRadius = (size.minDimension * 0.54f).coerceAtLeast(1f)
                val glowAlpha = (0.14f + 0.24f * smoothEnergy).coerceIn(0f, 1f)

                // Ambient glow
                drawCircle(
                    brush = Brush.radialGradient(
                        colors = listOf(
                            haloColor.copy(alpha = glowAlpha),
                            Color.Transparent
                        ),
                        center = center,
                        radius = glowRadius
                    ),
                    radius = glowRadius,
                    center = center
                )

                // Subtle outer guide ring matching prototype 128/320 = 0.40 ratio
                drawCircle(
                    color = Color.White.copy(alpha = 0.06f),
                    radius = outerGuideRadius,
                    center = center,
                    style = Stroke(width = 1.dp.toPx())
                )

                // 52 radial spectrum bars alternating accent / accent2 driven by real L/R VU
                val bars = 52
                val twoPi = (2.0 * PI).toFloat()
                val halfPi = (PI / 2.0).toFloat()
                val minBarPx = 2.5.dp.toPx()
                val barStrokePx = 2.2.dp.toPx()
                for (i in 0 until bars) {
                    val angle = (i.toFloat() / bars) * twoPi - halfPi
                    val cosA = cos(angle)
                    val sinA = sin(angle)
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
                    val barColor = if (i % 2 == 0) haloColor else tokens.accent2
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
                    style = Stroke(width = 2.dp.toPx())
                )
            }

            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(
                    text = if (isConnected) "%.1f".format(estMs) else "--.-",
                    style = MaterialTheme.typography.headlineMedium.copy(
                        fontSize = 26.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.ExtraBold,
                        fontFeatureSettings = "tnum"
                    ),
                    color = tokens.textPrimary
                )
                Text(
                    text = "MS TOTAL",
                    fontSize = 9.sp,
                    fontWeight = FontWeight.Bold,
                    letterSpacing = 1.4.sp,
                    color = tokens.textSecondary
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
                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp)
                    )
                }
            }
        }

        // Dual Stereo Precision VU Strip
        Column(verticalArrangement = Arrangement.spacedBy(5.dp)) {
            StereoVuBarRow(label = "L", level = smoothL, rawPct = vuLeftRaw)
            StereoVuBarRow(label = "R", level = smoothR, rawPct = vuRightRaw)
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
                    Button(
                        onClick = onClearLocalMute,
                        colors = ButtonDefaults.buttonColors(
                            containerColor = tokens.warn,
                            contentColor = Color(0xFF1A1000)
                        ),
                        shape = RoundedCornerShape(10.dp)
                    ) {
                        Text("Unmute", fontSize = 11.sp, fontWeight = FontWeight.Bold)
                    }
                }
            }
        }
    }
}

@Composable
private fun StereoVuBarRow(label: String, level: Float, rawPct: Int) {
    val tokens = LocalStudioTokens.current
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
        Box(
            modifier = Modifier
                .weight(1f)
                .height(6.dp)
                .clip(RoundedCornerShape(999.dp))
                .background(tokens.surface3)
        ) {
            Box(
                modifier = Modifier
                    .fillMaxHeight()
                    .fillMaxWidth(level.coerceIn(0f, 1f))
                    .clip(RoundedCornerShape(999.dp))
                    .background(
                        Brush.horizontalGradient(listOf(tokens.accent, tokens.accent2))
                    )
            )
        }
        Text(
            text = vuPctToDbLabel(rawPct),
            style = MaterialTheme.typography.labelSmall.copy(
                fontSize = 10.sp,
                fontFamily = FontFamily.Monospace,
                fontFeatureSettings = "tnum"
            ),
            color = tokens.textSecondary,
            modifier = Modifier.width(50.dp)
        )
    }
}

@Composable
private fun StreamFeelCard(
    qualityMode: Int,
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
            Text(
                text = "24-Bit / Bitrate ▾",
                fontSize = 11.sp,
                fontWeight = FontWeight.SemiBold,
                color = tokens.accent,
                modifier = Modifier.clickable { onOpenPro() }
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            val pills = listOf(
                Triple("Auto", 0, 1),
                Triple("Lossless", 1, 2),
                Triple("Gaming", 2, 3),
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
                        .clickable {
                            haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                            onSelectQuickQuality(modeIdx, cmd)
                        },
                    shape = RoundedCornerShape(12.dp),
                    color = if (selected) tokens.accentSoft else tokens.unselectedPill,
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
private fun MasterVolumeTransportCard(
    preampGainDb: Float,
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
    FlagshipCard(contentPadding = 12.dp, contentSpacing = 6.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            val safePreamp = if (preampGainDb.isFinite()) preampGainDb.coerceIn(-12f, 24f) else 0f
            val gainPct = (10.0.pow(safePreamp / 20.0) * 100.0).roundToInt().coerceIn(0, 1600)
            Text(
                text = "Master Volume",
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textSecondary
            )
            Text(
                text = if (isLocallyMuted) "MUTED" else "$gainPct% · ${"%+.1f".format(safePreamp)} dB",
                style = MaterialTheme.typography.labelLarge,
                fontFamily = FontFamily.Monospace,
                fontWeight = FontWeight.Bold,
                color = if (isLocallyMuted) tokens.dangerText else tokens.textPrimary
            )
        }

        val safeSliderPreamp = if (preampGainDb.isFinite()) preampGainDb.coerceIn(-12f, 24f) else 0f
        StudioSlider(
            value = safeSliderPreamp,
            onValueChange = onPreampChanged,
            onValueChangeFinished = onPreampFinished,
            valueRange = -12f..24f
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
                modifier = Modifier.clickable { onToggleMute() }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp)
                ) {
                    Icon(
                        imageVector = if (isLocallyMuted) Icons.AutoMirrored.Rounded.VolumeOff else Icons.AutoMirrored.Rounded.VolumeUp,
                        contentDescription = null,
                        tint = if (isLocallyMuted) tokens.dangerText else tokens.textSecondary,
                        modifier = Modifier.size(16.dp)
                    )
                    Text(
                        text = if (isLocallyMuted) "Unmute" else "Mute",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (isLocallyMuted) tokens.dangerText else tokens.textSecondary
                    )
                }
            }

            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                TransportIconButton(
                    icon = Icons.Rounded.SkipPrevious,
                    contentDescription = "Previous",
                    primary = false,
                    onClick = onPrev
                )
                TransportIconButton(
                    icon = if (isRemotePlaying) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                    contentDescription = if (isRemotePlaying) "Pause" else "Play",
                    primary = true,
                    onClick = onPlayPause
                )
                TransportIconButton(
                    icon = Icons.Rounded.SkipNext,
                    contentDescription = "Next",
                    primary = false,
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
    onClick: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val btnShape = RoundedCornerShape(12.dp)
    Box(
        modifier = Modifier
            .size(width = if (primary) 44.dp else 38.dp, height = 38.dp)
            .then(
                if (primary) {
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
            .clickable { onClick() },
        contentAlignment = Alignment.Center
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = if (primary) tokens.onAccent else tokens.textPrimary,
            modifier = Modifier.size(18.dp)
        )
    }
}

@Composable
private fun WirelessMicCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostAddress: String,
    sharePhoneMic: Boolean,
    isMicMuted: Boolean,
    enabled: Boolean,
    onTogglePhoneMic: (Boolean) -> Unit,
    onToggleMicMute: () -> Unit,
    onSetMicMuted: (Boolean) -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    val t by telemetryFlow.collectAsState()
    val micVu = ((t.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100)
    val smoothMic by animateFloatAsState(
        targetValue = if (sharePhoneMic && !isMicMuted) micVu / 100f else 0f,
        animationSpec = spring(stiffness = Spring.StiffnessMedium),
        label = "micVu"
    )
    var isPttLive by remember { mutableStateOf(false) }
    var pttUnmutedOnPress by remember { mutableStateOf(false) }
    val latestIsMicMuted by rememberUpdatedState(isMicMuted)
    val latestOnSetMicMuted by rememberUpdatedState(onSetMicMuted)

    DisposableEffect(Unit) {
        onDispose {
            if (isPttLive) {
                isPttLive = false
                if (pttUnmutedOnPress) {
                    pttUnmutedOnPress = false
                    latestOnSetMicMuted(true)
                }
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
                        text = "Wireless PC Mic (65532)",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "48 kHz AAudio · $hostAddress",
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
                onCheckedChange = onTogglePhoneMic
            )
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .alpha(if (sharePhoneMic) 1f else 0.45f),
            verticalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Box(
                    modifier = Modifier
                        .weight(1f)
                        .height(8.dp)
                        .clip(RoundedCornerShape(999.dp))
                        .background(tokens.surface3)
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxHeight()
                            .fillMaxWidth(smoothMic.coerceIn(0f, 1f))
                            .clip(RoundedCornerShape(999.dp))
                            .background(if (isMicMuted) tokens.warn else tokens.accent)
                    )
                }
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = if (isMicMuted) tokens.warnSoft else tokens.surface2,
                    border = BorderStroke(1.dp, if (isMicMuted) tokens.warn else tokens.borderHair),
                    modifier = Modifier.clickable(enabled = sharePhoneMic) { onToggleMicMute() }
                ) {
                    Text(
                        text = if (isMicMuted) "Unmute" else "Mute",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (isMicMuted) tokens.warn else tokens.textPrimary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                    )
                }
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = if (isPttLive) tokens.accent else tokens.surface2,
                    border = BorderStroke(
                        1.dp,
                        if (isPttLive) tokens.accent else tokens.borderHair
                    ),
                    modifier = Modifier.pointerInput(sharePhoneMic) {
                        if (!sharePhoneMic) return@pointerInput
                        detectTapGestures(
                            onPress = {
                                haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                val wasMuted = latestIsMicMuted
                                isPttLive = true
                                pttUnmutedOnPress = wasMuted
                                if (wasMuted) {
                                    latestOnSetMicMuted(false)
                                }
                                try {
                                    tryAwaitRelease()
                                } finally {
                                    isPttLive = false
                                    if (pttUnmutedOnPress) {
                                        pttUnmutedOnPress = false
                                        latestOnSetMicMuted(true)
                                    }
                                }
                            }
                        )
                    }
                ) {
                    Text(
                        text = if (isPttLive) "PTT LIVE" else "Hold PTT",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (isPttLive) tokens.onAccent else tokens.textPrimary,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                    )
                }
            }
            Text(
                text = "On PC: start Phone Receiver and select Virtual Cable as your mic in Discord/Zoom/OBS.",
                fontSize = 10.sp,
                color = tokens.textMuted
            )
        }
    }
}

@Composable
private fun PartyBroadcastCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostAddress: String,
    sharePhoneMic: Boolean,
    castPhoneInternalAudio: Boolean,
    partySilenceWarning: Boolean,
    partyCapturePackages: Set<String>,
    partyCodecProfile: Int,
    partyBitrateKbps: Int,
    forwardPartyToPc: Boolean,
    muteHostSpeakerInParty: Boolean,
    onTogglePartyCast: (Boolean) -> Unit,
    onPartySilenceWarning: (Boolean) -> Unit,
    onOpenAppPicker: () -> Unit,
    onShowPartyQr: () -> Unit,
    onDjDuckStart: () -> Unit,
    onDjDuckEnd: () -> Unit,
    onSelectPartyCodec: (profile: Int) -> Unit,
    onSelectPartyBitrate: (kbps: Int) -> Unit,
    onToggleForwardPartyPc: (Boolean) -> Unit,
    onToggleMuteLocalParty: (Boolean) -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val context = LocalContext.current
    val haptic = LocalHapticFeedback.current
    val t by telemetryFlow.collectAsState()
    var codecDrawerOpen by remember { mutableStateOf(false) }
    var isDjDucking by remember { mutableStateOf(false) }
    val latestOnDjDuckStart by rememberUpdatedState(onDjDuckStart)
    val latestOnDjDuckEnd by rememberUpdatedState(onDjDuckEnd)

    LaunchedEffect(sharePhoneMic) {
        if (!sharePhoneMic && isDjDucking) {
            isDjDucking = false
            latestOnDjDuckEnd()
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            if (isDjDucking) {
                isDjDucking = false
                latestOnDjDuckEnd()
            }
        }
    }

    val resolvedAppSourceLabel = remember(partyCapturePackages) {
        if (partyCapturePackages.isEmpty()) {
            "All Apps (Full Device Audio)"
        } else {
            val pm = context.packageManager
            val names = partyCapturePackages.sorted().map { pkg ->
                runCatching {
                    val ai = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        pm.getApplicationInfo(pkg, PackageManager.ApplicationInfoFlags.of(0))
                    } else {
                        @Suppress("DEPRECATION")
                        pm.getApplicationInfo(pkg, 0)
                    }
                    pm.getApplicationLabel(ai).toString().ifBlank { pkg.substringAfterLast('.') }
                }.getOrElse { pkg.substringAfterLast('.') }
            }
            when {
                names.size <= 3 -> names.joinToString(" + ")
                else -> "${names.take(2).joinToString(" + ")} + ${names.size - 2} more"
            }
        }
    }

    val partyPacked = t.partyPacked
    val partyListeners = (partyPacked and 0xFFL).toInt()
    val partyCodec = (partyPacked shr 8) and 0xFFL
    val partyPort = ((partyPacked shr 16) and 0xFFFFL).let { if (it > 0L) it else 65530L }
    val partyVu = ((partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100)
    val partySyncMs = t.partySyncMs

    LaunchedEffect(castPhoneInternalAudio, partyVu == 0) {
        if (castPhoneInternalAudio && partyVu == 0) {
            delay(3000)
            onPartySilenceWarning(true)
        } else {
            onPartySilenceWarning(false)
        }
    }

    val codecSummary = when (partyCodecProfile) {
        1 -> "16-Bit Lossless"
        2 -> "10ms Stab · ${partyBitrateKbps.coerceIn(96, 160)}k"
        else -> "Opus RLD · ${partyBitrateKbps}k"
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
                        .background(tokens.partySoft),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Podcasts,
                        contentDescription = null,
                        tint = tokens.partyText,
                        modifier = Modifier.size(18.dp)
                    )
                }
                Column {
                    Text(
                        text = "Party Mode ($partyPort)",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = if (castPhoneInternalAudio) {
                            "$partyListeners Peer(s) · ${liveCodecModeName(partyCodec)} · Sync +${partySyncMs}ms"
                        } else {
                            "Cast phone internal audio to peers & PCs"
                        },
                        fontSize = 10.sp,
                        fontFamily = FontFamily.Monospace,
                        color = tokens.partyText,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
            StudioToggleSwitch(
                checked = castPhoneInternalAudio,
                onCheckedChange = onTogglePartyCast,
                checkedTrackColor = tokens.party,
                checkedThumbColor = Color.White
            )
        }

        // Audio Source Picker Row
        FlagshipSubCard(contentPadding = 10.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Audio Source (Android 10–17)",
                        fontSize = 10.sp,
                        color = tokens.textMuted
                    )
                    Text(
                        text = resolvedAppSourceLabel,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.accentSoft,
                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f)),
                    modifier = Modifier.clickable(enabled = !castPhoneInternalAudio) { onOpenAppPicker() }
                ) {
                    Text(
                        text = "Pick Apps",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (castPhoneInternalAudio) tokens.textMuted else tokens.accent,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                    )
                }
            }
        }

        // Active Party Telemetry
        AnimatedVisibility(visible = castPhoneInternalAudio) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                FluidAudioVisualizer(vuPct = partyVu, isLive = partyVu > 0)
                if (partySilenceWarning) {
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = tokens.warnSoft,
                        border = BorderStroke(1.dp, tokens.warn.copy(alpha = 0.4f)),
                        modifier = Modifier.fillMaxWidth()
                    ) {
                        Text(
                            text = "No app audio detected — start music or check DRM/mute",
                            fontSize = 10.sp,
                            color = tokens.warn,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                        )
                    }
                }
            }
        }

        // Side-by-side Hold DJ Announce (-12 dB) + Party QR matching prototype 2-column row
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = when {
                    !sharePhoneMic -> tokens.surface2
                    isDjDucking -> tokens.warn
                    else -> tokens.partySoft
                },
                border = BorderStroke(
                    1.dp,
                    when {
                        !sharePhoneMic -> tokens.borderHair
                        isDjDucking -> tokens.warn
                        else -> tokens.party.copy(alpha = 0.45f)
                    }
                ),
                modifier = Modifier
                    .weight(1f)
                    .alpha(if (sharePhoneMic) 1f else 0.55f)
                    .pointerInput(sharePhoneMic) {
                        if (!sharePhoneMic) return@pointerInput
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
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 10.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Mic,
                        contentDescription = null,
                        tint = when {
                            !sharePhoneMic -> tokens.textMuted
                            isDjDucking -> Color(0xFF1A1000)
                            else -> tokens.partyText
                        },
                        modifier = Modifier.size(14.dp)
                    )
                    Spacer(Modifier.width(5.dp))
                    Text(
                        text = when {
                            !sharePhoneMic -> "DJ Duck · Mic Off"
                            isDjDucking -> "DJ LIVE (-12dB)"
                            else -> "Hold DJ (-12dB)"
                        },
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = when {
                            !sharePhoneMic -> tokens.textMuted
                            isDjDucking -> Color(0xFF1A1000)
                            else -> tokens.partyText
                        },
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }

            Surface(
                shape = RoundedCornerShape(14.dp),
                color = tokens.surface2,
                border = BorderStroke(1.dp, tokens.borderHair),
                modifier = Modifier
                    .weight(1f)
                    .clickable { onShowPartyQr() }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 10.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Icon(
                        imageVector = Icons.Rounded.QrCode,
                        contentDescription = null,
                        tint = tokens.textPrimary,
                        modifier = Modifier.size(14.dp)
                    )
                    Spacer(Modifier.width(5.dp))
                    Text(
                        text = "Party QR · $partyPort",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
        }

        // Collapsible Party Codec (Locked)
        FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 8.dp) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { codecDrawerOpen = !codecDrawerOpen },
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = "Party Codec (Locked)",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textSecondary
                )
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Text(
                        text = codecSummary,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        fontWeight = FontWeight.Bold,
                        color = tokens.partyText
                    )
                    Icon(
                        imageVector = if (codecDrawerOpen) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore,
                        contentDescription = null,
                        tint = tokens.partyText,
                        modifier = Modifier.size(16.dp)
                    )
                }
            }

            AnimatedVisibility(visible = codecDrawerOpen) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    HorizontalDivider(color = tokens.borderHair)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        listOf(0 to "Opus RLD", 1 to "16-Bit", 2 to "10ms Stab").forEach { (idx, lbl) ->
                            val selected = partyCodecProfile == idx
                            Surface(
                                modifier = Modifier
                                    .weight(1f)
                                    .clickable { onSelectPartyCodec(idx) },
                                shape = RoundedCornerShape(10.dp),
                                color = if (selected) tokens.partySoft else tokens.unselectedPill,
                                border = BorderStroke(
                                    1.dp,
                                    if (selected) tokens.party.copy(alpha = 0.5f) else tokens.borderHair
                                )
                            ) {
                                Box(
                                    modifier = Modifier.padding(vertical = 7.dp),
                                    contentAlignment = Alignment.Center
                                ) {
                                    Text(
                                        text = lbl,
                                        fontSize = 10.sp,
                                        fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                        color = if (selected) tokens.partyText else tokens.textSecondary
                                    )
                                }
                            }
                        }
                    }

                    if (partyCodecProfile != 1) {
                        val choices = if (partyCodecProfile == 2) listOf(96, 160) else listOf(96, 160, 256, 320)
                        val eff = if (partyCodecProfile == 2) partyBitrateKbps.coerceIn(96, 160) else partyBitrateKbps
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            choices.forEach { kbps ->
                                val selected = eff == kbps
                                Surface(
                                    modifier = Modifier
                                        .weight(1f)
                                        .clickable { onSelectPartyBitrate(kbps) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (selected) tokens.partySoft else tokens.unselectedPill,
                                    border = BorderStroke(
                                        1.dp,
                                        if (selected) tokens.party.copy(alpha = 0.5f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 6.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = "${kbps}k",
                                            fontSize = 10.sp,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                            color = if (selected) tokens.partyText else tokens.textSecondary
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Forward -> PC + Mute Local Speaker
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Surface(
                modifier = Modifier
                    .weight(1f)
                    .clickable(enabled = !castPhoneInternalAudio) {
                        onToggleForwardPartyPc(!forwardPartyToPc)
                    },
                shape = RoundedCornerShape(12.dp),
                color = tokens.surface2,
                border = BorderStroke(
                    1.dp,
                    if (forwardPartyToPc) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
                )
            ) {
                Box(
                    modifier = Modifier.padding(vertical = 9.dp, horizontal = 8.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        text = "Forward → PC: ${if (forwardPartyToPc) "ON" else "OFF"}",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (forwardPartyToPc) tokens.accent else tokens.textSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }

            Surface(
                modifier = Modifier
                    .weight(1f)
                    .clickable { onToggleMuteLocalParty(!muteHostSpeakerInParty) },
                shape = RoundedCornerShape(12.dp),
                color = tokens.surface2,
                border = BorderStroke(
                    1.dp,
                    if (muteHostSpeakerInParty) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
                )
            ) {
                Box(
                    modifier = Modifier.padding(vertical = 9.dp, horizontal = 8.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text(
                        text = "Mute Local: ${if (muteHostSpeakerInParty) "ON" else "OFF"}",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.SemiBold,
                        color = if (muteHostSpeakerInParty) tokens.accent else tokens.textSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
        }
    }
}

@Composable
private fun QuickActionDock(
    onOpenSpatial: () -> Unit,
    onOpenEq: () -> Unit,
    onOpenTelemetry: () -> Unit,
    onOpenPro: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .flagshipSurface(shape = RoundedCornerShape(tokens.cardRadius), elevation = 8.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 6.dp, vertical = 5.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            DockActionItem(
                icon = Icons.Rounded.Adjust,
                label = "Room 2D",
                tint = tokens.accent,
                onClick = onOpenSpatial,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.Rounded.Tune,
                label = "Tune & EQ",
                tint = tokens.accent2,
                onClick = onOpenEq,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.AutoMirrored.Rounded.ShowChart,
                label = "Telemetry",
                tint = tokens.warn,
                onClick = onOpenTelemetry,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.Rounded.Settings,
                label = "Pro",
                tint = tokens.partyText,
                onClick = onOpenPro,
                modifier = Modifier.weight(1f)
            )
        }
    }
}

@Composable
private fun DockActionItem(
    icon: ImageVector,
    label: String,
    tint: Color,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.93f else 1f,
        animationSpec = spring(dampingRatio = 0.7f, stiffness = Spring.StiffnessHigh),
        label = "dockItemScale"
    )
    Column(
        modifier = modifier
            .graphicsLayer(scaleX = scale, scaleY = scale)
            .clip(RoundedCornerShape(14.dp))
            .clickable(
                interactionSource = interactionSource,
                indication = null,
                onClick = onClick
            )
            .padding(vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
        Icon(
            imageVector = icon,
            contentDescription = label,
            tint = tint,
            modifier = Modifier.size(18.dp)
        )
        Text(
            text = label,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = tokens.textPrimary,
            maxLines = 1
        )
    }
}
