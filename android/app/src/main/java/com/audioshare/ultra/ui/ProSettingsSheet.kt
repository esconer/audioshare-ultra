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
import androidx.compose.foundation.layout.Row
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
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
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
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)

    val modeName = when (qualityMode) {
        1 -> "16-Bit Lossless"
        2 -> "Opus 5 ms"
        3 -> "10ms 2.4G"
        4 -> "24-Bit Master"
        else -> "Smart Auto"
    }
    val stabilityMode = qualityMode == 3
    val bitrateChoices = if (stabilityMode) listOf(96, 160) else listOf(96, 160, 256, 320, 510)
    val effectiveBitrate = if (stabilityMode) compressedBitrateKbps.coerceIn(96, 160) else compressedBitrateKbps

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
                        text = "Pro Engine & Safeguards",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Codec Quality, Wire v3, Player Focus & Theme",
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
                        Switch(
                            checked = useMaterialYou,
                            onCheckedChange = onToggleMaterialYou,
                            colors = SwitchDefaults.colors(
                                checkedThumbColor = tokens.onAccent,
                                checkedTrackColor = tokens.accent
                            )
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
                                            .clickable { onSelectM3ColorSeed(seed.key) },
                                        shape = RoundedCornerShape(10.dp),
                                        color = seed.swatchBg,
                                        border = BorderStroke(
                                            width = if (selected) 1.5.dp else 1.dp,
                                            color = if (selected) Color.White.copy(alpha = 0.78f) else seed.swatchAccent.copy(alpha = 0.30f)
                                        )
                                    ) {
                                        Box(
                                            modifier = Modifier.padding(vertical = 7.dp, horizontal = 4.dp),
                                            contentAlignment = Alignment.Center
                                        ) {
                                            Text(
                                                text = seed.label,
                                                fontSize = 11.sp,
                                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                                color = seed.swatchAccent,
                                                maxLines = 1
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
                                        .clickable { onSelectM3ColorSeed(MaterialYouSeed.KEY_SYSTEM) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (isSystem) tokens.accentSoft else tokens.surface3,
                                    border = BorderStroke(
                                        1.dp,
                                        if (isSystem) tokens.accent.copy(alpha = 0.65f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 6.dp, horizontal = 8.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = "System Wallpaper Dynamic Color (Android 12+)",
                                            fontSize = 10.sp,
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

                // Host Codec & Bitrate (96k - 510k) — Aligned 3-Column Grid matching prototype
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
                            color = tokens.textPrimary
                        )
                        Text(
                            text = "$modeName · ${effectiveBitrate}k",
                            style = MaterialTheme.typography.labelMedium,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent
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
                                label = "Smart Auto",
                                selected = qualityMode == 0,
                                onClick = { onSelectQualityMode(0, 1) },
                                modifier = Modifier.weight(1f)
                            )
                            CodecModePill(
                                label = "16-Bit",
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
                                label = "Opus 5 ms",
                                selected = qualityMode == 2,
                                onClick = { onSelectQualityMode(2, 3) },
                                modifier = Modifier.weight(1f)
                            )
                            CodecModePill(
                                label = "10ms 2.4G Max Range",
                                selected = qualityMode == 3,
                                onClick = { onSelectQualityMode(3, 4) },
                                modifier = Modifier.weight(2f)
                            )
                        }
                    }

                    if (qualityMode == 0 || qualityMode == 2 || qualityMode == 3) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(6.dp)
                        ) {
                            bitrateChoices.forEachIndexed { idx, kbps ->
                                val selected = effectiveBitrate == kbps
                                Surface(
                                    modifier = Modifier
                                        .weight(1f)
                                        .clickable { onSelectBitrate(kbps, idx) },
                                    shape = RoundedCornerShape(10.dp),
                                    color = if (selected) tokens.accentSoft else tokens.surface3,
                                    border = BorderStroke(
                                        1.dp,
                                        if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                                    )
                                ) {
                                    Box(
                                        modifier = Modifier.padding(vertical = 8.dp),
                                        contentAlignment = Alignment.Center
                                    ) {
                                        Text(
                                            text = "${kbps}k",
                                            fontSize = 11.sp,
                                            fontFamily = FontFamily.Monospace,
                                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                            color = if (selected) tokens.accent else tokens.textSecondary
                                        )
                                    }
                                }
                            }
                        }
                    }
                }

                // Honest Read-Only Wire v3 Engine Capability Status Rows
                EngineCapabilityStatusRow(
                    title = "Native 5ms Opus CELT + u16 RED",
                    subtitle = "2.5 ms lookahead · -25% CPU"
                )
                EngineCapabilityStatusRow(
                    title = "Stateless Hybrid LPC-RED",
                    subtitle = "Bit-exact backup + 9-bit fallback"
                )
                EngineCapabilityStatusRow(
                    title = "Smart DTX Silence Sleep",
                    subtitle = "Sleeps radio when PC audio is silent"
                )

                // Player Behavior & Safeguards (3 real AudioEngineService-backed toggles)
                Text(
                    text = "PLAYER BEHAVIOR & SAFEGUARDS",
                    fontSize = 10.sp,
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

                Text(
                    text = "AudioShare Ultra $appVersion · wire v3 (0xA5)",
                    style = MaterialTheme.typography.labelSmall,
                    fontFamily = FontFamily.Monospace,
                    color = tokens.textMuted
                )
            }
        }
    }
}

@Composable
private fun EngineCapabilityStatusRow(
    title: String,
    subtitle: String
) {
    val tokens = LocalStudioTokens.current
    FlagshipSubCard(contentPadding = 11.dp) {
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
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.accentSoft,
                border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
            ) {
                Text(
                    text = "Active · Wire v3",
                    fontSize = 9.sp,
                    fontFamily = FontFamily.Monospace,
                    fontWeight = FontWeight.Bold,
                    color = tokens.accent,
                    modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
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
        modifier = modifier.clickable { onClick() },
        shape = RoundedCornerShape(10.dp),
        color = if (selected) tokens.accentSoft else tokens.surface3,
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
                fontSize = 10.sp,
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
    FlagshipSubCard {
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
            Switch(
                checked = checked,
                onCheckedChange = onCheckedChange,
                colors = SwitchDefaults.colors(
                    checkedThumbColor = tokens.onAccent,
                    checkedTrackColor = tokens.accent
                )
            )
        }
    }
}
