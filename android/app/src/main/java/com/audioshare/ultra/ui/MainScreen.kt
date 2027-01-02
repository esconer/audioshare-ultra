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
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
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
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.widget.QuickConnectWidgetProvider
import com.audioshare.ultra.service.SnapshotExportResult
import com.audioshare.ultra.service.UsbHandoffMonitor
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.roundToInt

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

private fun detectActiveOutputRoute(context: Context): String {
    val am = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return "Speaker"
    val deviceTypes = AudioEngineService.getMediaOutputDevices(am).map { it.type }
    @Suppress("DEPRECATION")
    val scoActiveLegacy = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU &&
        runCatching { am.isBluetoothScoOn }.getOrDefault(false)
    return when (AudioEngineService.classifyOutputRoute(deviceTypes, Build.VERSION.SDK_INT, scoActiveLegacy)) {
        AudioOutputRoute.BLUETOOTH -> "Bluetooth"
        AudioOutputRoute.WIRED -> {
            val hasUsb = deviceTypes.any { type ->
                type == AudioDeviceInfo.TYPE_USB_DEVICE ||
                    (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && type == AudioDeviceInfo.TYPE_USB_HEADSET)
            }
            if (hasUsb) "USB" else "Wired"
        }
        AudioOutputRoute.SPEAKER -> "Speaker"
    }
}

@Composable
fun MainScreen(vm: AudioShareViewModel = viewModel()) {
    val themeConfig by remember(vm) {
        vm.uiState
            .map { it.useMaterialYou to it.m3ColorSeed }
            .distinctUntilChanged()
    }.collectAsState(
        initial = vm.uiState.value.let { it.useMaterialYou to it.m3ColorSeed }
    )
    AudioShareStudioTheme(
        useMaterialYou = themeConfig.first,
        m3ColorSeed = themeConfig.second
    ) {
        MainScreenContent(vm = vm)
    }
}

@Composable
private fun MainScreenContent(
    vm: AudioShareViewModel
) {
    val state by vm.uiState.collectAsState()
    val context = LocalContext.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val tokens = LocalStudioTokens.current
    val isLocallyMuted by AudioEngineService.isLocallyMutedFlow.collectAsState()
    val isMicMuted by AudioEngineService.isMicMutedFlow.collectAsState()
    val isRemotePlaying by AudioEngineService.isRemotePlayingFlow.collectAsState()
    val serviceLegacyV2Mismatch by AudioEngineService.hasLegacyV2MismatchFlow.collectAsState()
    val usbHandoffCandidate by vm.usbHandoffAvailable.collectAsState()
    val autoUsbHandoffEnabled by vm.autoUsbHandoffEnabled.collectAsState()

    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val prefs = remember { context.getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE) }
    val powerManager = remember { context.getSystemService(Context.POWER_SERVICE) as PowerManager }

    var showQrScanner by rememberSaveable { mutableStateOf(false) }
    var showPartyQrDialog by rememberSaveable { mutableStateOf(false) }
    var showAppSourcePicker by rememberSaveable { mutableStateOf(false) }
    var showRouteProfileDialog by rememberSaveable { mutableStateOf(false) }
    var manualPinReturnHost by rememberSaveable { mutableStateOf<String?>(null) }
    var manualPinReturnPin by rememberSaveable { mutableStateOf<String?>(null) }
    LaunchedEffect(state.activeSheet) {
        if (state.activeSheet == ActiveSheet.MANUAL_PIN) {
            if (manualPinReturnHost == null) {
                val cur = vm.uiState.value
                manualPinReturnHost = cur.hostAddress
                manualPinReturnPin = cur.pinCode
            }
        } else {
            manualPinReturnHost = null
            manualPinReturnPin = null
            if (vm.uiState.value.manualPinUserEdited) {
                vm.update { it.copy(manualPinUserEdited = false) }
            }
        }
    }
    var djSavedPreamp by remember { mutableStateOf<Float?>(null) }
    var djSavedMicMuted by remember { mutableStateOf<Boolean?>(null) }

    var hasLocalNetworkPerm by remember { mutableStateOf(MainActivity.hasLocalNetworkPermission(context)) }
    var localNetworkPermDenied by rememberSaveable { mutableStateOf(false) }

    var isBatteryUnrestricted by remember {
        mutableStateOf(
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                powerManager.isIgnoringBatteryOptimizations(context.packageName)
            } else true
        )
    }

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

    fun applyDspLive() {
        val snap = vm.uiState.value
        if (!AudioEngineService.isLocallyMutedState &&
            !AudioEngineService.isFocusAttenuatedState
        ) {
            AudioEngineService.nativeSetGainDb(snap.preampGainDb)
        }
        AudioEngineService.nativeConfigureDsp(
            snap.bassDb, snap.vocalDb, snap.trebleDb, snap.channelRole,
            snap.crossfeed, snap.nightMode, snap.gamingLock, snap.dolbyEffects
        )
    }

    fun syncAndSaveDsp(updatePreamp: Boolean = false, persistRouteProfile: Boolean = true) {
        val snap = vm.uiState.value
        prefs.edit()
            .putFloat("gain_db", snap.preampGainDb)
            .putFloat("bass_db", snap.bassDb)
            .putFloat("vocal_db", snap.vocalDb)
            .putFloat("treble_db", snap.trebleDb)
            .putBoolean("night_mode", snap.nightMode)
            .putBoolean("crossfeed", snap.crossfeed)
            .putBoolean("gaming_lock", snap.gamingLock)
            .putBoolean("dolby_fx", snap.dolbyEffects)
            .putInt("channel_role", snap.channelRole)
            .apply()
        if (persistRouteProfile && snap.perRouteProfilesEnabled) {
            vm.saveCurrentDspToActiveRoute()
        }
        applyDspLive()
        if (updatePreamp && snap.isConnected && AudioEngineService.isLocallyMutedState) {
            sendServiceAction(
                context,
                Intent(context, AudioEngineService::class.java).apply {
                    action = AudioEngineService.ACTION_CLEAR_LOCAL_MUTE
                }
            )
        }
    }

    fun setDolbyEffects(enabled: Boolean) {
        vm.update { it.copy(dolbyEffects = enabled) }
        prefs.edit().putBoolean("dolby_fx", enabled).apply()
        if (vm.uiState.value.isConnected) {
            sendServiceAction(
                context,
                Intent(context, AudioEngineService::class.java).apply {
                    action = AudioEngineService.ACTION_SET_DOLBY
                    putExtra("DOLBY_ENABLED", enabled)
                }
            )
        }
    }

    fun toggleRemotePlayPause() {
        if (!vm.uiState.value.isConnected) return
        sendServiceAction(
            context,
            Intent(context, AudioEngineService::class.java).apply {
                action = AudioEngineService.ACTION_REMOTE_PLAY_PAUSE
            }
        )
    }

    fun selectStreamPreset(preset: Int) {
        val clamped = preset.coerceIn(0, 2)
        val syncedQualityMode = when (clamped) {
            1 -> 2 // Gaming -> LowLatencyCompressed
            2 -> 1 // Audiophile -> StudioLossless
            else -> 0 // Balanced -> Smart Auto
        }
        val syncedGamingLock = clamped == 1
        vm.update {
            it.copy(
                streamPreset = clamped,
                qualityMode = syncedQualityMode,
                gamingLock = syncedGamingLock
            )
        }
        prefs.edit()
            .putInt("stream_preset", clamped)
            .putInt("quality_mode", syncedQualityMode)
            .putBoolean("gaming_lock", syncedGamingLock)
            .apply()
        runCatching { AudioEngineService.nativeSetStreamPreset(clamped) }
        runCatching {
            AudioEngineService.nativeSetStartupPreferences(
                clamped,
                AudioEngineService.qualityModeToMediaCmd(syncedQualityMode),
                AudioEngineService.bitrateKbpsToMediaCmd(vm.uiState.value.compressedBitrateKbps)
            )
        }
    }

    fun selectHostQualityMode(mode: Int, mediaCmd: Int) {
        val prev = vm.uiState.value
        if (!prev.isConnected) {
            scope.launch { snackbarHostState.showSnackbar("Connect to a host to control host mode") }
            return
        }
        val prevPreset = prev.streamPreset
        val nextPreset = when (prevPreset) {
            1 -> if (mode == 2) 1 else 0
            2 -> if (mode == 1 || mode == 4) 2 else 0
            else -> 0
        }
        val presetChanged = nextPreset != prevPreset
        val nextGamingLock = if (presetChanged) (nextPreset == 1) else prev.gamingLock
        vm.update {
            it.copy(
                streamPreset = nextPreset,
                qualityMode = mode,
                gamingLock = nextGamingLock
            )
        }
        prefs.edit()
            .putInt("stream_preset", nextPreset)
            .putInt("quality_mode", mode)
            .apply {
                if (presetChanged) putBoolean("gaming_lock", nextGamingLock)
            }
            .apply()
        if (presetChanged) {
            runCatching { AudioEngineService.nativeSetStreamPreset(nextPreset) }
            // Keep pending_gaming_lock_command scoped to gaming lock off (40) rather than
            // REQUESTED_MODE_PRESET_BALANCED (42) so the host honors the explicit mediaCmd below.
            AudioEngineService.nativeSendMediaCommand(if (nextGamingLock) 41 else 40)
            applyDspLive()
        }
        AudioEngineService.nativeSendMediaCommand(mediaCmd)
        runCatching {
            AudioEngineService.nativeSetStartupPreferences(
                nextPreset,
                mediaCmd,
                AudioEngineService.bitrateKbpsToMediaCmd(vm.uiState.value.compressedBitrateKbps)
            )
        }
    }

    fun applyBtOverrideLive(rawMs: Int) {
        val sanitized = AudioEngineService.sanitizeBtDelayOverrideMs(rawMs)
        vm.update { it.copy(btDelayOverrideMs = sanitized) }
        // Only push BT delay directly into native engine when Bluetooth is genuinely active
        if (vm.uiState.value.btEarbudsDetected && sanitized > AudioEngineService.BT_DELAY_OVERRIDE_AUTO_MS) {
            AudioEngineService.nativeReportBluetoothDelayMs(sanitized)
        }
    }

    fun commitBtOverride() {
        val sanitized = AudioEngineService.sanitizeBtDelayOverrideMs(vm.uiState.value.btDelayOverrideMs)
        vm.update { it.copy(btDelayOverrideMs = sanitized) }
        prefs.edit().putInt("bt_delay_override_ms", sanitized).apply()
        sendServiceAction(
            context,
            Intent(context, AudioEngineService::class.java).apply {
                action = AudioEngineService.ACTION_SET_BT_OFFSET
            }
        )
    }

    fun resetBtOverrideAuto() {
        vm.update { it.copy(btDelayOverrideMs = 0) }
        prefs.edit().putInt("bt_delay_override_ms", 0).apply()
        sendServiceAction(
            context,
            Intent(context, AudioEngineService::class.java).apply {
                action = AudioEngineService.ACTION_SET_BT_OFFSET
            }
        )
    }

    fun launchConnectToHost(addr: String, isUsb: Boolean? = null, pin: String) {
        val cleanPin = pin.trim()
        val snapBefore = vm.uiState.value
        vm.update {
            it.copy(
                hostAddress = addr,
                pinCode = cleanPin,
                selectedTab = 0,
                awaitingConnectResult = true,
                connectAttemptId = it.connectAttemptId + 1,
                lastHandledAuthFailures = 0L,
                manualAuthError = null,
                manualAuthInfo = null,
                pendingAuthFailureAbort = false,
                manualPinTargetOnly = false,
                protocolMismatchDismissed = false
            )
        }
        val intent = Intent(context, AudioEngineService::class.java).apply {
            putExtra("HOST_ADDR", addr)
            if (isUsb != null) putExtra("IS_USB", isUsb)
            putExtra("GAIN_DB", snapBefore.preampGainDb)
            putExtra("PIN", cleanPin)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }.onFailure { err ->
            vm.update {
                it.copy(
                    hostAddress = snapBefore.hostAddress,
                    pinCode = snapBefore.pinCode,
                    selectedTab = snapBefore.selectedTab,
                    awaitingConnectResult = snapBefore.awaitingConnectResult,
                    connectAttemptId = snapBefore.connectAttemptId,
                    lastHandledAuthFailures = snapBefore.lastHandledAuthFailures,
                    manualAuthError = snapBefore.manualAuthError,
                    manualAuthInfo = snapBefore.manualAuthInfo,
                    pendingAuthFailureAbort = snapBefore.pendingAuthFailureAbort,
                    manualPinTargetOnly = snapBefore.manualPinTargetOnly,
                    protocolMismatchDismissed = snapBefore.protocolMismatchDismissed
                )
            }
            scope.launch {
                snackbarHostState.showSnackbar(
                    "Unable to start audio service: ${err.message ?: err.javaClass.simpleName}"
                )
            }
            return
        }
        AudioEngineService.resetProtocolMismatchState()
        val keepPartyOrMicTelemetry = snapBefore.castPhoneInternalAudio ||
            snapBefore.sharePhoneMic ||
            AudioEngineService.isPartyCasting ||
            AudioEngineService.isPhoneMicActive
        if (keepPartyOrMicTelemetry) {
            vm.resetClientTelemetry()
        } else {
            vm.resetTelemetry()
        }
        prefs.edit().putString("last_host_addr", addr).apply()
        HostPinStore.savePin(prefs, addr, cleanPin)
        QuickConnectWidgetProvider.requestWidgetUpdate(context)
        if (snapBefore.sharePhoneMic && !snapBefore.castPhoneInternalAudio) {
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
                vm.update { it.copy(sharePhoneMic = false) }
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
                if (wolHost.lastIp.isNotBlank()) {
                    val cur = vm.uiState.value
                    if (!cur.isConnected && !cur.awaitingConnectResult) {
                        val resolvedAddr = resolveWolTargetAddress(cur.hostAddress, wolHost.lastIp)
                        val targetPin = HostPinStore.getPin(prefs, resolvedAddr)
                        vm.update { it.copy(hostAddress = resolvedAddr, pinCode = targetPin) }
                    }
                }
                snackbarHostState.showSnackbar("Sent Wake-on-LAN magic packet to ${wolHost.name} (${wolHost.mac})")
            } else {
                snackbarHostState.showSnackbar("Failed to send WoL packet: ${res.exceptionOrNull()?.message ?: "network error"}")
            }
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
            val snap = vm.uiState.value
            if (snap.sharePhoneMic) vm.update { it.copy(sharePhoneMic = false) }
            val cleanPin = snap.pinCode.trim()
            HostPinStore.savePin(prefs, snap.hostAddress, cleanPin)
            scope.launch {
                val appCtx = context.applicationContext
                val startErr: Exception? = withContext(kotlinx.coroutines.NonCancellable) {
                    val targetUids = withContext(Dispatchers.IO) {
                        resolveSelectedUids(appCtx, snap.partyCapturePackages)
                    }
                    val svcIntent = Intent(appCtx, AudioEngineService::class.java).apply {
                        action = AudioEngineService.ACTION_START_PARTY_CAST
                        putExtra("PROJECTION_RESULT_CODE", result.resultCode)
                        putExtra("PROJECTION_DATA", resultData)
                        putExtra("TARGET_HOSTS", if (snap.forwardPartyToPc) snap.hostAddress else "")
                        putExtra("PIN", cleanPin)
                        putExtra(AudioEngineService.EXTRA_TARGET_UIDS, targetUids)
                    }
                    try {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                            appCtx.startForegroundService(svcIntent)
                        } else {
                            appCtx.startService(svcIntent)
                        }
                        vm.update { it.copy(castPhoneInternalAudio = true) }
                        null
                    } catch (err: Exception) {
                        vm.update { it.copy(castPhoneInternalAudio = false) }
                        err
                    }
                }
                if (startErr != null) {
                    snackbarHostState.showSnackbar(
                        "Unable to start Party Mode: ${startErr.message ?: startErr.javaClass.simpleName}"
                    )
                }
            }
        } else {
            vm.update { it.copy(castPhoneInternalAudio = false) }
        }
    }

    val castAudioPermissionLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        val pendingCast = vm.uiState.value.pendingInternalAudioCast
        vm.update { it.copy(pendingInternalAudioCast = false) }
        if (granted && pendingCast) {
            projectionLauncher.launch(createAudioCaptureProjectionIntent())
        } else if (!granted) {
            vm.update { it.copy(castPhoneInternalAudio = false) }
            scope.launch { snackbarHostState.showSnackbar("Audio capture permission is required for Party Mode") }
        }
    }

    fun launchPartyCastAfterLocalNet() {
        val hasPerm = ContextCompat.checkSelfPermission(
            context, Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (hasPerm) {
            projectionLauncher.launch(createAudioCaptureProjectionIntent())
        } else {
            vm.update { it.copy(pendingInternalAudioCast = true) }
            castAudioPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    fun launchPhoneMicService() {
        val snap = vm.uiState.value
        val targetAddr = snap.hostAddress.trim()
        val cleanPin = snap.pinCode.trim()
        if (cleanPin != snap.pinCode) {
            vm.update { it.copy(pinCode = cleanPin) }
        }
        HostPinStore.savePin(prefs, targetAddr, cleanPin)

        // Warn if targeting an encrypted discovered host with a blank PIN
        val targetNorm = HostPinStore.normalizeHost(targetAddr)
        val matchedHost = snap.discoveredHosts.firstOrNull {
            HostPinStore.normalizeHost(it.addr) == targetNorm
        }
        if (matchedHost?.encrypted == true && cleanPin.isEmpty()) {
            scope.launch {
                snackbarHostState.showSnackbar(
                    "${matchedHost.name} requires a PIN — enter it via Target PC → Enter IP / PIN if rejected."
                )
            }
        }

        val intent = Intent(context, AudioEngineService::class.java).apply {
            action = AudioEngineService.ACTION_START_PHONE_MIC
            putExtra("HOST_ADDR", targetAddr)
            putExtra("PIN", cleanPin)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }.onFailure { err ->
            vm.update { it.copy(sharePhoneMic = false) }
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
        if (granted) launchPhoneMicService()
        else {
            vm.update { it.copy(sharePhoneMic = false) }
            scope.launch { snackbarHostState.showSnackbar("Microphone permission is required to share phone mic") }
        }
    }

    val localNetworkPermLauncher = rememberLauncherForActivityResult(
        contract = ActivityResultContracts.RequestPermission()
    ) { granted ->
        hasLocalNetworkPerm = granted || MainActivity.hasLocalNetworkPermission(context)
        localNetworkPermDenied = !hasLocalNetworkPerm
        val queued = vm.uiState.value.pendingLocalNetworkAction
        vm.update { it.copy(pendingLocalNetworkAction = null) }
        if (hasLocalNetworkPerm) {
            AudioEngineService.nativeSetScannerPaused(false)
            when (queued) {
                is PendingLocalNetworkAction.Connect ->
                    launchConnectToHost(queued.addr, queued.isUsb, queued.pin)
                is PendingLocalNetworkAction.WakeWol ->
                    sendWolToHost(queued.host)
                PendingLocalNetworkAction.PhoneMic -> {
                    val hasMicPerm = ContextCompat.checkSelfPermission(
                        context, Manifest.permission.RECORD_AUDIO
                    ) == PackageManager.PERMISSION_GRANTED
                    if (hasMicPerm) launchPhoneMicService()
                    else micPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
                }
                PendingLocalNetworkAction.PartyCast ->
                    launchPartyCastAfterLocalNet()
                null -> Unit
            }
        } else {
            scope.launch {
                val deniedMsg = when (queued) {
                    is PendingLocalNetworkAction.WakeWol ->
                        "Local Network permission is required to send Wake-on-LAN packets."
                    PendingLocalNetworkAction.PhoneMic -> {
                        vm.update { it.copy(sharePhoneMic = false) }
                        "Local Network permission is required for Wi-Fi phone mic. USB (127.0.0.1) still works."
                    }
                    PendingLocalNetworkAction.PartyCast -> {
                        vm.update { it.copy(castPhoneInternalAudio = false) }
                        "Local Network permission is required for Party Mode."
                    }
                    else ->
                        "Local Network permission is needed for Wi-Fi streaming. USB (127.0.0.1) still works."
                }
                snackbarHostState.showSnackbar(deniedMsg)
            }
        }
    }

    fun connectToHost(addr: String, isUsb: Boolean? = null, pin: String) {
        val isLocalLoopback = MainActivity.isLoopbackAddress(addr) ||
            AudioEngineService.isLoopbackHost(addr)
        if (!isLocalLoopback &&
            Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(context)
        ) {
            hasLocalNetworkPerm = false
            vm.update { it.copy(pendingLocalNetworkAction = PendingLocalNetworkAction.Connect(addr, isUsb, pin)) }
            localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
            return
        }
        launchConnectToHost(addr, isUsb, pin)
    }

    fun startPhoneMicInService(): Boolean {
        val targetAddr = vm.uiState.value.hostAddress.trim()
        val isLocalLoopback = MainActivity.isLoopbackAddress(targetAddr) ||
            AudioEngineService.isLoopbackHost(targetAddr)
        if (!isLocalLoopback &&
            Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(context)
        ) {
            hasLocalNetworkPerm = false
            vm.update { it.copy(pendingLocalNetworkAction = PendingLocalNetworkAction.PhoneMic) }
            localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
            return false
        }
        val hasMicPerm = ContextCompat.checkSelfPermission(
            context, Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED
        if (!hasMicPerm) {
            micPermissionLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return false
        }
        launchPhoneMicService()
        return true
    }

    fun saveTargetHost(host: String, pin: String) {
        val cleanHost = host.trim()
        val cleanPin = pin.trim()
        if (cleanHost.isEmpty()) return
        vm.update { it.copy(hostAddress = cleanHost, pinCode = cleanPin) }
        prefs.edit().putString("last_host_addr", cleanHost).apply()
        HostPinStore.savePin(prefs, cleanHost, cleanPin)
        QuickConnectWidgetProvider.requestWidgetUpdate(context)
        val snapNow = vm.uiState.value
        if (snapNow.sharePhoneMic && !snapNow.castPhoneInternalAudio) {
            if (startPhoneMicInService()) {
                scope.launch {
                    snackbarHostState.showSnackbar("Target PC saved & Phone Mic retargeted to $cleanHost")
                }
            }
        } else {
            scope.launch {
                snackbarHostState.showSnackbar("Target PC saved: $cleanHost")
            }
        }
    }

    fun exportTraceCsvAction() {
        vm.update { it.copy(activeSheet = ActiveSheet.NONE) }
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
    }

    fun copyAndShareDiagnosticsAction() {
        vm.update { it.copy(activeSheet = ActiveSheet.NONE) }
        scope.launch {
            val diag = withContext(Dispatchers.IO) { buildAndroidDiagnosticsReport(context) }
            if (diag == null) {
                snackbarHostState.showSnackbar("Diagnostics unavailable")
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
                snackbarHostState.showSnackbar("Diagnostics copied & ready to share (${diag.length} chars)")
            }
        }
    }

    // Pause UsbHandoffMonitor polling whenever the UI is not visible (ON_STOP).
    DisposableEffect(lifecycleOwner, vm) {
        vm.setUiVisible(lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
        vm.refreshHeadsetConnected()
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> vm.setUiVisible(true)
                Lifecycle.Event.ON_RESUME -> vm.refreshHeadsetConnected()
                Lifecycle.Event.ON_STOP -> vm.setUiVisible(false)
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            vm.setUiVisible(false)
        }
    }

    // Service Broadcast Receiver
    DisposableEffect(context) {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                when (intent?.action) {
                    AudioEngineService.ACTION_PARTY_CAST_STATE -> {
                        val active = intent.getBooleanExtra(AudioEngineService.EXTRA_PARTY_CAST_ACTIVE, false)
                        vm.update { it.copy(castPhoneInternalAudio = active) }
                        intent.getStringExtra(AudioEngineService.EXTRA_PARTY_CAST_ERROR)?.takeIf { it.isNotBlank() }?.let { err ->
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                    AudioEngineService.ACTION_PHONE_MIC_STATE -> {
                        val active = intent.getBooleanExtra(AudioEngineService.EXTRA_PHONE_MIC_ACTIVE, false)
                        vm.update { it.copy(sharePhoneMic = active) }
                        intent.getStringExtra(AudioEngineService.EXTRA_PHONE_MIC_ERROR)?.takeIf { it.isNotBlank() }?.let { err ->
                            scope.launch { snackbarHostState.showSnackbar(err) }
                        }
                    }
                    AudioEngineService.ACTION_SLEEP_TIMER_STATE -> {
                        val mins = intent.getIntExtra(AudioEngineService.EXTRA_SLEEP_REMAINING_MINS, 0)
                        vm.update { it.copy(sleepRemainingMins = mins) }
                    }
                    AudioEngineService.ACTION_STREAM_STATE -> {
                        val active = intent.getBooleanExtra(AudioEngineService.EXTRA_STREAM_ACTIVE, false)
                        vm.update {
                            it.copy(
                                isConnected = active,
                                awaitingConnectResult = false,
                                lastHandledAuthFailures = 0L,
                                connectAttemptId = if (!active) it.connectAttemptId + 1 else it.connectAttemptId
                            )
                        }
                        if (!active) {
                            AudioEngineService.resetProtocolMismatchState()
                            if (!vm.uiState.value.castPhoneInternalAudio &&
                                !vm.uiState.value.sharePhoneMic &&
                                !AudioEngineService.isPartyCasting &&
                                !AudioEngineService.isPartyCastStarting &&
                                !AudioEngineService.isPhoneMicActive
                            ) {
                                vm.resetTelemetry()
                            } else {
                                vm.resetClientTelemetry()
                            }
                        }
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

    // Queue incoming QR/BROWSABLE deep links for explicit user confirmation
    var pendingDeepLinkHost by rememberSaveable { mutableStateOf("") }
    var pendingDeepLinkPin by rememberSaveable { mutableStateOf<String?>(null) }
    var pendingDeepLinkId by rememberSaveable { mutableStateOf(0L) }
    val pendingDeepLinkConfirm: MainActivity.Companion.PendingDeepLink? =
        pendingDeepLinkHost.takeIf { it.isNotEmpty() }?.let {
            MainActivity.Companion.PendingDeepLink(
                host = it,
                pin = pendingDeepLinkPin,
                id = pendingDeepLinkId
            )
        }
    val pendingDeepLink by MainActivity.pendingDeepLink.collectAsState()
    LaunchedEffect(pendingDeepLink) {
        val link = pendingDeepLink ?: return@LaunchedEffect
        MainActivity.clearPendingDeepLink(link)
        if (link.host.isNotEmpty()) {
            pendingDeepLinkHost = link.host
            pendingDeepLinkPin = link.pin
            pendingDeepLinkId = link.id
        }
    }

    // Safety timeout so awaitingConnectResult cannot remain stuck if a service broadcast is missed
    LaunchedEffect(state.awaitingConnectResult, state.connectAttemptId) {
        if (!state.awaitingConnectResult) return@LaunchedEffect
        delay(10_000)
        if (!AudioEngineService.isStreaming) {
            vm.update { it.copy(awaitingConnectResult = false) }
        }
    }

    // Reset auth failure & telemetry state on external disconnect
    LaunchedEffect(state.isConnected) {
        if (!state.isConnected) {
            AudioEngineService.resetProtocolMismatchState()
            val partyOrMicActive = vm.uiState.value.castPhoneInternalAudio ||
                vm.uiState.value.sharePhoneMic ||
                AudioEngineService.isPartyCasting ||
                AudioEngineService.isPartyCastStarting ||
                AudioEngineService.isPhoneMicActive
            if (!partyOrMicActive) {
                vm.resetTelemetry()
            } else {
                vm.resetClientTelemetry()
            }
            vm.update { cur ->
                val clearAuthSheet = cur.pendingAuthFailureAbort || cur.manualAuthError != null
                cur.copy(
                    lastHandledAuthFailures = 0L,
                    pendingAuthFailureAbort = if (clearAuthSheet) false else cur.pendingAuthFailureAbort,
                    manualAuthError = if (clearAuthSheet) null else cur.manualAuthError,
                    manualAuthInfo = if (clearAuthSheet) null else cur.manualAuthInfo,
                    manualPinTargetOnly = if (clearAuthSheet) false else cur.manualPinTargetOnly,
                    activeSheet = if (clearAuthSheet && cur.activeSheet == ActiveSheet.MANUAL_PIN) {
                        ActiveSheet.NONE
                    } else {
                        cur.activeSheet
                    }
                )
            }
        }
    }

    // Opt-in idle update check (runs at most once per launch and once per 24h)
    LaunchedEffect(Unit) {
        vm.maybeAutoCheckForUpdates()
    }

    // 2s Host Discovery & Service State Sync
    LaunchedEffect(Unit) {
        lifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                hasLocalNetworkPerm = MainActivity.hasLocalNetworkPermission(context)
                if (hasLocalNetworkPerm) localNetworkPermDenied = false
                val streamingNow = AudioEngineService.isStreaming
                if (streamingNow && !AudioEngineService.isClientConnecting && vm.uiState.value.awaitingConnectResult) {
                    vm.update { it.copy(awaitingConnectResult = false) }
                }
                val partyNow = AudioEngineService.isPartyCasting || AudioEngineService.isPartyCastStarting
                val micNow = AudioEngineService.isPhoneMicActive
                val sleepNow = AudioEngineService.sleepRemainingMinutes
                vm.update { cur ->
                    if (cur.isConnected == streamingNow &&
                        cur.castPhoneInternalAudio == partyNow &&
                        cur.sharePhoneMic == micNow &&
                        cur.sleepRemainingMins == sleepNow
                    ) {
                        cur
                    } else {
                        cur.copy(
                            isConnected = streamingNow,
                            castPhoneInternalAudio = partyNow,
                            sharePhoneMic = micNow,
                            sleepRemainingMins = sleepNow
                        )
                    }
                }
                if (!streamingNow && !partyNow && !micNow && vm.hasStaleTelemetry()) {
                    vm.resetTelemetry()
                }
                val csv = withContext(Dispatchers.IO) {
                    runCatching { AudioEngineService.nativeGetDiscoveredHosts() }.getOrDefault("")
                }
                val discovered = vm.parseDiscoveredCsv(csv)
                vm.updateDiscoveredHosts(discovered)
                if (discovered.isNotEmpty()) {
                    val savedWol = vm.uiState.value.savedWolHosts
                    val hostsNeedingMac = discovered.filter { host ->
                        if (host.isUsb || host.name.contains("Party", ignoreCase = true)) {
                            false
                        } else {
                            val cleanIp = AudioEngineService.extractHostAddress(host.addr)
                            val trimmedName = host.name.trim()
                            cleanIp.isNotBlank() &&
                                !AudioEngineService.isLoopbackHost(cleanIp) &&
                                savedWol.none { it.lastIp == cleanIp && it.name == trimmedName }
                        }
                    }
                    if (hostsNeedingMac.isNotEmpty()) {
                        val discoveredMacs = withContext(Dispatchers.IO) {
                            hostsNeedingMac.mapNotNull { host ->
                                val mac = AudioEngineService.getDiscoveredHostMac(host.addr)
                                if (mac.isNotEmpty()) Triple(host.name, host.addr, mac) else null
                            }
                        }
                        discoveredMacs.forEach { (name, addr, mac) ->
                            vm.autoCaptureDiscoveredWolMac(name, addr, mac)
                        }
                    }
                }
                val route = withContext(Dispatchers.IO) { detectActiveOutputRoute(context) }
                vm.setActiveOutputRoute(route)
                vm.refreshHeadsetConnected()
                delay(2000)
            }
        }
    }

    // Silent auth-rejection watchdog (encrypted host drops unverified packets)
    LaunchedEffect(state.isConnected, state.awaitingConnectResult, state.hostAddress, state.connectAttemptId) {
        if (!state.isConnected || state.awaitingConnectResult) return@LaunchedEffect
        val attempt = state.connectAttemptId
        delay(3500)
        val snap = vm.uiState.value
        if (!snap.isConnected || snap.activeSheet == ActiveSheet.MANUAL_PIN || snap.promptedSilentRejectAttempt == attempt) {
            return@LaunchedEffect
        }
        val targetNorm = HostPinStore.normalizeHost(snap.hostAddress)
        val matched = snap.discoveredHosts.firstOrNull {
            val norm = HostPinStore.normalizeHost(it.addr)
            norm.isNotEmpty() && norm == targetNorm
        }
        val targetEncrypted = matched?.encrypted == true
        val anyEncrypted = snap.discoveredHosts.any { it.encrypted }
        val shouldPrompt = targetEncrypted || snap.pinCode.isNotEmpty() || (matched == null && anyEncrypted)
        if (shouldPrompt && vm.telemetry.value.rxPackets == 0L) {
            vm.update {
                it.copy(
                    promptedSilentRejectAttempt = attempt,
                    pendingAuthFailureAbort = true,
                    manualPinTargetOnly = false,
                    manualAuthInfo = null,
                    manualAuthError = "Invalid Host PIN: Host rejected HMAC handshake. Re-scan QR or enter the Desktop PIN.",
                    activeSheet = ActiveSheet.MANUAL_PIN
                )
            }
        }
    }

    // 16 Hz Live Telemetry Poller (reuses a single LongArray to avoid 16.6 Hz JNI heap churn)
    LaunchedEffect(state.isConnected, state.castPhoneInternalAudio, state.sharePhoneMic) {
        val telemetryBuf = LongArray(AudioEngineService.TELEMETRY_ARRAY_LEN)
        lifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (vm.uiState.value.isConnected ||
                vm.uiState.value.castPhoneInternalAudio ||
                vm.uiState.value.sharePhoneMic
            ) {
                if (vm.uiState.value.isConnected && !AudioEngineService.isStreaming) {
                    vm.update {
                        it.copy(
                            isConnected = false,
                            connectAttemptId = it.connectAttemptId + 1
                        )
                    }
                }
                val pollAttempt = vm.uiState.value.connectAttemptId
                val filled = withContext(Dispatchers.IO) {
                    runCatching { AudioEngineService.nativeFillTelemetry(telemetryBuf) }.getOrDefault(false)
                }
                val snapNow = vm.uiState.value
                val anyActive = snapNow.isConnected ||
                    snapNow.castPhoneInternalAudio ||
                    snapNow.sharePhoneMic
                if (!filled || !anyActive || pollAttempt != snapNow.connectAttemptId || snapNow.awaitingConnectResult) {
                    delay(60)
                    continue
                }
                if (snapNow.isConnected) {
                    AudioEngineService.updateProtocolMismatchFromTelemetry(telemetryBuf)
                }
                vm.updateTelemetry(telemetryBuf)
                if (snapNow.sharePhoneMic) {
                    val packedMicCfg = withContext(Dispatchers.IO) {
                        runCatching { AudioEngineService.nativeGetPhoneMicProcessingConfig() }
                            .getOrDefault(0L)
                    }
                    vm.applyHostMicProcessingPacked(packedMicCfg)
                }
                val authErrs = telemetryBuf.getOrElse(5) { 0L }
                val afterSnap = vm.uiState.value
                if (afterSnap.isConnected && !afterSnap.awaitingConnectResult && authErrs > afterSnap.lastHandledAuthFailures) {
                    vm.update {
                        it.copy(
                            lastHandledAuthFailures = authErrs,
                            pendingAuthFailureAbort = true,
                            manualPinTargetOnly = false,
                            manualAuthInfo = null,
                            manualAuthError = "Invalid Host PIN ($authErrs rejected): Check the Desktop PIN or re-scan QR.",
                            activeSheet = ActiveSheet.MANUAL_PIN
                        )
                    }
                }
                delay(if (vm.uiState.value.isConnected) 60 else 250)
            }
        }
    }

    // Poll connected Party peers only while Party Cast is active (zero overhead in normal playback).
    LaunchedEffect(state.castPhoneInternalAudio) {
        if (!state.castPhoneInternalAudio) {
            vm.clearPartyPeers()
            return@LaunchedEffect
        }
        lifecycleOwner.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (vm.uiState.value.castPhoneInternalAudio) {
                withContext(Dispatchers.IO) {
                    vm.refreshPartyPeers()
                }
                delay(1000L)
            }
        }
    }

    LaunchedEffect(state.btEarbudsDetected) {
        val route = withContext(Dispatchers.IO) { detectActiveOutputRoute(context) }
        vm.setActiveOutputRoute(route)
        vm.refreshHeadsetConnected()
    }

    LaunchedEffect(state.activeAudioOutputRoute, state.perRouteProfilesEnabled) {
        val currentRoute = state.activeAudioOutputRoute
        val previousRouteName = vm.uiState.value.lastObservedRoute
        if (previousRouteName != currentRoute.name) {
            vm.update { it.copy(lastObservedRoute = currentRoute.name) }
        }
        if (previousRouteName != null && previousRouteName != currentRoute.name && state.perRouteProfilesEnabled) {
            vm.loadRouteAudioProfile(currentRoute)?.let { prof ->
                vm.update {
                    it.copy(
                        preampGainDb = prof.preampDb,
                        bassDb = prof.bassDb,
                        vocalDb = prof.midDb,
                        trebleDb = prof.trebleDb,
                        crossfeed = prof.crossfeed,
                        nightMode = prof.nightMode
                    )
                }
                // Preserve local/safety mute (e.g. headphone unplug) while still
                // persisting the route preamp and applying EQ/Crossfeed/Night Mode to native.
                syncAndSaveDsp(updatePreamp = false, persistRouteProfile = false)
            }
        }
    }

    var autoUsbPermPromptedTarget by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(
        state.isConnected,
        state.awaitingConnectResult,
        state.hostAddress,
        autoUsbHandoffEnabled,
        usbHandoffCandidate,
        hasLocalNetworkPerm
    ) {
        if (usbHandoffCandidate == null || hasLocalNetworkPerm) {
            autoUsbPermPromptedTarget = null
        }
        if (state.awaitingConnectResult) return@LaunchedEffect
        val eligible = UsbHandoffMonitor.shouldAutoTriggerHandoff(
            currentHostAddress = state.hostAddress,
            isConnected = state.isConnected,
            autoEnabled = autoUsbHandoffEnabled,
            candidate = usbHandoffCandidate
        )
        if (eligible != null) {
            val targetAddr = eligible.toHostAddress(
                UsbHandoffMonitor.extractPort(state.hostAddress)
            )
            if (!MainActivity.isLoopbackAddress(targetAddr) &&
                !AudioEngineService.isLoopbackHost(targetAddr) &&
                Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                !MainActivity.hasLocalNetworkPermission(context)
            ) {
                if (autoUsbPermPromptedTarget != targetAddr) {
                    autoUsbPermPromptedTarget = targetAddr
                    val cleanPin = state.pinCode.trim().ifEmpty {
                        HostPinStore.getPin(prefs, targetAddr).trim()
                    }
                    hasLocalNetworkPerm = false
                    vm.update {
                        it.copy(
                            pendingLocalNetworkAction = PendingLocalNetworkAction.Connect(
                                targetAddr,
                                true,
                                cleanPin
                            )
                        )
                    }
                    localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
                }
            } else if (vm.triggerUsbFastHandoff(context)) {
                snackbarHostState.showSnackbar("Switching to ${eligible.displayLabel}...")
            }
        }
    }

    val wireProtocolMismatchActive = state.isConnected && (state.wireProtocolMismatch || serviceLegacyV2Mismatch)
    LaunchedEffect(state.connectAttemptId, wireProtocolMismatchActive) {
        if (!wireProtocolMismatchActive && vm.uiState.value.protocolMismatchDismissed) {
            vm.update { it.copy(protocolMismatchDismissed = false) }
        }
    }

    val isLiveStage = state.isConnected || state.castPhoneInternalAudio || state.sharePhoneMic || state.showLiveStageOverride
    val resolvedHostName = remember(state.discoveredHosts, state.hostAddress) {
        val normTarget = HostPinStore.normalizeHost(state.hostAddress)
        state.discoveredHosts.firstOrNull { HostPinStore.normalizeHost(it.addr) == normTarget }?.name
            ?: AudioEngineService.extractHostAddress(state.hostAddress).ifBlank { "Studio Host" }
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
        val topAuraBaseState = animateColorAsState(
            targetValue = if (isLiveStage && state.selectedTab == 1) tokens.party else tokens.accent,
            animationSpec = tween(durationMillis = 360),
            label = "stageAuraColor"
        )
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(tokens.phoneBg)
                .drawBehind {
                    if (size.width <= 0f || size.height <= 0f) return@drawBehind
                    val topAuraBase = topAuraBaseState.value
                    drawRect(
                        brush = Brush.radialGradient(
                            colors = listOf(
                                topAuraBase.copy(alpha = 0.24f),
                                topAuraBase.copy(alpha = 0.08f),
                                Color.Transparent
                            ),
                            center = Offset(size.width * 0.5f, 20.dp.toPx()),
                            radius = (size.width * 0.98f).coerceAtLeast(1f)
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
                        discoveredHosts = state.discoveredHosts,
                        savedWolHosts = state.savedWolHosts,
                        lastHostAddress = state.hostAddress,
                        isBatteryUnrestricted = isBatteryUnrestricted,
                        hasLocalNetworkPerm = hasLocalNetworkPerm,
                        localNetworkPermDenied = localNetworkPermDenied,
                        awaitingConnectResult = state.awaitingConnectResult,
                        connectingHostAddr = state.hostAddress,
                        onCancelConnect = {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
                                }
                            )
                            vm.update {
                                it.copy(
                                    awaitingConnectResult = false,
                                    isConnected = false,
                                    connectAttemptId = it.connectAttemptId + 1
                                )
                            }
                            AudioEngineService.resetProtocolMismatchState()
                            val partyOrMicActive = vm.uiState.value.castPhoneInternalAudio ||
                                vm.uiState.value.sharePhoneMic ||
                                AudioEngineService.isPartyCasting ||
                                AudioEngineService.isPartyCastStarting ||
                                AudioEngineService.isPhoneMicActive
                            if (!partyOrMicActive) {
                                vm.resetTelemetry()
                            } else {
                                vm.resetClientTelemetry()
                            }
                        },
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
                                // Snapshot prior target before opening ManualPinSheet so Cancel restores it
                                val prev = vm.uiState.value
                                manualPinReturnHost = prev.hostAddress
                                manualPinReturnPin = prev.pinCode
                                // Unified encrypted host PIN entry via ManualPinSheet (neutral info prompt)
                                vm.update {
                                    it.copy(
                                        hostAddress = host.addr,
                                        pinCode = "",
                                        manualAuthError = null,
                                        manualAuthInfo = "Enter the pairing PIN for ${host.name} (${host.addr}).",
                                        pendingAuthFailureAbort = false,
                                        manualPinTargetOnly = false,
                                        activeSheet = ActiveSheet.MANUAL_PIN
                                    )
                                }
                            } else {
                                connectToHost(host.addr, host.isUsb, if (host.encrypted) savedPin.orEmpty() else "")
                            }
                        },
                        onConnectUsbDirect = {
                            val usbAddr = "127.0.0.1:65530"
                            connectToHost(usbAddr, true, HostPinStore.getPin(prefs, usbAddr))
                        },
                        onConnectLastHost = {
                            connectToHost(state.hostAddress, null, state.pinCode)
                        },
                        onWakeWolHost = { wolHost ->
                            if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                                !MainActivity.hasLocalNetworkPermission(context)
                            ) {
                                hasLocalNetworkPerm = false
                                vm.update { it.copy(pendingLocalNetworkAction = PendingLocalNetworkAction.WakeWol(wolHost)) }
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
                            vm.update { it.copy(selectedTab = 1, showLiveStageOverride = true) }
                        },
                        onScanQr = { launchQrScanner() },
                        onOpenManualPin = {
                            vm.update {
                                it.copy(
                                    manualAuthError = null,
                                    manualAuthInfo = null,
                                    pendingAuthFailureAbort = false,
                                    manualPinTargetOnly = false,
                                    activeSheet = ActiveSheet.MANUAL_PIN
                                )
                            }
                        },
                        onOpenProSettings = { vm.update { it.copy(activeSheet = ActiveSheet.PRO) } },
                        usbHandoffCandidate = usbHandoffCandidate,
                        onTriggerUsbFastHandoff = {
                            val candidate = usbHandoffCandidate
                            val targetAddr = candidate?.toHostAddress(
                                UsbHandoffMonitor.extractPort(state.hostAddress)
                            )
                            if (targetAddr != null &&
                                !MainActivity.isLoopbackAddress(targetAddr) &&
                                !AudioEngineService.isLoopbackHost(targetAddr) &&
                                Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                                !MainActivity.hasLocalNetworkPermission(context)
                            ) {
                                val cleanPin = state.pinCode.trim().ifEmpty {
                                    HostPinStore.getPin(prefs, targetAddr).trim()
                                }
                                hasLocalNetworkPerm = false
                                vm.update {
                                    it.copy(
                                        pendingLocalNetworkAction = PendingLocalNetworkAction.Connect(
                                            targetAddr,
                                            true,
                                            cleanPin
                                        )
                                    )
                                }
                                localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
                            } else {
                                val label = candidate?.displayLabel ?: "USB-C"
                                if (vm.triggerUsbFastHandoff(context)) {
                                    scope.launch {
                                        snackbarHostState.showSnackbar("Switching to $label...")
                                    }
                                }
                            }
                        }
                    )
                } else {
                    LiveStageScreen(
                        telemetryFlow = vm.telemetry,
                        vuStateFlow = vm.vuState,
                        partyPeersFlow = vm.partyPeers,
                        discoveredHosts = state.discoveredHosts,
                        hostLabel = resolvedHostName,
                        hostAddress = state.hostAddress,
                        isConnected = state.isConnected,
                        isLocallyMuted = isLocallyMuted,
                        isRemotePlaying = isRemotePlaying,
                        wireProtocolMismatch = wireProtocolMismatchActive && !state.protocolMismatchDismissed,
                        onDismissProtocolMismatch = { vm.update { it.copy(protocolMismatchDismissed = true) } },
                        latencyDebug = state.latencyDebug,
                        sleepRemainingMins = state.sleepRemainingMins,
                        activeSpace = state.selectedTab.coerceIn(0, 1),
                        channelRole = state.channelRole,
                        streamPreset = state.streamPreset,
                        qualityMode = state.qualityMode,
                        preampGainDb = state.preampGainDb,
                        gamingLock = state.gamingLock,
                        dolbyEffects = state.dolbyEffects,
                        activeOutputRoute = state.activeOutputRoute,
                        sharePhoneMic = state.sharePhoneMic,
                        isMicMuted = isMicMuted,
                        castPhoneInternalAudio = state.castPhoneInternalAudio,
                        partySilenceWarning = state.partySilenceWarning,
                        partyCapturePackages = state.partyCapturePackages,
                        partyCodecProfile = state.partyCodecProfile,
                        partyBitrateKbps = state.partyBitrateKbps,
                        forwardPartyToPc = state.forwardPartyToPc,
                        muteHostSpeakerInParty = state.muteHostSpeakerInParty,
                        onSelectSpace = { space -> vm.update { it.copy(selectedTab = space) } },
                        onSelectTargetPc = { addr, pin ->
                            val cleanPin = pin.trim().ifEmpty { HostPinStore.getPin(prefs, addr) }
                            vm.update { it.copy(hostAddress = addr, pinCode = cleanPin) }
                            prefs.edit().putString("last_host_addr", addr).apply()
                            QuickConnectWidgetProvider.requestWidgetUpdate(context)
                            val snapNow = vm.uiState.value
                            if (snapNow.sharePhoneMic && !snapNow.castPhoneInternalAudio) {
                                if (startPhoneMicInService()) {
                                    scope.launch {
                                        snackbarHostState.showSnackbar("Phone Mic retargeted to $addr")
                                    }
                                }
                            } else {
                                scope.launch {
                                    snackbarHostState.showSnackbar("Target PC set to $addr")
                                }
                            }
                        },
                        onSwitchToUsbDirect = {
                            val usbAddr = "127.0.0.1:65530"
                            connectToHost(usbAddr, true, HostPinStore.getPin(prefs, usbAddr))
                        },
                        onOpenManualPin = {
                            vm.update {
                                it.copy(
                                    manualAuthError = null,
                                    manualAuthInfo = null,
                                    pendingAuthFailureAbort = false,
                                    manualPinTargetOnly = false,
                                    activeSheet = ActiveSheet.MANUAL_PIN
                                )
                            }
                        },
                        onOpenTargetPin = {
                            vm.update {
                                it.copy(
                                    manualAuthError = null,
                                    manualAuthInfo = null,
                                    pendingAuthFailureAbort = false,
                                    manualPinTargetOnly = true,
                                    activeSheet = ActiveSheet.MANUAL_PIN
                                )
                            }
                        },
                        onExportSnapshotWav = {
                            scope.launch {
                                val res = withContext(Dispatchers.IO) { vm.exportSnapshotWav(context) }
                                val msg = when (res) {
                                    is SnapshotExportResult.Success -> "Saved 30s replay to ${res.path}"
                                    SnapshotExportResult.EmptyBuffer -> "No audio buffered yet — stream audio first to export a 30s WAV replay"
                                    is SnapshotExportResult.Error -> "WAV export failed: ${res.message}"
                                }
                                snackbarHostState.showSnackbar(msg)
                            }
                        },
                        onToggleHud = {
                            val next = !vm.uiState.value.latencyDebug
                            vm.update { it.copy(latencyDebug = next) }
                            prefs.edit().putBoolean("latency_debug", next).apply()
                        },
                        onCycleSleepTimer = {
                            val curMins = vm.uiState.value.sleepRemainingMins
                            val nextMins = when {
                                curMins <= 0 -> 15
                                curMins <= 15 -> 30
                                curMins <= 30 -> 60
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
                            val snap = vm.uiState.value
                            if (snap.isConnected) {
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
                                    }
                                )
                            }
                            if (snap.castPhoneInternalAudio) {
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_STOP_PARTY_CAST
                                    }
                                )
                            }
                            if (snap.sharePhoneMic) {
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_STOP_PHONE_MIC
                                    }
                                )
                            }
                            vm.update {
                                it.copy(
                                    isConnected = false,
                                    castPhoneInternalAudio = false,
                                    sharePhoneMic = false,
                                    showLiveStageOverride = false,
                                    awaitingConnectResult = false,
                                    pendingAuthFailureAbort = false,
                                    manualAuthError = null,
                                    manualAuthInfo = null,
                                    lastHandledAuthFailures = 0L,
                                    connectAttemptId = it.connectAttemptId + 1
                                )
                            }
                            AudioEngineService.resetProtocolMismatchState()
                            vm.resetTelemetry()
                        },
                        onToggleMute = {
                            sendServiceAction(
                                context,
                                Intent(context, AudioEngineService::class.java).apply {
                                    action = AudioEngineService.ACTION_TOGGLE_MUTE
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
                        onPrevTrack = {
                            if (vm.uiState.value.isConnected) {
                                AudioEngineService.nativeSendMediaCommand(12)
                            }
                        },
                        onPlayPause = { toggleRemotePlayPause() },
                        onNextTrack = {
                            if (vm.uiState.value.isConnected) {
                                AudioEngineService.nativeSendMediaCommand(11)
                            }
                        },
                        onPreampChanged = { v ->
                            vm.update { it.copy(preampGainDb = v) }
                            applyDspLive()
                        },
                        onPreampFinished = { syncAndSaveDsp(updatePreamp = true) },
                        onSelectStreamPreset = { preset -> selectStreamPreset(preset) },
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
                                val snap = vm.uiState.value
                                if (snap.hostAddress == "192.168.42.129:65530") {
                                    val firstPc = snap.discoveredHosts.firstOrNull { !it.name.contains("Party", ignoreCase = true) }
                                    if (firstPc != null) {
                                        val savedPin = HostPinStore.getPin(prefs, firstPc.addr)
                                        vm.update { it.copy(hostAddress = firstPc.addr, pinCode = savedPin) }
                                    }
                                }
                                startPhoneMicInService()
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
                            val snap = vm.uiState.value
                            if (snap.isConnected && snap.sharePhoneMic) {
                                val saved = djSavedPreamp ?: snap.preampGainDb.also { djSavedPreamp = it }
                                if (!AudioEngineService.isLocallyMutedState && !AudioEngineService.isFocusAttenuatedState) {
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
                                if (!AudioEngineService.isLocallyMutedState && !AudioEngineService.isFocusAttenuatedState) {
                                    AudioEngineService.nativeSetGainDb(vm.uiState.value.preampGainDb)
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
                                if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                                    !MainActivity.hasLocalNetworkPermission(context)
                                ) {
                                    hasLocalNetworkPerm = false
                                    vm.update { it.copy(pendingLocalNetworkAction = PendingLocalNetworkAction.PartyCast) }
                                    localNetworkPermLauncher.launch(MainActivity.PERMISSION_ACCESS_LOCAL_NETWORK)
                                } else {
                                    launchPartyCastAfterLocalNet()
                                }
                            } else {
                                vm.update { it.copy(castPhoneInternalAudio = false) }
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_STOP_PARTY_CAST
                                    }
                                )
                            }
                        },
                        onPartySilenceWarning = { warn -> vm.update { it.copy(partySilenceWarning = warn) } },
                        onOpenAppPicker = { showAppSourcePicker = true },
                        onShowPartyQr = { showPartyQrDialog = true },
                        onSelectPartyCodec = { profileIdx ->
                            vm.update { it.copy(partyCodecProfile = profileIdx) }
                            prefs.edit().putInt("party_codec_profile", profileIdx).apply()
                            AudioEngineService.nativeSetPartyCodecConfig(profileIdx, vm.uiState.value.partyBitrateKbps)
                        },
                        onSelectPartyBitrate = { kbps ->
                            vm.update { it.copy(partyBitrateKbps = kbps) }
                            prefs.edit().putInt("party_bitrate_kbps", kbps).apply()
                            AudioEngineService.nativeSetPartyCodecConfig(vm.uiState.value.partyCodecProfile, kbps)
                        },
                        onToggleForwardPartyPc = { enabled ->
                            vm.update { it.copy(forwardPartyToPc = enabled) }
                            prefs.edit().putBoolean("party_forward_pc", enabled).apply()
                            if (vm.uiState.value.castPhoneInternalAudio) {
                                scope.launch {
                                    snackbarHostState.showSnackbar("Restart Party Mode to apply PC forwarding change")
                                }
                            }
                        },
                        onUpdatePartyPeerTrim = { peerIp, gainDb, delayTrimMs ->
                            vm.updatePartyPeerTrim(peerIp, gainDb, delayTrimMs)
                        },
                        onToggleMuteLocalParty = { mute ->
                            vm.update { it.copy(muteHostSpeakerInParty = mute) }
                            prefs.edit().putBoolean("party_mute_local", mute).apply()
                            if (vm.uiState.value.castPhoneInternalAudio) {
                                sendServiceAction(
                                    context,
                                    Intent(context, AudioEngineService::class.java).apply {
                                        action = AudioEngineService.ACTION_SET_PARTY_LOCAL_SPEAKER_MUTE
                                        putExtra("MUTE_LOCAL", mute)
                                    }
                                )
                            }
                        },
                        onOpenSpatialSheet = { vm.update { it.copy(activeSheet = ActiveSheet.SPATIAL) } },
                        onOpenEqSheet = { vm.update { it.copy(activeSheet = ActiveSheet.EQ) } },
                        onOpenTelemetrySheet = { vm.update { it.copy(activeSheet = ActiveSheet.TELEMETRY) } },
                        onOpenProSheet = { vm.update { it.copy(activeSheet = ActiveSheet.PRO) } },
                        sidetoneEnabled = state.sidetoneEnabled,
                        sidetoneGainPct = state.sidetoneGainPct,
                        headsetConnected = state.headsetConnected,
                        onToggleSidetone = { vm.setSidetoneEnabled(it) },
                        onSidetoneGainChange = { vm.setSidetoneGainPct(it) },
                        micPickupMode = state.micPickupMode,
                        micGateThresholdDb = state.micGateThresholdDb,
                        micRnnoiseEnabled = state.micRnnoiseEnabled,
                        onSelectMicPickupMode = { vm.setMicPickupMode(it) },
                        onMicGateThresholdChange = { vm.setMicGateThresholdDb(it, persist = false) },
                        onMicGateThresholdCommit = { vm.setMicGateThresholdDb(it, persist = true) },
                        onToggleMicRnnoise = { vm.setMicRnnoiseEnabled(it) }
                    )
                }
            }
        }
    }

    // ==================== MODULAR BOTTOM SHEETS ====================

    when (state.activeSheet) {
        ActiveSheet.SPATIAL -> SpatialStageSheet(
            channelRole = state.channelRole,
            onSelectRole = { role ->
                vm.update { it.copy(channelRole = role) }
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
            onDismiss = { vm.update { it.copy(activeSheet = ActiveSheet.NONE) } }
        )

        ActiveSheet.EQ -> EqSheet(
            preampGainDb = state.preampGainDb,
            bassDb = state.bassDb,
            vocalDb = state.vocalDb,
            trebleDb = state.trebleDb,
            nightMode = state.nightMode,
            crossfeed = state.crossfeed,
            gamingLock = state.gamingLock,
            dolbyEffects = state.dolbyEffects,
            onPreampChanged = { v ->
                vm.update { it.copy(preampGainDb = v) }
                applyDspLive()
            },
            onPreampFinished = { syncAndSaveDsp(updatePreamp = true) },
            onBassChanged = { v ->
                vm.update { it.copy(bassDb = v) }
                applyDspLive()
            },
            onVocalChanged = { v ->
                vm.update { it.copy(vocalDb = v) }
                applyDspLive()
            },
            onTrebleChanged = { v ->
                vm.update { it.copy(trebleDb = v) }
                applyDspLive()
            },
            onBandFinished = { syncAndSaveDsp() },
            onApplyPreset = { p, b, v, tr ->
                vm.update { it.copy(preampGainDb = p, bassDb = b, vocalDb = v, trebleDb = tr) }
                syncAndSaveDsp(updatePreamp = true)
            },
            onResetAll = {
                vm.update { it.copy(preampGainDb = 0f, bassDb = 0f, vocalDb = 0f, trebleDb = 0f) }
                syncAndSaveDsp(updatePreamp = true)
            },
            onNightModeChanged = { v ->
                vm.update { it.copy(nightMode = v) }
                syncAndSaveDsp()
            },
            onCrossfeedChanged = { v ->
                vm.update { it.copy(crossfeed = v) }
                syncAndSaveDsp()
            },
            onGamingLockChanged = { v ->
                val demoteGamingPreset = !v && vm.uiState.value.streamPreset == 1
                val nextPreset = if (demoteGamingPreset) 0 else vm.uiState.value.streamPreset
                vm.update { it.copy(gamingLock = v, streamPreset = nextPreset) }
                if (demoteGamingPreset) {
                    prefs.edit().putInt("stream_preset", nextPreset).apply()
                    runCatching { AudioEngineService.nativeSetStreamPreset(nextPreset) }
                    AudioEngineService.nativeSendMediaCommand(40)
                    runCatching {
                        val snap = vm.uiState.value
                        AudioEngineService.nativeSetStartupPreferences(
                            nextPreset,
                            AudioEngineService.qualityModeToMediaCmd(snap.qualityMode),
                            AudioEngineService.bitrateKbpsToMediaCmd(snap.compressedBitrateKbps)
                        )
                    }
                }
                syncAndSaveDsp()
            },
            onDolbyEffectsChanged = { setDolbyEffects(it) },
            onDismiss = { vm.update { it.copy(activeSheet = ActiveSheet.NONE) } }
        )

        ActiveSheet.TELEMETRY -> TelemetrySheet(
            telemetryFlow = vm.telemetry,
            latencyHistoryFlow = vm.latencyHistory,
            btDelayOverrideMs = state.btDelayOverrideMs,
            isBtActive = state.btEarbudsDetected || state.activeOutputRoute == "Bluetooth",
            activeOutputRoute = state.activeOutputRoute,
            onBtOverrideChanged = { v -> applyBtOverrideLive(v) },
            onBtOverrideFinished = { commitBtOverride() },
            onBtAuto = { resetBtOverrideAuto() },
            onExportTraceCsv = { exportTraceCsvAction() },
            onCopyDiagnostics = { copyAndShareDiagnosticsAction() },
            onDismiss = { vm.update { it.copy(activeSheet = ActiveSheet.NONE) } }
        )

        ActiveSheet.PRO -> ProSettingsSheet(
            useMaterialYou = state.useMaterialYou,
            m3ColorSeed = state.m3ColorSeed,
            qualityMode = state.qualityMode,
            compressedBitrateKbps = state.compressedBitrateKbps,
            isConnected = state.isConnected,
            wireProtocolMismatch = wireProtocolMismatchActive,
            exclusiveAudioFocus = state.exclusiveAudioFocus,
            stopOnDisconnect = state.stopOnDisconnect,
            mediaStyleNotification = state.mediaStyleNotification,
            appVersion = remember(context) { appVersionLabel(context) },
            onToggleMaterialYou = { enabled -> vm.setMaterialYouEnabled(enabled) },
            onSelectM3ColorSeed = { seed -> vm.setM3ColorSeed(seed) },
            onSelectQualityMode = { mode, cmd -> selectHostQualityMode(mode, cmd) },
            onSelectBitrate = { kbps, idx ->
                if (!vm.uiState.value.isConnected) {
                    scope.launch { snackbarHostState.showSnackbar("Connect to a host to control host mode") }
                } else {
                    vm.update { it.copy(compressedBitrateKbps = kbps) }
                    prefs.edit().putInt("target_bitrate_kbps", kbps).apply()
                    AudioEngineService.nativeSendMediaCommand(30 + idx)
                    runCatching {
                        val snap = vm.uiState.value
                        AudioEngineService.nativeSetStartupPreferences(
                            snap.streamPreset,
                            AudioEngineService.qualityModeToMediaCmd(snap.qualityMode),
                            AudioEngineService.bitrateKbpsToMediaCmd(kbps)
                        )
                    }
                }
            },
            onToggleExclusiveAudioFocus = { enabled ->
                vm.setExclusiveAudioFocus(enabled)
                if (vm.uiState.value.isConnected) {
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
                if (vm.uiState.value.isConnected) {
                    sendServiceAction(
                        context,
                        Intent(context, AudioEngineService::class.java).apply {
                            action = AudioEngineService.ACTION_APPLY_SAFEGUARDS
                        }
                    )
                }
            },
            onExportTraceCsv = { exportTraceCsvAction() },
            onCopyDiagnostics = { copyAndShareDiagnosticsAction() },
            onDismiss = { vm.update { it.copy(activeSheet = ActiveSheet.NONE) } },
            autoUsbHandoffEnabled = autoUsbHandoffEnabled,
            onToggleAutoUsbHandoff = { vm.setAutoUsbHandoffEnabled(it) },
            perRouteProfilesEnabled = state.perRouteProfilesEnabled,
            onTogglePerRouteProfiles = { vm.setPerRouteProfilesEnabled(it) },
            autoCheckUpdates = state.autoCheckUpdates,
            updateUiState = state.updateUiState,
            onAutoCheckUpdatesChange = { vm.setAutoCheckUpdates(it) },
            onCheckForUpdatesNow = { vm.checkForUpdatesNow() },
            onDownloadUpdate = { vm.downloadPendingUpdate() }
        )

        ActiveSheet.MANUAL_PIN -> ManualPinSheet(
            hostAddress = state.hostAddress,
            pinCode = state.pinCode,
            authErrorMessage = state.manualAuthError,
            authInfoMessage = state.manualAuthInfo,
            targetOnlyMode = state.manualPinTargetOnly,
            onSaveTarget = { host, pin ->
                manualPinReturnHost = null
                manualPinReturnPin = null
                vm.update {
                    it.copy(
                        activeSheet = ActiveSheet.NONE,
                        manualAuthError = null,
                        manualAuthInfo = null,
                        manualPinTargetOnly = false
                    )
                }
                saveTargetHost(host, pin)
            },
            onHostAddressChange = { nextAddr ->
                val savedPin = HostPinStore.getSavedPinForHost(prefs, nextAddr).orEmpty()
                vm.update { current ->
                    val hostChanged = HostPinStore.normalizeHost(current.hostAddress) !=
                        HostPinStore.normalizeHost(nextAddr)
                    val nextPin = when {
                        hostChanged -> savedPin
                        !current.manualPinUserEdited -> savedPin
                        else -> current.pinCode
                    }
                    current.copy(
                        hostAddress = nextAddr,
                        pinCode = nextPin,
                        manualPinUserEdited = if (hostChanged) false else current.manualPinUserEdited,
                        manualAuthError = null,
                        manualAuthInfo = null
                    )
                }
            },
            onPinCodeChange = { nextPin ->
                vm.update {
                    it.copy(
                        pinCode = nextPin,
                        manualPinUserEdited = true,
                        manualAuthError = null,
                        manualAuthInfo = null
                    )
                }
            },
            onConnect = { host, pin ->
                manualPinReturnHost = null
                manualPinReturnPin = null
                vm.update {
                    it.copy(
                        activeSheet = ActiveSheet.NONE,
                        manualAuthError = null,
                        manualAuthInfo = null,
                        pendingAuthFailureAbort = false,
                        manualPinTargetOnly = false
                    )
                }
                val cleanHost = host.trim()
                val derivedIsUsb = if (AudioEngineService.isLoopbackHost(cleanHost)) true else null
                connectToHost(cleanHost, derivedIsUsb, pin)
            },
            onScanQr = {
                val restoreHost = manualPinReturnHost
                val restorePin = manualPinReturnPin
                manualPinReturnHost = null
                manualPinReturnPin = null
                vm.update {
                    it.copy(
                        hostAddress = restoreHost ?: it.hostAddress,
                        pinCode = restorePin ?: it.pinCode,
                        activeSheet = ActiveSheet.NONE,
                        manualAuthError = null,
                        manualAuthInfo = null,
                        manualPinTargetOnly = false
                    )
                }
                launchQrScanner()
            },
            onDismiss = {
                val cur = vm.uiState.value
                val hadAuthFailure = cur.pendingAuthFailureAbort || cur.manualAuthError != null
                val stopFailingStream = hadAuthFailure && cur.isConnected
                val restoreHost = if (!stopFailingStream) manualPinReturnHost else null
                val restorePin = if (!stopFailingStream) manualPinReturnPin else null
                manualPinReturnHost = null
                manualPinReturnPin = null
                vm.update {
                    it.copy(
                        hostAddress = restoreHost ?: it.hostAddress,
                        pinCode = restorePin ?: it.pinCode,
                        pendingAuthFailureAbort = false,
                        activeSheet = ActiveSheet.NONE,
                        manualAuthError = null,
                        manualAuthInfo = null,
                        manualPinTargetOnly = false,
                        awaitingConnectResult = if (stopFailingStream) false else it.awaitingConnectResult,
                        lastHandledAuthFailures = if (stopFailingStream) 0L else it.lastHandledAuthFailures,
                        isConnected = if (stopFailingStream) false else it.isConnected,
                        connectAttemptId = if (stopFailingStream) it.connectAttemptId + 1 else it.connectAttemptId
                    )
                }
                // Stop failing auth stream on dismiss so watchdog/poller does not re-open in a loop
                if (stopFailingStream) {
                    AudioEngineService.resetProtocolMismatchState()
                    val partyOrMicActive = vm.uiState.value.castPhoneInternalAudio ||
                        vm.uiState.value.sharePhoneMic ||
                        AudioEngineService.isPartyCasting ||
                        AudioEngineService.isPartyCastStarting ||
                        AudioEngineService.isPhoneMicActive
                    if (!partyOrMicActive) {
                        vm.resetTelemetry()
                    } else {
                        vm.resetClientTelemetry()
                    }
                    sendServiceAction(
                        context,
                        Intent(context, AudioEngineService::class.java).apply {
                            action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
                        }
                    )
                }
            }
        )

        ActiveSheet.NONE -> Unit
    }

    // ==================== DIALOGS ====================

    if (showAppSourcePicker) {
        AppAudioSourcePickerDialog(
            selectedPackages = state.partyCapturePackages,
            onConfirm = { updated ->
                vm.update { it.copy(partyCapturePackages = updated) }
                prefs.edit().apply {
                    if (updated.isEmpty()) remove("party_capture_packages")
                    else putStringSet("party_capture_packages", updated)
                }.apply()
                showAppSourcePicker = false
                if (vm.uiState.value.castPhoneInternalAudio) {
                    scope.launch {
                        snackbarHostState.showSnackbar("Restart Party Mode to apply updated app selection")
                    }
                }
            },
            onDismiss = { showAppSourcePicker = false }
        )
    }

    pendingDeepLinkConfirm?.let { link ->
        val clearPendingDeepLinkConfirm = {
            pendingDeepLinkHost = ""
            pendingDeepLinkPin = null
            pendingDeepLinkId = 0L
        }
        AlertDialog(
            onDismissRequest = clearPendingDeepLinkConfirm,
            containerColor = tokens.surface1,
            titleContentColor = tokens.textPrimary,
            textContentColor = tokens.textSecondary,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Connect to PC?") },
            text = {
                Text(
                    text = if (link.pin != null) {
                        "Connect to ${link.host}? This link includes a pairing PIN that will be saved for this host."
                    } else {
                        "Connect to ${link.host}? Any existing saved PIN for this host will be kept."
                    },
                    style = MaterialTheme.typography.bodyMedium,
                    color = tokens.textSecondary
                )
            },
            confirmButton = {
                FlagshipPrimaryButton(
                    onClick = {
                        clearPendingDeepLinkConfirm()
                        val effectivePin = link.pin?.trim()?.takeIf { it.isNotEmpty() }
                            ?: HostPinStore.getPin(prefs, link.host)
                        connectToHost(link.host, null, effectivePin)
                    }
                ) {
                    Text("Connect", fontWeight = FontWeight.Bold)
                }
            },
            dismissButton = {
                FlagshipSecondaryButton(
                    onClick = clearPendingDeepLinkConfirm
                ) {
                    Text("Cancel", fontWeight = FontWeight.SemiBold)
                }
            }
        )
    }

    if (showQrScanner) {
        QrScannerDialog(
            onDismiss = { showQrScanner = false },
            onScanned = { host, pin ->
                showQrScanner = false
                val cleanHost = host.trim()
                val effectivePin = pin?.trim()?.takeIf { it.isNotEmpty() } ?: HostPinStore.getPin(prefs, cleanHost)
                connectToHost(cleanHost, null, effectivePin)
            },
            onEnterManually = {
                showQrScanner = false
                vm.update {
                    it.copy(
                        manualAuthError = null,
                        manualAuthInfo = null,
                        pendingAuthFailureAbort = false,
                        manualPinTargetOnly = false,
                        activeSheet = ActiveSheet.MANUAL_PIN
                    )
                }
            }
        )
    }

    if (showPartyQrDialog) {
        LivePartyQrDialog(
            telemetryFlow = vm.telemetry,
            pinCode = if (state.castPhoneInternalAudio) AudioEngineService.activePartyPin else state.pinCode,
            isPartyActive = state.castPhoneInternalAudio,
            onDismiss = { showPartyQrDialog = false },
            onCopied = { scope.launch { snackbarHostState.showSnackbar("Party link copied") } }
        )
    }

    if (showRouteProfileDialog) {
        val outputRoute = state.activeAudioOutputRoute
        val savedProf = remember(
            outputRoute,
            state.perRouteProfilesEnabled,
            state.preampGainDb,
            state.bassDb,
            state.vocalDb,
            state.trebleDb,
            state.crossfeed,
            state.nightMode
        ) {
            vm.loadRouteAudioProfile(outputRoute)
        }
        val isBtRoute = outputRoute == AudioOutputRoute.BLUETOOTH || state.btEarbudsDetected
        AlertDialog(
            onDismissRequest = { showRouteProfileDialog = false },
            containerColor = tokens.surface1,
            titleContentColor = tokens.textPrimary,
            textContentColor = tokens.textSecondary,
            shape = RoundedCornerShape(24.dp),
            title = { Text("Output Route · ${outputRoute.displayLabel}") },
            text = {
                Column(
                    modifier = Modifier.verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text(
                        text = if (savedProf != null) {
                            val fxTags = buildList {
                                if (savedProf.crossfeed) add("Crossfeed")
                                if (savedProf.nightMode) add("Night")
                            }
                            val fxSuffix = if (fxTags.isNotEmpty()) " · ${fxTags.joinToString(" + ")}" else ""
                            "Saved DSP: Pre %+.1f · Bass %+.1f · Mid %+.1f · Treble %+.1f dB%s".format(
                                savedProf.preampDb,
                                savedProf.bassDb,
                                savedProf.midDb,
                                savedProf.trebleDb,
                                fxSuffix
                            )
                        } else {
                            "No custom DSP profile saved for ${outputRoute.displayLabel} yet."
                        },
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontSize = 12.sp,
                            fontFamily = FontFamily.Monospace,
                            fontFeatureSettings = "tnum"
                        ),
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

                    // Direct BT Lip-Sync calibration inside BT route dialog
                    if (isBtRoute) {
                        HorizontalDivider(color = tokens.borderHair)
                        val isAuto = state.btDelayOverrideMs == AudioEngineService.BT_DELAY_OVERRIDE_AUTO_MS
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Text(
                                text = "BT Lip-Sync Delay",
                                fontSize = 13.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = tokens.textPrimary
                            )
                            Text(
                                text = if (isAuto) "Auto" else "+${state.btDelayOverrideMs} ms",
                                style = MaterialTheme.typography.labelMedium.copy(
                                    fontFamily = FontFamily.Monospace,
                                    fontWeight = FontWeight.Bold,
                                    fontFeatureSettings = "tnum"
                                ),
                                color = tokens.accent
                            )
                        }
                        val btMaxMs = AudioEngineService.BT_DELAY_OVERRIDE_MAX_MS
                        StudioSlider(
                            value = state.btDelayOverrideMs.toFloat().coerceIn(0f, btMaxMs.toFloat()),
                            onValueChange = { v -> applyBtOverrideLive(v.roundToInt()) },
                            onValueChangeFinished = { commitBtOverride() },
                            valueRange = 0f..btMaxMs.toFloat(),
                            defaultValue = 0f
                        )
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp)
                        ) {
                            Surface(
                                shape = RoundedCornerShape(10.dp),
                                color = tokens.surface2,
                                border = BorderStroke(1.dp, tokens.borderHair),
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 44.dp)
                                    .clickable {
                                        val next = (state.btDelayOverrideMs - 10).coerceAtLeast(0)
                                        applyBtOverrideLive(next)
                                        commitBtOverride()
                                    }
                            ) {
                                Box(contentAlignment = Alignment.Center) {
                                    Text("-10 ms", fontSize = 11.sp, fontWeight = FontWeight.Bold, color = tokens.textPrimary)
                                }
                            }
                            Surface(
                                shape = RoundedCornerShape(10.dp),
                                color = if (isAuto) tokens.accentSoft else tokens.surface2,
                                border = BorderStroke(1.dp, if (isAuto) tokens.accent else tokens.borderHair),
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 44.dp)
                                    .clickable { resetBtOverrideAuto() }
                            ) {
                                Box(contentAlignment = Alignment.Center) {
                                    Text(
                                        "Auto",
                                        fontSize = 11.sp,
                                        fontWeight = FontWeight.Bold,
                                        color = if (isAuto) tokens.accent else tokens.textPrimary
                                    )
                                }
                            }
                            Surface(
                                shape = RoundedCornerShape(10.dp),
                                color = tokens.surface2,
                                border = BorderStroke(1.dp, tokens.borderHair),
                                modifier = Modifier
                                    .weight(1f)
                                    .heightIn(min = 44.dp)
                                    .clickable {
                                        val next = (state.btDelayOverrideMs + 10).coerceAtMost(btMaxMs)
                                        applyBtOverrideLive(next)
                                        commitBtOverride()
                                    }
                            ) {
                                Box(contentAlignment = Alignment.Center) {
                                    Text("+10 ms", fontSize = 11.sp, fontWeight = FontWeight.Bold, color = tokens.textPrimary)
                                }
                            }
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    vm.saveCurrentDspToActiveRoute()
                    showRouteProfileDialog = false
                    scope.launch { snackbarHostState.showSnackbar("Saved DSP profile for ${outputRoute.displayLabel}") }
                }) { Text("Save Current EQ") }
            },
            dismissButton = {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    TextButton(onClick = {
                        vm.resetRouteAudioProfile(outputRoute)
                        vm.update {
                            it.copy(
                                preampGainDb = 0f,
                                bassDb = 0f,
                                vocalDb = 0f,
                                trebleDb = 0f,
                                crossfeed = false,
                                nightMode = false
                            )
                        }
                        syncAndSaveDsp(updatePreamp = true, persistRouteProfile = false)
                        showRouteProfileDialog = false
                        scope.launch { snackbarHostState.showSnackbar("Reset ${outputRoute.displayLabel} profile to Flat Studio") }
                    }) { Text("Reset Route") }
                    TextButton(onClick = { showRouteProfileDialog = false }) { Text("Close") }
                }
            }
        )
    }
}

@Composable
private fun LivePartyQrDialog(
    telemetryFlow: StateFlow<TelemetrySnapshot>,
    pinCode: String,
    isPartyActive: Boolean,
    onDismiss: () -> Unit,
    onCopied: () -> Unit
) {
    val partyPort by remember(telemetryFlow) {
        telemetryFlow
            .map { t ->
                ((t.partyPacked shr 16) and 0xFFFFL).let {
                    if (it > 0L) it.toInt() else 65530
                }
            }
            .distinctUntilChanged()
    }.collectAsState(initial = 65530)
    PartyQrDialog(
        partyPort = partyPort,
        pinCode = pinCode,
        isPartyActive = isPartyActive,
        onDismiss = onDismiss,
        onCopied = onCopied
    )
}

internal fun resolveWolTargetAddress(currentHostAddr: String, wolIp: String): String {
    val cleanWol = wolIp.trim()
    val cleanCur = currentHostAddr.trim()
    if (cleanWol.isEmpty()) return cleanCur
    val curHost = if (cleanCur.startsWith("[")) {
        cleanCur.substringAfter("[").substringBefore("]")
    } else if (cleanCur.count { it == ':' } == 1) {
        cleanCur.substringBeforeLast(":")
    } else {
        cleanCur
    }
    val curPort = if (cleanCur.startsWith("[") && cleanCur.contains("]:")) {
        cleanCur.substringAfterLast("]:").takeIf { it.isNotEmpty() && it.all(Char::isDigit) }
    } else if (!cleanCur.startsWith("[") && cleanCur.count { it == ':' } == 1) {
        cleanCur.substringAfterLast(":").takeIf { it.isNotEmpty() && it.all(Char::isDigit) }
    } else {
        null
    }
    return if (curHost == cleanWol && curPort != null) {
        cleanCur
    } else {
        cleanWol
    }
}

