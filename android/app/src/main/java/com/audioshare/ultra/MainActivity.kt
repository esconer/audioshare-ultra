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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.ui.graphics.Color
import androidx.core.content.ContextCompat
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.ui.HostPinStore
import com.audioshare.ultra.ui.MainScreen
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

private val StudioDarkColors = darkColorScheme(
    primary = Color(0xFF4F8BFF),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFF2563EB),
    onPrimaryContainer = Color(0xFFFFFFFF),
    secondary = Color(0xFF38BDF8),
    secondaryContainer = Color(0xFF16253E),
    onSecondaryContainer = Color(0xFFE0F2FE),
    tertiary = Color(0xFF34D399),
    background = Color(0xFF070A10),
    onBackground = Color(0xFFF4F7FB),
    surface = Color(0xFF0E1420),
    onSurface = Color(0xFFF4F7FB),
    surfaceVariant = Color(0xFF151D2E),
    onSurfaceVariant = Color(0xFF8B9AB5),
    error = Color(0xFFF87171)
)

class MainActivity : ComponentActivity() {
    companion object {
        // String literal + numeric API 37 guard compiles cleanly across SDK 34..37.
        const val PERMISSION_ACCESS_LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
        const val API_LEVEL_ANDROID_17 = 37

        fun hasLocalNetworkPermission(context: Context): Boolean {
            if (Build.VERSION.SDK_INT < API_LEVEL_ANDROID_17) return true
            return ContextCompat.checkSelfPermission(
                context,
                PERMISSION_ACCESS_LOCAL_NETWORK
            ) == PackageManager.PERMISSION_GRANTED
        }

        fun isLoopbackAddress(addr: String): Boolean {
            val trimmed = addr.trim()
            return trimmed.startsWith("127.0.0.1") || trimmed.startsWith("[::1]")
        }

        private val _pendingDeepLink = MutableStateFlow<Pair<String, String>?>(null)
        val pendingDeepLink: StateFlow<Pair<String, String>?> = _pendingDeepLink.asStateFlow()

        fun clearPendingDeepLink(consumed: Pair<String, String>) {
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
            MaterialTheme(colorScheme = StudioDarkColors) {
                MainScreen()
            }
        }
    }

    override fun onStart() {
        super.onStart()
        // On Android 17+ (API 37+), gate LAN UDP beacon discovery behind
        // ACCESS_LOCAL_NETWORK so we never probe the local subnet before consent.
        if (hasLocalNetworkPermission(this)) {
            multicastLock?.let { if (!it.isHeld) it.acquire() }
            AudioEngineService.nativeSetScannerPaused(false)
        } else {
            AudioEngineService.nativeSetScannerPaused(true)
        }
    }

    override fun onResume() {
        super.onResume()
        // Immediately enable LAN discovery if permission was just granted in-app
        // or via App Settings without requiring an Activity restart.
        if (hasLocalNetworkPermission(this)) {
            multicastLock?.let { if (!it.isHeld) it.acquire() }
            AudioEngineService.nativeSetScannerPaused(false)
        }
    }

    override fun onStop() {
        // Stop the background UDP scanner while the app is in the background.
        AudioEngineService.nativeSetScannerPaused(true)
        // Release the multicast lock once the UI is no longer visible.
        multicastLock?.let { if (it.isHeld) it.release() }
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
            if (uri.scheme == "asultra" && uri.host == "connect") {
                val scannedHost = uri.getQueryParameter("host")?.trim()
                if (!scannedHost.isNullOrEmpty() &&
                    scannedHost.length <= 64 &&
                    scannedHost.matches(Regex("^[0-9a-fA-F.:\\[\\]]+$"))
                ) {
                    val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                    // Desktop `build_qr_connect_uri` and Android `PartyQrDialog`
                    // omit `&pin=` when PIN encryption is OFF. Clear any stale
                    // saved PIN for that host when `pin` is omitted so scanning
                    // an unencrypted QR code never fails with a stale old PIN.
                    val effectivePin = (uri.getQueryParameter("pin") ?: "").trim()

                    prefs.edit().putString("last_host_addr", scannedHost).apply()
                    HostPinStore.savePin(prefs, scannedHost, effectivePin)

                    // Store in a StateFlow so MainScreen consumes it once composed,
                    // avoiding the cold-start race where an ephemeral broadcast fires
                    // before setContent { MainScreen() } registers its receiver.
                    _pendingDeepLink.value = scannedHost to effectivePin

                    // On Android 17+, defer LAN service start to MainScreen's
                    // ACCESS_LOCAL_NETWORK permission flow; loopback (127.0.0.1) still connects directly.
                    if (!isLoopbackAddress(scannedHost) && !hasLocalNetworkPermission(this)) {
                        return
                    }

                    val svcIntent = Intent(this, AudioEngineService::class.java).apply {
                        putExtra("HOST_ADDR", scannedHost)
                        putExtra("PIN", effectivePin)
                    }
                    runCatching {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            startForegroundService(svcIntent)
                        } else {
                            startService(svcIntent)
                        }
                    }
                }
            }
        }
    }

    override fun onDestroy() {
        multicastLock?.let { if (it.isHeld) it.release() }
        super.onDestroy()
    }
}
