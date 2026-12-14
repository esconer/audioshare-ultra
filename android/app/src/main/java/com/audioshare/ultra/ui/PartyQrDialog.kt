package com.audioshare.ultra.ui

import android.graphics.Bitmap
import android.net.Uri
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material3.*
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.Inet4Address
import java.net.NetworkInterface

data class PhoneNetEndpoint(
    val ifaceName: String,
    val ip: String,
    val isHotspot: Boolean
)

/**
 * Enumerate reachable local IPv4 addresses on this phone, prioritizing
 * Mobile Hotspot (`ap*`, `swlan*`, `softap*`, `192.168.43.*`) and Wi-Fi
 * (`wlan*`) while excluding unreachable cellular/VPN adapters (`rmnet*`,
 * `ccmni*`, `pdp*`, `tun*`, `ppp*`, `dummy*`).
 */
fun listReachablePartyEndpoints(): List<PhoneNetEndpoint> {
    val result = mutableListOf<PhoneNetEndpoint>()
    runCatching {
        val ifaces = NetworkInterface.getNetworkInterfaces() ?: return emptyList()
        for (iface in ifaces) {
            if (!iface.isUp || iface.isLoopback) continue
            val name = iface.name.lowercase()
            val skip = name.startsWith("rmnet") || name.startsWith("ccmni") ||
                name.startsWith("pdp") || name.startsWith("tun") ||
                name.startsWith("ppp") || name.startsWith("dummy") ||
                name.contains("rmnet")
            if (skip) continue
            for (addr in iface.inetAddresses) {
                if (addr is Inet4Address && !addr.isLoopbackAddress && !addr.isLinkLocalAddress) {
                    val ip = addr.hostAddress ?: continue
                    val isHotspot = name.startsWith("ap") || name.startsWith("swlan") ||
                        name.startsWith("softap") || ip.startsWith("192.168.43.")
                    result.add(PhoneNetEndpoint(iface.name, ip, isHotspot))
                }
            }
        }
    }
    return result.sortedByDescending {
        if (it.isHotspot) 2
        else if (it.ifaceName.lowercase().startsWith("wlan")) 1
        else 0
    }
}

private sealed interface QrRenderState {
    data object Loading : QrRenderState
    data class Ready(val bitmap: Bitmap) : QrRenderState
    data object Error : QrRenderState
}

private fun renderQrBitmap(uri: String, sizePx: Int = 256): Bitmap? = runCatching {
    val hints: Map<EncodeHintType, Any> = mapOf(EncodeHintType.MARGIN to 2)
    val matrix = QRCodeWriter().encode(uri, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
    val bmp = Bitmap.createBitmap(sizePx, sizePx, Bitmap.Config.RGB_565)
    val pixels = IntArray(sizePx * sizePx)
    for (y in 0 until sizePx) {
        val rowOff = y * sizePx
        for (x in 0 until sizePx) {
            pixels[rowOff + x] = if (matrix[x, y]) 0xFF000000.toInt() else 0xFFFFFFFF.toInt()
        }
    }
    bmp.setPixels(pixels, 0, sizePx, 0, 0, sizePx, sizePx)
    bmp
}.getOrNull()

@OptIn(ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
fun PartyQrDialog(
    partyPort: Int,
    pinCode: String,
    isPartyActive: Boolean = true,
    onDismiss: () -> Unit,
    onCopied: () -> Unit
) {
    val clipboard = LocalClipboardManager.current
    // Tri-state loading: null = Loading, emptyList() = NoNetwork, non-empty = Ready
    val loadedEndpoints by produceState<List<PhoneNetEndpoint>?>(null) {
        value = withContext(Dispatchers.Default) { listReachablePartyEndpoints() }
    }
    val endpoints = loadedEndpoints.orEmpty()
    var selectedIdx by remember { mutableIntStateOf(0) }
    val activeEndpoint = endpoints.getOrNull(selectedIdx)
    val ip = activeEndpoint?.ip
    val uri = remember(ip, partyPort, pinCode) {
        if (ip == null) return@remember null
        val cleanPin = pinCode.trim()
        Uri.Builder()
            .scheme("asultra")
            .authority("connect")
            .appendQueryParameter("host", "$ip:$partyPort")
            .apply { if (cleanPin.isNotEmpty()) appendQueryParameter("pin", cleanPin) }
            .build()
            .toString()
    }
    val qrState by produceState<QrRenderState>(QrRenderState.Loading, uri) {
        if (uri == null) {
            value = QrRenderState.Loading
            return@produceState
        }
        value = QrRenderState.Loading
        val bmp = withContext(Dispatchers.Default) { renderQrBitmap(uri) }
        value = if (bmp != null) QrRenderState.Ready(bmp) else QrRenderState.Error
    }

    val tokens = LocalStudioTokens.current
    Dialog(onDismissRequest = onDismiss) {
        FlagshipCard(contentPadding = 18.dp, contentSpacing = 12.dp) {
            Text(
                "Join Party via QR Code",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.Bold
            )
            Text(
                "Friends can scan this from AudioShare Ultra even on routers that block discovery beacons.",
                style = MaterialTheme.typography.bodySmall,
                color = tokens.textSecondary
            )
            if (!isPartyActive) {
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = tokens.warnSoft,
                    border = BorderStroke(1.dp, tokens.warn.copy(alpha = 0.45f)),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Text(
                        text = "Party Mode is currently off. Turn on Party Mode so friends can receive audio when they scan.",
                        style = MaterialTheme.typography.labelSmall,
                        color = tokens.warn,
                        modifier = Modifier.padding(10.dp)
                    )
                }
            }
            if (endpoints.size > 1) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    endpoints.forEachIndexed { idx, ep ->
                        FilterChip(
                            selected = selectedIdx == idx,
                            onClick = { selectedIdx = idx },
                            label = { Text("${if (ep.isHotspot) "Hotspot" else "Wi-Fi"} ${ep.ip}") }
                        )
                    }
                }
            }
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(min = 120.dp)
                    .padding(vertical = 4.dp),
                contentAlignment = Alignment.Center
            ) {
                when {
                    loadedEndpoints == null || (uri != null && qrState is QrRenderState.Loading) -> {
                        Column(
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            CircularProgressIndicator(
                                color = tokens.accent,
                                strokeWidth = 2.5.dp,
                                modifier = Modifier.size(28.dp)
                            )
                            Text(
                                text = "Preparing Party QR...",
                                style = MaterialTheme.typography.labelSmall,
                                color = tokens.textSecondary
                            )
                        }
                    }
                    uri != null && qrState is QrRenderState.Error -> {
                        Text(
                            text = "Unable to generate QR code",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error
                        )
                    }
                    uri != null && qrState is QrRenderState.Ready -> {
                        val bitmap = (qrState as QrRenderState.Ready).bitmap
                        Box(
                            modifier = Modifier
                                .size(224.dp)
                                .clip(RoundedCornerShape(16.dp))
                                .background(Color.White)
                                .padding(10.dp)
                        ) {
                            val imageBitmap = remember(bitmap) { bitmap.asImageBitmap() }
                            Image(
                                bitmap = imageBitmap,
                                contentDescription = "Party Pairing QR Code",
                                filterQuality = FilterQuality.None,
                                modifier = Modifier.fillMaxSize()
                            )
                        }
                    }
                }
            }
            if (loadedEndpoints != null && uri == null) {
                Text(
                    "Enable Wi-Fi or Mobile Hotspot to generate a Party QR",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error
                )
            } else if (uri != null) {
                Text(
                    uri,
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.labelSmall,
                    color = tokens.accent
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                FlagshipSecondaryButton(
                    onClick = {
                        uri?.let {
                            clipboard.setText(AnnotatedString(it))
                            onCopied()
                        }
                    },
                    enabled = uri != null
                ) {
                    Icon(Icons.Rounded.ContentCopy, null, Modifier.size(15.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Copy Link", fontWeight = FontWeight.SemiBold)
                }
                TextButton(onClick = onDismiss) { Text("Done") }
            }
        }
    }
}
