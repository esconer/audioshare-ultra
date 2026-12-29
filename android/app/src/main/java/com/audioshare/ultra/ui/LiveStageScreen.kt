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

internal fun liveCodecModeName(mode: Long): String = when (mode.toInt()) {
    0 -> "LOSSLESS LPC"
    1 -> "RAW PCM16"
    2 -> "OPUS VBR"
    3 -> "DTX STANDBY"
    4 -> "OPUS RLD"
    else -> "WIRE V3"
}

private val VU_PCT_DB_LABELS: Array<String> = Array(101) { pct ->
    if (pct <= 1) {
        "-∞ dB"
    } else {
        val db = (20.0 * ln(pct / 100.0) / ln(10.0)).coerceIn(-48.0, 0.0)
        "${"%.1f".format(db)} dB"
    }
}

internal fun vuPctToDbLabel(pct: Int): String = VU_PCT_DB_LABELS[pct.coerceIn(0, 100)]

@Composable
fun LiveStageScreen(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    vuStateFlow: StateFlow<TelemetryVuState>,
    partyPeersFlow: StateFlow<List<PartyPeerUiState>>,
    discoveredHosts: List<DiscoveredHostItem>,
    hostLabel: String,
    hostAddress: String,
    isConnected: Boolean,
    isLocallyMuted: Boolean,
    isRemotePlaying: Boolean,
    wireProtocolMismatch: Boolean,
    onDismissProtocolMismatch: () -> Unit,
    latencyDebug: Boolean,
    sleepRemainingMins: Int,
    activeSpace: Int, // 0 = Listen, 1 = Broadcast
    channelRole: Int,
    streamPreset: Int,
    qualityMode: Int,
    preampGainDb: Float,
    gamingLock: Boolean,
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
    onSelectTargetPc: (addr: String, pin: String) -> Unit,
    onSwitchToUsbDirect: () -> Unit,
    onOpenManualPin: () -> Unit,
    onOpenTargetPin: () -> Unit = onOpenManualPin,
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
    onSelectStreamPreset: (Int) -> Unit,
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
    onUpdatePartyPeerTrim: (peerIp: String, gainDb: Float, delayTrimMs: Int) -> Unit,
    onToggleMuteLocalParty: (Boolean) -> Unit,
    onOpenSpatialSheet: () -> Unit,
    onOpenEqSheet: () -> Unit,
    onOpenTelemetrySheet: () -> Unit,
    onOpenProSheet: () -> Unit,
    modifier: Modifier = Modifier,
    sidetoneEnabled: Boolean = false,
    sidetoneGainPct: Int = 50,
    headsetConnected: Boolean = false,
    onToggleSidetone: (Boolean) -> Unit = {},
    onSidetoneGainChange: (Int) -> Unit = {},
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
    var showTargetPcPicker by rememberSaveable { mutableStateOf(false) }

    val hasAnyActiveStream = isConnected || castPhoneInternalAudio || sharePhoneMic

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
                    modifier = Modifier.padding(start = 12.dp, top = 6.dp, bottom = 6.dp, end = 4.dp),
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
                            color = tokens.dangerText,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                        Text(
                            text = "Update PC app to v1.1 (Wire v3) for full compatibility.",
                            fontSize = 10.sp,
                            color = tokens.dangerText.copy(alpha = 0.85f),
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                    Box(
                        modifier = Modifier
                            .size(48.dp)
                            .clip(CircleShape)
                            .clickable { onDismissProtocolMismatch() },
                        contentAlignment = Alignment.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .size(28.dp)
                                .clip(CircleShape)
                                .background(tokens.danger.copy(alpha = 0.16f))
                                .border(1.dp, tokens.danger.copy(alpha = 0.35f), CircleShape),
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
        }

        // Simplified Top Live Status Bar (2 clean 48dp controls)
        LiveTopStatusBar(
            telemetryFlow = telemetryFlow,
            hostLabel = hostLabel,
            isConnected = isConnected,
            hasAnyActiveStream = hasAnyActiveStream,
            onOpenTelemetry = onOpenTelemetrySheet,
            onDisconnect = onDisconnect
        )

        // Optional Monospace Live HUD Strip
        if (latencyDebug) {
            LiveHudStrip(telemetryFlow = telemetryFlow)
        }

        // 2-Space Directional Rail: Listen + Broadcast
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
                                        vuStateFlow = vuStateFlow,
                                        isConnected = isConnected,
                                        isLocallyMuted = isLocallyMuted,
                                        gamingLock = gamingLock,
                                        dolbyEffects = dolbyEffects,
                                        activeOutputRoute = activeOutputRoute,
                                        channelRole = channelRole,
                                        onDoubleTapMute = {
                                            haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                            onToggleMute()
                                        },
                                        onOpenRouteProfile = onOpenRouteProfile,
                                        onOpenSpatial = onOpenSpatialSheet,
                                        onClearLocalMute = onClearLocalMute,
                                        onSwitchToUsbDirect = onSwitchToUsbDirect,
                                        onOpenManualPin = onOpenManualPin
                                    )
                                }
                                Column(
                                    modifier = Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(10.dp)
                                ) {
                                    StreamFeelCard(
                                        streamPreset = streamPreset,
                                        qualityMode = qualityMode,
                                        onSelectStreamPreset = onSelectStreamPreset,
                                        onSelectQuickQuality = onSelectQuickQuality,
                                        onOpenPro = onOpenProSheet
                                    )
                                    MasterVolumeTransportCard(
                                        preampGainDb = preampGainDb,
                                        isConnected = isConnected,
                                        isLocallyMuted = isLocallyMuted,
                                        isRemotePlaying = isRemotePlaying,
                                        onPreampChanged = onPreampChanged,
                                        onPreampFinished = onPreampFinished,
                                        onToggleMute = onToggleMute,
                                        onPrev = onPrevTrack,
                                        onPlayPause = onPlayPause,
                                        onNext = onNextTrack
                                    )
                                    ListenQuickToolsRow(
                                        latencyDebug = latencyDebug,
                                        sleepRemainingMins = sleepRemainingMins,
                                        onExportSnapshotWav = onExportSnapshotWav,
                                        onToggleHud = onToggleHud,
                                        onCycleSleepTimer = onCycleSleepTimer
                                    )
                                }
                            }
                        } else {
                            HeroAudioHaloCard(
                                telemetryFlow = telemetryFlow,
                                vuStateFlow = vuStateFlow,
                                isConnected = isConnected,
                                isLocallyMuted = isLocallyMuted,
                                gamingLock = gamingLock,
                                dolbyEffects = dolbyEffects,
                                activeOutputRoute = activeOutputRoute,
                                channelRole = channelRole,
                                onDoubleTapMute = {
                                    haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                    onToggleMute()
                                },
                                onOpenRouteProfile = onOpenRouteProfile,
                                onOpenSpatial = onOpenSpatialSheet,
                                onClearLocalMute = onClearLocalMute,
                                onSwitchToUsbDirect = onSwitchToUsbDirect,
                                onOpenManualPin = onOpenManualPin
                            )
                            StreamFeelCard(
                                streamPreset = streamPreset,
                                qualityMode = qualityMode,
                                onSelectStreamPreset = onSelectStreamPreset,
                                onSelectQuickQuality = onSelectQuickQuality,
                                onOpenPro = onOpenProSheet
                            )
                            MasterVolumeTransportCard(
                                preampGainDb = preampGainDb,
                                isConnected = isConnected,
                                isLocallyMuted = isLocallyMuted,
                                isRemotePlaying = isRemotePlaying,
                                onPreampChanged = onPreampChanged,
                                onPreampFinished = onPreampFinished,
                                onToggleMute = onToggleMute,
                                onPrev = onPrevTrack,
                                onPlayPause = onPlayPause,
                                onNext = onNextTrack
                            )
                            ListenQuickToolsRow(
                                latencyDebug = latencyDebug,
                                sleepRemainingMins = sleepRemainingMins,
                                onExportSnapshotWav = onExportSnapshotWav,
                                onToggleHud = onToggleHud,
                                onCycleSleepTimer = onCycleSleepTimer
                            )
                        }
                    } else {
                        // SPACE B: BROADCAST (Target PC Selector + Wireless PC Mic + Party Mode)
                        TargetPcSelectorBar(
                            hostLabel = hostLabel,
                            hostAddress = hostAddress,
                            onChangeTarget = { showTargetPcPicker = true }
                        )

                        if (isTablet) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                                verticalAlignment = Alignment.Top
                            ) {
                                WirelessMicCard(
                                    vuStateFlow = vuStateFlow,
                                    hostLabel = hostLabel,
                                    hostAddress = hostAddress,
                                    isConnected = isConnected,
                                    sharePhoneMic = sharePhoneMic,
                                    isMicMuted = isMicMuted,
                                    enabled = !castPhoneInternalAudio,
                                    onTogglePhoneMic = onTogglePhoneMic,
                                    onToggleMicMute = onToggleMicMute,
                                    onSetMicMuted = onSetMicMuted,
                                    onDjDuckStart = onDjDuckStart,
                                    onDjDuckEnd = onDjDuckEnd,
                                    modifier = Modifier.weight(1f),
                                    sidetoneEnabled = sidetoneEnabled,
                                    sidetoneGainPct = sidetoneGainPct,
                                    headsetConnected = headsetConnected,
                                    onSetSidetoneEnabled = onToggleSidetone,
                                    onSetSidetoneGainPct = onSidetoneGainChange,
                                    micPickupMode = micPickupMode,
                                    micGateThresholdDb = micGateThresholdDb,
                                    micRnnoiseEnabled = micRnnoiseEnabled,
                                    onSelectMicPickupMode = onSelectMicPickupMode,
                                    onMicGateThresholdChange = onMicGateThresholdChange,
                                    onMicGateThresholdCommit = onMicGateThresholdCommit,
                                    onToggleMicRnnoise = onToggleMicRnnoise
                                )
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                    PartyBroadcastCard(
                                        telemetryFlow = telemetryFlow,
                                        vuStateFlow = vuStateFlow,
                                        partyPeersFlow = partyPeersFlow,
                                        hostLabel = hostLabel,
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
                                        onSelectPartyCodec = onSelectPartyCodec,
                                        onSelectPartyBitrate = onSelectPartyBitrate,
                                        onToggleForwardPartyPc = onToggleForwardPartyPc,
                                        onUpdatePartyPeerTrim = onUpdatePartyPeerTrim,
                                        onToggleMuteLocalParty = onToggleMuteLocalParty,
                                        modifier = Modifier.weight(1f)
                                    )
                                }
                            }
                        } else {
                            WirelessMicCard(
                                vuStateFlow = vuStateFlow,
                                hostLabel = hostLabel,
                                hostAddress = hostAddress,
                                isConnected = isConnected,
                                sharePhoneMic = sharePhoneMic,
                                isMicMuted = isMicMuted,
                                enabled = !castPhoneInternalAudio,
                                onTogglePhoneMic = onTogglePhoneMic,
                                onToggleMicMute = onToggleMicMute,
                                onSetMicMuted = onSetMicMuted,
                                onDjDuckStart = onDjDuckStart,
                                onDjDuckEnd = onDjDuckEnd,
                                sidetoneEnabled = sidetoneEnabled,
                                sidetoneGainPct = sidetoneGainPct,
                                headsetConnected = headsetConnected,
                                onSetSidetoneEnabled = onToggleSidetone,
                                onSetSidetoneGainPct = onSidetoneGainChange,
                                micPickupMode = micPickupMode,
                                micGateThresholdDb = micGateThresholdDb,
                                micRnnoiseEnabled = micRnnoiseEnabled,
                                onSelectMicPickupMode = onSelectMicPickupMode,
                                onMicGateThresholdChange = onMicGateThresholdChange,
                                    onMicGateThresholdCommit = onMicGateThresholdCommit,
                                onToggleMicRnnoise = onToggleMicRnnoise
                            )
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                PartyBroadcastCard(
                                    telemetryFlow = telemetryFlow,
                                    vuStateFlow = vuStateFlow,
                                    partyPeersFlow = partyPeersFlow,
                                    hostLabel = hostLabel,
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
                                    onSelectPartyCodec = onSelectPartyCodec,
                                    onSelectPartyBitrate = onSelectPartyBitrate,
                                    onToggleForwardPartyPc = onToggleForwardPartyPc,
                                    onUpdatePartyPeerTrim = onUpdatePartyPeerTrim,
                                    onToggleMuteLocalParty = onToggleMuteLocalParty
                                )
                            }
                        }
                    }
                    Spacer(Modifier.height(4.dp))
                }
            }
        }

        // Hide Listen-only dock when in standalone Broadcast space with no active Listen stream
        if (activeSpace == 0 || isConnected) {
            QuickActionDock(
                onOpenSpatial = onOpenSpatialSheet,
                onOpenEq = onOpenEqSheet,
                onOpenTelemetry = onOpenTelemetrySheet,
                onOpenPro = onOpenProSheet
            )
        }
    }

    if (showTargetPcPicker) {
        val pcHosts = remember(discoveredHosts) {
            discoveredHosts.filter { !it.name.contains("Party", ignoreCase = true) }
        }
        AlertDialog(
            onDismissRequest = { showTargetPcPicker = false },
            containerColor = tokens.surface1,
            titleContentColor = tokens.textPrimary,
            textContentColor = tokens.textSecondary,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Select Target PC") },
            text = {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text(
                        text = "Used for Wireless PC Mic and forwarding Phone Media to PC.",
                        fontSize = 12.sp,
                        color = tokens.textSecondary
                    )
                    if (pcHosts.isEmpty()) {
                        Text(
                            text = "No PCs discovered on LAN yet. Enter IP / PIN manually below.",
                            fontSize = 12.sp,
                            color = tokens.textMuted
                        )
                    } else {
                        pcHosts.forEach { host ->
                            val isSelected = HostPinStore.normalizeHost(host.addr) == HostPinStore.normalizeHost(hostAddress)
                            Surface(
                                shape = RoundedCornerShape(14.dp),
                                color = if (isSelected) tokens.accentSoft else tokens.surface2,
                                border = BorderStroke(
                                    1.dp,
                                    if (isSelected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                                ),
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 48.dp)
                                    .clickable {
                                        showTargetPcPicker = false
                                        onSelectTargetPc(host.addr, "")
                                    }
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Computer,
                                        contentDescription = null,
                                        tint = if (isSelected) tokens.accent else tokens.textSecondary,
                                        modifier = Modifier.size(18.dp)
                                    )
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(
                                            text = host.name,
                                            fontSize = 13.sp,
                                            fontWeight = FontWeight.Bold,
                                            color = tokens.textPrimary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                        Text(
                                            text = host.addr,
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            color = tokens.textSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                    }
                                    if (host.encrypted) {
                                        Text(
                                            text = "PIN",
                                            fontSize = 10.sp,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = FontWeight.Bold,
                                            color = tokens.warn
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    showTargetPcPicker = false
                    onOpenTargetPin()
                }) {
                    Text("Enter IP / PIN")
                }
            },
            dismissButton = {
                TextButton(onClick = { showTargetPcPicker = false }) {
                    Text("Close")
                }
            }
        )
    }
}

private data class TopStatusBarSlice(
    val estimatedLatencyTenthsMs: Long,
    val authRejected: Boolean,
    val hostSilent: Boolean
)

@Composable
private fun LiveTopStatusBar(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostLabel: String,
    isConnected: Boolean,
    hasAnyActiveStream: Boolean,
    onOpenTelemetry: () -> Unit,
    onDisconnect: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val statusSlice by remember(telemetryFlow) {
        telemetryFlow
            .map {
                TopStatusBarSlice(
                    estimatedLatencyTenthsMs = it.estimatedLatencyTenthsMs,
                    authRejected = it.authErrors > AUTH_ERROR_WARNING_THRESHOLD,
                    hostSilent = it.hostSilenceSec >= 3L
                )
            }
            .distinctUntilChanged()
    }.collectAsState(
        initial = telemetryFlow.value.let {
            TopStatusBarSlice(
                estimatedLatencyTenthsMs = it.estimatedLatencyTenthsMs,
                authRejected = it.authErrors > AUTH_ERROR_WARNING_THRESHOLD,
                hostSilent = it.hostSilenceSec >= 3L
            )
        }
    )
    val estMs = statusSlice.estimatedLatencyTenthsMs / 10.0
    val dotColor = when {
        !isConnected -> tokens.textMuted
        statusSlice.authRejected -> tokens.danger
        statusSlice.hostSilent -> tokens.warn
        else -> tokens.accent
    }

    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        // Host Status Pill (48dp touch height)
        Box(
            modifier = Modifier
                .weight(1f, fill = false)
                .heightIn(min = 48.dp)
                .flagshipSurface(shape = CircleShape, elevation = 4.dp)
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    contentDescription = if (isConnected) {
                        "Host $hostLabel, latency ${"%.1f".format(estMs)} milliseconds. Open telemetry"
                    } else {
                        "Host $hostLabel, disconnected. Open telemetry"
                    }
                }
                .clickable { onOpenTelemetry() },
            contentAlignment = Alignment.CenterStart
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                PulsingStatusDot(active = isConnected, color = dotColor)
                Text(
                    text = hostLabel,
                    fontSize = 12.sp,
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
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            fontFeatureSettings = "tnum"
                        ),
                        color = tokens.accent,
                        maxLines = 1
                    )
                }
            }
        }

        Spacer(Modifier.width(8.dp))

        // Isolated Disconnect / Back Pill (48dp touch height)
        Surface(
            shape = CircleShape,
            color = if (hasAnyActiveStream) tokens.dangerSoft else tokens.surface2,
            border = BorderStroke(
                1.dp,
                if (hasAnyActiveStream) tokens.danger.copy(alpha = 0.4f) else tokens.borderHair
            ),
            modifier = Modifier
                .heightIn(min = 48.dp)
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    contentDescription = if (hasAnyActiveStream) {
                        "Disconnect active audio stream"
                    } else {
                        "Back to connect screen"
                    }
                }
                .clickable { onDisconnect() }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(5.dp)
            ) {
                if (!hasAnyActiveStream) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Rounded.ArrowBack,
                        contentDescription = null,
                        tint = tokens.textPrimary,
                        modifier = Modifier.size(16.dp)
                    )
                }
                Text(
                    text = if (hasAnyActiveStream) "Disconnect" else "Back",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Bold,
                    color = if (hasAnyActiveStream) tokens.dangerText else tokens.textPrimary,
                    maxLines = 1
                )
            }
        }
    }
}

@Composable
private fun ListenQuickToolsRow(
    latencyDebug: Boolean,
    sleepRemainingMins: Int,
    onExportSnapshotWav: () -> Unit,
    onToggleHud: () -> Unit,
    onCycleSleepTimer: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        // 30s Replay Clip Snapshot
        Surface(
            shape = RoundedCornerShape(14.dp),
            color = tokens.surface1,
            border = BorderStroke(1.dp, tokens.borderHair),
            modifier = Modifier
                .weight(1f)
                .heightIn(min = 48.dp)
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    contentDescription = "Save 30 second audio replay WAV snapshot"
                }
                .clickable { onExportSnapshotWav() }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.FiberManualRecord,
                    contentDescription = null,
                    tint = tokens.danger,
                    modifier = Modifier.size(10.dp)
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = "30s Replay",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }

        // HUD Toggle
        Surface(
            shape = RoundedCornerShape(14.dp),
            color = if (latencyDebug) tokens.accentSoft else tokens.surface1,
            border = BorderStroke(
                1.dp,
                if (latencyDebug) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
            ),
            modifier = Modifier
                .weight(0.85f)
                .heightIn(min = 48.dp)
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (latencyDebug) "On" else "Off"
                    contentDescription = "Toggle live latency HUD"
                }
                .clickable { onToggleHud() }
        ) {
            Box(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                contentAlignment = Alignment.Center
            ) {
                Text(
                    text = if (latencyDebug) "HUD · ON" else "HUD",
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    color = if (latencyDebug) tokens.accent else tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }

        // Sleep Timer Cycle
        Surface(
            shape = RoundedCornerShape(14.dp),
            color = if (sleepRemainingMins > 0) tokens.accentSoft else tokens.surface1,
            border = BorderStroke(
                1.dp,
                if (sleepRemainingMins > 0) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
            ),
            modifier = Modifier
                .weight(1f)
                .heightIn(min = 48.dp)
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (sleepRemainingMins > 0) {
                        "$sleepRemainingMins minutes remaining"
                    } else {
                        "Off"
                    }
                    contentDescription = "Cycle sleep timer"
                }
                .clickable { onCycleSleepTimer() }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 10.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.Bedtime,
                    contentDescription = null,
                    tint = if (sleepRemainingMins > 0) tokens.accent else tokens.textSecondary,
                    modifier = Modifier.size(14.dp)
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    text = if (sleepRemainingMins > 0) "Sleep ${sleepRemainingMins}m" else "Sleep Off",
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        fontFeatureSettings = "tnum"
                    ),
                    color = if (sleepRemainingMins > 0) tokens.accent else tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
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
                .padding(horizontal = 10.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Text(
                text = "LAT ${"%.1f".format(estMs)}ms · JIT ${"%.1f".format(jitMs)}ms",
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontFeatureSettings = "tnum"
                ),
                color = tokens.accent,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false)
            )
            Spacer(Modifier.width(8.dp))
            Text(
                text = "FEC/PLC ${t.fecHealed}/${t.wsolaPlc} · ${if (t.clockDriftPpm >= 0) "+" else ""}${t.clockDriftPpm} ppm",
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontFeatureSettings = "tnum"
                ),
                color = tokens.accent,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false)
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
    val tabShape = RoundedCornerShape((tokens.cardRadius - 4.dp).coerceAtLeast(10.dp))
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
            .heightIn(min = 44.dp)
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
            .semantics(mergeDescendants = true) {
                role = Role.Tab
                this.selected = selected
                contentDescription = "$label mode"
            }
            .clickable { onClick() }
            .padding(vertical = 10.dp),
        contentAlignment = Alignment.Center
    ) {
        Text(
            text = label,
            fontSize = 12.sp,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
            color = fgColor,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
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
                .padding(horizontal = 6.dp, vertical = 4.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            DockActionItem(
                icon = Icons.Rounded.Adjust,
                label = "Room 2D",
                accessibilityLabel = "Open 2D Room spatial stage",
                tint = tokens.textPrimary,
                onClick = onOpenSpatial,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.Rounded.Tune,
                label = "Tune & EQ",
                accessibilityLabel = "Open equalizer and sound tuning",
                tint = tokens.textPrimary,
                onClick = onOpenEq,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.AutoMirrored.Rounded.ShowChart,
                label = "Telemetry",
                accessibilityLabel = "Open live stream telemetry",
                tint = tokens.textPrimary,
                onClick = onOpenTelemetry,
                modifier = Modifier.weight(1f)
            )
            DockActionItem(
                icon = Icons.Rounded.Settings,
                label = "Pro",
                accessibilityLabel = "Open pro audio settings",
                tint = tokens.textPrimary,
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
    accessibilityLabel: String = label,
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
            .heightIn(min = 48.dp)
            .graphicsLayer(scaleX = scale, scaleY = scale)
            .clip(RoundedCornerShape(14.dp))
            .semantics(mergeDescendants = true) {
                role = Role.Button
                contentDescription = accessibilityLabel
            }
            .clickable(
                interactionSource = interactionSource,
                indication = null,
                onClick = onClick
            )
            .padding(vertical = 6.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = tint,
            modifier = Modifier.size(18.dp)
        )
        Spacer(Modifier.height(2.dp))
        Text(
            text = label,
            fontSize = 10.sp,
            fontWeight = FontWeight.SemiBold,
            color = tokens.textSecondary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis
        )
    }
}
