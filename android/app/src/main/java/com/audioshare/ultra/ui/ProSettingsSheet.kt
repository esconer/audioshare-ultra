package com.audioshare.ultra.ui

import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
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
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class)
@Composable
fun ProSettingsSheet(
    useMaterialYou: Boolean,
    qualityMode: Int,
    compressedBitrateKbps: Int,
    isConnected: Boolean,
    appVersion: String,
    onToggleMaterialYou: (Boolean) -> Unit,
    onSelectQualityMode: (mode: Int, mediaCmd: Int) -> Unit,
    onSelectBitrate: (kbps: Int, cmdIdx: Int) -> Unit,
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
                        text = "Pro Engine & Theme",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Material You, Host Codec & Wire v3",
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
                // Material You Dynamic Color Toggle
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
                                text = "Material You Dynamic Color",
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.textPrimary
                            )
                            Text(
                                text = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                    "Off = Studio Obsidian · On = System wallpaper palette"
                                } else {
                                    "Off = Studio Obsidian · On = Expressive Sage palette"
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

                    FlowRow(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp)
                    ) {
                        listOf(
                            0 to "Smart Auto",
                            1 to "16-Bit",
                            4 to "24-Bit Master",
                            2 to "Opus 5 ms",
                            3 to "10ms 2.4G Max Range"
                        ).forEach { (idx, label) ->
                            val selected = qualityMode == idx
                            Surface(
                                shape = RoundedCornerShape(10.dp),
                                color = if (selected) tokens.accentSoft else tokens.surface3,
                                border = BorderStroke(
                                    1.dp,
                                    if (selected) tokens.accent.copy(alpha = 0.5f) else tokens.borderHair
                                ),
                                modifier = Modifier.clickable {
                                    onSelectQualityMode(idx, idx + 1)
                                }
                            ) {
                                Text(
                                    text = label,
                                    fontSize = 11.sp,
                                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium,
                                    color = if (selected) tokens.accent else tokens.textSecondary,
                                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp)
                                )
                            }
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

                // Wire v3 Protocol Engine Status Indicator
                FlagshipSubCard(contentSpacing = 4.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            text = "Wire v3 Protocol Engine",
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary
                        )
                        Surface(
                            shape = RoundedCornerShape(999.dp),
                            color = tokens.accentSoft,
                            border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
                        ) {
                            Text(
                                text = "0xA5 · ACTIVE",
                                fontSize = 10.sp,
                                fontFamily = FontFamily.Monospace,
                                fontWeight = FontWeight.Bold,
                                color = tokens.accent,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp)
                            )
                        }
                    }
                    Text(
                        text = "ASULCTR3 48B HMAC · Native 5/10 ms Opus CELT · Adaptive LPC & Hybrid LPC-RED · Smart DTX",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.textSecondary
                    )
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
