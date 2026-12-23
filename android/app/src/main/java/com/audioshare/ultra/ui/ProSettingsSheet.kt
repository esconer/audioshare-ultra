package com.audioshare.ultra.ui

import android.os.Build
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Share
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProSettingsSheet(
    useMaterialYou: Boolean,
    m3ColorSeed: String,
    qualityMode: Int,
    compressedBitrateKbps: Int,
    isConnected: Boolean,
    wireProtocolMismatch: Boolean = false,
    exclusiveAudioFocus: Boolean,
    stopOnDisconnect: Boolean,
    mediaStyleNotification: Boolean,
    appVersion: String,
    onToggleMaterialYou: (Boolean) -> Unit,
    onSelectM3ColorSeed: (String) -> Unit,
    onSelectQualityMode: (mode: Int, mediaCmd: Int) -> Unit,
    onSelectBitrate: (kbps: Int, cmdIdx: Int) -> Unit,
    onToggleExclusiveAudioFocus: (Boolean) -> Unit,
    onToggleStopOnDisconnect: (Boolean) -> Unit,
    onToggleMediaStyleNotification: (Boolean) -> Unit,
    onExportTraceCsv: () -> Unit,
    onCopyDiagnostics: () -> Unit,
    onDismiss: () -> Unit,
    autoUsbHandoffEnabled: Boolean = false,
    onToggleAutoUsbHandoff: (Boolean) -> Unit = {},
    perRouteProfilesEnabled: Boolean = false,
    onTogglePerRouteProfiles: (Boolean) -> Unit = {},
    autoCheckUpdates: Boolean = false,
    updateUiState: UpdateUiState = UpdateUiState.Idle,
    onAutoCheckUpdatesChange: (Boolean) -> Unit = {},
    onCheckForUpdatesNow: () -> Unit = {},
    onDownloadUpdate: () -> Unit = {}
) {
    val tokens = LocalStudioTokens.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    val modeName = when (qualityMode) {
        1 -> "16-Bit Lossless"
        2 -> "Smooth Wi-Fi (Opus)"
        3 -> "Max Range (2.4G)"
        4 -> "24-Bit Master"
        else -> "Auto"
    }
    val isLosslessMode = qualityMode == 1 || qualityMode == 4
    val stabilityMode = qualityMode == 3
    val bitrateChoices = if (stabilityMode) listOf(96, 160) else listOf(96, 160, 256, 320, 510)
    val effectiveBitrate = if (stabilityMode) compressedBitrateKbps.coerceIn(96, 160) else compressedBitrateKbps
    val codecSummaryText = if (isLosslessMode) "$modeName · PCM/LPC" else "$modeName · ${effectiveBitrate}k"

    val wireBadgeText = when {
        !isConnected -> "Standby"
        wireProtocolMismatch -> "Legacy v2"
        else -> "Active · Wire v3"
    }
    val wireBadgeColor = when {
        !isConnected -> tokens.textSecondary
        wireProtocolMismatch -> tokens.dangerText
        else -> tokens.accent
    }
    val wireBadgeBg = when {
        !isConnected -> tokens.surface3
        wireProtocolMismatch -> tokens.dangerSoft
        else -> tokens.accentSoft
    }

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
                        text = "Pro Engine & Safeguards",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Codec Quality, Player Focus & Theme",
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
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                // Material You Dynamic Color Toggle + 4 Seed Swatches (+ System on Android 12+)
                FlagshipSubCard(contentSpacing = 10.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .padding(end = 12.dp)
                        ) {
                            Text(
                                text = "Material You Dynamic Color",
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.textPrimary
                            )
                            Text(
                                text = if (!useMaterialYou) {
                                    "Off = Minimal Studio Obsidian"
                                } else if (m3ColorSeed == MaterialYouSeed.KEY_SYSTEM && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                    "Material You · System Wallpaper"
                                } else {
                                    "Material You · ${MaterialYouSeed.fromKey(m3ColorSeed).label}"
                                },
                                style = MaterialTheme.typography.labelSmall,
                                color = tokens.textSecondary
                            )
                        }
                        StudioToggleSwitch(
                            checked = useMaterialYou,
                            onCheckedChange = onToggleMaterialYou
                        )
                    }

                    AnimatedVisibility(visible = useMaterialYou) {
                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(6.dp)
                            ) {
                                MaterialYouSeed.entries.forEach { seed ->
                                    val selected = m3ColorSeed == seed.key
                                    Surface(
                                        modifier = Modifier
                                            .weight(1f)
                                            .heightIn(min = 44.dp)
                                            .clickable { onSelectM3ColorSeed(seed.key) },
                                        shape = RoundedCornerShape(10.dp),
                                        color = seed.swatchBg,
                                        border = BorderStroke(
                                            width = if (selected) 1.5.dp else 1.dp,
                                            color = if (selected) Color.White.copy(alpha = 0.78f) else seed.swatchAccent.copy(alpha = 0.30f)
                                        )
                                    ) {
                                        Box(
                                            modifier = Modifier.padding(vertical = 8.dp, horizontal = 4.dp),
                                            contentAlignment = Alignment.Center
                                        ) {
                                            Text(
                                                text = seed.label,
                                                fontSize = 11.sp,
                                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                                color = seed.swatchAccent,
                                                maxLines = 1,
                                                overflow = TextOverflow.Ellipsis
                                            )
                                        }
                                    }
                                }
                            }
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                val isSystem = m3ColorSeed == MaterialYouSeed.KEY_SYSTEM
                                Surface(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .heightIn(min = 44.dp)
                                        .clickable { onSelectM3ColorSeed(MaterialYouSeed.KEY_SYSTEM) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (isSystem) tokens.accentSoft else tokens.unselectedPill,
                                    border = BorderStroke(
                                        1.dp,
                                        if (isSystem) tokens.accent.copy(alpha = 0.65f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 8.dp, horizontal = 8.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = "System Wallpaper Dynamic Color (Android 12+)",
                                            fontSize = 11.sp,
                                            fontWeight = if (isSystem) FontWeight.Bold else FontWeight.Medium,
                                            color = if (isSystem) tokens.accent else tokens.textSecondary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                // Host Codec & Bitrate (96k - 510k)
                FlagshipSubCard(contentSpacing = 10.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Host Codec & Bitrate",
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier
                                .weight(1f)
                                .padding(end = 8.dp)
                        )
                        Text(
                            text = codecSummaryText,
                            style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }

                    if (!isConnected) {
                        Text(
                            text = "Connect to a host to change live codec & bitrate.",
                            style = MaterialTheme.typography.labelSmall,
                            color = tokens.textMuted
                        )
                    }

                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            CodecModePill(
                                label = "Auto",
                                selected = qualityMode == 0,
                                onClick = { onSelectQualityMode(0, 1) },
                                modifier = Modifier.weight(1f)
                            )
                            CodecModePill(
                                label = "16-Bit Lossless",
                                selected = qualityMode == 1,
                                onClick = { onSelectQualityMode(1, 2) },
                                modifier = Modifier.weight(1f)
                            )
                            CodecModePill(
                                label = "24-Bit Master",
                                selected = qualityMode == 4,
                                onClick = { onSelectQualityMode(4, 5) },
                                modifier = Modifier.weight(1f)
                            )
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            CodecModePill(
                                label = "Smooth Wi-Fi (Opus)",
                                selected = qualityMode == 2,
                                onClick = { onSelectQualityMode(2, 3) },
                                modifier = Modifier.weight(1.15f)
                            )
                            CodecModePill(
                                label = "Max Range (2.4G)",
                                selected = qualityMode == 3,
                                onClick = { onSelectQualityMode(3, 4) },
                                modifier = Modifier.weight(1f)
                            )
                        }
                    }

                    if (!isLosslessMode) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            bitrateChoices.forEachIndexed { idx, kbps ->
                                val selected = effectiveBitrate == kbps
                                Surface(
                                    modifier = Modifier
                                        .weight(1f)
                                        .heightIn(min = 44.dp)
                                        .clickable { onSelectBitrate(kbps, idx) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (selected) tokens.accentSoft else tokens.unselectedPill,
                                    border = BorderStroke(
                                        1.dp,
                                        if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 8.dp, horizontal = 2.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = "${kbps}k",
                                            style = MaterialTheme.typography.labelSmall.copy(
                                                fontSize = 11.sp,
                                                fontFamily = FontFamily.Monospace,
                                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                                fontFeatureSettings = "tnum"
                                            ),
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

                // Player Behavior & Safeguards (3 real AudioEngineService-backed toggles)
                Text(
                    text = "PLAYER BEHAVIOR & SAFEGUARDS",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    letterSpacing = 1.2.sp,
                    color = tokens.textMuted,
                    modifier = Modifier.padding(top = 2.dp, start = 2.dp)
                )

                SafeguardToggleCard(
                    title = "Exclusive Audio Focus",
                    subtitle = "Off = Mix with other phone apps",
                    checked = exclusiveAudioFocus,
                    onCheckedChange = onToggleExclusiveAudioFocus
                )
                SafeguardToggleCard(
                    title = "Stop on Headset / BT Disconnect",
                    subtitle = "Prevents sudden speaker blast",
                    checked = stopOnDisconnect,
                    onCheckedChange = onToggleStopOnDisconnect
                )
                SafeguardToggleCard(
                    title = "Media Style Notification",
                    subtitle = "Lock-screen & Bluetooth media controls",
                    checked = mediaStyleNotification,
                    onCheckedChange = onToggleMediaStyleNotification
                )
                SafeguardToggleCard(
                    title = "Auto USB-C Handoff",
                    subtitle = "Automatically promote Wi-Fi stream to USB-C when plugged in",
                    checked = autoUsbHandoffEnabled,
                    onCheckedChange = onToggleAutoUsbHandoff
                )
                SafeguardToggleCard(
                    title = "Per-Route Audio Profiles",
                    subtitle = "Remember EQ, Pre-Amp, Crossfeed & Night Mode per output route",
                    checked = perRouteProfilesEnabled,
                    onCheckedChange = onTogglePerRouteProfiles
                )

                // Compact Transport Spec Strip bound to live connection / wire protocol state
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 6.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Transport Engine",
                            style = MaterialTheme.typography.labelMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary
                        )
                        Surface(
                            shape = RoundedCornerShape(999.dp),
                            color = wireBadgeBg,
                            border = BorderStroke(1.dp, wireBadgeColor.copy(alpha = 0.35f))
                        ) {
                            Text(
                                text = wireBadgeText,
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold,
                                color = wireBadgeColor,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                            )
                        }
                    }
                    Text(
                        text = "5ms Opus CELT · Hybrid LPC-RED · Smart DTX Silence Saver",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.textMuted
                    )
                }

                // Diagnostics & Logs (reachable even while disconnected for crash/connection troubleshooting)
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 8.dp) {
                    Text(
                        text = "Diagnostics & Logs",
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = tokens.textPrimary
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        FlagshipSecondaryButton(
                            onClick = onCopyDiagnostics,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 10.dp)
                        ) {
                            Icon(Icons.Rounded.Share, contentDescription = null, modifier = Modifier.size(15.dp))
                            Spacer(Modifier.width(5.dp))
                            Text(
                                text = "Copy / Share Diag",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        FlagshipSecondaryButton(
                            onClick = onExportTraceCsv,
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 10.dp)
                        ) {
                            Icon(Icons.Rounded.Download, contentDescription = null, modifier = Modifier.size(15.dp))
                            Spacer(Modifier.width(5.dp))
                            Text(
                                text = "Export Trace (.csv)",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }
                }

                // Updates (opt-in 24h idle check; zero extra permissions)
                FlagshipSubCard(contentPadding = 10.dp, contentSpacing = 8.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .padding(end = 10.dp)
                        ) {
                            Text(
                                text = "Check for Updates",
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.textPrimary
                            )
                            Text(
                                text = "Opt-in: checks once every 24h when idle. Zero extra permissions.",
                                style = MaterialTheme.typography.labelSmall,
                                color = tokens.textSecondary
                            )
                        }
                        StudioToggleSwitch(
                            checked = autoCheckUpdates,
                            onCheckedChange = onAutoCheckUpdatesChange
                        )
                    }

                    val statusText = when (updateUiState) {
                        UpdateUiState.Idle -> "Automatic checks are ${if (autoCheckUpdates) "enabled" else "off"}."
                        UpdateUiState.Checking -> "Checking GitHub Releases..."
                        is UpdateUiState.UpToDate -> "Up to date (v${updateUiState.currentVersion})"
                        is UpdateUiState.Available -> "Update available: v${updateUiState.offer.version}"
                        is UpdateUiState.DownloadEnqueued -> if (updateUiState.viaBrowser) {
                            "Opened v${updateUiState.version} download in browser."
                        } else {
                            "Downloading v${updateUiState.version}. Tap notification when finished to install."
                        }
                        is UpdateUiState.Error -> updateUiState.message
                    }
                    val statusColor = when (updateUiState) {
                        is UpdateUiState.Available -> tokens.accent
                        is UpdateUiState.Error -> tokens.dangerText
                        else -> tokens.textSecondary
                    }
                    Text(
                        text = statusText,
                        style = MaterialTheme.typography.labelSmall,
                        color = statusColor
                    )

                    FlagshipSecondaryButton(
                        onClick = onCheckForUpdatesNow,
                        enabled = updateUiState !is UpdateUiState.Checking,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 48.dp),
                        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                    ) {
                        Text(
                            text = if (updateUiState is UpdateUiState.Checking) "Checking..." else "Check Now",
                            fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }

                    if (updateUiState is UpdateUiState.Available) {
                        FlagshipPrimaryButton(
                            onClick = onDownloadUpdate,
                            modifier = Modifier
                                .fillMaxWidth()
                                .heightIn(min = 48.dp),
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                        ) {
                            Icon(Icons.Rounded.Download, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = if (updateUiState.offer.apkAsset != null) {
                                    "Download APK (v${updateUiState.offer.version})"
                                } else {
                                    "Open Release Page (v${updateUiState.offer.version})"
                                },
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Bold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }
                }

                Text(
                    text = "AudioShare Ultra $appVersion",
                    style = MaterialTheme.typography.labelSmall,
                    fontFamily = FontFamily.Monospace,
                    color = tokens.textMuted
                )
            }
        }
    }
}

@Composable
private fun CodecModePill(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    Surface(
        modifier = modifier
            .heightIn(min = 44.dp)
            .clickable { onClick() },
        shape = RoundedCornerShape(10.dp),
        color = if (selected) tokens.accentSoft else tokens.unselectedPill,
        border = BorderStroke(
            1.dp,
            if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
        )
    ) {
        Box(
            modifier = Modifier.padding(horizontal = 6.dp, vertical = 8.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = label,
                fontSize = 11.sp,
                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                color = if (selected) tokens.accent else tokens.textSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun SafeguardToggleCard(
    title: String,
    subtitle: String,
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit
) {
    val tokens = LocalStudioTokens.current
    FlagshipSubCard(contentPadding = 10.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Column(
                modifier = Modifier
                    .weight(1f)
                    .padding(end = 10.dp)
            ) {
                Text(
                    text = title,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary
                )
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.textSecondary
                )
            }
            StudioToggleSwitch(
                checked = checked,
                onCheckedChange = onCheckedChange
            )
        }
    }
}
