package com.audioshare.ultra.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Build
import android.provider.Settings
import android.widget.Toast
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Computer
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material.icons.rounded.DeleteOutline
import androidx.compose.material.icons.rounded.Download
import androidx.compose.material.icons.rounded.Lock
import androidx.compose.material.icons.rounded.Podcasts
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material.icons.rounded.QrCodeScanner
import androidx.compose.material.icons.rounded.Settings
import androidx.compose.material.icons.rounded.Share
import androidx.compose.material.icons.rounded.Usb
import androidx.compose.material.icons.rounded.Wifi
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.service.UsbHandoffCandidate
import com.audioshare.ultra.service.UsbHandoffMonitor

private const val PC_APP_RELEASES_URL = "https://github.com/esconer/audioshare-ultra/releases"

private enum class PcSetupTab(val label: String) {
    WIFI("Wi-Fi"),
    USB_TETHER("USB Tether"),
    USB_ADB("USB ADB")
}

@Composable
fun ConnectStageScreen(
    discoveredHosts: List<DiscoveredHostItem>,
    savedWolHosts: List<WolHostEntry>,
    lastHostAddress: String,
    isBatteryUnrestricted: Boolean,
    hasLocalNetworkPerm: Boolean,
    localNetworkPermDenied: Boolean,
    awaitingConnectResult: Boolean = false,
    connectingHostAddr: String? = null,
    onCancelConnect: () -> Unit = {},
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
    usbHandoffCandidate: UsbHandoffCandidate? = null,
    onTriggerUsbFastHandoff: () -> Unit = {},
    modifier: Modifier = Modifier
) {
    val tokens = LocalStudioTokens.current
    var showAddWolDialog by rememberSaveable { mutableStateOf(false) }
    var showPcSetupSheet by rememberSaveable { mutableStateOf(false) }
    var pcSetupInitialTabIndex by rememberSaveable { mutableIntStateOf(PcSetupTab.WIFI.ordinal) }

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
                Column(modifier = Modifier.weight(1f)) {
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
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                Box(
                    modifier = Modifier
                        .size(48.dp)
                        .clip(CircleShape)
                        .clickable { onOpenProSettings() },
                    contentAlignment = Alignment.Center
                ) {
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .flagshipSurface(shape = CircleShape, elevation = 4.dp),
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
            }

            // Inline Connecting... state banner with Cancel
            if (awaitingConnectResult) {
                FlagshipCard(
                    borderColor = tokens.accent.copy(alpha = 0.55f),
                    contentPadding = 12.dp
                ) {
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
                            CircularProgressIndicator(
                                color = tokens.accent,
                                strokeWidth = 2.5.dp,
                                modifier = Modifier.size(20.dp)
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = "Connecting to Host...",
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.textPrimary
                                )
                                Text(
                                    text = connectingHostAddr ?: lastHostAddress,
                                    style = MaterialTheme.typography.labelSmall,
                                    fontFamily = FontFamily.Monospace,
                                    color = tokens.accent,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }
                        TextButton(onClick = onCancelConnect) {
                            Text("Cancel", color = tokens.dangerText, fontWeight = FontWeight.SemiBold)
                        }
                    }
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

            // Compact USB-C Fast-Handoff Pill (shown when USB-C is ready while on Wi-Fi)
            val activeUsbHandoff = UsbHandoffMonitor.planWifiToUsbHandoff(
                currentHostAddress = lastHostAddress,
                candidate = usbHandoffCandidate
            )
            if (activeUsbHandoff != null && !awaitingConnectResult) {
                UsbFastHandoffBanner(
                    candidate = activeUsbHandoff,
                    onTriggerHandoff = onTriggerUsbFastHandoff
                )
            }

            if (isTablet) {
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
                            awaitingConnectResult = awaitingConnectResult,
                            connectingHostAddr = connectingHostAddr,
                            onConnectDiscovered = onConnectDiscovered,
                            onConnectLastHost = onConnectLastHost,
                            onWakeWolHost = onWakeWolHost,
                            onRemoveWolHost = onRemoveWolHost,
                            onAddWolClick = { showAddWolDialog = true },
                            onOpenPcSetupGuide = { tab ->
                                pcSetupInitialTabIndex = tab.ordinal
                                showPcSetupSheet = true
                            }
                        )
                    }
                    Column(
                        modifier = Modifier.weight(0.85f),
                        verticalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        SendFromPhoneCard(onClick = onQuickParty)
                        ConnectActionButtonsRow(
                            onConnectUsbDirect = onConnectUsbDirect,
                            onScanQr = onScanQr,
                            onOpenManualPin = onOpenManualPin
                        )
                    }
                }
            } else {
                HostsAndWolSection(
                    discoveredHosts = discoveredHosts,
                    savedWolHosts = savedWolHosts,
                    lastHostAddress = lastHostAddress,
                    awaitingConnectResult = awaitingConnectResult,
                    connectingHostAddr = connectingHostAddr,
                    onConnectDiscovered = onConnectDiscovered,
                    onConnectLastHost = onConnectLastHost,
                    onWakeWolHost = onWakeWolHost,
                    onRemoveWolHost = onRemoveWolHost,
                    onAddWolClick = { showAddWolDialog = true },
                    onOpenPcSetupGuide = { tab ->
                        pcSetupInitialTabIndex = tab.ordinal
                        showPcSetupSheet = true
                    }
                )

                SendFromPhoneCard(onClick = onQuickParty)

                ConnectActionButtonsRow(
                    onConnectUsbDirect = onConnectUsbDirect,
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

    if (showPcSetupSheet) {
        val initialTab = PcSetupTab.entries.getOrElse(pcSetupInitialTabIndex) { PcSetupTab.WIFI }
        PcSetupGuideSheet(
            initialTab = initialTab,
            onDismiss = { showPcSetupSheet = false }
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
    val pulseProgressState = pulseTransition.animateFloat(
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
                    val pulseProgress = pulseProgressState.value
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
                    text = if (hostCount > 0) "Local Network & USB Ready" else "Listening for your PC",
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Text(
                    text = if (hostCount > 0) {
                        "$hostCount host(s) online · Wi-Fi & USB"
                    } else {
                        "Wi-Fi · USB Tethering · USB ADB"
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }

            Box(
                modifier = Modifier
                    .heightIn(min = 48.dp)
                    .clickable { onRequestBatteryExemption() },
                contentAlignment = Alignment.Center
            ) {
                Surface(
                    shape = RoundedCornerShape(999.dp),
                    color = if (isBatteryUnrestricted) tokens.accentSoft else tokens.warnSoft,
                    border = BorderStroke(
                        1.dp,
                        if (isBatteryUnrestricted) tokens.accent.copy(alpha = 0.35f) else tokens.warn.copy(alpha = 0.45f)
                    )
                ) {
                    Text(
                        text = if (isBatteryUnrestricted) "Battery OK" else "Fix Battery",
                        fontSize = 11.sp,
                        fontWeight = FontWeight.Bold,
                        color = if (isBatteryUnrestricted) tokens.accent else tokens.warn,
                        modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)
                    )
                }
            }
        }
    }
}

@Composable
private fun UsbFastHandoffBanner(
    candidate: UsbHandoffCandidate,
    onTriggerHandoff: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val accessibilityLabel =
        "USB-C fast handoff available. Switch from Wi-Fi to ${candidate.displayLabel} at ${candidate.hostIp}."

    FlagshipCard(
        borderColor = tokens.accent.copy(alpha = 0.45f),
        contentPadding = 12.dp
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp)
                .clip(RoundedCornerShape(12.dp))
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    contentDescription = accessibilityLabel
                }
                .clickable(onClick = onTriggerHandoff),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .clip(CircleShape)
                    .background(tokens.accentSoft),
                contentAlignment = Alignment.Center
            ) {
                Icon(
                    imageVector = Icons.Rounded.Usb,
                    contentDescription = null,
                    tint = tokens.accent,
                    modifier = Modifier.size(18.dp)
                )
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "USB-C Ready · Fast Handoff",
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Bold,
                    color = tokens.textPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
                Text(
                    text = "${candidate.displayLabel} · ${candidate.hostIp}",
                    style = MaterialTheme.typography.labelSmall,
                    fontFamily = FontFamily.Monospace,
                    color = tokens.textSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.accentSoft,
                border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.4f))
            ) {
                Text(
                    text = "Switch",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.Bold,
                    color = tokens.accent,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp)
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
    awaitingConnectResult: Boolean,
    connectingHostAddr: String?,
    onConnectDiscovered: (DiscoveredHostItem) -> Unit,
    onConnectLastHost: () -> Unit,
    onWakeWolHost: (WolHostEntry) -> Unit,
    onRemoveWolHost: (mac: String) -> Unit,
    onAddWolClick: () -> Unit,
    onOpenPcSetupGuide: (PcSetupTab) -> Unit
) {
    val tokens = LocalStudioTokens.current
    val hasRealSavedHost = lastHostAddress.isNotBlank() && lastHostAddress != "192.168.42.129:65530"

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically
    ) {
        Text(
            text = "ONLINE & SLEEPING PCS",
            fontSize = 11.sp,
            fontWeight = FontWeight.Bold,
            letterSpacing = 1.4.sp,
            color = tokens.textMuted
        )
        Box(
            modifier = Modifier
                .heightIn(min = 48.dp)
                .clip(RoundedCornerShape(10.dp))
                .clickable { onAddWolClick() }
                .padding(horizontal = 8.dp),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = "+ Add WoL PC",
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
                color = tokens.accent
            )
        }
    }

    if (discoveredHosts.isNotEmpty()) {
        discoveredHosts.forEach { host ->
            val isConnectingThis = awaitingConnectResult && connectingHostAddr == host.addr
            FlagshipCard(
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
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false)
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
                                text = host.addr,
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                                color = tokens.textSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }

                    Spacer(Modifier.width(8.dp))

                    Surface(
                        shape = RoundedCornerShape(999.dp),
                        color = tokens.accentSoft,
                        border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.32f))
                    ) {
                        Text(
                            text = if (host.isUsb) "USB · 2.5ms" else "Wi-Fi",
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.SemiBold,
                            color = tokens.accent,
                            modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp)
                        )
                    }
                }

                FlagshipPrimaryButton(
                    onClick = { onConnectDiscovered(host) },
                    enabled = !awaitingConnectResult,
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = 48.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 10.dp)
                ) {
                    if (isConnectingThis) {
                        CircularProgressIndicator(
                            color = tokens.onAccent,
                            strokeWidth = 2.dp,
                            modifier = Modifier.size(16.dp)
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(
                            text = "Connecting...",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.ExtraBold
                        )
                    } else {
                        Text(
                            text = "1-Tap Stream Audio",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.ExtraBold
                        )
                    }
                }
            }
        }
    } else if (!hasRealSavedHost) {
        FlagshipCard(contentPadding = 14.dp, contentSpacing = 12.dp) {
            Row(
                modifier = Modifier.fillMaxWidth(),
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
                        imageVector = Icons.Rounded.Computer,
                        contentDescription = null,
                        tint = tokens.accent,
                        modifier = Modifier.size(22.dp)
                    )
                }
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(3.dp)
                ) {
                    Text(
                        text = "Requires Free PC App",
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary
                    )
                    Text(
                        text = "Install AudioShare Ultra on Windows or Linux to stream audio over Wi-Fi, USB Tethering, or USB ADB.",
                        style = MaterialTheme.typography.bodySmall,
                        color = tokens.textSecondary
                    )
                }
            }

            HorizontalDivider(color = tokens.borderHair)

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                FlagshipPrimaryButton(
                    onClick = { onOpenPcSetupGuide(PcSetupTab.WIFI) },
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Download,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp)
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        text = "Get PC App",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
                FlagshipSecondaryButton(
                    onClick = { onOpenPcSetupGuide(PcSetupTab.USB_TETHER) },
                    modifier = Modifier
                        .weight(1f)
                        .heightIn(min = 48.dp),
                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                ) {
                    Icon(
                        imageVector = Icons.Rounded.Usb,
                        contentDescription = null,
                        tint = tokens.accent,
                        modifier = Modifier.size(16.dp)
                    )
                    Spacer(Modifier.width(6.dp))
                    Text(
                        text = "USB Setup",
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
        }
    } else {
        FlagshipCard(contentPadding = 14.dp, contentSpacing = 10.dp) {
            Text(
                text = "Waiting for Your PC",
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.Bold,
                color = tokens.textPrimary
            )
            Text(
                text = "Open AudioShare Ultra on your PC over Wi-Fi, USB Tethering, or USB ADB.",
                style = MaterialTheme.typography.bodySmall,
                color = tokens.textSecondary
            )
            FlagshipSecondaryButton(
                onClick = onConnectLastHost,
                enabled = !awaitingConnectResult,
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp),
                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
            ) {
                Text(
                    text = "Reconnect Last: ${AudioEngineService.extractHostAddress(lastHostAddress)}",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 48.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .clickable { onOpenPcSetupGuide(PcSetupTab.WIFI) }
                    .padding(horizontal = 8.dp),
                contentAlignment = Alignment.Center
            ) {
                Text(
                    text = "PC download & USB Tethering guide",
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    color = tokens.accent,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis
                )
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
                    horizontalArrangement = Arrangement.spacedBy(2.dp)
                ) {
                    Box(
                        modifier = Modifier
                            .heightIn(min = 48.dp)
                            .clickable { onWakeWolHost(wolHost) },
                        contentAlignment = Alignment.Center
                    ) {
                        Surface(
                            shape = RoundedCornerShape(999.dp),
                            color = tokens.accentSoft,
                            border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
                        ) {
                            Text(
                                text = "Wake PC",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.Bold,
                                color = tokens.accent,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp)
                            )
                        }
                    }
                    IconButton(
                        onClick = { onRemoveWolHost(wolHost.mac) },
                        modifier = Modifier.size(48.dp)
                    ) {
                        Icon(
                            imageVector = Icons.Rounded.DeleteOutline,
                            contentDescription = "Remove sleeping PC",
                            tint = tokens.textMuted,
                            modifier = Modifier.size(20.dp)
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SendFromPhoneCard(onClick: () -> Unit) {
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
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Send From Phone",
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Wireless PC Mic · Phone Media to PC · Party Mode",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.textSecondary,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis
                    )
                }
            }
            Spacer(Modifier.width(8.dp))
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = tokens.partySoft,
                border = BorderStroke(1.dp, tokens.party.copy(alpha = 0.35f))
            ) {
                Text(
                    text = "Send",
                    fontSize = 11.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = tokens.partyText,
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp)
                )
            }
        }
    }
}

@Composable
private fun ConnectActionButton(
    icon: ImageVector,
    label: String,
    tint: Color,
    fontWeight: FontWeight,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    borderColor: Color? = null
) {
    val btnShape = RoundedCornerShape(16.dp)
    val surfaceMod = if (borderColor != null) {
        modifier
            .heightIn(min = 48.dp)
            .flagshipSurface(shape = btnShape, borderColor = borderColor, elevation = 4.dp)
    } else {
        modifier
            .heightIn(min = 48.dp)
            .flagshipSurface(shape = btnShape, elevation = 4.dp)
    }
    Box(
        modifier = surfaceMod
            .clickable(onClick = onClick)
            .padding(vertical = 10.dp, horizontal = 8.dp),
        contentAlignment = Alignment.Center
    ) {
        Row(
            horizontalArrangement = Arrangement.Center,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(16.dp)
            )
            Spacer(Modifier.width(4.dp))
            Text(
                text = label,
                fontSize = 11.sp,
                fontWeight = fontWeight,
                color = tint,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis
            )
        }
    }
}

@Composable
private fun ConnectActionButtonsRow(
    onConnectUsbDirect: () -> Unit,
    onScanQr: () -> Unit,
    onOpenManualPin: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
        if (maxWidth < 320.dp) {
            // Narrow tablet right pane (600-720 dp): 1+2 stacked layout avoids label truncation
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                ConnectActionButton(
                    icon = Icons.Rounded.Usb,
                    label = "USB ADB",
                    tint = tokens.accent,
                    fontWeight = FontWeight.Bold,
                    borderColor = tokens.accent.copy(alpha = 0.35f),
                    onClick = onConnectUsbDirect,
                    modifier = Modifier.fillMaxWidth()
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    ConnectActionButton(
                        icon = Icons.Rounded.QrCodeScanner,
                        label = "Scan QR",
                        tint = tokens.textSecondary,
                        fontWeight = FontWeight.Medium,
                        onClick = onScanQr,
                        modifier = Modifier.weight(1f)
                    )
                    ConnectActionButton(
                        icon = Icons.Rounded.Lock,
                        label = "Manual IP",
                        tint = tokens.textSecondary,
                        fontWeight = FontWeight.Medium,
                        onClick = onOpenManualPin,
                        modifier = Modifier.weight(1f)
                    )
                }
            }
        } else {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                ConnectActionButton(
                    icon = Icons.Rounded.Usb,
                    label = "USB ADB",
                    tint = tokens.accent,
                    fontWeight = FontWeight.Bold,
                    borderColor = tokens.accent.copy(alpha = 0.35f),
                    onClick = onConnectUsbDirect,
                    modifier = Modifier.weight(1f)
                )
                ConnectActionButton(
                    icon = Icons.Rounded.QrCodeScanner,
                    label = "Scan QR",
                    tint = tokens.textSecondary,
                    fontWeight = FontWeight.Medium,
                    onClick = onScanQr,
                    modifier = Modifier.weight(1f)
                )
                ConnectActionButton(
                    icon = Icons.Rounded.Lock,
                    label = "Manual IP",
                    tint = tokens.textSecondary,
                    fontWeight = FontWeight.Medium,
                    onClick = onOpenManualPin,
                    modifier = Modifier.weight(1f)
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
    var pcName by rememberSaveable { mutableStateOf("STUDIO-RIG") }
    var macInput by rememberSaveable { mutableStateOf("") }
    var ipInput by rememberSaveable { mutableStateOf(defaultIp) }
    var errorText by rememberSaveable { mutableStateOf<String?>(null) }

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
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .imePadding()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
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

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PcSetupGuideSheet(
    initialTab: PcSetupTab,
    onDismiss: () -> Unit
) {
    val tokens = LocalStudioTokens.current
    val context = LocalContext.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var selectedTabIndex by rememberSaveable(initialTab) { mutableIntStateOf(initialTab.ordinal) }
    val selectedTab = PcSetupTab.entries.getOrElse(selectedTabIndex) { PcSetupTab.WIFI }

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
                        text = "PC App & Setup Guide",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.Bold,
                        color = tokens.textPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis
                    )
                    Text(
                        text = "Windows & Linux companion · Wi-Fi or USB",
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
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                // Top card: Free PC App download & share
                FlagshipSubCard(contentPadding = 12.dp, contentSpacing = 10.dp) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(
                            modifier = Modifier
                                .size(38.dp)
                                .clip(RoundedCornerShape(12.dp))
                                .background(tokens.accentSoft),
                            contentAlignment = Alignment.Center
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Computer,
                                contentDescription = null,
                                tint = tokens.accent,
                                modifier = Modifier.size(20.dp)
                            )
                        }
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "Free PC App (Windows & Linux)",
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.Bold,
                                color = tokens.textPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                            Text(
                                text = PC_APP_RELEASES_URL,
                                style = MaterialTheme.typography.labelSmall,
                                fontFamily = FontFamily.Monospace,
                                color = tokens.accent,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        FlagshipPrimaryButton(
                            onClick = {
                                val sendIntent = Intent(Intent.ACTION_SEND).apply {
                                    type = "text/plain"
                                    putExtra(Intent.EXTRA_SUBJECT, "AudioShare Ultra PC App")
                                    putExtra(
                                        Intent.EXTRA_TEXT,
                                        "Download AudioShare Ultra for Windows & Linux: $PC_APP_RELEASES_URL"
                                    )
                                }
                                runCatching {
                                    context.startActivity(
                                        Intent.createChooser(sendIntent, "Send PC App Link")
                                    )
                                }.onFailure {
                                    Toast.makeText(
                                        context,
                                        "Unable to open share menu",
                                        Toast.LENGTH_SHORT
                                    ).show()
                                }
                            },
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp),
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.Share,
                                contentDescription = null,
                                modifier = Modifier.size(16.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = "Send to PC",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Bold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                        FlagshipSecondaryButton(
                            onClick = {
                                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                cm?.setPrimaryClip(
                                    ClipData.newPlainText("AudioShare Ultra PC App", PC_APP_RELEASES_URL)
                                )
                                Toast.makeText(
                                    context,
                                    "PC app link copied",
                                    Toast.LENGTH_SHORT
                                ).show()
                            },
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 48.dp),
                            contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.ContentCopy,
                                contentDescription = null,
                                tint = tokens.textSecondary,
                                modifier = Modifier.size(16.dp)
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = "Copy Link",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.SemiBold,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }
                }

                // 3-way segmented selector: Wi-Fi | USB Tether | USB ADB
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(14.dp))
                        .background(tokens.surface2)
                        .border(1.dp, tokens.borderHair, RoundedCornerShape(14.dp))
                        .padding(4.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp)
                ) {
                    PcSetupTab.entries.forEach { tab ->
                        val isSelected = tab == selectedTab
                        val segmentShape = RoundedCornerShape(10.dp)
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .heightIn(min = 40.dp)
                                .clip(segmentShape)
                                .background(if (isSelected) tokens.accentSoft else Color.Transparent)
                                .then(
                                    if (isSelected) {
                                        Modifier.border(
                                            1.dp,
                                            tokens.accent.copy(alpha = 0.45f),
                                            segmentShape
                                        )
                                    } else {
                                        Modifier
                                    }
                                )
                                .clickable { selectedTabIndex = tab.ordinal }
                                .padding(horizontal = 6.dp, vertical = 8.dp),
                            contentAlignment = Alignment.Center
                        ) {
                            Text(
                                text = tab.label,
                                fontSize = 12.sp,
                                fontWeight = if (isSelected) FontWeight.Bold else FontWeight.Medium,
                                color = if (isSelected) tokens.accent else tokens.textSecondary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis
                            )
                        }
                    }
                }

                // Mode-specific setup steps
                FlagshipSubCard(contentPadding = 12.dp, contentSpacing = 10.dp) {
                    when (selectedTab) {
                        PcSetupTab.WIFI -> {
                            Text(
                                text = "Wi-Fi Automatic Radar",
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.Bold,
                                color = tokens.textPrimary
                            )
                            SetupStepRow(
                                step = "1",
                                text = "Open AudioShare Ultra on your PC and click Start Host."
                            )
                            SetupStepRow(
                                step = "2",
                                text = "Your PC appears on Studio Radar automatically on the same Wi-Fi, or tap Scan QR."
                            )
                        }

                        PcSetupTab.USB_TETHER -> {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Text(
                                    text = "USB Tethering",
                                    style = MaterialTheme.typography.titleSmall,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.textPrimary
                                )
                                Surface(
                                    shape = RoundedCornerShape(999.dp),
                                    color = tokens.accentSoft,
                                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
                                ) {
                                    Text(
                                        text = "< 17 ms · No ADB Needed",
                                        fontSize = 10.sp,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.SemiBold,
                                        color = tokens.accent,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                    )
                                }
                            }
                            SetupStepRow(
                                step = "1",
                                text = "Plug in a USB cable and enable USB Tethering in Android Settings (no Developer Options required)."
                            )
                            SetupStepRow(
                                step = "2",
                                text = "Start AudioShare Ultra on your PC and connect directly to your PC's USB IP."
                            )
                            FlagshipSecondaryButton(
                                onClick = {
                                    runCatching {
                                        context.startActivity(Intent(Settings.ACTION_WIRELESS_SETTINGS))
                                    }.onFailure {
                                        runCatching {
                                            context.startActivity(Intent(Settings.ACTION_SETTINGS))
                                        }.onFailure {
                                            Toast.makeText(
                                                context,
                                                "Unable to open Android Settings",
                                                Toast.LENGTH_SHORT
                                            ).show()
                                        }
                                    }
                                },
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .heightIn(min = 48.dp),
                                contentPadding = PaddingValues(horizontal = 12.dp, vertical = 10.dp)
                            ) {
                                Icon(
                                    imageVector = Icons.Rounded.Settings,
                                    contentDescription = null,
                                    tint = tokens.accent,
                                    modifier = Modifier.size(16.dp)
                                )
                                Spacer(Modifier.width(6.dp))
                                Text(
                                    text = "Open Tethering Settings",
                                    fontSize = 12.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis
                                )
                            }
                        }

                        PcSetupTab.USB_ADB -> {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically
                            ) {
                                Text(
                                    text = "USB ADB Tunnel",
                                    style = MaterialTheme.typography.titleSmall,
                                    fontWeight = FontWeight.Bold,
                                    color = tokens.textPrimary
                                )
                                Surface(
                                    shape = RoundedCornerShape(999.dp),
                                    color = tokens.accentSoft,
                                    border = BorderStroke(1.dp, tokens.accent.copy(alpha = 0.35f))
                                ) {
                                    Text(
                                        text = "127.0.0.1",
                                        fontSize = 10.sp,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.SemiBold,
                                        color = tokens.accent,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 4.dp)
                                    )
                                }
                            }
                            SetupStepRow(
                                step = "1",
                                text = "Enable USB Debugging on Android and connect your phone to your PC via USB."
                            )
                            SetupStepRow(
                                step = "2",
                                text = "Tap USB ADB below Studio Radar — works without Wi-Fi or Android 17 Local Network permission."
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SetupStepRow(
    step: String,
    text: String
) {
    val tokens = LocalStudioTokens.current
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.Top
    ) {
        Box(
            modifier = Modifier
                .size(22.dp)
                .clip(CircleShape)
                .background(tokens.accentSoft),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = step,
                fontSize = 11.sp,
                fontWeight = FontWeight.Bold,
                color = tokens.accent
            )
        }
        Text(
            text = text,
            style = MaterialTheme.typography.bodySmall,
            color = tokens.textSecondary,
            modifier = Modifier.weight(1f)
        )
    }
}
