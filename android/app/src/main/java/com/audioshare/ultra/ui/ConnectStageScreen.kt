package com.audioshare.ultra.ui

import android.os.Build
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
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
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Podcasts
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.audioshare.ultra.MainActivity

@Composable
fun ConnectStageScreen(
    discoveredHosts: List<DiscoveredHostItem>,
    savedWolHosts: List<WolHostEntry>,
    lastHostAddress: String,
    isBatteryUnrestricted: Boolean,
    hasLocalNetworkPerm: Boolean,
    localNetworkPermDenied: Boolean,
    onRequestLocalNetworkPerm: () -> Unit,
    onOpenAppSettings: () -> Unit,
    onRequestBatteryExemption: () -> Unit,
    onConnectDiscovered: (DiscoveredHostItem) -> Unit,
    onConnectUsbDirect: () -> Unit,
    onConnectLastHost: () -> Unit,
    onWakeWolHost: (WolHostEntry) -> Unit,
    onSaveWolHost: (name: String, mac: String, lastIp: String) -> Boolean,
    onRemoveWolHost: (mac: String) -> Unit,
    onQuickParty: () -> Unit,
    onScanQr: () -> Unit,
    onOpenManualPin: () -> Unit,
    onOpenProSettings: () -> Unit,
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    var showAddWolDialog by remember { mutableStateOf(false) }

    BoxWithConstraints(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 16.dp, vertical = 8.dp)
    ) {
        val isTablet = maxWidth >= 600.dp

        Column(
            modifier = Modifier
                .fillMaxSize()
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            // Header
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column {
                    Text(
                        text = "AUDIOSHARE ULTRA",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 1.6.sp,
                        color = tokens.accent
                    )
                    Text(
                        text = "Studio Radar",
                        style = MaterialTheme.typography.headlineSmall,
                        fontWeight = FontWeight.ExtraBold,
                        color = tokens.textPrimary
                    )
                }
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .flagshipSurface(shape = CircleShape, elevation = 4.dp)
                        .clickable { onOpenProSettings() },
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Settings,
                        contentDescription = "Pro Settings",
                        tint = tokens.textSecondary,
                        modifier = Modifier.size(20.dp)
                    )
                }
            }

            // Android 17+ Local Network Permission Rationale Card
            if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 && !hasLocalNetworkPerm) {
                FlagshipCard(borderColor = tokens.warn.copy(alpha = 0.55f)) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.Wifi,
                            contentDescription = null,
                            tint = tokens.warn,
                            modifier = Modifier.size(18.dp)
                        )
                        Text(
                            text = "Local Network Access Required for Wi-Fi",
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.warn
                        )
                    }
                    Text(
                        text = if (localNetworkPermDenied) {
                            "Local Network permission was denied. Allow it to discover PCs and stream over Wi-Fi, or use USB (127.0.0.1) without it."
                        } else {
                            "Android 17 requires Local Network access for LAN discovery and Wi-Fi streaming. USB (127.0.0.1) works without this permission."
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = tokens.textSecondary
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        FilledTonalButton(
                            onClick = onRequestLocalNetworkPerm,
                            modifier = Modifier.weight(1f)
                        ) {
                            Text("Allow Local Network")
                        }
                        if (localNetworkPermDenied) {
                            OutlinedButton(onClick = onOpenAppSettings) {
                                Text("Settings")
                            }
                        }
                    }
                }
            }

            // Radar Status Banner Card
            RadarStatusBanner(
                hostCount = discoveredHosts.size,
                isBatteryUnrestricted = isBatteryUnrestricted,
                onRequestBatteryExemption = onRequestBatteryExemption
            )

            if (isTablet) {
                // Tablet / Foldable 2-Column Adaptive Layout
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                    verticalAlignment = Alignment.Top
                ) {
                    Column(
                        modifier = Modifier.weight(1.15f),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        HostsAndWolSection(
                            discoveredHosts = discoveredHosts,
                            savedWolHosts = savedWolHosts,
                            lastHostAddress = lastHostAddress,
                            onConnectDiscovered = onConnectDiscovered,
                            onConnectUsbDirect = onConnectUsbDirect,
                            onConnectLastHost = onConnectLastHost,
                            onWakeWolHost = onWakeWolHost,
                            onRemoveWolHost = onRemoveWolHost,
                            onAddWolClick = { showAddWolDialog = true }
                        )
                    }
                    Column(
                        modifier = Modifier.weight(0.85f),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        QuickPartyCard(onClick = onQuickParty)
                        ConnectActionButtonsRow(
                            onScanQr = onScanQr,
                            onOpenManualPin = onOpenManualPin
                        )
                    }
                }
            } else {
                // Phone Single-Column Layout
                HostsAndWolSection(
                    discoveredHosts = discoveredHosts,
                    savedWolHosts = savedWolHosts,
                    lastHostAddress = lastHostAddress,
                    onConnectDiscovered = onConnectDiscovered,
                    onConnectUsbDirect = onConnectUsbDirect,
                    onConnectLastHost = onConnectLastHost,
                    onWakeWolHost = onWakeWolHost,
                    onRemoveWolHost = onRemoveWolHost,
                    onAddWolClick = { showAddWolDialog = true }
                )

                QuickPartyCard(onClick = onQuickParty)

                ConnectActionButtonsRow(
                    onScanQr = onScanQr,
                    onOpenManualPin = onOpenManualPin
                )
            }

            Spacer(Modifier.height(12.dp))
        }
    }

    if (showAddWolDialog) {
        AddWolHostDialog(
            defaultIp = lastHostAddress,
            onSave = { name, mac, ip ->
                val ok = onSaveWolHost(name, mac, ip)
                if (ok) showAddWolDialog = false
                ok
            },
            onDismiss = { showAddWolDialog = false }
        )
    }
}

@Composable
private fun RadarStatusBanner(
    hostCount: Int,
    isBatteryUnrestricted: Boolean,
    onRequestBatteryExemption: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val pulseTransition = rememberInfiniteTransition(label = "radarPulse")
    val pulseProgress by pulseTransition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 2000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "radarRing"
    )

    FlagshipCard(contentPadding = 12.dp) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Box(
                modifier = Modifier.size(42.dp),
                contentAlignment = Alignment.Center
            ) {
                Canvas(modifier = Modifier.fillMaxSize()) {
                    if (size.minDimension <= 0f) return@Canvas
                    val maxR = size.minDimension / 2f
                    val r = (maxR * (0.48f + 0.52f * pulseProgress)).coerceAtLeast(0.5f)
                    drawCircle(
                        color = tokens.accent.copy(alpha = ((1f - pulseProgress) * 0.7f).coerceIn(0f, 1f)),
                        radius = r,
                        style = Stroke(width = 1.5.dp.toPx())
                    )
                }
                Box(
                    modifier = Modifier
                        .size(32.dp)
                        .clip(CircleShape)
                        .background(tokens.accentSoft),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Wifi,
                        contentDescription = null,
                        tint = tokens.accent,
                        modifier = Modifier.size(16.dp)
                    )
                }
            }

            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "Local Network & USB Ready",
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary
                )
                Text(
                    text = if (hostCount > 0) {
                        "$hostCount wire v3 host(s) · Wi-Fi & USB ADB"
                    } else {
                        "Scanning LAN & USB for wire v3 hosts..."
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }

            Surface(
                shape = RoundedCornerShape(999.dp),
                color = if (isBatteryUnrestricted) tokens.accentSoft else tokens.warnSoft,
                border = BorderStroke(
                    1.dp,
                    if (isBatteryUnrestricted) tokens.accent.copy(alpha = 0.35f) else tokens.warn.copy(alpha = 0.45f)
                ),
                modifier = Modifier.clickable {
                    onRequestBatteryExemption()
                }
            ) {
                Text(
                    text = if (isBatteryUnrestricted) "Battery OK" else "Fix Battery",
                    fontSize = 10.sp,
                    fontWeight = FontWeight.Bold,
                    color = if (isBatteryUnrestricted) tokens.accent else tokens.warn,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                )
            }
        }
    }
}

@Composable
private fun HostsAndWolSection(
    discoveredHosts: List<DiscoveredHostItem>,
    savedWolHosts: List<WolHostEntry>,
    lastHostAddress: String,
    onConnectDiscovered: (DiscoveredHostItem) -> Unit,
    onConnectUsbDirect: () -> Unit,
    onConnectLastHost: () -> Unit,
    onWakeWolHost: (WolHostEntry) -> Unit,
    onRemoveWolHost: (mac: String) -> Unit,
    onAddWolClick: () -> Unit
) {
    val tokens = LocalStudioTokens.current

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = "ONLINE & SLEEPING PCS",
            fontSize = 10.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = 1.4.sp,
            color = tokens.textMuted
        )
        Text(
            text = "+ Add WoL PC",
            fontSize = 11.sp,
            fontWeight = FontWeight.SemiBold,
            color = tokens.accent,
            modifier = Modifier.clickable { onAddWolClick() }
        )
    }

    if (discoveredHosts.isNotEmpty()) {
        discoveredHosts.forEach { host ->
            FlagshipCard(
                modifier = Modifier.clickable { onConnectDiscovered(host) },
                contentPadding = 14.dp,
                contentSpacing = 12.dp
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.Top
                ) {
                    Row(
                        modifier = Modifier.weight(1f),
                        horizontalArrangement = Arrangement.spacedBy(12.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(
                            modifier = Modifier
                                .size(44.dp)
                                .clip(RoundedCornerShape(14.dp))
                                .background(tokens.accentSoft),
                            contentAlignment = Alignment.Center
                        ) {
                            Icon(
                                imageVector = if (host.isUsb) Icons.Rounded.Usb else Icons.Rounded.Computer,
                                contentDescription = null,
                                tint = tokens.accent,
                                modifier = Modifier.size(22.dp)
                            )
                        }
                        Column(modifier = Modifier.weight(1f)) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp)
                            ) {
                                Text(
                                    text = host.name,
                                    style = MaterialTheme.typography.titleSmall,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.textPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                                if (host.encrypted) {
                                    Icon(
                                        imageVector = Icons.Rounded.Lock,
                                        contentDescription = "Encrypted",
                                        tint = tokens.accent,
                                        modifier = Modifier.size(14.dp)
                                    )
                                }
                            }
                            Text(
                                text = "${host.addr} · wire v3",
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                                color = tokens.textSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }

                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = tokens.accentSoft,
                        border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.32f))
                    ) {
                        Text(
                            text = if (host.isUsb) "USB Direct · 2.5ms" else "Wi-Fi · LAN",
                            fontSize = 10.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.accent,
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp)
                        )
                    }
                }

                FlagshipPrimaryButton(
                    onClick = { onConnectDiscovered(host) },
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(44.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp)
                ) {
                    Text(
                        text = "1-Tap Stream Audio",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.ExtraBold
                    )
                }
            }
        }
    } else {
        FlagshipCard(contentPadding = 14.dp, contentSpacing = 10.dp) {
            Text(
                text = "No Online PCs Detected Yet",
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.Bold,
                color = tokens.textPrimary
            )
            Text(
                text = "Open AudioShare Ultra on your PC on the same Wi-Fi, or connect directly over USB ADB.",
                style = MaterialTheme.typography.bodySmall,
                color = tokens.textSecondary
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                FlagshipPrimaryButton(
                    onClick = onConnectUsbDirect,
                    modifier = Modifier
                        .weight(1f)
                        .height(42.dp),
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp)
                ) {
                    Icon(Icons.Rounded.Usb, contentDescription = null, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(4.dp))
                    Text("USB Direct", fontSize = 11.sp, fontWeight = FontWeight.Bold, maxLines = 1)
                }
                FlagshipSecondaryButton(
                    onClick = onConnectLastHost,
                    modifier = Modifier
                        .weight(1f)
                        .height(42.dp),
                    contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp)
                ) {
                    Text(
                        text = "Last: ${lastHostAddress.substringBefore(":")}",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
        }
    }

    // Sleeping PCs (Wake-on-LAN)
    savedWolHosts.forEach { wolHost ->
        FlagshipCard(contentPadding = 12.dp) {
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
                            .size(40.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(tokens.surface2),
                        contentAlignment = Alignment.Center
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.PowerSettingsNew,
                            contentDescription = null,
                            tint = tokens.textMuted,
                            modifier = Modifier.size(20.dp)
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = "${wolHost.name} (Asleep)",
                            style = MaterialTheme.typography.bodyMedium,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.textPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                        Text(
                            text = "MAC ${wolHost.mac}",
                            style = MaterialTheme.typography.labelSmall,
                            fontFamily = FontFamily.Monospace,
                            color = tokens.textSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = tokens.accentSoft,
                        border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f)),
                        modifier = Modifier.clickable { onWakeWolHost(wolHost) }
                    ) {
                        Text(
                            text = "Wake & Stream",
                            fontSize = 10.sp,
                            fontWeight = FontWeight.Bold,
                            color = tokens.accent,
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                        )
                    }
                    IconButton(
                        onClick = { onRemoveWolHost(wolHost.mac) },
                        modifier = Modifier.size(30.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.DeleteOutline,
                            contentDescription = "Remove sleeping PC",
                            tint = tokens.textMuted,
                            modifier = Modifier.size(16.dp)
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun QuickPartyCard(onClick: () -> Unit) {
    val tokens = LocalStudioTokens.current
    FlagshipCard(
        modifier = Modifier.clickable { onClick() },
        contentPadding = 12.dp
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Row(
                modifier = Modifier.weight(1f),
                horizontalArrangement = Arrangement.spacedBy(12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(tokens.partySoft),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Podcasts,
                        contentDescription = null,
                        tint = tokens.partyText,
                        modifier = Modifier.size(20.dp)
                    )
                }
                Column {
                    Text(
                        text = "Broadcast Without a PC",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Party Mode or Wireless Mic",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.textSecondary
                    )
                }
            }
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.partySoft,
                border = BorderStroke(1.dp, tokens.party.copy(alpha = 0.35f))
            ) {
                Text(
                    text = "Party",
                    fontSize = 10.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.partyText,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp)
                )
            }
        }
    }
}

@Composable
private fun ConnectActionButtonsRow(
    onScanQr: () -> Unit,
    onOpenManualPin: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val btnShape = RoundedCornerShape(16.dp)
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        Box(
            modifier = Modifier
                .weight(1f)
                .flagshipSurface(shape = btnShape, elevation = 4.dp)
                .clickable { onScanQr() }
                .padding(vertical = 12.dp, horizontal = 10.dp),
            contentAlignment = Alignment.Center
        ) {
            Row(
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.QrCodeScanner,
                    contentDescription = null,
                    tint = tokens.textSecondary,
                    modifier = Modifier.size(16.dp)
                )
                Spacer(Modifier.width(6.dp))
                Text(
                    text = "Scan PC QR",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = tokens.textSecondary
                )
            }
        }

        Box(
            modifier = Modifier
                .weight(1f)
                .flagshipSurface(shape = btnShape, elevation = 4.dp)
                .clickable { onOpenManualPin() }
                .padding(vertical = 12.dp, horizontal = 10.dp),
            contentAlignment = Alignment.Center
        ) {
            Row(
                horizontalArrangement = Arrangement.Center,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Icon(
                    imageVector = Icons.Rounded.Lock,
                    contentDescription = null,
                    tint = tokens.textSecondary,
                    modifier = Modifier.size(16.dp)
                )
                Spacer(Modifier.width(6.dp))
                Text(
                    text = "Manual IP / PIN",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = tokens.textSecondary
                )
            }
        }
    }
}

@Composable
private fun AddWolHostDialog(
    defaultIp: String,
    onSave: (name: String, mac: String, lastIp: String) -> Boolean,
    onDismiss: () -> Unit
) {
    var pcName by remember { mutableStateOf("STUDIO-RIG") }
    var macInput by remember { mutableStateOf("") }
    var ipInput by remember { mutableStateOf(defaultIp) }
    var errorText by remember { mutableStateOf<String?>(null) }

    val tokens = LocalStudioTokens.current
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = tokens.surface1,
        titleContentColor = tokens.textPrimary,
        textContentColor = tokens.textSecondary,
        shape = RoundedCornerShape(24.dp),
        title = {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Icon(Icons.Rounded.Add, contentDescription = null)
                Text("Add Sleeping PC (Wake-on-LAN)")
            }
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Sends a 102-byte UDP magic packet to 255.255.255.255:9 to wake your PC.",
                    style = MaterialTheme.typography.bodySmall
                )
                val fieldColors = flagshipTextFieldColors()
                OutlinedTextField(
                    value = pcName,
                    onValueChange = { pcName = it },
                    label = { Text("PC Name") },
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    colors = fieldColors,
                    modifier = Modifier.fillMaxWidth()
                )
                OutlinedTextField(
                    value = macInput,
                    onValueChange = {
                        macInput = it
                        errorText = null
                    },
                    label = { Text("MAC Address (e.g. AA:BB:CC:DD:EE:FF)") },
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    colors = fieldColors,
                    textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                    modifier = Modifier.fillMaxWidth()
                )
                OutlinedTextField(
                    value = ipInput,
                    onValueChange = { ipInput = it },
                    label = { Text("Last Host IP:Port (Optional)") },
                    singleLine = true,
                    shape = RoundedCornerShape(12.dp),
                    colors = fieldColors,
                    textStyle = MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace),
                    modifier = Modifier.fillMaxWidth()
                )
                if (errorText != null) {
                    Text(
                        text = errorText.orEmpty(),
                        style = MaterialTheme.typography.labelSmall,
                        color = MaterialTheme.colorScheme.error
                    )
                }
            }
        },
        confirmButton = {
            TextButton(onClick = {
                if (!onSave(pcName, macInput, ipInput)) {
                    errorText = "Enter a valid 6-byte MAC address (e.g. A4:BF:01:8C:92:10)."
                }
            }) {
                Text("Save")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("Cancel") }
        }
    )
}
