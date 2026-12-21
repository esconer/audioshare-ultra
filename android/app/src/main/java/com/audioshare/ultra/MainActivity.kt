package com.audioshare.ultra

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.ui.MainScreen
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

class MainActivity : ComponentActivity() {
    companion object {
        // String literal + numeric API 37 guard compiles cleanly across SDK 34..37.
        const val PERMISSION_ACCESS_LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
        const val API_LEVEL_ANDROID_17 = 37
        private val DEEP_LINK_HOST_REGEX = Regex("^[0-9a-fA-F.:\\[\\]]+$")
        private val DEEP_LINK_IPV4_REGEX = Regex("^(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})\\.(\\d{1,3})$")
        private val DEEP_LINK_IPV6_CHARS_REGEX = Regex("^[0-9a-fA-F:.]+$")
        private val deepLinkSeq = java.util.concurrent.atomic.AtomicLong(0L)

        data class PendingDeepLink(val host: String, val pin: String?, val id: Long = 0L)

        fun isValidDeepLinkHostPort(raw: String): Boolean {
            if (raw.isEmpty() || raw.length > 64 || !raw.matches(DEEP_LINK_HOST_REGEX)) return false
            val hostPart: String
            val portPart: String?
            if (raw.startsWith('[')) {
                val closeIdx = raw.indexOf(']')
                if (closeIdx <= 1) return false
                hostPart = raw.substring(1, closeIdx)
                if (!hostPart.contains(':') || !hostPart.matches(DEEP_LINK_IPV6_CHARS_REGEX)) return false
                val rest = raw.substring(closeIdx + 1)
                portPart = if (rest.isEmpty()) {
                    null
                } else if (rest.startsWith(':') && rest.length > 1) {
                    rest.substring(1)
                } else {
                    return false
                }
                val isValidV6 = runCatching {
                    java.net.InetAddress.getByName(hostPart) is java.net.Inet6Address
                }.getOrDefault(false)
                if (!isValidV6) return false
            } else {
                val colonIdx = raw.indexOf(':')
                if (colonIdx >= 0 && raw.indexOf(':', colonIdx + 1) >= 0) {
                    // Unbracketed IPv6 literal without port
                    if (!raw.matches(DEEP_LINK_IPV6_CHARS_REGEX)) return false
                    return runCatching {
                        java.net.InetAddress.getByName(raw) is java.net.Inet6Address
                    }.getOrDefault(false)
                }
                hostPart = if (colonIdx >= 0) raw.substring(0, colonIdx) else raw
                portPart = if (colonIdx >= 0) raw.substring(colonIdx + 1) else null
                if (colonIdx >= 0 && portPart.isNullOrEmpty()) return false
                val ipv4Match = DEEP_LINK_IPV4_REGEX.matchEntire(hostPart) ?: return false
                for (i in 1..4) {
                    val octetStr = ipv4Match.groupValues[i]
                    if (octetStr.length > 1 && octetStr.startsWith('0')) return false
                    val octet = octetStr.toIntOrNull() ?: return false
                    if (octet !in 0..255) return false
                }
            }
            if (portPart != null) {
                if (portPart.startsWith('0') || portPart.any { !it.isDigit() }) return false
                val port = portPart.toIntOrNull() ?: return false
                if (port !in 1..65535) return false
            }
            return true
        }

        fun hasLocalNetworkPermission(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < API_LEVEL_ANDROID_17) return true
            return ContextCompat.checkSelfPermission(
                context,
                PERMISSION_ACCESS_LOCAL_NETWORK
            ) == PackageManager.PERMISSION_GRANTED
        }

        fun isLoopbackAddress(addr: String): Boolean =
            AudioEngineService.isLoopbackHost(addr)

        private val _pendingDeepLink = MutableStateFlow<PendingDeepLink?>(null)
        val pendingDeepLink: StateFlow<PendingDeepLink?> = _pendingDeepLink.asStateFlow()

        fun clearPendingDeepLink(consumed: PendingDeepLink) {
            _pendingDeepLink.compareAndSet(consumed, null)
        }
    }

    private var multicastLock: WifiManager.MulticastLock? = null
    private val notificationPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { /* The foreground service still runs; granting just exposes its controls. */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Seamless edge-to-edge obsidian canvas behind status & gesture bars.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
        )
        super.onCreate(savedInstanceState)

        // Install the native panic hook before onStart() touches JNI (scanner).
        runCatching {
            val crashPath = java.io.File(filesDir, "audioshare-ultra-crash.log").absolutePath
            AudioEngineService.nativeInstallCrashHook(crashPath)
        }

        // Hardware volume rocker always adjusts media volume, even before a
        // native stream has opened an AAudio stream of its own.
        volumeControlStream = android.media.AudioManager.STREAM_MUSIC

        // targetSdk 37: the FGS notification controls (Mute / Play-Pause /
        // Disconnect) stay hidden until POST_NOTIFICATIONS is granted.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        // Allow Android Wi-Fi hardware filter to receive UDP Auto-Discovery Beacons (Port 65531)
        val wifiMgr = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
        multicastLock = wifiMgr?.createMulticastLock("AudioShareUltra::DiscoveryBroadcastLock")?.apply {
            setReferenceCounted(false)
        }

        if (savedInstanceState == null) {
            handleConnectIntent(intent)
        }

        setContent {
            MainScreen()
        }
    }

    override fun onStart() {
        super.onStart()
        AudioEngineService.uiVisible = true
        // On Android 17+ (API 37+), gate LAN UDP beacon discovery behind
        // ACCESS_LOCAL_NETWORK so we never probe the local subnet before consent.
        if (hasLocalNetworkPermission(this)) {
            runCatching { multicastLock?.let { if (!it.isHeld) it.acquire() } }
        }
        AudioEngineService.syncScannerPauseState(this)
    }

    override fun onResume() {
        super.onResume()
        AudioEngineService.uiVisible = true
        // Immediately enable LAN discovery if permission was just granted in-app
        // or via App Settings without requiring an Activity restart.
        if (hasLocalNetworkPermission(this)) {
            runCatching { multicastLock?.let { if (!it.isHeld) it.acquire() } }
        }
        AudioEngineService.syncScannerPauseState(this)
    }

    override fun onStop() {
        AudioEngineService.uiVisible = false
        // Sync scanner state (and service-owned MulticastLock) BEFORE releasing
        // the Activity's MulticastLock so background MediaStyle streaming on
        // Wi-Fi never loses multicast reception.
        AudioEngineService.syncScannerPauseState(this)
        // Release the Activity's multicast lock once the UI is no longer visible.
        runCatching { multicastLock?.let { if (it.isHeld) it.release() } }
        super.onStop()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleConnectIntent(intent)
    }

    private fun handleConnectIntent(intent: Intent?) {
        if (intent == null || (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return
        }
        // Check if launched via 1-Scan QR Code (asultra://connect?host=IP:PORT&pin=PIN)
        intent.data?.let { uri ->
            if (uri.scheme.equals("asultra", ignoreCase = true) &&
                uri.host.equals("connect", ignoreCase = true)
            ) {
                val scannedHost = uri.getQueryParameter("host")?.trim()
                if (!scannedHost.isNullOrEmpty() && isValidDeepLinkHostPort(scannedHost)) {
                    val cleanPin = uri.getQueryParameter("pin")?.trim()?.takeIf { it.isNotEmpty() }
                    _pendingDeepLink.value = PendingDeepLink(
                        host = scannedHost,
                        pin = cleanPin,
                        id = deepLinkSeq.incrementAndGet()
                    )
                }
            }
        }
    }

    override fun onDestroy() {
        runCatching { multicastLock?.let { if (it.isHeld) it.release() } }
        super.onDestroy()
    }
}
