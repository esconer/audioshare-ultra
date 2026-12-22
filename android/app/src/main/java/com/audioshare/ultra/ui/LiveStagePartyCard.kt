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
internal fun PartyBroadcastCard(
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
        3 -> "Pure VBR · ${partyBitrateKbps}k"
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
                        listOf(0 to "Opus RLD", 1 to "16-Bit", 2 to "10ms Stab", 3 to "Pure VBR").forEach { (idx, lbl) ->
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
                                    modifier = Modifier.padding(horizontal = 2.dp, vertical = 8.dp),
                                    contentAlignment = Alignment.Center
                                ) {
                                    Text(
                                        text = lbl,
                                        fontSize = 10.sp,
                                        maxLines = 1,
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

