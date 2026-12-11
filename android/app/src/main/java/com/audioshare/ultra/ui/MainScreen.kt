package com.audioshare.ultra.ui

import android.Manifest
import android.app.Activity
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.service.AudioEngineService
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.properties.ReadWriteProperty
import kotlin.reflect.KProperty

private enum class ActiveSheet {
    NONE, SPATIAL, EQ, TELEMETRY, PRO, MANUAL_PIN
}

private fun sendServiceAction(context: Context, intent: Intent) {
    runCatching { context.startService(intent) }
}

private fun appVersionLabel(context: Context): String = runCatching {
    val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        context.packageManager.getPackageInfo(
            context.packageName,
            PackageManager.PackageInfoFlags.of(0)
        )
    } else {
        @Suppress("DEPRECATION")
        context.packageManager.getPackageInfo(context.packageName, 0)
    }
    val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
        info.longVersionCode
    } else {
        @Suppress("DEPRECATION")
        info.versionCode.toLong()
    }
    "v${info.versionName ?: "unknown"} ($code)"
}.getOrDefault("unknown")

private fun buildAndroidDiagnosticsReport(context: Context): String? {
    val nativeDiag = runCatching { AudioEngineService.nativeGetDiagnostics() }
        .getOrNull()?.takeIf { it.isNotBlank() } ?: return null
    val header = buildString {
        appendLine("App     : AudioShare Ultra ${appVersionLabel(context)}")
        appendLine(
            "Device  : ${Build.MANUFACTURER} ${Build.MODEL} " +
                "(Android ${Build.VERSION.RELEASE}, API ${Build.VERSION.SDK_INT})"
        )
    }
    val crashFile = java.io.File(context.filesDir, "audioshare-ultra-crash.log")
    val crashTail = runCatching {
        if (crashFile.isFile && crashFile.length() > 0L) {
            "\n--- Last Native Crash Log ---\n" + crashFile.readText().takeLast(4000)
        } else {
            ""
        }
    }.getOrDefault("")
    return header + nativeDiag + crashTail
}

private fun detectActiveOutputRoute(context: Context, btMs: Long): String {
    if (btMs > 0L) return "Bluetooth"
    val am = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return "Speaker"
    val outputs = runCatching { am.getDevices(AudioManager.GET_DEVICES_OUTPUTS) }.getOrNull() ?: return "Speaker"
    val hasBt = outputs.any { d ->
        d.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && d.type == AudioDeviceInfo.TYPE_HEARING_AID) ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                (d.type == AudioDeviceInfo.TYPE_BLE_HEADSET || d.type == AudioDeviceInfo.TYPE_BLE_SPEAKER))
    }
    if (hasBt) return "Bluetooth"
    val hasUsb = outputs.any { d ->
        d.type == AudioDeviceInfo.TYPE_USB_DEVICE ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && d.type == AudioDeviceInfo.TYPE_USB_HEADSET)
    }
    if (hasUsb) return "USB"
    val hasWired = outputs.any { d ->
        d.type == AudioDeviceInfo.TYPE_WIRED_HEADSET || d.type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
    }
    if (hasWired) return "Wired"
    return "Speaker"
}

@Composable
fun MainScreen(vm: AudioShareViewModel = viewModel()) {
    val state by vm.uiState.collectAsState()
    AudioShareStudioTheme(
        useMaterialYou = state.useMaterialYou,
        m3ColorSeed = state.m3ColorSeed
    ) {
        MainScreenContent(vm = vm, state = state)
    }
}

@Composable
private fun MainScreenContent(
    vm: AudioShareViewModel,
    state: AudioShareUiState
) {
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val tokens = LocalStudioTokens.current
    val isLocallyMuted by AudioEngineService.isLocallyMutedFlow.collectAsState()
    val isMicMuted by AudioEngineService.isMicMutedFlow.collectAsState()
    val isRemotePlaying by AudioEngineService.isRemotePlayingFlow.collectAsState()
    val serviceLegacyV2Mismatch by AudioEngineService.hasLegacyV2MismatchFlow.collectAsState()

    fun <T> vmField(
        read: (AudioShareUiState) -> T,
        write: (AudioShareUiState, T) -> AudioShareUiState
    ): ReadWriteProperty<Any?, T> = object : ReadWriteProperty<Any?, T> {
        override fun getValue(thisRef: Any?, property: KProperty<*>): T {
            @Suppress("UNUSED_VARIABLE")
            val trackedSnapshot = read(state)
            return read(vm.uiState.value)
        }
        override fun setValue(thisRef: Any?, property: KProperty<*>, value: T) {
            vm.update { write(it, value) }
        }
    }

    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val prefs = remember { context.getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE) }
    val powerManager = remember { context.getSystemService(Context.POWER_SERVICE) as PowerManager }

    var activeSheet by remember { mutableStateOf(ActiveSheet.NONE) }
    var showQrScanner by remember { mutableStateOf(false) }
    var showPartyQrDialog by remember { mutableStateOf(false) }
    var showAppSourcePicker by remember { mutableStateOf(false) }
    var showRouteProfileDialog by remember { mutableStateOf(false) }
    var manualAuthError by remember { mutableStateOf<String?>(null) }
    var djSavedPreamp by remember { mutableStateOf<Float?>(null) }
    var djSavedMicMuted by remember { mutableStateOf<Boolean?>(null) }
    var protocolMismatchDismissed by remember { mutableStateOf(false) }
    var lastObservedRoute by remember { mutableStateOf<String?>(null) }

    var hasLocalNetworkPerm by remember { mutableStateOf(MainActivity.hasLocalNetworkPermission(context)) }
    var localNetworkPermDenied by remember { mutableStateOf(false) }
    var pendingLanConnect by remember { mutableStateOf<Triple<String, Boolean?, String>?>(null) }
    var pendingWolHost by remember { mutableStateOf<WolHostEntry?>(null) }
    var pendingEncryptedHost by remember { mutableStateOf<DiscoveredHostItem?>(null) }
    var promptPinInput by remember { mutableStateOf("") }

    var lastHandledAuthFailures by remember { mutableLongStateOf(0L) }
    var connectAttemptId by remember { mutableIntStateOf(0) }
    var promptedSilentRejectAttempt by remember { mutableIntStateOf(-1) }
    var awaitingConnectResult by remember { mutableStateOf(false) }

    var isBatteryUnrestricted by remember {
        mutableStateOf(
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                powerManager.isIgnoringBatteryOptimizations(context.packageName)
            } else true
        )
    }

    var hostAddress by vmField({ it.hostAddress }, { s, v -> s.copy(hostAddress = v) })
    var pinCode by vmField({ it.pinCode }, { s, v -> s.copy(pinCode = v) })
    var activeSpace by vmField({ it.selectedTab }, { s, v -> s.copy(selectedTab = v) })
    var isConnected by vmField({ it.isConnected }, { s, v -> s.copy(isConnected = v) })
    var showLiveStageOverride by vmField({ it.showLiveStageOverride }, { s, v -> s.copy(showLiveStageOverride = v) })
    var preampGainDb by vmField({ it.preampGainDb }, { s, v -> s.copy(preampGainDb = v) })
    var bassDb by vmField({ it.bassDb }, { s, v -> s.copy(bassDb = v) })
    var vocalDb by vmField({ it.vocalDb }, { s, v -> s.copy(vocalDb = v) })
    var trebleDb by vmField({ it.trebleDb }, { s, v -> s.copy(trebleDb = v) })
    var nightMode by vmField({ it.nightMode }, { s, v -> s.copy(nightMode = v) })
    var crossfeed by vmField({ it.crossfeed }, { s, v -> s.copy(crossfeed = v) })
    var gamingLock by vmField({ it.gamingLock }, { s, v -> s.copy(gamingLock = v) })
    var dolbyEffects by vmField({ it.dolbyEffects }, { s, v -> s.copy(dolbyEffects = v) })
    var latencyDebug by vmField({ it.latencyDebug }, { s, v -> s.copy(latencyDebug = v) })
    var channelRole by vmField({ it.channelRole }, { s, v -> s.copy(channelRole = v) })
    var qualityMode by vmField({ it.qualityMode }, { s, v -> s.copy(qualityMode = v) })
    var compressedBitrateKbps by vmField({ it.compressedBitrateKbps }, { s, v -> s.copy(compressedBitrateKbps = v) })
    var btDelayOverrideMs by vmField({ it.btDelayOverrideMs }, { s, v -> s.copy(btDelayOverrideMs = v) })
    var sharePhoneMic by vmField({ it.sharePhoneMic }, { s, v -> s.copy(sharePhoneMic = v) })
    var castPhoneInternalAudio by vmField({ it.castPhoneInternalAudio }, { s, v -> s.copy(castPhoneInternalAudio = v) })
    var forwardPartyToPc by vmField({ it.forwardPartyToPc }, { s, v -> s.copy(forwardPartyToPc = v) })
    var muteHostSpeakerInParty by vmField({ it.muteHostSpeakerInParty }, { s, v -> s.copy(muteHostSpeakerInParty = v) })
    var partyCodecProfile by vmField({ it.partyCodecProfile }, { s, v -> s.copy(partyCodecProfile = v) })
    var partyBitrateKbps by vmField({ it.partyBitrateKbps }, { s, v -> s.copy(partyBitrateKbps = v) })
    var partyCapturePackages by vmField({ it.partyCapturePackages }, { s, v -> s.copy(partyCapturePackages = v) })
    var sleepTimerMinutes by vmField({ it.sleepRemainingMins }, { s, v -> s.copy(sleepRemainingMins = v) })
    var pendingInternalAudioCast by vmField({ it.pendingInternalAudioCast }, { s, v -> s.copy(pendingInternalAudioCast = v) })
    var partySilenceWarning by vmField({ it.partySilenceWarning }, { s, v -> s.copy(partySilenceWarning = v) })
    var discoveredHosts by vmField({ it.discoveredHosts }, { s, v -> s.copy(discoveredHosts = v) })

    val cameraPermLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) showQrScanner = true
        else scope.launch { snackbarHostState.showSnackbar("Camera permission needed to scan the PC QR code") }
    }

    fun launchQrScanner() {
        val granted = ContextCompat.checkSelfPermission(
            context, Manifest.permission.CAMERA
        ) == PackageManager.PERMISSION_GRANTED
        if (granted) showQrScanner = true else cameraPermLauncher.launch(Manifest.permission.CAMERA)
    }

    val batteryOptLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { _ ->
        isBatteryUnrestricted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            powerManager.isIgnoringBatteryOptimizations(context.packageName)
        } else true
    }

    fun applyDspLive(updatePreamp: Boolean = false) {
        if (updatePreamp || !AudioEngineService.isLocallyMutedState) {
            AudioEngineService.nativeSetGainDb(preampGainDb)
        }
        AudioEngineService.nativeConfigureDsp(
            bassDb, vocalDb, trebleDb, channelRole,
            crossfeed, nightMode, gamingLock, dolbyEffects
        )
    }

    fun syncAndSaveDsp(updatePreamp: Boolean = false) {
        prefs.edit()
            .putFloat("gain_db", preampGainDb)
            .putFloat("bass_db", bassDb)
            .putFloat("vocal_db", vocalDb)
            .putFloat("treble_db", trebleDb)
            .putBoolean("night_mode", nightMode)
            .putBoolean("crossfeed", crossfeed)
            .putBoolean("gaming_lock", gamingLock)
            .putBoolean("dolby_fx", dolbyEffects)
            .putInt("channel_role", channelRole)
            .apply()
        applyDspLive(updatePreamp = updatePreamp)
        if (updatePreamp && isConnected && AudioEngineService.isLocallyMutedState) {
            sendServiceAction(
                context,
                Intent(context, AudioEngineService::class.java).apply {
                    action = AudioEngineService.ACTION_CLEAR_LOCAL_MUTE
                }
            )
        }
    }

    fun setDolbyEffects(enabled: Boolean) {
        dolbyEffects = enabled
        prefs.edit().putBoolean("dolby_fx", enabled).apply()
        if (isConnected) {
            sendServiceAction(
                context,
                Intent(context, AudioEngineService::class.java).apply {
                    action = "ACTION_SET_DOLBY"
                    putExtra("DOLBY_ENABLED", enabled)
                }
            )
        }
    }

    fun toggleRemotePlayPause() {
        if (isConnected) {
            sendServiceAction(
                context,
                Intent(context, AudioEngineService::class.java).apply {
                    action = AudioEngineService.ACTION_REMOTE_PLAY_PAUSE
                }
            )
        } else {
            AudioEngineService.nativeSendMediaCommand(10)
        }
    }

    fun selectHostQualityMode(mode: Int, mediaCmd: Int) {
        if (!isConnected) {
            scope.launch { snackbarHostState.showSnackbar("Connect to a host to control host mode") }
            return
        }
        qualityMode = mode
        prefs.edit().putInt("quality_mode", mode).apply()
        AudioEngineService.nativeSendMediaCommand(mediaCmd)
    }

    fun launchConnectToHost(addr: String, isUsb: Boolean? = null, pin: String) {
        val cleanPin = pin.trim()
        hostAddress = addr
        pinCode = cleanPin
        awaitingConnectResult = true
        connectAttemptId += 1
        lastHandledAuthFailures = 0L
        manualAuthError = null
        protocolMismatchDismissed = false
        AudioEngineService.resetProtocolMismatchState()
        activeSpace = 0
        vm.resetTelemetry()
        prefs.edit().putString("last_host_addr", addr).apply()
        HostPinStore.savePin(prefs, addr, cleanPin)
        val intent = Intent(context, AudioEngineService::class.java).apply {
            putExtra("HOST_ADDR", addr)
            if (isUsb != null) putExtra("IS_USB", isUsb)
            putExtra("GAIN_DB", preampGainDb)
            putExtra("PIN", cleanPin)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }.onFailure { err ->
            awaitingConnectResult = false
            scope.launch {
                snackbarHostState.showSnackbar(
                    "Unable to start audio service: ${err.message ?: err.javaClass.simpleName}"
                )
            }
            return
        }
        if (sharePhoneMic && !castPhoneInternalAudio) {
            val micIntent = Intent(context, AudioEngineService::class.java).apply {
                action = AudioEngineService.ACTION_START_PHONE_MIC
                putExtra("HOST_ADDR", addr)
                putExtra("PIN", cleanPin)
            }
            runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(micIntent)
                } else {
                    context.startService(micIntent)
                }
            }.onFailure { err ->
                sharePhoneMic = false
                scope.launch {
                    snackbarHostState.showSnackbar(
                        "Unable to start phone mic service: ${err.message ?: err.javaClass.simpleName}"
                    )
                }
            }
        }
    }

    fun sendWolToHost(wolHost: WolHostEntry) {
        scope.launch {
            val res = WakeOnLanHelper.sendMagicPacket(wolHost.mac, wolHost.lastIp)
            if (res.isSuccess) {
                snackbarHostState.showSnackbar("Sent Wake-on-LAN magic packet to ${wolHost.name} (${wolHost.mac})")
                if (wolHost.lastIp.isNotBlank()) {
                    hostAddress = wolHost.lastIp
                }
            } else {
                snackbarHostState.showSnackbar("Failed to send WoL packet: ${res.exceptionOrNull()?.message ?: "network error"}")
            }
        }
    }

    val localNetworkPermLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasLocalNetworkPerm = granted || MainActivity.hasLocalNetworkPermission(context)
        localNetworkPermDenied = !hasLocalNetworkPerm
        val queued = pendingLanConnect
        pendingLanConnect = null
        val queuedWol = pendingWolHost
        pendingWolHost = null
        if (hasLocalNetworkPerm) {
            AudioEngineService.nativeSetScannerPaused(false)
            if (queued != null) {
                launchConnectToHost(queued.first, queued.second, queued.third)
            }
            if (queuedWol != null) {
                sendWolToHost(queuedWol)
            }
        } else {
            scope.launch {
                val deniedMsg = if (queuedWol != null) {
                    "Local Network permission is required to send Wake-on-LAN packets."
                } else {
                    "Local Network permission is needed for Wi-Fi streaming. USB (127.0.0.1) still works."
                }
                snackbarHostState.showSnackbar(deniedMsg)
            }
        }
    }

    fun connectToHost(addr: String, isUsb: Boolean? = null, pin: String) {
        val isLocalLoopbackOrUsb = isUsb == true ||
            MainActivity.isLoopbackAddress(addr) ||
            AudioEngineService.isLoopbackHost(addr)
        if (!isLocalLoopbackOrUsb &&
            Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(context)
        ) {
            hasLocalNetworkPerm = false
            pendingLanConnect = Triple(addr, isUsb, pin)
            localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
            return
        }
        launchConnectToHost(addr, isUsb, pin)
    }

    fun startPhoneMicInService() {
        val intent = Intent(context, AudioEngineService::class.java).apply {
            action = AudioEngineService.ACTION_START_PHONE_MIC
            putExtra("HOST_ADDR", hostAddress)
            putExtra("PIN", pinCode)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }.onFailure { err ->
            sharePhoneMic = false
            scope.launch {
                snackbarHostState.showSnackbar(
                    "Unable to start phone mic service: ${err.message ?: err.javaClass.simpleName}"
                )
            }
        }
    }

    val micPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (granted) startPhoneMicInService()
        else {
            sharePhoneMic = false
            scope.launch { snackbarHostState.showSnackbar("Microphone permission is required to share phone mic") }
        }
    }

    fun createAudioCaptureProjectionIntent(): Intent {
        val mgr = context.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            mgr.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
        } else {
            mgr.createScreenCaptureIntent()
        }
    }

    val projectionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.StartActivityForResult()
    ) { result ->
        val resultData = result.data
        if (result.resultCode == Activity.RESULT_OK && resultData != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            if (sharePhoneMic) sharePhoneMic = false
            val cleanPin = pinCode.trim()
            HostPinStore.savePin(prefs, hostAddress, cleanPin)
            val targetUids = resolveSelectedUids(context, partyCapturePackages)
            val svcIntent = Intent(context, AudioEngineService::class.java).apply {
                action = AudioEngineService.ACTION_START_PARTY_CAST
                putExtra("PROJECTION_RESULT_CODE", result.resultCode)
                putExtra("PROJECTION_DATA", resultData)
                putExtra("TARGET_HOSTS", if (forwardPartyToPc) hostAddress else "")
                putExtra("PIN", cleanPin)
                putExtra(AudioEngineService.EXTRA_TARGET_UIDS, targetUids)
            }
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(svcIntent)
                } else {
                    context.startService(svcIntent)
                }
                castPhoneInternalAudio = true
            } catch (_: Exception) {
                castPhoneInternalAudio = false
            }
        } else {
            castPhoneInternalAudio = false
        }
    }

    val castAudioPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        val pendingCast = pendingInternalAudioCast
        pendingInternalAudioCast = false
        if (granted && pendingCast) {
            projectionLauncher.launch(createAudioCaptureProjectionIntent())
        } else if (!granted) {
            castPhoneInternalAudio = false
            scope.launch { snackbarHostState.showSnackbar("Audio capture permission is required for Party Mode") }
        }
    }

    // Service Broadcast Receiver
    DisposableEffect(context) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                when (intent?.action) {
                    AudioEngineService.ACTION_PARTY_CAST_STATE -> {
                        castPhoneInternalAudio = intent.getBooleanExtra(AudioEngineService.EXTRA_PARTY_CAST_ACTIVE, false)
                        intent.getStringExtra(AudioEngineService.EXTRA_PARTY_CAST_ERROR)?.takeIf { it.isNotBlank() }?.let { err ->
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                    AudioEngineService.ACTION_PHONE_MIC_STATE -> {
                        sharePhoneMic = intent.getBooleanExtra(AudioEngineService.EXTRA_PHONE_MIC_ACTIVE, false)
                        intent.getStringExtra(AudioEngineService.EXTRA_PHONE_MIC_ERROR)?.takeIf { it.isNotBlank() }?.let { err ->
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                    AudioEngineService.ACTION_SLEEP_TIMER_STATE -> {
                        sleepTimerMinutes = intent.getIntExtra(AudioEngineService.EXTRA_SLEEP_REMAINING_MINS, 0)
                    }
                    AudioEngineService.ACTION_STREAM_STATE -> {
                        isConnected = intent.getBooleanExtra(AudioEngineService.EXTRA_STREAM_ACTIVE, false)
                        awaitingConnectResult = false
                        lastHandledAuthFailures = 0L
                        intent.getStringExtra(AudioEngineService.EXTRA_STREAM_ERROR)?.takeIf { it.isNotBlank() }?.let { err ->
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                }
            }
        }
        val filter = IntentFilter().apply {
            addAction(AudioEngineService.ACTION_PARTY_CAST_STATE)
            addAction(AudioEngineService.ACTION_PHONE_MIC_STATE)
            addAction(AudioEngineService.ACTION_SLEEP_TIMER_STATE)
            addAction(AudioEngineService.ACTION_STREAM_STATE)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("DEPRECATION")
            context.registerReceiver(receiver, filter)
        }
        onDispose { runCatching { context.unregisterReceiver(receiver) } }
    }

    // Consume QR deep links
    val pendingDeepLink by MainActivity.pendingDeepLink.collectAsState()
    LaunchedEffect(pendingDeepLink) {
        val link = pendingDeepLink ?: return@LaunchedEffect
        val (linkedHost, linkedPin) = link
        MainActivity.clearPendingDeepLink(link)
        if (linkedHost.isNotEmpty()) {
            hostAddress = linkedHost
            pinCode = linkedPin
            if (!MainActivity.isLoopbackAddress(linkedHost) &&
                Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                !MainActivity.hasLocalNetworkPermission(context)
            ) {
                hasLocalNetworkPerm = false
                pendingLanConnect = Triple(linkedHost, null, linkedPin)
                localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
            } else {
                awaitingConnectResult = true
                connectAttemptId += 1
                lastHandledAuthFailures = 0L
                vm.resetTelemetry()
            }
        }
    }

    // 2s Host Discovery & Service State Sync
    LaunchedEffect(Unit) {
        lifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                hasLocalNetworkPerm = MainActivity.hasLocalNetworkPermission(context)
                if (hasLocalNetworkPerm) localNetworkPermDenied = false
                isConnected = AudioEngineService.isStreaming
                castPhoneInternalAudio = AudioEngineService.isPartyCasting || AudioEngineService.isPartyCastStarting
                sharePhoneMic = AudioEngineService.isPhoneMicActive
                sleepTimerMinutes = AudioEngineService.sleepRemainingMinutes
                val currentTelemetry = vm.telemetry.value
                if (!isConnected && !castPhoneInternalAudio && !sharePhoneMic &&
                    (currentTelemetry.rxPackets != 0L || currentTelemetry.partyPacked != 0L || currentTelemetry.vuPeak != 0L)
                ) {
                    vm.resetTelemetry()
                }
                val csv = withContext(Dispatchers.IO) {
                    runCatching { AudioEngineService.nativeGetDiscoveredHosts() }.getOrDefault("")
                }
                discoveredHosts = vm.parseDiscoveredCsv(csv)
                vm.setActiveOutputRoute(detectActiveOutputRoute(context, vm.telemetry.value.btMs))
                delay(2000)
            }
        }
    }

    // Silent auth-rejection watchdog (encrypted host drops unverified packets)
    LaunchedEffect(isConnected, awaitingConnectResult, hostAddress, connectAttemptId) {
        if (!isConnected || awaitingConnectResult) return@LaunchedEffect
        val attempt = connectAttemptId
        delay(3500)
        if (!isConnected || activeSheet == ActiveSheet.MANUAL_PIN || promptedSilentRejectAttempt == attempt) {
            return@LaunchedEffect
        }
        val targetNorm = HostPinStore.normalizeHost(hostAddress)
        val matched = discoveredHosts.firstOrNull {
            val norm = HostPinStore.normalizeHost(it.addr)
            norm.isNotEmpty() && norm == targetNorm
        }
        val targetEncrypted = matched?.encrypted == true
        val anyEncrypted = discoveredHosts.any { it.encrypted }
        val shouldPrompt = targetEncrypted || pinCode.isNotEmpty() || (matched == null && anyEncrypted)
        if (shouldPrompt && vm.telemetry.value.rxPackets == 0L) {
            promptedSilentRejectAttempt = attempt
            manualAuthError = "Invalid Host PIN: Host rejected HMAC handshake. Re-scan QR or enter the Desktop PIN."
            activeSheet = ActiveSheet.MANUAL_PIN
        }
    }

    // 16 Hz Live Telemetry Poller
    LaunchedEffect(isConnected, castPhoneInternalAudio, sharePhoneMic) {
        lifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (isConnected || castPhoneInternalAudio || sharePhoneMic) {
                if (isConnected && !AudioEngineService.isStreaming) {
                    isConnected = false
                }
                val pollAttempt = connectAttemptId
                val raw = withContext(Dispatchers.IO) {
                    runCatching { AudioEngineService.nativeGetTelemetry() }.getOrNull()
                }
                if (raw == null || pollAttempt != connectAttemptId || awaitingConnectResult) {
                    delay(60)
                    continue
                }
                AudioEngineService.updateProtocolMismatchFromTelemetry(raw)
                vm.updateTelemetry(raw)
                val authErrs = raw.getOrElse(5) { 0L }
                if (isConnected && !awaitingConnectResult && authErrs > lastHandledAuthFailures) {
                    lastHandledAuthFailures = authErrs
                    if (activeSheet != ActiveSheet.MANUAL_PIN) {
                        manualAuthError = "Invalid Host PIN ($authErrs rejected): Check the Desktop PIN or re-scan QR."
                        activeSheet = ActiveSheet.MANUAL_PIN
                    }
                }
                delay(if (isConnected) 60 else 250)
            }
        }
    }

    LaunchedEffect(state.btEarbudsDetected) {
        vm.setActiveOutputRoute(detectActiveOutputRoute(context, vm.telemetry.value.btMs))
    }

    LaunchedEffect(state.activeOutputRoute, state.perRouteProfilesEnabled) {
        val currentRoute = state.activeOutputRoute
        val previousRoute = lastObservedRoute
        lastObservedRoute = currentRoute
        if (previousRoute != null && previousRoute != currentRoute && state.perRouteProfilesEnabled) {
            vm.loadRouteProfile(currentRoute)?.let { prof ->
                preampGainDb = prof.preampGainDb
                bassDb = prof.bassDb
                vocalDb = prof.vocalDb
                trebleDb = prof.trebleDb
                // Preserve local/safety mute (e.g. headphone unplug) while still
                // persisting the route preamp and applying EQ bands to native.
                syncAndSaveDsp(updatePreamp = false)
            }
        }
    }

    val wireProtocolMismatchActive = isConnected && (state.wireProtocolMismatch || serviceLegacyV2Mismatch)
    LaunchedEffect(connectAttemptId, wireProtocolMismatchActive) {
        if (!wireProtocolMismatchActive) {
            protocolMismatchDismissed = false
        }
    }

    val isLiveStage = isConnected || castPhoneInternalAudio || sharePhoneMic || showLiveStageOverride
    val resolvedHostName = remember(discoveredHosts, hostAddress) {
        val normTarget = HostPinStore.normalizeHost(hostAddress)
        discoveredHosts.firstOrNull { HostPinStore.normalizeHost(it.addr) == normTarget }?.name
            ?: hostAddress.substringBefore(":").ifBlank { "Studio Host" }
    }

    Scaffold(
        contentWindowInsets = WindowInsets.safeDrawing,
        containerColor = tokens.phoneBg,
        snackbarHost = {
            SnackbarHost(hostState = snackbarHostState) { data ->
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp, vertical = 14.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Box(
                        modifier = Modifier
                            .shadow(
                                elevation = 10.dp,
                                shape = CircleShape,
                                ambientColor = Color.Black.copy(alpha = 0.45f),
                                spotColor = Color.Black.copy(alpha = 0.45f)
                            )
                            .clip(CircleShape)
                            .background(tokens.surface3)
                            .border(1.dp, tokens.borderStrong, CircleShape)
                            .padding(horizontal = 16.dp, vertical = 10.dp)
                    ) {
                        Text(
                            text = data.visuals.message,
                            fontSize = 12.sp,
                            fontWeight = FontWeight.Medium,
                            color = tokens.textPrimary
                        )
                    }
                }
            }
        }
    ) { innerPadding ->
        val topAuraBase by animateColorAsState(
            targetValue = if (isLiveStage && activeSpace == 1) tokens.party else tokens.accent,
            animationSpec = tween(durationMillis = 360),
            label = "stageAuraColor"
        )
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(tokens.phoneBg)
                .drawBehind {
                    if (size.width <= 0f || size.height <= 0f) return@drawBehind
                    drawRect(
                        brush = Brush.radialGradient(
                            colors = listOf(
                                topAuraBase.copy(alpha = 0.18f),
                                topAuraBase.copy(alpha = 0.05f),
                                Color.Transparent
                            ),
                            center = Offset(size.width * 0.5f, 20.dp.toPx()),
                            radius = (size.width * 0.88f).coerceAtLeast(1f)
                        )
                    )
                }
                .padding(innerPadding)
        ) {
            AnimatedContent(
                targetState = isLiveStage,
                transitionSpec = {
                    (fadeIn(tween(220)) + scaleIn(initialScale = 0.985f, animationSpec = tween(220)))
                        .togetherWith(fadeOut(tween(160)))
                },
                label = "connectLiveStageTransition"
            ) { live ->
            if (!live) {
                ConnectStageScreen(
                    discoveredHosts = discoveredHosts,
                    savedWolHosts = state.savedWolHosts,
                    lastHostAddress = hostAddress,
                    isBatteryUnrestricted = isBatteryUnrestricted,
                    hasLocalNetworkPerm = hasLocalNetworkPerm,
                    localNetworkPermDenied = localNetworkPermDenied,
                    onRequestLocalNetworkPerm = {
                        localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
                    },
                    onOpenAppSettings = {
                        runCatching {
                            context.startActivity(
                                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                                    data = Uri.parse("package:${context.packageName}")
                                }
                            )
                        }
                    },
                    onRequestBatteryExemption = {
                        val req = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).apply {
                            data = Uri.parse("package:${context.packageName}")
                        }
                        try {
                            batteryOptLauncher.launch(req)
                        } catch (_: Exception) {
                            runCatching {
                                batteryOptLauncher.launch(
                                    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                                        data = Uri.parse("package:${context.packageName}")
                                    }
                                )
                            }
                        }
                    },
                    onConnectDiscovered = { host ->
                        val savedPin = HostPinStore.getSavedPinForHost(prefs, host.addr)
                        if (host.encrypted && savedPin.isNullOrBlank()) {
                            pendingEncryptedHost = host
                            promptPinInput = ""
                        } else {
                            connectToHost(host.addr, host.isUsb, if (host.encrypted) savedPin.orEmpty() else "")
                        }
                    },
                    onConnectUsbDirect = {
                        val usbAddr = "127.0.0.1:65530"
                        connectToHost(usbAddr, true, HostPinStore.getPin(prefs, usbAddr))
                    },
                    onConnectLastHost = {
                        connectToHost(hostAddress, null, pinCode)
                    },
                    onWakeWolHost = { wolHost ->
                        if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                            !MainActivity.hasLocalNetworkPermission(context)
                        ) {
                            hasLocalNetworkPerm = false
                            pendingWolHost = wolHost
                            localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
                            scope.launch {
                                snackbarHostState.showSnackbar(
                                    "Local Network permission is required to send Wake-on-LAN packets."
                                )
                            }
                        } else {
                            sendWolToHost(wolHost)
                        }
                    },
                    onSaveWolHost = { name, mac, lastIp -> vm.saveWolHost(name, mac, lastIp) },
                    onRemoveWolHost = { mac -> vm.removeWolHost(mac) },
                    onQuickParty = {
                        activeSpace = 1
                        showLiveStageOverride = true
                    },
                    onScanQr = { launchQrScanner() },
                    onOpenManualPin = {
                        manualAuthError = null
                        activeSheet = ActiveSheet.MANUAL_PIN
                    },
                    onOpenProSettings = { activeSheet = ActiveSheet.PRO }
                )
            } else {
                LiveStageScreen(
                    telemetryFlow = vm.telemetry,
                    hostLabel = resolvedHostName,
                    hostAddress = hostAddress,
                    isConnected = isConnected,
                    isLocallyMuted = isLocallyMuted,
                    isRemotePlaying = isRemotePlaying,
                    wireProtocolMismatch = wireProtocolMismatchActive && !protocolMismatchDismissed,
                    onDismissProtocolMismatch = { protocolMismatchDismissed = true },
                    latencyDebug = latencyDebug,
                    sleepRemainingMins = sleepTimerMinutes,
                    activeSpace = activeSpace.coerceIn(0, 1),
                    channelRole = channelRole,
                    qualityMode = qualityMode,
                    preampGainDb = preampGainDb,
                    dolbyEffects = dolbyEffects,
                    activeOutputRoute = state.activeOutputRoute,
                    sharePhoneMic = sharePhoneMic,
                    isMicMuted = isMicMuted,
                    castPhoneInternalAudio = castPhoneInternalAudio,
                    partySilenceWarning = partySilenceWarning,
                    partyCapturePackages = partyCapturePackages,
                    partyCodecProfile = partyCodecProfile,
                    partyBitrateKbps = partyBitrateKbps,
                    forwardPartyToPc = forwardPartyToPc,
                    muteHostSpeakerInParty = muteHostSpeakerInParty,
                    onSelectSpace = { activeSpace = it },
                    onExportSnapshotWav = {
                        scope.launch {
                            val savedPath = withContext(Dispatchers.IO) { vm.exportSnapshotWav(context) }
                            val msg = if (savedPath != null) {
                                "Saved 30s replay to $savedPath"
                            } else {
                                "No audio buffered yet — stream audio first to export a 30s WAV replay"
                            }
                            snackbarHostState.showSnackbar(msg)
                        }
                    },
                    onToggleHud = {
                        val next = !latencyDebug
                        latencyDebug = next
                        prefs.edit().putBoolean("latency_debug", next).apply()
                    },
                    onCycleSleepTimer = {
                        val nextMins = when {
                            sleepTimerMinutes <= 0 -> 15
                            sleepTimerMinutes <= 15 -> 30
                            sleepTimerMinutes <= 30 -> 60
                            else -> 0
                        }
                        sendServiceAction(
                            context,
                            Intent(context, AudioEngineService::class.java).apply {
                                action = AudioEngineService.ACTION_SET_SLEEP_TIMER
                                putExtra("MINUTES", nextMins)
                            }
                        )
                    },
                    onDisconnect = {
                        if (isConnected) {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
                                }
                            )
                            isConnected = false
                        }
                        if (castPhoneInternalAudio) {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_PARTY_CAST
                                }
                            )
                            castPhoneInternalAudio = false
                        }
                        if (sharePhoneMic) {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_PHONE_MIC
                                }
                            )
                            sharePhoneMic = false
                        }
                        showLiveStageOverride = false
                    },
                    onToggleMute = {
                        sendServiceAction(
                            context,
                            Intent(context, AudioEngineService::class.java).apply {
                                action = "ACTION_TOGGLE_MUTE"
                            }
                        )
                    },
                    onClearLocalMute = {
                        sendServiceAction(
                            context,
                            Intent(context, AudioEngineService::class.java).apply {
                                action = AudioEngineService.ACTION_CLEAR_LOCAL_MUTE
                            }
                        )
                    },
                    onPrevTrack = { AudioEngineService.nativeSendMediaCommand(12) },
                    onPlayPause = { toggleRemotePlayPause() },
                    onNextTrack = { AudioEngineService.nativeSendMediaCommand(11) },
                    onPreampChanged = {
                        preampGainDb = it
                        applyDspLive(updatePreamp = true)
                    },
                    onPreampFinished = { syncAndSaveDsp(updatePreamp = true) },
                    onSelectQuickQuality = { mode, cmd -> selectHostQualityMode(mode, cmd) },
                    onOpenRouteProfile = { showRouteProfileDialog = true },
                    onTogglePhoneMic = { enabled ->
                        if (!enabled) {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_PHONE_MIC
                                }
                            )
                        } else {
                            if (hostAddress == "192.168.42.129:65530") {
                                val firstPc = discoveredHosts.firstOrNull { !it.name.contains("Party", ignoreCase = true) }
                                if (firstPc != null) {
                                    hostAddress = firstPc.addr
                                    pinCode = HostPinStore.getPin(prefs, firstPc.addr)
                                }
                            }
                            val hasPerm = ContextCompat.checkSelfPermission(
                                context, Manifest.permission.RECORD_AUDIO
                            ) == PackageManager.PERMISSION_GRANTED
                            if (hasPerm) startPhoneMicInService()
                            else micPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
                        }
                    },
                    onToggleMicMute = {
                        sendServiceAction(
                            context,
                            Intent(context, AudioEngineService::class.java).apply {
                                action = AudioEngineService.ACTION_TOGGLE_MIC_MUTE
                            }
                        )
                    },
                    onSetMicMuted = { muted ->
                        sendServiceAction(
                            context,
                            Intent(context, AudioEngineService::class.java).apply {
                                action = AudioEngineService.ACTION_SET_MIC_MUTE
                                putExtra("MIC_MUTED", muted)
                            }
                        )
                    },
                    onDjDuckStart = {
                        if (sharePhoneMic) {
                            val saved = djSavedPreamp ?: preampGainDb.also { djSavedPreamp = it }
                            if (!AudioEngineService.isLocallyMutedState) {
                                AudioEngineService.nativeSetGainDb((saved - 12f).coerceAtLeast(-96f))
                            }
                            if (isMicMuted) {
                                djSavedMicMuted = true
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_SET_MIC_MUTE
                                        putExtra("MIC_MUTED", false)
                                    }
                                )
                            }
                        }
                    },
                    onDjDuckEnd = {
                        if (djSavedPreamp != null) {
                            djSavedPreamp = null
                            if (!AudioEngineService.isLocallyMutedState) {
                                AudioEngineService.nativeSetGainDb(preampGainDb)
                            }
                        }
                        if (djSavedMicMuted == true) {
                            djSavedMicMuted = null
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_SET_MIC_MUTE
                                    putExtra("MIC_MUTED", true)
                                }
                            )
                        }
                    },
                    onTogglePartyCast = { enabled ->
                        if (enabled) {
                            val hasPerm = ContextCompat.checkSelfPermission(
                                context, Manifest.permission.RECORD_AUDIO
                            ) == PackageManager.PERMISSION_GRANTED
                            if (hasPerm) {
                                projectionLauncher.launch(createAudioCaptureProjectionIntent())
                            } else {
                                pendingInternalAudioCast = true
                                castAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
                            }
                        } else {
                            castPhoneInternalAudio = false
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_PARTY_CAST
                                }
                            )
                        }
                    },
                    onPartySilenceWarning = { partySilenceWarning = it },
                    onOpenAppPicker = { showAppSourcePicker = true },
                    onShowPartyQr = { showPartyQrDialog = true },
                    onSelectPartyCodec = { profileIdx ->
                        partyCodecProfile = profileIdx
                        prefs.edit().putInt("party_codec_profile", profileIdx).apply()
                        AudioEngineService.nativeSetPartyCodecConfig(profileIdx, partyBitrateKbps)
                    },
                    onSelectPartyBitrate = { kbps ->
                        partyBitrateKbps = kbps
                        prefs.edit().putInt("party_bitrate_kbps", kbps).apply()
                        AudioEngineService.nativeSetPartyCodecConfig(partyCodecProfile, kbps)
                    },
                    onToggleForwardPartyPc = { enabled ->
                        forwardPartyToPc = enabled
                        prefs.edit().putBoolean("party_forward_pc", enabled).apply()
                    },
                    onToggleMuteLocalParty = { mute ->
                        muteHostSpeakerInParty = mute
                        prefs.edit().putBoolean("party_mute_local", mute).apply()
                        if (castPhoneInternalAudio) {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_SET_PARTY_LOCAL_SPEAKER_MUTE
                                    putExtra("MUTE_LOCAL", mute)
                                }
                            )
                        }
                    },
                    onOpenSpatialSheet = { activeSheet = ActiveSheet.SPATIAL },
                    onOpenEqSheet = { activeSheet = ActiveSheet.EQ },
                    onOpenTelemetrySheet = { activeSheet = ActiveSheet.TELEMETRY },
                    onOpenProSheet = { activeSheet = ActiveSheet.PRO }
                )
            }
            }
        }
    }

    // ==================== MODULAR BOTTOM SHEETS ====================

    when (activeSheet) {
        ActiveSheet.SPATIAL -> SpatialStageSheet(
            channelRole = channelRole,
            onSelectRole = { role ->
                channelRole = role
                syncAndSaveDsp()
            },
            onPingSpeaker = {
                val ok = vm.triggerPingChime()
                scope.launch {
                    snackbarHostState.showSnackbar(
                        if (ok) "Playing 1 kHz speaker identification tone" else "Unable to play ping tone"
                    )
                }
            },
            onDismiss = { activeSheet = ActiveSheet.NONE }
        )

        ActiveSheet.EQ -> EqSheet(
            preampGainDb = preampGainDb,
            bassDb = bassDb,
            vocalDb = vocalDb,
            trebleDb = trebleDb,
            nightMode = nightMode,
            crossfeed = crossfeed,
            gamingLock = gamingLock,
            dolbyEffects = dolbyEffects,
            onPreampChanged = {
                preampGainDb = it
                applyDspLive(updatePreamp = true)
            },
            onPreampFinished = { syncAndSaveDsp(updatePreamp = true) },
            onBassChanged = {
                bassDb = it
                applyDspLive()
            },
            onVocalChanged = {
                vocalDb = it
                applyDspLive()
            },
            onTrebleChanged = {
                trebleDb = it
                applyDspLive()
            },
            onBandFinished = { syncAndSaveDsp() },
            onApplyPreset = { p, b, v, tr ->
                preampGainDb = p
                bassDb = b
                vocalDb = v
                trebleDb = tr
                syncAndSaveDsp(updatePreamp = true)
            },
            onResetAll = {
                preampGainDb = 0f
                bassDb = 0f
                vocalDb = 0f
                trebleDb = 0f
                syncAndSaveDsp(updatePreamp = true)
            },
            onNightModeChanged = {
                nightMode = it
                syncAndSaveDsp()
            },
            onCrossfeedChanged = {
                crossfeed = it
                syncAndSaveDsp()
            },
            onGamingLockChanged = {
                gamingLock = it
                syncAndSaveDsp()
            },
            onDolbyEffectsChanged = { setDolbyEffects(it) },
            onDismiss = { activeSheet = ActiveSheet.NONE }
        )

        ActiveSheet.TELEMETRY -> TelemetrySheet(
            telemetryFlow = vm.telemetry,
            latencyHistoryFlow = vm.latencyHistory,
            btDelayOverrideMs = btDelayOverrideMs,
            onBtOverrideChanged = { v ->
                val sanitized = AudioEngineService.sanitizeBtDelayOverrideMs(v)
                btDelayOverrideMs = sanitized
                if (sanitized > AudioEngineService.BT_DELAY_OVERRIDE_AUTO_MS) {
                    AudioEngineService.nativeReportBluetoothDelayMs(sanitized)
                }
            },
            onBtOverrideFinished = {
                val sanitized = AudioEngineService.sanitizeBtDelayOverrideMs(btDelayOverrideMs)
                btDelayOverrideMs = sanitized
                prefs.edit().putInt("bt_delay_override_ms", sanitized).apply()
                sendServiceAction(
                    context,
                    Intent(context, AudioEngineService::class.java).apply {
                        action = AudioEngineService.ACTION_SET_BT_OFFSET
                    }
                )
            },
            onBtAuto = {
                btDelayOverrideMs = 0
                prefs.edit().putInt("bt_delay_override_ms", 0).apply()
                sendServiceAction(
                    context,
                    Intent(context, AudioEngineService::class.java).apply {
                        action = AudioEngineService.ACTION_SET_BT_OFFSET
                    }
                )
            },
            onExportTraceCsv = {
                activeSheet = ActiveSheet.NONE
                scope.launch {
                    val csv = withContext(Dispatchers.IO) {
                        runCatching { AudioEngineService.nativeExportTraceCsv() }.getOrNull()
                    }
                    if (csv.isNullOrBlank()) {
                        snackbarHostState.showSnackbar("No telemetry trace samples recorded yet")
                    } else {
                        val sendIntent = Intent(Intent.ACTION_SEND).apply {
                            type = "text/csv"
                            putExtra(Intent.EXTRA_SUBJECT, "AudioShare Ultra Telemetry Trace")
                            putExtra(Intent.EXTRA_TEXT, csv)
                        }
                        runCatching {
                            context.startActivity(Intent.createChooser(sendIntent, "Export Trace CSV"))
                        }
                    }
                }
            },
            onCopyDiagnostics = {
                val diag = buildAndroidDiagnosticsReport(context)
                activeSheet = ActiveSheet.NONE
                if (diag == null) {
                    scope.launch { snackbarHostState.showSnackbar("Diagnostics unavailable") }
                } else {
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? android.content.ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText("AudioShare Ultra diagnostics", diag))
                    val shareIntent = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_SUBJECT, "AudioShare Ultra Diagnostics")
                        putExtra(Intent.EXTRA_TEXT, diag)
                    }
                    runCatching {
                        context.startActivity(Intent.createChooser(shareIntent, "Share Diagnostics"))
                    }
                    scope.launch { snackbarHostState.showSnackbar("Diagnostics copied & ready to share (${diag.length} chars)") }
                }
            },
            onDismiss = { activeSheet = ActiveSheet.NONE }
        )

        ActiveSheet.PRO -> ProSettingsSheet(
            useMaterialYou = state.useMaterialYou,
            m3ColorSeed = state.m3ColorSeed,
            qualityMode = qualityMode,
            compressedBitrateKbps = compressedBitrateKbps,
            isConnected = isConnected,
            exclusiveAudioFocus = state.exclusiveAudioFocus,
            stopOnDisconnect = state.stopOnDisconnect,
            mediaStyleNotification = state.mediaStyleNotification,
            appVersion = remember(context) { appVersionLabel(context) },
            onToggleMaterialYou = { enabled -> vm.setMaterialYouEnabled(enabled) },
            onSelectM3ColorSeed = { seed -> vm.setM3ColorSeed(seed) },
            onSelectQualityMode = { mode, cmd -> selectHostQualityMode(mode, cmd) },
            onSelectBitrate = { kbps, idx ->
                if (!isConnected) {
                    scope.launch { snackbarHostState.showSnackbar("Connect to a host to control host mode") }
                } else {
                    compressedBitrateKbps = kbps
                    prefs.edit().putInt("target_bitrate_kbps", kbps).apply()
                    AudioEngineService.nativeSendMediaCommand(30 + idx)
                }
            },
            onToggleExclusiveAudioFocus = { enabled ->
                vm.setExclusiveAudioFocus(enabled)
                if (isConnected) {
                    sendServiceAction(
                        context,
                        Intent(context, AudioEngineService::class.java).apply {
                            action = AudioEngineService.ACTION_APPLY_SAFEGUARDS
                        }
                    )
                }
            },
            onToggleStopOnDisconnect = { enabled -> vm.setStopOnDisconnect(enabled) },
            onToggleMediaStyleNotification = { enabled ->
                vm.setMediaStyleNotification(enabled)
                if (isConnected) {
                    sendServiceAction(
                        context,
                        Intent(context, AudioEngineService::class.java).apply {
                            action = AudioEngineService.ACTION_APPLY_SAFEGUARDS
                        }
                    )
                }
            },
            onDismiss = { activeSheet = ActiveSheet.NONE }
        )

        ActiveSheet.MANUAL_PIN -> ManualPinSheet(
            hostAddress = hostAddress,
            pinCode = pinCode,
            authErrorMessage = manualAuthError,
            onHostAddressChange = { nextAddr ->
                hostAddress = nextAddr
                pinCode = HostPinStore.getSavedPinForHost(prefs, nextAddr).orEmpty()
                manualAuthError = null
            },
            onPinCodeChange = { nextPin ->
                pinCode = nextPin
                manualAuthError = null
            },
            onConnect = { host, pin ->
                activeSheet = ActiveSheet.NONE
                manualAuthError = null
                val cleanHost = host.trim()
                val derivedIsUsb = if (AudioEngineService.isLoopbackHost(cleanHost)) true else null
                connectToHost(cleanHost, derivedIsUsb, pin)
            },
            onScanQr = { launchQrScanner() },
            onDismiss = {
                activeSheet = ActiveSheet.NONE
                manualAuthError = null
            }
        )

        ActiveSheet.NONE -> Unit
    }

    // ==================== DIALOGS ====================

    if (showAppSourcePicker) {
        AppAudioSourcePickerDialog(
            selectedPackages = partyCapturePackages,
            onConfirm = { updated ->
                partyCapturePackages = updated
                prefs.edit().apply {
                    if (updated.isEmpty()) remove("party_capture_packages")
                    else putStringSet("party_capture_packages", updated)
                }.apply()
                showAppSourcePicker = false
            },
            onDismiss = { showAppSourcePicker = false }
        )
    }

    if (showQrScanner) {
        QrScannerDialog(
            onDismiss = { showQrScanner = false },
            onScanned = { host, pin ->
                showQrScanner = false
                connectToHost(host.trim(), null, pin.trim())
            }
        )
    }

    if (showPartyQrDialog) {
        val partyPort = ((vm.telemetry.value.partyPacked shr 16) and 0xFFFFL).let {
            if (it > 0L) it.toInt() else 65530
        }
        PartyQrDialog(
            partyPort = partyPort,
            pinCode = if (castPhoneInternalAudio) AudioEngineService.activePartyPin else pinCode,
            onDismiss = { showPartyQrDialog = false },
            onCopied = { scope.launch { snackbarHostState.showSnackbar("Party link copied") } }
        )
    }

    if (showRouteProfileDialog) {
        val route = state.activeOutputRoute
        val savedProf = vm.loadRouteProfile(route)
        AlertDialog(
            onDismissRequest = { showRouteProfileDialog = false },
            containerColor = tokens.surface1,
            titleContentColor = tokens.textPrimary,
            textContentColor = tokens.textSecondary,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Output Route · $route") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        text = if (savedProf != null) {
                            "Saved DSP: Pre %+.1f · Bass %+.1f · Mid %+.1f · Treble %+.1f dB".format(
                                savedProf.preampGainDb,
                                savedProf.bassDb,
                                savedProf.vocalDb,
                                savedProf.trebleDb
                            )
                        } else {
                            "No custom EQ/Pre-Amp profile saved for $route yet."
                        },
                        fontSize = 12.sp,
                        fontFamily = FontFamily.Monospace,
                        color = tokens.textSecondary
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "Auto-Restore Per-Route EQ",
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.textPrimary
                            )
                            Text(
                                text = "Remembers EQ + Pre-Amp for Speaker, Wired, USB & BT",
                                fontSize = 11.sp,
                                color = tokens.textSecondary
                            )
                        }
                        StudioToggleSwitch(
                            checked = state.perRouteProfilesEnabled,
                            onCheckedChange = { vm.setPerRouteProfilesEnabled(it) }
                        )
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    vm.saveRouteProfile(route, preampGainDb, bassDb, vocalDb, trebleDb)
                    showRouteProfileDialog = false
                    scope.launch { snackbarHostState.showSnackbar("Saved EQ + Pre-Amp profile for $route") }
                }) { Text("Save Current EQ") }
            },
            dismissButton = {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    TextButton(onClick = {
                        vm.resetRouteProfile(route)
                        preampGainDb = 0f
                        bassDb = 0f
                        vocalDb = 0f
                        trebleDb = 0f
                        syncAndSaveDsp(updatePreamp = true)
                        showRouteProfileDialog = false
                        scope.launch { snackbarHostState.showSnackbar("Reset $route profile to Flat Studio") }
                    }) { Text("Reset Route") }
                    TextButton(onClick = { showRouteProfileDialog = false }) { Text("Close") }
                }
            }
        )
    }

    pendingEncryptedHost?.let { host ->
        AlertDialog(
            onDismissRequest = { pendingEncryptedHost = null },
            containerColor = tokens.surface1,
            titleContentColor = tokens.textPrimary,
            textContentColor = tokens.textSecondary,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Encrypted Host") },
            text = {
                Column {
                    Text("Enter the pairing PIN for ${host.name} (${host.addr})")
                    OutlinedTextField(
                        value = promptPinInput,
                        onValueChange = { promptPinInput = it },
                        label = { Text("PIN") },
                        singleLine = true,
                        shape = RoundedCornerShape(12.dp),
                        colors = flagshipTextFieldColors(),
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 8.dp)
                    )
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    val target = pendingEncryptedHost ?: return@TextButton
                    pendingEncryptedHost = null
                    if (promptPinInput.isBlank()) {
                        scope.launch { snackbarHostState.showSnackbar("PIN is required for this host") }
                    } else {
                        connectToHost(target.addr, target.isUsb, promptPinInput)
                    }
                }) { Text("Connect") }
            },
            dismissButton = {
                TextButton(onClick = { pendingEncryptedHost = null }) { Text("Cancel") }
            }
        )
    }
}
