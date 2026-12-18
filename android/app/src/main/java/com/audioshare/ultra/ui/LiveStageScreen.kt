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

private const val HALO_BAR_COUNT = 52
private val HALO_COS = FloatArray(HALO_BAR_COUNT) { i ->
    cos(((i.toFloat() / HALO_BAR_COUNT) * (2.0 * PI) - (PI / 2.0)).toFloat())
}
private val HALO_SIN = FloatArray(HALO_BAR_COUNT) { i ->
    sin(((i.toFloat() / HALO_BAR_COUNT) * (2.0 * PI) - (PI / 2.0)).toFloat())
}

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

private fun vuPctToDbLabel(pct: Int): String = VU_PCT_DB_LABELS[pct.coerceIn(0, 100)]

@Composable
fun LiveStageScreen(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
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
    modifier: Modifier = Modifier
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
                                    telemetryFlow = telemetryFlow,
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
                                    modifier = Modifier.weight(1f)
                                )
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                    PartyBroadcastCard(
                                        telemetryFlow = telemetryFlow,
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
                                telemetryFlow = telemetryFlow,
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
                                onDjDuckEnd = onDjDuckEnd
                            )
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                                PartyBroadcastCard(
                                    telemetryFlow = telemetryFlow,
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
                    authRejected = it.authErrors > 5L,
                    hostSilent = it.hostSilenceSec >= 3L
                )
            }
            .distinctUntilChanged()
    }.collectAsState(
        initial = telemetryFlow.value.let {
            TopStatusBarSlice(
                estimatedLatencyTenthsMs = it.estimatedLatencyTenthsMs,
                authRejected = it.authErrors > 5L,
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
private fun HeroAudioHaloCard(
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
    onOpenManualPin: () -> Unit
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
                                    color = Color(0xFF1A1000),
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
                            contentColor = Color(0xFF1A1000)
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

@Composable
private fun StreamFeelCard(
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
private fun MasterVolumeTransportCard(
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

@Composable
private fun TargetPcSelectorBar(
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
private fun WirelessMicCard(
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
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    // null when idle; true = Hold PTT (temporarily unmuted, restore mute on release);
    // false = Hold Mute (temporarily muted, restore live mic on release).
    var pttRestoreMuteState by remember { mutableStateOf<Boolean?>(null) }
    var isDjDucking by remember { mutableStateOf(false) }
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
                                isHoldMuting -> Color(0xFF1A1000)
                                else -> tokens.textPrimary
                            },
                            maxLines = 1
                        )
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
                            tint = if (isDjDucking) Color(0xFF1A1000) else tokens.accent,
                            modifier = Modifier.size(16.dp)
                        )
                        Spacer(Modifier.width(6.dp))
                        Text(
                            text = if (isDjDucking) "DJ Ducking Active (-12 dB)" else "Hold DJ Talk-Over (-12 dB)",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Bold,
                            color = if (isDjDucking) Color(0xFF1A1000) else tokens.accent,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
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

@Composable
private fun PartyBroadcastStatusSubtitle(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    hostLabel: String,
    castPhoneInternalAudio: Boolean
) {
    val tokens = LocalStudioTokens.current
    val statusText = if (castPhoneInternalAudio) {
        val partyStatus by remember(telemetryFlow) {
            telemetryFlow
                .map { t ->
                    val packed = t.partyPacked
                    Triple(
                        (packed and 0xFFL).toInt(),
                        (packed shr 8) and 0xFFL,
                        t.partySyncMs
                    )
                }
                .distinctUntilChanged()
        }.collectAsState(
            initial = telemetryFlow.value.let { t ->
                val packed = t.partyPacked
                Triple(
                    (packed and 0xFFL).toInt(),
                    (packed shr 8) and 0xFFL,
                    t.partySyncMs
                )
            }
        )
        val (partyListeners, partyCodec, partySyncMs) = partyStatus
        "$partyListeners Peer(s) · ${liveCodecModeName(partyCodec)} · +${partySyncMs}ms"
    } else {
        "Stream phone apps to peers & $hostLabel"
    }
    Text(
        text = statusText,
        style = MaterialTheme.typography.labelSmall.copy(
            fontSize = 10.sp,
            fontFamily = FontFamily.Monospace,
            fontFeatureSettings = "tnum"
        ),
        color = tokens.partyText,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis
    )
}

@Composable
private fun PartyLiveTelemetrySection(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    partySilenceWarning: Boolean,
    onPartySilenceWarning: (Boolean) -> Unit
) {
    val tokens = LocalStudioTokens.current
    val partyVu by remember(telemetryFlow) {
        telemetryFlow
            .map { ((it.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100) }
            .distinctUntilChanged()
    }.collectAsState(
        initial = ((telemetryFlow.value.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100)
    )
    val latestOnPartySilenceWarning by rememberUpdatedState(onPartySilenceWarning)

    LaunchedEffect(partyVu == 0) {
        if (partyVu == 0) {
            delay(3000)
            latestOnPartySilenceWarning(true)
        } else {
            latestOnPartySilenceWarning(false)
        }
    }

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

@Composable
private fun PartyBroadcastCard(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    partyPeersFlow: StateFlow<List<PartyPeerUiState>>,
    hostLabel: String,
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
    onSelectPartyCodec: (profile: Int) -> Unit,
    onSelectPartyBitrate: (kbps: Int) -> Unit,
    onToggleForwardPartyPc: (Boolean) -> Unit,
    onUpdatePartyPeerTrim: (peerIp: String, gainDb: Float, delayTrimMs: Int) -> Unit,
    onToggleMuteLocalParty: (Boolean) -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    val context = LocalContext.current
    var codecDrawerOpen by remember { mutableStateOf(false) }

    val resolvedAppSourceLabel by produceState(
        initialValue = if (partyCapturePackages.isEmpty()) "All Apps (Full Device Audio)" else "${partyCapturePackages.size} Selected App(s)",
        partyCapturePackages,
        context
    ) {
        if (partyCapturePackages.isEmpty()) {
            value = "All Apps (Full Device Audio)"
            return@produceState
        }
        value = withContext(Dispatchers.IO) {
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

    val latestOnPartySilenceWarning by rememberUpdatedState(onPartySilenceWarning)
    LaunchedEffect(castPhoneInternalAudio) {
        if (!castPhoneInternalAudio) {
            latestOnPartySilenceWarning(false)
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
                        text = "Phone Media & Party Mode",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    PartyBroadcastStatusSubtitle(
                        telemetryFlow = telemetryFlow,
                        hostLabel = hostLabel,
                        castPhoneInternalAudio = castPhoneInternalAudio
                    )
                }
            }
            StudioToggleSwitch(
                checked = castPhoneInternalAudio,
                onCheckedChange = onTogglePartyCast,
                checkedTrackColor = tokens.party,
                checkedThumbColor = Color.White,
                modifier = Modifier.semantics {
                    contentDescription = if (castPhoneInternalAudio) {
                        "Stop phone media and party broadcast"
                    } else {
                        "Start phone media and party broadcast"
                    }
                }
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
                        text = if (castPhoneInternalAudio) "Audio Source (applies on restart)" else "Audio Source",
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
                Spacer(Modifier.width(8.dp))
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = tokens.accentSoft,
                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f)),
                    modifier = Modifier
                        .heightIn(min = 40.dp)
                        .alpha(if (castPhoneInternalAudio) 0.55f else 1f)
                        .clickable { onOpenAppPicker() }
                ) {
                    Box(
                        modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                        contentAlignment = Alignment.Center
                    ) {
                        Text(
                            text = "Pick Apps",
                            fontSize = 11.sp,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent
                        )
                    }
                }
            }
        }

        // Active Party Telemetry (scoped 16 Hz leaf composable)
        AnimatedVisibility(visible = castPhoneInternalAudio) {
            PartyLiveTelemetrySection(
                telemetryFlow = telemetryFlow,
                partySilenceWarning = partySilenceWarning,
                onPartySilenceWarning = onPartySilenceWarning
            )
        }

        // Per-Peer Gain & +-50 ms Delay Trim Controls (visible when peers > 0)
        PartyPeersTrimSection(
            castPhoneInternalAudio = castPhoneInternalAudio,
            partyPeersFlow = partyPeersFlow,
            onUpdatePartyPeerTrim = onUpdatePartyPeerTrim
        )

        // Party QR Invite Button (full width, 48dp height)
        Surface(
            shape = RoundedCornerShape(14.dp),
            color = tokens.surface2,
            border = BorderStroke(1.dp, tokens.borderHair),
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp)
                .clickable { onShowPartyQr() }
        ) {
            Row(
                modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.QrCode,
                    contentDescription = null,
                    tint = tokens.textPrimary,
                    modifier = Modifier.size(16.dp)
                )
                Spacer(Modifier.width(6.dp))
                Text(
                    text = "Share Party Join QR",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
        }

        // Collapsible Party Codec
        FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 8.dp) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 40.dp)
                    .clickable { codecDrawerOpen = !codecDrawerOpen },
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = "Broadcast Codec",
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
                                    .heightIn(min = 40.dp)
                                    .clickable { onSelectPartyCodec(idx) },
                                shape = RoundedCornerShape(10.dp),
                                color = if (selected) tokens.partySoft else tokens.unselectedPill,
                                border = BorderStroke(
                                    1.dp,
                                    if (selected) tokens.party.copy(alpha = 0.5f) else tokens.borderHair
                                )
                            ) {
                                Box(
                                    modifier = Modifier.padding(vertical = 8.dp),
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
                                        .heightIn(min = 40.dp)
                                        .clickable { onSelectPartyBitrate(kbps) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (selected) tokens.partySoft else tokens.unselectedPill,
                                    border = BorderStroke(
                                        1.dp,
                                        if (selected) tokens.party.copy(alpha = 0.5f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 8.dp),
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
                    .heightIn(min = 48.dp)
                    .alpha(if (castPhoneInternalAudio) 0.55f else 1f)
                    .clickable {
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
                    modifier = Modifier.padding(vertical = 10.dp, horizontal = 8.dp),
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
                    .heightIn(min = 48.dp)
                    .clickable { onToggleMuteLocalParty(!muteHostSpeakerInParty) },
                shape = RoundedCornerShape(12.dp),
                color = tokens.surface2,
                border = BorderStroke(
                    1.dp,
                    if (muteHostSpeakerInParty) tokens.accent.copy(alpha = 0.45f) else tokens.borderHair
                )
            ) {
                Box(
                    modifier = Modifier.padding(vertical = 10.dp, horizontal = 8.dp),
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
private fun PartyPeersTrimSection(
    castPhoneInternalAudio: Boolean,
    partyPeersFlow: StateFlow<List<PartyPeerUiState>>,
    onUpdatePartyPeerTrim: (peerIp: String, gainDb: Float, delayTrimMs: Int) -> Unit
) {
    val partyPeers by partyPeersFlow.collectAsState()
    val tokens = LocalStudioTokens.current

    AnimatedVisibility(visible = castPhoneInternalAudio && partyPeers.isNotEmpty()) {
        FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 8.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Text(
                    text = "Peer Mix & Sync Trim",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = tokens.textPrimary
                )
                Text(
                    text = "${partyPeers.size} ${if (partyPeers.size == 1) "peer" else "peers"}",
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.partyText
                )
            }
            partyPeers.forEachIndexed { index, peer ->
                if (index > 0) {
                    HorizontalDivider(color = tokens.borderHair)
                }
                key(peer.ip) {
                    PartyPeerTrimRow(
                        peer = peer,
                        onUpdateTrim = { gainDb, delayTrimMs ->
                            onUpdatePartyPeerTrim(peer.ip, gainDb, delayTrimMs)
                        }
                    )
                }
            }
        }
    }
}

@Composable
private fun PartyPeerTrimRow(
    peer: PartyPeerUiState,
    onUpdateTrim: (gainDb: Float, delayTrimMs: Int) -> Unit
) {
    val tokens = LocalStudioTokens.current
    var localGainDb by remember(peer.ip) { mutableFloatStateOf(peer.gainDb) }
    var localDelayTrimMs by remember(peer.ip) { mutableIntStateOf(peer.delayTrimMs) }
    var isDraggingGain by remember(peer.ip) { mutableStateOf(false) }
    var isDraggingDelay by remember(peer.ip) { mutableStateOf(false) }

    LaunchedEffect(peer.gainDb) {
        if (!isDraggingGain) {
            localGainDb = peer.gainDb
        }
    }
    LaunchedEffect(peer.delayTrimMs) {
        if (!isDraggingDelay) {
            localDelayTrimMs = peer.delayTrimMs
        }
    }

    val effectiveDelayMs = (peer.delayMs + localDelayTrimMs).coerceIn(0, 2000)
    val gainLabel = if (kotlin.math.abs(localGainDb) < 0.05f) {
        "0.0 dB"
    } else {
        "${"%.1f".format(localGainDb)} dB"
    }
    val delayLabel = if (localDelayTrimMs >= 0) {
        "+${localDelayTrimMs} ms"
    } else {
        "${localDelayTrimMs} ms"
    }
    val isModified = kotlin.math.abs(localGainDb) >= 0.05f || localDelayTrimMs != 0

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(2.dp)
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = peer.ip,
                    fontSize = 11.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Text(
                    text = if (localDelayTrimMs == 0) {
                        "Sync ${peer.delayMs} ms"
                    } else {
                        "Sync ${peer.delayMs} ms → ${effectiveDelayMs} ms"
                    },
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    color = tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
            Spacer(Modifier.width(8.dp))
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = if (isModified) tokens.partySoft else tokens.unselectedPill,
                border = BorderStroke(
                    1.dp,
                    if (isModified) tokens.party.copy(alpha = 0.45f) else tokens.borderHair
                ),
                modifier = Modifier
                    .heightIn(min = 36.dp)
                    .alpha(if (isModified) 1f else 0.55f)
                    .semantics(mergeDescendants = true) {
                        role = Role.Button
                        contentDescription = "Reset gain and delay trim for peer ${peer.ip}"
                        stateDescription = if (isModified) "Modified" else "Default"
                    }
                    .clickable(enabled = isModified) {
                        isDraggingGain = false
                        isDraggingDelay = false
                        localGainDb = 0f
                        localDelayTrimMs = 0
                        onUpdateTrim(0f, 0)
                    }
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Refresh,
                        contentDescription = null,
                        tint = if (isModified) tokens.partyText else tokens.textMuted,
                        modifier = Modifier.size(13.dp)
                    )
                    Text(
                        text = "Reset",
                        fontSize = 10.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (isModified) tokens.partyText else tokens.textMuted
                    )
                }
            }
        }

        // Compact Gain Trim (-24 dB .. 0 dB, attenuation-only)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "Gain",
                fontSize = 10.sp,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textSecondary
            )
            Text(
                text = gainLabel,
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    fontFeatureSettings = "tnum"
                ),
                color = tokens.partyText
            )
        }
        StudioSlider(
            value = localGainDb,
            onValueChange = { raw ->
                isDraggingGain = true
                val snapped = (raw * 2f).roundToInt() / 2f
                localGainDb = snapped.coerceIn(
                    AudioEngineService.PARTY_PEER_GAIN_MIN_DB,
                    AudioEngineService.PARTY_PEER_GAIN_MAX_DB
                )
                onUpdateTrim(localGainDb, localDelayTrimMs)
            },
            onValueChangeFinished = {
                isDraggingGain = false
                onUpdateTrim(localGainDb, localDelayTrimMs)
            },
            valueRange = AudioEngineService.PARTY_PEER_GAIN_MIN_DB..AudioEngineService.PARTY_PEER_GAIN_MAX_DB,
            centerZero = false,
            defaultValue = 0f,
            accentColor = tokens.party,
            glowColor = tokens.party.copy(alpha = 0.25f),
            modifier = Modifier.semantics {
                contentDescription = "Gain trim for peer ${peer.ip}"
                stateDescription = gainLabel
            }
        )

        // Compact Delay Trim (-50 ms .. +50 ms)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = "Delay Trim",
                fontSize = 10.sp,
                fontWeight = FontWeight.SemiBold,
                color = tokens.textSecondary
            )
            Text(
                text = delayLabel,
                style = MaterialTheme.typography.labelSmall.copy(
                    fontSize = 10.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    fontFeatureSettings = "tnum"
                ),
                color = tokens.accent
            )
        }
        StudioSlider(
            value = localDelayTrimMs.toFloat(),
            onValueChange = { raw ->
                isDraggingDelay = true
                localDelayTrimMs = raw.roundToInt().coerceIn(-50, 50)
                onUpdateTrim(localGainDb, localDelayTrimMs)
            },
            onValueChangeFinished = {
                isDraggingDelay = false
                onUpdateTrim(localGainDb, localDelayTrimMs)
            },
            valueRange = -50f..50f,
            centerZero = true,
            defaultValue = 0f,
            accentColor = tokens.accent,
            glowColor = tokens.accentGlow,
            modifier = Modifier.semantics {
                contentDescription = "Delay trim for peer ${peer.ip}"
                stateDescription = delayLabel
            }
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
