package com.audioshare.ultra.service

import android.app.*
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.session.MediaSession
import android.net.ConnectivityManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PerformanceHintManager
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import androidx.annotation.RequiresApi
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.ui.AudioOutputRoute
import com.audioshare.ultra.ui.HostPinStore
import com.audioshare.ultra.widget.QuickConnectWidgetProvider
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

class AudioEngineService : Service(), AudioManager.OnAudioFocusChangeListener {

    companion object {
        init {
            System.loadLibrary("audioshare_jni")
        }

        private val sessionStateLock = Any()
        private val _sessionStateFlow = MutableStateFlow(ServiceSessionState())
        val sessionStateFlow: StateFlow<ServiceSessionState> = _sessionStateFlow.asStateFlow()

        private val _isLocallyMutedFlow = MutableStateFlow(false)
        val isLocallyMutedFlow: StateFlow<Boolean> = _isLocallyMutedFlow.asStateFlow()

        private val _isMicMutedFlow = MutableStateFlow(false)
        val isMicMutedFlow: StateFlow<Boolean> = _isMicMutedFlow.asStateFlow()

        private val _isRemotePlayingFlow = MutableStateFlow(true)
        val isRemotePlayingFlow: StateFlow<Boolean> = _isRemotePlayingFlow.asStateFlow()

        private val _hasLegacyV2MismatchFlow = MutableStateFlow(false)
        val hasLegacyV2MismatchFlow: StateFlow<Boolean> = _hasLegacyV2MismatchFlow.asStateFlow()

        private fun updateSessionState(transform: (ServiceSessionState) -> ServiceSessionState) {
            synchronized(sessionStateLock) {
                val updated = transform(_sessionStateFlow.value)
                _sessionStateFlow.value = updated
                _isLocallyMutedFlow.value = updated.isLocallyMuted
                _isMicMutedFlow.value = updated.isMicMuted
                _isRemotePlayingFlow.value = updated.isRemotePlaying
                _hasLegacyV2MismatchFlow.value = updated.hasLegacyV2Mismatch
            }
        }

        var isStreaming: Boolean
            get() = _sessionStateFlow.value.isStreaming
            private set(value) {
                if (_sessionStateFlow.value.isStreaming != value) {
                    updateSessionState { it.copy(isStreaming = value) }
                }
            }

        var isClientConnecting: Boolean
            get() = _sessionStateFlow.value.isClientConnecting
            internal set(value) {
                if (_sessionStateFlow.value.isClientConnecting != value) {
                    updateSessionState { it.copy(isClientConnecting = value) }
                }
            }

        // Party Mode (internal-audio cast) is owned by this service, not the
        // Compose UI: the MediaProjection consent token is one-shot and must
        // be redeemed only after startForeground(...MEDIA_PROJECTION).
        const val ACTION_START_PARTY_CAST = "ACTION_START_PARTY_CAST"
        const val ACTION_STOP_PARTY_CAST = "ACTION_STOP_PARTY_CAST"
        const val ACTION_PARTY_CAST_STATE = "ACTION_PARTY_CAST_STATE"
        const val ACTION_STOP_CLIENT_ONLY = "ACTION_STOP_CLIENT_ONLY"
        const val EXTRA_PARTY_CAST_ACTIVE = "PARTY_CAST_ACTIVE"
        const val EXTRA_PARTY_CAST_ERROR = "PARTY_CAST_ERROR"
        const val EXTRA_TARGET_UIDS = "TARGET_UIDS"
        const val ACTION_START_PHONE_MIC = "ACTION_START_PHONE_MIC"
        const val ACTION_STOP_PHONE_MIC = "ACTION_STOP_PHONE_MIC"
        const val ACTION_TOGGLE_MIC_MUTE = "ACTION_TOGGLE_MIC_MUTE"
        const val ACTION_SET_MIC_MUTE = "ACTION_SET_MIC_MUTE"
        const val ACTION_SET_SIDETONE_CONFIG = "ACTION_SET_SIDETONE_CONFIG"
        const val EXTRA_SIDETONE_ENABLED = "SIDETONE_ENABLED"
        const val EXTRA_SIDETONE_GAIN_PCT = "SIDETONE_GAIN_PCT"
        const val ACTION_APPLY_SAFEGUARDS = "ACTION_APPLY_SAFEGUARDS"
        const val ACTION_PHONE_MIC_STATE = "ACTION_PHONE_MIC_STATE"
        const val EXTRA_PHONE_MIC_ACTIVE = "PHONE_MIC_ACTIVE"
        const val ACTION_SET_BT_OFFSET = "ACTION_SET_BT_OFFSET"
        const val ACTION_CLEAR_LOCAL_MUTE = "ACTION_CLEAR_LOCAL_MUTE"
        // Service-owned sleep timer: the countdown lives here so screen-off and
        // Activity recreation can no longer kill it.
        const val ACTION_SET_SLEEP_TIMER = "ACTION_SET_SLEEP_TIMER"
        const val ACTION_SLEEP_TIMER_STATE = "ACTION_SLEEP_TIMER_STATE"
        const val EXTRA_SLEEP_REMAINING_MINS = "SLEEP_REMAINING_MINS"
        // Stream connect result is broadcast so the UI can show a real error
        // Snackbar instead of optimistically claiming a successful connection.
        const val ACTION_STREAM_STATE = "ACTION_STREAM_STATE"
        const val EXTRA_STREAM_ACTIVE = "STREAM_ACTIVE"
        const val EXTRA_STREAM_ERROR = "STREAM_ERROR"
        const val EXTRA_PRESERVE_STARTUP_PREFS = "PRESERVE_STARTUP_PREFS"
        // Party Host actions are handled by the service so they work from the
        // foreground notification even when the Compose UI is not running.
        const val ACTION_TOGGLE_PARTY_MUTE = "ACTION_TOGGLE_PARTY_MUTE"
        const val ACTION_SET_PARTY_LOCAL_SPEAKER_MUTE = "ACTION_SET_PARTY_LOCAL_SPEAKER_MUTE"
        const val ACTION_DEEP_LINK_HOST = "ACTION_DEEP_LINK_HOST"
        const val ACTION_REMOTE_PLAY_PAUSE = "ACTION_REMOTE_PLAY_PAUSE"
        const val ACTION_MEDIA_PREV = "ACTION_MEDIA_PREV"
        const val ACTION_MEDIA_PLAY_PAUSE = "ACTION_MEDIA_PLAY_PAUSE"
        const val ACTION_MEDIA_NEXT = "ACTION_MEDIA_NEXT"
        const val EXTRA_PHONE_MIC_ERROR = "PHONE_MIC_ERROR"
        const val ACTION_SET_DOLBY = "ACTION_SET_DOLBY"
        const val ACTION_TOGGLE_MUTE = "ACTION_TOGGLE_MUTE"

        // Single source of truth for BT Lip-Sync calibration override bounds
        // shared across TelemetrySheet, MainScreen, and reportBluetoothRoute().
        const val BT_DELAY_OVERRIDE_AUTO_MS = 0
        const val BT_DELAY_OVERRIDE_MIN_MS = 5
        const val BT_DELAY_OVERRIDE_MAX_MS = 450

        // Power-aware polling cadence constants (normal vs. sustained idle-DTX).
        const val ADPF_REPORT_INTERVAL_MS = 1_000L
        const val ADPF_REPORT_IDLE_DTX_MS = 5_000L
        const val METADATA_POLL_INTERVAL_MS = 2_000L
        const val METADATA_POLL_IDLE_DTX_MS = 10_000L
        const val SILENCE_WATCHDOG_INTERVAL_MS = 15_000L
        const val SILENCE_WATCHDOG_IDLE_WAKE_MS = 2_000L

        fun sanitizeBtDelayOverrideMs(rawMs: Int): Int {
            if (rawMs <= BT_DELAY_OVERRIDE_AUTO_MS) return BT_DELAY_OVERRIDE_AUTO_MS
            return rawMs.coerceIn(BT_DELAY_OVERRIDE_MIN_MS, BT_DELAY_OVERRIDE_MAX_MS)
        }

        fun isLoopbackHost(addr: String): Boolean {
            val trimmed = addr.trim().lowercase()
            return trimmed == "127.0.0.1" ||
                trimmed.startsWith("127.0.0.1:") ||
                trimmed == "[::1]" ||
                trimmed.startsWith("[::1]:") ||
                trimmed == "::1" ||
                trimmed == "localhost" ||
                trimmed.startsWith("localhost:")
        }

        /**
         * Extracts the bare host/IP from `host:port`, `[ipv6]:port`, `[ipv6]`,
         * or an unbracketed IPv6 literal (e.g. `::1`, `fe80::1%rndis0`).
         */
        fun extractHostAddress(raw: String): String {
            val trimmed = raw.trim()
            if (trimmed.isEmpty()) return ""
            if (trimmed.startsWith("[")) {
                val closeIdx = trimmed.indexOf(']')
                return if (closeIdx >= 1) trimmed.substring(1, closeIdx) else trimmed.removePrefix("[")
            }
            val firstColon = trimmed.indexOf(':')
            if (firstColon == -1) return trimmed
            val lastColon = trimmed.lastIndexOf(':')
            return if (firstColon == lastColon) trimmed.substring(0, firstColon) else trimmed
        }

        var isPartyCasting: Boolean
            get() = _sessionStateFlow.value.isPartyCasting
            internal set(value) {
                if (_sessionStateFlow.value.isPartyCasting != value) {
                    updateSessionState { it.copy(isPartyCasting = value) }
                }
            }

        var isPartyCastStarting: Boolean
            get() = _sessionStateFlow.value.isPartyCastStarting
            internal set(value) {
                if (_sessionStateFlow.value.isPartyCastStarting != value) {
                    updateSessionState { it.copy(isPartyCastStarting = value) }
                }
            }

        @Volatile
        var activePartyPin: String = ""
            internal set

        var isPhoneMicActive: Boolean
            get() = _sessionStateFlow.value.isPhoneMicActive
            internal set(value) {
                if (_sessionStateFlow.value.isPhoneMicActive != value) {
                    updateSessionState { it.copy(isPhoneMicActive = value) }
                }
            }

        var sleepRemainingMinutes: Int
            get() = _sessionStateFlow.value.sleepRemainingMinutes
            internal set(value) {
                if (_sessionStateFlow.value.sleepRemainingMinutes != value) {
                    updateSessionState { it.copy(sleepRemainingMinutes = value) }
                }
            }

        var isLocallyMutedState: Boolean
            get() = _sessionStateFlow.value.isLocallyMuted
            private set(value) {
                if (_sessionStateFlow.value.isLocallyMuted != value) {
                    updateSessionState { it.copy(isLocallyMuted = value) }
                }
            }

        @Volatile
        var isFocusAttenuatedState: Boolean = false
            private set

        private val MEDIA_ROUTE_AUDIO_ATTRIBUTES: AudioAttributes by lazy {
            AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build()
        }

        fun getMediaOutputDevices(am: AudioManager): List<AudioDeviceInfo> {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                val routed = runCatching {
                    am.getAudioDevicesForAttributes(MEDIA_ROUTE_AUDIO_ATTRIBUTES)
                }.getOrNull()
                if (!routed.isNullOrEmpty()) return routed
            }
            return runCatching { am.getDevices(AudioManager.GET_DEVICES_OUTPUTS).toList() }
                .getOrDefault(emptyList())
        }

        fun classifyOutputRoute(
            deviceTypes: List<Int>,
            apiLevel: Int,
            scoActiveLegacy: Boolean
        ): AudioOutputRoute {
            if (apiLevel < Build.VERSION_CODES.TIRAMISU && scoActiveLegacy) {
                return AudioOutputRoute.BLUETOOTH
            }
            if (deviceTypes.isEmpty()) return AudioOutputRoute.SPEAKER
            val hasBt = deviceTypes.any { type ->
                type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP ||
                    (apiLevel >= Build.VERSION_CODES.P && type == AudioDeviceInfo.TYPE_HEARING_AID) ||
                    (apiLevel >= Build.VERSION_CODES.S &&
                        (type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                            type == AudioDeviceInfo.TYPE_BLE_SPEAKER)) ||
                    (apiLevel >= Build.VERSION_CODES.TIRAMISU &&
                        (type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO ||
                            type == AudioDeviceInfo.TYPE_BLE_BROADCAST))
            }
            if (hasBt) return AudioOutputRoute.BLUETOOTH
            val hasWired = deviceTypes.any { type ->
                type == AudioDeviceInfo.TYPE_USB_DEVICE ||
                    (apiLevel >= Build.VERSION_CODES.O && type == AudioDeviceInfo.TYPE_USB_HEADSET) ||
                    type == AudioDeviceInfo.TYPE_WIRED_HEADSET ||
                    type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
            }
            if (hasWired) return AudioOutputRoute.WIRED
            return AudioOutputRoute.SPEAKER
        }

        var isMicMutedState: Boolean
            get() = _sessionStateFlow.value.isMicMuted
            private set(value) {
                if (_sessionStateFlow.value.isMicMuted != value) {
                    updateSessionState { it.copy(isMicMuted = value) }
                }
            }

        var isRemotePlayingState: Boolean
            get() = _sessionStateFlow.value.isRemotePlaying
            private set(value) {
                if (_sessionStateFlow.value.isRemotePlaying != value) {
                    updateSessionState { it.copy(isRemotePlaying = value) }
                }
            }

        var hasLegacyV2Mismatch: Boolean
            get() = _sessionStateFlow.value.hasLegacyV2Mismatch
            private set(value) {
                if (_sessionStateFlow.value.hasLegacyV2Mismatch != value) {
                    updateSessionState { it.copy(hasLegacyV2Mismatch = value) }
                }
            }

        private val protocolMismatchCountAtomic = java.util.concurrent.atomic.AtomicLong(0L)
        val protocolMismatchCount: Long
            get() = protocolMismatchCountAtomic.get()

        @Volatile
        var activeStreamIsUsb: Boolean = false
            private set

        @Volatile
        var activeHostAddr: String = ""
            private set

        @Volatile
        var activeTrackTitle: String = ""
            internal set

        @Volatile
        var activeTrackArtist: String = ""
            internal set

        @Volatile
        var uiVisible: Boolean = false
            internal set

        @Volatile
        private var activeService: AudioEngineService? = null

        fun shouldKeepScannerActive(
            hasLocalNetPerm: Boolean,
            uiVisible: Boolean,
            isStreaming: Boolean,
            isUsb: Boolean,
            mediaStyleEnabled: Boolean
        ): Boolean {
            if (!hasLocalNetPerm) return false
            return uiVisible || (isStreaming && !isUsb && mediaStyleEnabled)
        }

        fun syncScannerPauseState(context: Context) {
            val hasLocalNetPerm = MainActivity.hasLocalNetworkPermission(context)
            val mediaStyleEnabled = context
                .getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                .getBoolean("media_style_notification", true)
            val keepActive = shouldKeepScannerActive(
                hasLocalNetPerm = hasLocalNetPerm,
                uiVisible = uiVisible,
                isStreaming = isStreaming,
                isUsb = activeStreamIsUsb,
                mediaStyleEnabled = mediaStyleEnabled
            )
            runCatching { nativeSetScannerPaused(!keepActive) }
            activeService?.syncServiceMulticastLock(keepActive)
        }

        @Volatile
        var latestLatencyMs: Int = 0
            private set

        /** Updates cached live latency (ms) from telemetry slot 20 (`estimatedLatencyTenthsMs`). */
        fun updateLiveLatencyFromTelemetry(raw: LongArray): Int {
            val tenths = if (raw.size > 20) raw[20] else 0L
            val ms = if (tenths > 0L) ((tenths + 5L) / 10L).toInt().coerceAtLeast(1) else 0
            latestLatencyMs = ms
            return ms
        }

        /** Telemetry slot 27 (`TELEMETRY_IDX_PROTOCOL_MISMATCH`) from native JNI. */
        fun updateProtocolMismatchFromTelemetry(raw: LongArray) {
            updateLiveLatencyFromTelemetry(raw)
            val mismatch = raw.size > 27 && raw[27] != 0L
            if (mismatch) {
                protocolMismatchCountAtomic.incrementAndGet()
            }
            if (hasLegacyV2Mismatch != mismatch) {
                hasLegacyV2Mismatch = mismatch
            }
        }

        fun resetProtocolMismatchState() {
            protocolMismatchCountAtomic.set(0L)
            hasLegacyV2Mismatch = false
            latestLatencyMs = 0
        }

        // Process-wide single-thread executor and generation counters matching
        // the process-wide Rust statics (`GLOBAL_ANDROID_CLIENT` /
        // `GLOBAL_PHONE_MIC_TX`). Keeping these in the companion object ensures
        // a rapid Service destroy/recreate (e.g. Disconnect -> Reconnect) can
        // NEVER race Instance #1's async teardown against Instance #2's start.
        private val engineExecutor = java.util.concurrent.Executors.newSingleThreadExecutor()
        private val connectGen = java.util.concurrent.atomic.AtomicLong(0)
        internal val micGen = java.util.concurrent.atomic.AtomicLong(0)
        internal val pingChimePlaying = java.util.concurrent.atomic.AtomicBoolean(false)

        internal val MEDIA_MUSIC_ATTRS: AudioAttributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()

        @Volatile
        private var outputLatencyMethodResolved: Boolean = false
        @Volatile
        private var cachedOutputLatencyMethod: java.lang.reflect.Method? = null

        internal fun resolveOutputLatencyMethod(am: AudioManager): java.lang.reflect.Method? {
            if (!outputLatencyMethodResolved) {
                cachedOutputLatencyMethod = runCatching {
                    am.javaClass.getMethod("getOutputLatency", Int::class.javaPrimitiveType)
                }.getOrNull()
                outputLatencyMethodResolved = true
            }
            return cachedOutputLatencyMethod
        }

        @JvmStatic
        external fun nativeStartClient(
            hostAddr: String,
            isUsb: Boolean,
            gainDb: Float,
            pin: String,
            dolbyEffects: Boolean
        ): Boolean

        @JvmStatic
        external fun nativeStartClientConfigured(
            hostAddr: String,
            isUsb: Boolean,
            gainDb: Float,
            pin: String,
            dolbyEffects: Boolean,
            bassDb: Float,
            presDb: Float,
            trebDb: Float,
            role: Int,
            crossfeed: Boolean,
            nightMode: Boolean,
            gamingLock: Boolean
        ): Boolean

        @JvmStatic
        external fun nativeStopClient()

        @JvmStatic
        external fun nativeSetGainDb(gainDb: Float)

        const val TELEMETRY_ARRAY_LEN = 29

        @JvmStatic
        external fun nativeGetTelemetry(): LongArray?

        @JvmStatic
        external fun nativeFillTelemetry(out: LongArray): Boolean

        @JvmStatic
        external fun nativeReportBluetoothDelayMs(delayMs: Int)

        @JvmStatic
        external fun nativeRequestExclusiveMmapReclaim()

        @JvmStatic
        external fun nativeSetStartupPreferences(preset: Int, qualityCmd: Int, bitrateCmd: Int)

        @JvmStatic
        external fun nativeSetStreamPreset(preset: Int)

        @JvmStatic
        external fun nativeTriggerSocketRebind()

        @JvmStatic
        external fun nativeTriggerWakeSocketRebind()

        @JvmStatic
        external fun nativeSendMediaCommand(cmdCode: Int)

        /** Map persisted `quality_mode` preference (0..4) to wire command (1..5). */
        fun qualityModeToMediaCmd(mode: Int): Int = when (mode) {
            0 -> 1 // Auto
            1 -> 2 // 16-Bit Lossless
            2 -> 3 // Smooth Wi-Fi (Opus)
            3 -> 4 // Max Range (2.4G)
            4 -> 5 // 24-Bit Master
            else -> 0
        }

        /** Map persisted `target_bitrate_kbps` preference to wire command (30..34). */
        fun bitrateKbpsToMediaCmd(kbps: Int): Int = when (kbps) {
            96 -> 30
            160 -> 31
            256 -> 32
            320 -> 33
            510 -> 34
            else -> 0
        }

        @JvmStatic
        external fun nativeConfigureDsp(
            bassDb: Float,
            presDb: Float,
            trebDb: Float,
            role: Int,
            crossfeed: Boolean,
            nightMode: Boolean,
            gamingLock: Boolean,
            dolbyEffects: Boolean
        )

        @JvmStatic
        external fun nativePushCapturedAudio(pcmFloat: FloatArray)

        @JvmStatic
        external fun nativeStartPhoneMic(hostIp: String, useHardwareMic: Boolean, pin: String): Boolean

        @JvmStatic
        external fun nativeStopPhoneMic()

        @JvmStatic
        external fun nativeSetPhoneMicProcessingConfig(
            pickupMode: Int,
            gateThresholdDb: Int,
            rnnoiseEnabled: Boolean
        )

        @JvmStatic
        external fun nativeGetPhoneMicProcessingConfig(): Long

        fun syncPhoneMicProcessingConfig(
            pickupMode: Int,
            gateThresholdDb: Int,
            rnnoiseEnabled: Boolean
        ) {
            val clampedMode = pickupMode.coerceIn(0, 3)
            val clampedDb = gateThresholdDb.coerceIn(-65, -30)
            runCatching {
                nativeSetPhoneMicProcessingConfig(clampedMode, clampedDb, rnnoiseEnabled)
            }
        }

        @JvmStatic
        external fun nativeSetMicSidetoneConfig(
            enabled: Boolean,
            gainPct: Int,
            headsetConnected: Boolean
        )

        /**
         * Returns true when a wired, USB, or Bluetooth headset/headphone
         * output is connected. Sidetone is strictly locked out when false so
         * live mic audio can never feed back through the phone loudspeaker.
         */
        fun hasHeadsetOutput(am: AudioManager): Boolean {
            val devices = runCatching { am.getDevices(AudioManager.GET_DEVICES_OUTPUTS) }
                .getOrNull() ?: return false
            val apiLevel = Build.VERSION.SDK_INT
            return devices.any { dev ->
                when (dev.type) {
                    AudioDeviceInfo.TYPE_WIRED_HEADSET,
                    AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
                    AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                    AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> true
                    AudioDeviceInfo.TYPE_USB_HEADSET -> apiLevel >= Build.VERSION_CODES.O
                    AudioDeviceInfo.TYPE_HEARING_AID -> apiLevel >= Build.VERSION_CODES.P
                    AudioDeviceInfo.TYPE_BLE_HEADSET -> apiLevel >= Build.VERSION_CODES.S
                    else -> false
                }
            }
        }

        fun syncSidetoneConfig(context: Context, enabled: Boolean, gainPct: Int): Boolean {
            val am = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            val headsetConnected = am != null && hasHeadsetOutput(am)
            val clampedGain = gainPct.coerceIn(0, 100)
            runCatching { nativeSetMicSidetoneConfig(enabled, clampedGain, headsetConnected) }
            return headsetConnected
        }

        @JvmStatic
        external fun nativeSetPartyCastMuted(muted: Boolean)

        @JvmStatic
        external fun nativeSetPartyCodecConfig(codecProfile: Int, bitrateKbps: Int)

        @JvmStatic
        external fun nativeSetPartyPeerTrim(peerIp: String, gainDb: Float, delayTrimMs: Int): Boolean

        @JvmStatic
        external fun nativeGetPartyPeersSnapshot(): String?

        @JvmStatic
        external fun nativeTakePartyMediaCommand(): Int

        @JvmStatic
        private external fun nativeGetDiscoveredHostsNullable(): String?

        @JvmStatic
        fun nativeGetDiscoveredHosts(): String = nativeGetDiscoveredHostsNullable().orEmpty()

        @JvmStatic
        external fun nativeGetDiscoveredHostMetadata(hostAddr: String): String?

        @JvmStatic
        external fun nativeGetClientNowPlaying(): String?

        /**
         * Returns the discovered Wake-on-LAN MAC (`AA:BB:CC:DD:EE:FF`) for
         * [hostAddr] from the native discovery scanner, or `""` when absent.
         */
        fun getDiscoveredHostMac(hostAddr: String): String {
            if (hostAddr.isBlank()) return ""
            val raw = runCatching { nativeGetDiscoveredHostMetadata(hostAddr) }.getOrNull().orEmpty()
            if (raw.isEmpty()) return ""
            return raw.substringBefore('|').trim()
        }

        @JvmStatic
        external fun nativeGetRealtimeTids(): IntArray?

        @JvmStatic
        external fun nativeGetWorkDurationUs(): Long

        @JvmStatic
        external fun nativeGetDiagnostics(): String?

        @JvmStatic
        external fun nativeExportTraceCsv(): String?

        @JvmStatic
        external fun nativeGetAuthFailures(): Long

        @JvmStatic
        external fun nativeLogEvent(level: Int, component: String, message: String)

        @JvmStatic
        external fun nativeSetScannerPaused(paused: Boolean)

        @JvmStatic
        external fun nativeInstallCrashHook(crashLogPath: String)

        @JvmStatic
        external fun nativeTriggerPingChime(): Boolean

        @JvmStatic
        external fun nativeExportSnapshotWav(): ByteArray?

        // =========================================================================
        // v1.2 Party Per-Peer Trim Hooks (Rust JNI wired with safe fallbacks)
        // =========================================================================

        const val PARTY_PEER_GAIN_MIN_DB = -24.0f
        const val PARTY_PEER_GAIN_MAX_DB = 0.0f
        const val PARTY_PEER_DELAY_TRIM_MIN_MS = -50
        const val PARTY_PEER_DELAY_TRIM_MAX_MS = 50

        /**
         * Updates per-peer attenuation gain (`-24..0 dB`) and sync delay trim (`-50..+50 ms`)
         * for an active Party listener IP. Safe against missing native symbols.
         */
        fun setPartyPeerTrim(peerIp: String, gainDb: Float, delayTrimMs: Int): Boolean {
            val cleanIp = peerIp.trim()
            if (cleanIp.isEmpty()) return false
            val safeGain = if (gainDb.isFinite()) {
                gainDb.coerceIn(PARTY_PEER_GAIN_MIN_DB, PARTY_PEER_GAIN_MAX_DB)
            } else {
                0f
            }
            val safeDelay = delayTrimMs.coerceIn(PARTY_PEER_DELAY_TRIM_MIN_MS, PARTY_PEER_DELAY_TRIM_MAX_MS)
            return try {
                nativeSetPartyPeerTrim(cleanIp, safeGain, safeDelay)
            } catch (_: UnsatisfiedLinkError) {
                false
            }
        }

        /**
         * Returns a pipe-delimited snapshot of active Party peers
         * (`ip|delay_ms|gain_db|delay_trim_ms|fec_permille`), or empty string when idle.
         */
        fun getPartyPeersSnapshot(): String {
            return try {
                nativeGetPartyPeersSnapshot().orEmpty()
            } catch (_: UnsatisfiedLinkError) {
                ""
            }
        }

        // =========================================================================
        // v1.1 Studio DSP & Snapshot Hooks (Rust JNI wired with safe fallbacks)
        // =========================================================================

        fun triggerPingChime(): Boolean = triggerPingChimeImpl()


        fun exportSnapshotWav(context: Context): SnapshotExportResult = exportSnapshotWavImpl(context)
    }

    internal var wifiLock: WifiManager.WifiLock? = null
    internal var highPerfWifiLock: WifiManager.WifiLock? = null
    @Volatile internal var idleDtxWifiRelaxed: Boolean = false
    private val serviceMulticastLockGuard = Any()
    private var serviceMulticastLock: WifiManager.MulticastLock? = null

    internal fun syncServiceMulticastLock(keepActive: Boolean) {
        synchronized(serviceMulticastLockGuard) {
            if (keepActive && !serviceDestroyed) {
                val lock = serviceMulticastLock ?: runCatching {
                    val wifiMgr = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                    wifiMgr?.createMulticastLock("AudioShareUltra::ServiceDiscoveryMulticastLock")?.apply {
                        setReferenceCounted(false)
                    }
                }.getOrNull()?.also { serviceMulticastLock = it }
                runCatching { lock?.let { if (!it.isHeld) it.acquire() } }
            } else {
                runCatching { serviceMulticastLock?.let { if (it.isHeld) it.release() } }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        activeService = this
        runCatching {
            val crashPath = java.io.File(filesDir, "audioshare-ultra-crash.log").absolutePath
            nativeInstallCrashHook(crashPath)
        }
        // Crash-safe local speaker mute recovery: if a previous process crashed
        // while Party Mode had muted STREAM_MUSIC, restore the persisted volume.
        runCatching {
            if (!isPartyCasting && !projectionActive) {
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                val persistedVol = prefs.getInt("party_saved_music_vol", -1)
                if (persistedVol > 0) {
                    val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
                    if (am.getStreamVolume(AudioManager.STREAM_MUSIC) == 0) {
                        am.setStreamVolume(AudioManager.STREAM_MUSIC, persistedVol, 0)
                    }
                    prefs.edit().remove("party_saved_music_vol").apply()
                }
            }
        }
    }

    internal var wakeLock: PowerManager.WakeLock? = null
    internal var perfHintSession: PerformanceHintManager.Session? = null
    internal var thermalStatusListener: PowerManager.OnThermalStatusChangedListener? = null
    @Volatile
    internal var thermalThrottled: Boolean = false
    internal var lastAdpfPlcCount: Long = -1L
    internal var audioManager: AudioManager? = null
    internal var focusRequest: AudioFocusRequest? = null
    internal var mediaSession: MediaSession? = null
    internal var currentTrackTitle: String = ""
    internal var currentTrackArtist: String = ""
    internal var lastMetadataNotificationRefreshElapsedMs: Long = 0L
    internal val metadataNotificationRefreshRunnable = Runnable {
        if (!serviceDestroyed && !serviceStopped && foregroundStarted && (isStreaming || isClientConnecting)) {
            lastMetadataNotificationRefreshElapsedMs = SystemClock.elapsedRealtime()
            startForegroundNotification(currentHostAddr, currentIsUsb)
        }
    }
    internal var audioDeviceCallback: AudioDeviceCallback? = null
    // Re-check 350 ms after device add/remove (AudioFlinger often updates
    // getAudioDevicesForAttributes after the callback fires) and poll every
    // 5 s while streaming to catch OS Media Output switches where no device
    // is added or removed.
    internal val btRouteRecheckRunnable = Runnable {
        if (!serviceDestroyed && !serviceStopped && audioDeviceCallback != null) {
            reportBluetoothRoute()
            if (micCaptureActive) {
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                syncSidetoneConfig(
                    this@AudioEngineService,
                    prefs.getBoolean("sidetone_enabled", false),
                    prefs.getInt("sidetone_gain_pct", 50)
                )
            }
        }
    }
    internal val btRoutePollRunnable = object : Runnable {
        override fun run() {
            if (serviceDestroyed || serviceStopped || audioDeviceCallback == null) return
            reportBluetoothRoute()
            mainHandler.postDelayed(this, 5000L)
        }
    }
    internal var currentGainDb = 0.0f
    internal var isLocallyMuted: Boolean = false
        set(value) {
            field = value
            isLocallyMutedState = value
        }
    // Last value handed to native A/V sync. Device callbacks can re-report the
    // same route repeatedly; log only real transitions to keep the report useful.
    internal var lastReportedBtDelayMs: Int = -1
    internal var lastReportedBtRouteMode: String = ""
    internal var lastServiceOutputRouteName: String? = null
    internal var currentHostAddr: String = ""
    @Volatile
    internal var currentIsUsb: Boolean = false
    internal var micTargetAddr: String = ""
    @Volatile
    internal var micIsUsb: Boolean = false
    private var noisyReceiverRegistered: Boolean = false
    private var screenWakeReceiverRegistered: Boolean = false
    private var lastWakeRebindElapsedMs: Long = 0L
    private val screenWakeReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (serviceDestroyed || !isStreaming || currentIsUsb) return
            val action = intent?.action ?: return
            val shouldRebind = when (action) {
                Intent.ACTION_SCREEN_ON -> true
                PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED -> {
                    val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
                    pm != null && !pm.isDeviceIdleMode
                }
                else -> if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                    action == PowerManager.ACTION_DEVICE_LIGHT_IDLE_MODE_CHANGED
                ) {
                    val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
                    pm != null && !pm.isDeviceLightIdleMode
                } else {
                    false
                }
            }
            if (!shouldRebind) return
            val nowMs = SystemClock.elapsedRealtime()
            if (nowMs - lastWakeRebindElapsedMs < 1500L) return
            lastWakeRebindElapsedMs = nowMs
            updateIdleDtxPowerState(false)
            runCatching {
                nativeLogEvent(1, "net-roam", "Wake/Doze exit ($action) — checking socket freshness")
                nativeTriggerWakeSocketRebind()
            }
        }
    }
    internal var remoteMediaPlaying: Boolean = true
        set(value) {
            field = value
            isRemotePlayingState = value
        }
    // Raw low-latency output is the default. `true` opts into the shared
    // mixer so OEM post-processing (Dolby Atmos, Dirac, system EQ) applies.
    internal var dolbyEffects: Boolean = false
    // Tracks whether audio focus was interrupted (call / notification / loss)
    // so regaining focus triggers one bounded Exclusive MMAP reclaim attempt
    // if AAudio was kicked down to the shared mixer.
    internal var lostAudioFocus: Boolean = false
    // Tracks whether playback gain is currently muted (-96 dB) or ducked (-12 dB)
    // due to AUDIOFOCUS_LOSS_TRANSIENT / AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK so
    // turning Exclusive Audio Focus OFF mid-call/duck restores liveGainDb cleanly.
    internal var focusAttenuated: Boolean = false
        set(value) {
            field = value
            isFocusAttenuatedState = value
        }
    // Only microphone / internal-audio capture may declare the MICROPHONE
    // foreground-service type. Plain playback must never request it.
    internal var micCaptureActive: Boolean = false
    // Internal-audio playback capture is a mediaProjection foreground
    // service, not a microphone one.
    internal var projectionActive: Boolean = false
        set(value) {
            field = value
            isPartyCastStarting = value && !isPartyCasting
        }
    internal var networkCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile
    internal var lastActiveNetworkHandle: Long = -1L
    @Volatile
    internal var lastNetworkLinkAddresses: Set<String> = emptySet()
    @Volatile
    internal var lastLinkChangeRebindElapsedMs: Long = 0L
    internal var activeCaster: PhoneAudioCaster? = null
    internal var foregroundStarted: Boolean = false
    // Party-only state owned here (not in Compose) so a screen-off / background
    // host never leaves the phone speaker stuck at volume 0 and peer media keys
    // keep working. Default local-speaker mute is ON (party_mute_local = true).
    internal var isPartyCastMuted: Boolean = false
    internal var isMicMuted: Boolean = false
        set(value) {
            field = value
            isMicMutedState = value
        }
    @Volatile
    internal var serviceDestroyed: Boolean = false
    internal var serviceStopped: Boolean = false
    internal var savedPartyMusicVolume: Int = -1
    internal val partyMediaHandler = Handler(Looper.getMainLooper())
    // Polls peer remote media commands (10..12) in the Service so friends can
    // control playback even when the Party Host screen is off.
    internal val partyMediaPollRunnable = object : Runnable {
        override fun run() {
            if (!isPartyCasting) return
            val cmd = runCatching { nativeTakePartyMediaCommand() }.getOrDefault(0)
            if (cmd in 10..12) {
                val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
                val keyCode = when (cmd) {
                    10 -> KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE
                    11 -> KeyEvent.KEYCODE_MEDIA_NEXT
                    else -> KeyEvent.KEYCODE_MEDIA_PREVIOUS
                }
                am.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, keyCode))
                am.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_UP, keyCode))
            }
            partyMediaHandler.postDelayed(this, 250L)
        }
    }
    // The native RX/TX threads publish their TIDs shortly after start, so the
    // first ADPF query can race them. Refresh once immediately and once on the
    // next half-second without accumulating delayed callbacks.
    internal val adpfHandler = Handler(Looper.getMainLooper())
    internal val adpfRefreshRunnable = Runnable { refreshAdpfHintSession() }
    internal val adpfReportRunnable = object : Runnable {
        override fun run() {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
            if (serviceDestroyed || serviceStopped || thermalThrottled) return
            val session = perfHintSession ?: return
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                closeAdpfHintSession()
                return
            }
            val measuredUs = runCatching { nativeGetWorkDurationUs() }.getOrDefault(0L)
            val actualDurationNs = if (measuredUs > 0L) {
                (measuredUs * 1_000L).coerceIn(500_000L, 4_500_000L)
            } else {
                val stats = runCatching { nativeGetTelemetry() }.getOrNull()
                val plcNow = if (stats != null && stats.size > 3) stats[3] else 0L
                val plcDelta = if (lastAdpfPlcCount >= 0L) (plcNow - lastAdpfPlcCount).coerceAtLeast(0L) else 0L
                lastAdpfPlcCount = plcNow
                if (plcDelta > 0L) 2_750_000L else 1_600_000L
            }
            runCatching { session.reportActualWorkDuration(actualDurationNs) }
            val nextAdpfDelayMs = if (idleDtxWifiRelaxed) ADPF_REPORT_IDLE_DTX_MS else ADPF_REPORT_INTERVAL_MS
            adpfHandler.postDelayed(this, nextAdpfDelayMs)
        }
    }
    private val sleepHandler = Handler(Looper.getMainLooper())
    internal val mainHandler = Handler(Looper.getMainLooper())
    private var sleepDeadlineElapsedMs: Long = 0L
    private val sleepTickRunnable = object : Runnable {
        override fun run() {
            if (sleepDeadlineElapsedMs <= 0L) return
            val remainingMs = sleepDeadlineElapsedMs - SystemClock.elapsedRealtime()
            if (remainingMs <= 0L) {
                sleepDeadlineElapsedMs = 0L
                broadcastSleepTimer(0)
                stopStreamAndService()
            } else {
                val remainingMins = ((remainingMs + 59_999L) / 60_000L).toInt().coerceAtLeast(1)
                broadcastSleepTimer(remainingMins)
                sleepHandler.postDelayed(this, remainingMs.coerceAtMost(60_000L))
            }
        }
    }

    // Host-silence watchdog. The old 300 s auto-disconnect lived in the Compose
    // UI, which cannot poll once the screen is off. Keep it here so it survives
    // rotation and backgrounding: tick every 15 s (or 2 s while idle-DTX Wi-Fi
    // locks are relaxed so resume re-acquires quickly) and stop cleanly once the
    // host telemetry reports >= 300 s of silence, but only for a plain listening
    // session (no party cast, no phone mic). Native telemetry index 6 is the
    // existing host-silence seconds counter.
    private val silenceHandler = Handler(Looper.getMainLooper())
    private val silenceWatchdogRunnable = object : Runnable {
        override fun run() {
            if (!isStreaming && !isPartyCasting && !projectionActive && !isPhoneMicActive) {
                updateIdleDtxPowerState(false)
                return
            }
            if (isStreaming && !isPartyCasting && !projectionActive && !isPhoneMicActive) {
                val telemetry = runCatching { nativeGetTelemetry() }.getOrNull()
                if (telemetry != null) {
                    updateProtocolMismatchFromTelemetry(telemetry)
                }
                val silenceSec = telemetry?.getOrElse(6) { 0L } ?: 0L
                val serverDtxSilent = telemetry?.getOrElse(7) { 0L } ?: 0L
                if (silenceSec >= 300L) {
                    updateIdleDtxPowerState(false)
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    return
                } else if (shouldRelaxIdleDtxWifi(silenceSec, serverDtxSilent)) {
                    updateIdleDtxPowerState(true)
                } else {
                    updateIdleDtxPowerState(false)
                }
            } else {
                updateIdleDtxPowerState(false)
            }
            val nextWatchdogDelayMs = if (idleDtxWifiRelaxed) SILENCE_WATCHDOG_IDLE_WAKE_MS else SILENCE_WATCHDOG_INTERVAL_MS
            silenceHandler.postDelayed(this, nextWatchdogDelayMs)
        }
    }

    private fun scheduleSilenceWatchdog() {
        silenceHandler.removeCallbacks(silenceWatchdogRunnable)
        silenceHandler.postDelayed(silenceWatchdogRunnable, SILENCE_WATCHDOG_INTERVAL_MS)
    }

    private fun stopSilenceWatchdog() {
        silenceHandler.removeCallbacks(silenceWatchdogRunnable)
    }

    // Polls decrypted ASULMET1 Now Playing metadata (`state|title|artist`) from
    // the active client session while streaming so lock-screen MediaStyle and the
    // Home Widget reflect live SMTC/MPRIS2 changes without blocking the main thread.
    private val metadataTelemetryBuf = LongArray(TELEMETRY_ARRAY_LEN)
    private val metadataPollRunnable = object : Runnable {
        override fun run() {
            if (serviceDestroyed || !isStreaming) return
            runOnEngine {
                if (runCatching { nativeFillTelemetry(metadataTelemetryBuf) }.getOrDefault(false)) {
                    updateLiveLatencyFromTelemetry(metadataTelemetryBuf)
                }
                val raw = runCatching { nativeGetClientNowPlaying() }
                    .getOrNull()
                    .orEmpty()
                val parts = if (raw.isNotEmpty()) raw.split('|', limit = 3) else emptyList()
                val stateStr = parts.getOrNull(0).orEmpty()
                val valid = stateStr == "0" || stateStr == "1"
                val title = if (valid) parts.getOrNull(1).orEmpty() else ""
                val artist = if (valid) parts.getOrNull(2).orEmpty() else ""
                val playing = if (valid) stateStr == "1" else null
                mainHandler.post {
                    if (!serviceDestroyed && isStreaming) {
                        updateNowPlayingMetadata(title, artist, playing)
                    }
                }
            }
            val nextMetaDelayMs = if (idleDtxWifiRelaxed) METADATA_POLL_IDLE_DTX_MS else METADATA_POLL_INTERVAL_MS
            mainHandler.postDelayed(this, nextMetaDelayMs)
        }
    }

    private fun scheduleMetadataPoll() {
        mainHandler.removeCallbacks(metadataPollRunnable)
        mainHandler.postDelayed(metadataPollRunnable, 500L)
    }

    private fun stopMetadataPoll() {
        mainHandler.removeCallbacks(metadataPollRunnable)
    }

    internal fun reschedulePowerAwarePollsNow() {
        if (serviceDestroyed || serviceStopped) return
        if (isStreaming) {
            mainHandler.removeCallbacks(metadataPollRunnable)
            mainHandler.postDelayed(metadataPollRunnable, 500L)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && perfHintSession != null && !thermalThrottled) {
            adpfHandler.removeCallbacks(adpfReportRunnable)
            adpfHandler.postDelayed(adpfReportRunnable, 1_000L)
        }
    }

    // Auto-mute if wired headphones are unplugged or Bluetooth earbuds disconnect unexpectedly
    private val becomingNoisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY && !serviceStopped) {
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                if (micCaptureActive) {
                    syncSidetoneConfig(
                        this@AudioEngineService,
                        prefs.getBoolean("sidetone_enabled", false),
                        prefs.getInt("sidetone_gain_pct", 50)
                    )
                }
                if (!isStreaming) return
                val stopOnDisconnect = prefs.getBoolean("stop_on_disconnect", true)
                if (!stopOnDisconnect) return
                runCatching {
                    nativeLogEvent(1, "audio-noisy", "Audio becoming noisy - output auto-muted")
                }
                isLocallyMuted = true
                nativeSetGainDb(-96.0f)
                reportBluetoothRoute()
                startForegroundNotification(currentHostAddr, currentIsUsb)
                QuickConnectWidgetProvider.requestWidgetUpdate(this@AudioEngineService)
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // A sticky restart delivers a null intent. If no stream is alive there
        // is nothing to reconnect, so tearing down here avoids falling through
        // to the auto-connect path with the default host.
        if (intent == null) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
        }
        if (intent?.action == "ACTION_STOP") {
            ensureForegroundBeforeStop()
            stopStreamAndService()
            return START_NOT_STICKY
        }
        serviceStopped = false
        if (intent?.action == ACTION_STOP_CLIENT_ONLY) {
            val keepAlive = isPartyCasting || projectionActive || micCaptureActive
            val gen = connectGen.incrementAndGet()
            // Release PC-playback-only OS hooks immediately (MediaSession,
            // AudioFocus, becomingNoisyReceiver, audioDeviceCallback) so an
            // active Party Mode session does not route peer media keys right
            // back into our own dead MediaSession.
            releaseClientPlaybackResources(keepMicMonitoring = micCaptureActive)
            isClientConnecting = false
            isStreaming = false
            activeStreamIsUsb = false
            activeHostAddr = ""
            syncScannerPauseState(this)
            isLocallyMuted = false
            remoteMediaPlaying = true
            resetProtocolMismatchState()
            sleepDeadlineElapsedMs = 0L
            sleepHandler.removeCallbacks(sleepTickRunnable)
            if (keepAlive) {
                currentHostAddr = when {
                    isPartyCasting -> "Party Audio Broadcast"
                    micCaptureActive -> micTargetAddr
                    else -> ""
                }
                currentIsUsb = if (!isPartyCasting && micCaptureActive) micIsUsb else false
                updateIdleDtxPowerState(false)
            } else {
                currentHostAddr = ""
                currentIsUsb = false
                idleDtxWifiRelaxed = false
            }
            stopSilenceWatchdog()
            broadcastSleepTimer(0)
            broadcastStreamState(false, null)
            runOnEngine {
                if (gen == connectGen.get()) {
                    nativeStopClient()
                }
                mainHandler.post {
                    if (serviceDestroyed || gen != connectGen.get()) return@post
                    if (!isPartyCasting && !projectionActive && !micCaptureActive) {
                        stopStreamAndService()
                    } else {
                        releaseWifiLockIfUnused()
                        startForegroundNotification(currentHostAddr, currentIsUsb)
                        refreshAdpfHintSession()
                    }
                }
            }
            return if (keepAlive) START_STICKY else START_NOT_STICKY
        }
        if (intent?.action == ACTION_SET_DOLBY) {
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            dolbyEffects = intent.getBooleanExtra("DOLBY_ENABLED", dolbyEffects)
            prefs.edit().putBoolean("dolby_fx", dolbyEffects).apply()
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            // Reopen the AAudio stream BEFORE querying `reportBluetoothRoute()`
            // and refresh once more after Android's HAL settles (400 ms) so
            // `bluetooth_delay_ms` does not stay stuck on Samsung's 290 ms
            // normal-mixer Dolby delay after toggling Dolby OFF.
            if (isStreaming) {
                applyDspFromPrefs(gamingLock = liveGamingLockFromTelemetry())
                reportBluetoothRoute()
                mainHandler.postDelayed({
                    if (!serviceDestroyed && isStreaming) reportBluetoothRoute()
                }, 400L)
            }
            if (foregroundStarted) {
                startForegroundNotification(currentHostAddr, currentIsUsb)
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_START_PARTY_CAST) {
            return startPartyCast(intent)
        }
        if (intent?.action == ACTION_STOP_PARTY_CAST) {
            return stopPartyCast()
        }
        if (intent?.action == ACTION_TOGGLE_PARTY_MUTE) {
            if (isPartyCasting) {
                isPartyCastMuted = !isPartyCastMuted
                runCatching { nativeSetPartyCastMuted(isPartyCastMuted) }
                if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_SET_PARTY_LOCAL_SPEAKER_MUTE) {
            if (isPartyCasting || projectionActive) {
                applyLocalPartySpeakerMute(intent.getBooleanExtra("MUTE_LOCAL", false))
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_TOGGLE_MIC_MUTE) {
            if (micCaptureActive) {
                isMicMuted = !isMicMuted
                runCatching { nativeSetPartyCastMuted(isMicMuted) }
                if (foregroundStarted) {
                    startForegroundNotification(currentHostAddr, currentIsUsb, includeMicType = true)
                }
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_SET_MIC_MUTE) {
            if (micCaptureActive) {
                val targetMuted = intent.getBooleanExtra("MIC_MUTED", false)
                if (isMicMuted != targetMuted) {
                    isMicMuted = targetMuted
                    runCatching { nativeSetPartyCastMuted(isMicMuted) }
                    if (foregroundStarted) {
                        startForegroundNotification(currentHostAddr, currentIsUsb, includeMicType = true)
                    }
                }
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_SET_SIDETONE_CONFIG) {
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            val enabled = intent.getBooleanExtra(
                EXTRA_SIDETONE_ENABLED,
                prefs.getBoolean("sidetone_enabled", false)
            )
            val gainPct = intent.getIntExtra(
                EXTRA_SIDETONE_GAIN_PCT,
                prefs.getInt("sidetone_gain_pct", 50)
            ).coerceIn(0, 100)
            prefs.edit()
                .putBoolean("sidetone_enabled", enabled)
                .putInt("sidetone_gain_pct", gainPct)
                .apply()
            syncSidetoneConfig(this, enabled, gainPct)
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_APPLY_SAFEGUARDS) {
            if (isStreaming) {
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                val exclusiveFocus = prefs.getBoolean("exclusive_audio_focus", true)
                if (exclusiveFocus && !isLocallyMuted) {
                    requestAudioFocus(dolbyEffects)
                } else if (!exclusiveFocus) {
                    val wasAttenuated = focusAttenuated
                    val hadFocusLoss = lostAudioFocus
                    if ((wasAttenuated || hadFocusLoss) && !isLocallyMuted) {
                        val liveGainDb = prefs.getFloat("gain_db", currentGainDb)
                        currentGainDb = liveGainDb
                        nativeSetGainDb(liveGainDb)
                        if (!dolbyEffects) {
                            runCatching { nativeRequestExclusiveMmapReclaim() }
                        }
                    }
                    focusRequest?.let { audioManager?.abandonAudioFocusRequest(it) }
                    focusRequest = null
                    lostAudioFocus = false
                    focusAttenuated = false
                }
                setupHardwareBluetoothMediaSession()
                syncScannerPauseState(this)
                if (foregroundStarted) {
                    startForegroundNotification(currentHostAddr, currentIsUsb)
                }
            } else {
                syncScannerPauseState(this)
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_START_PHONE_MIC) {
            // targetSdk 34 forbids declaring the MICROPHONE foreground-service
            // type without RECORD_AUDIO. Refuse before touching the native mic
            // so a denied permission never leaves an orphan FGS running.
            if (checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) !=
                android.content.pm.PackageManager.PERMISSION_GRANTED
            ) {
                broadcastPhoneMicState(false, "Microphone permission is required to share phone mic")
                if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive) {
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    return START_NOT_STICKY
                }
                return START_STICKY
            }
            val target = intent.getStringExtra("HOST_ADDR").orEmpty().trim()
            if (!isLoopbackHost(target) &&
                !MainActivity.isLoopbackAddress(target) &&
                Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                !MainActivity.hasLocalNetworkPermission(this)
            ) {
                val errMsg = "Local Network permission is required for Wi-Fi phone mic."
                if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive) {
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    broadcastPhoneMicState(false, errMsg)
                    return START_NOT_STICKY
                }
                broadcastPhoneMicState(false, errMsg)
                return START_STICKY
            }
            // Probe MICROPHONE FGS promotion BEFORE tearing down any active
            // Party Cast so a denied FGS promotion leaves Party Cast intact.
            val prevProjectionActive = projectionActive || activeCaster != null
            val pin = intent.getStringExtra("PIN").orEmpty().trim()
            val nextMicTargetAddr = target.ifEmpty { "PC Video-Call Mic" }
            val nextMicIsUsb = isUsbHost(target)
            val probeHostAddr = if (!isStreaming && !isClientConnecting) nextMicTargetAddr else currentHostAddr
            val probeIsUsb = if (!isStreaming && !isClientConnecting) nextMicIsUsb else currentIsUsb
            if (!startForegroundNotification(
                    probeHostAddr,
                    probeIsUsb,
                    includeMicType = true,
                    includeProjectionType = prevProjectionActive
                )
            ) {
                val errMsg = "Unable to start microphone foreground service (Android background or permission restriction)"
                if (!isStreaming && !isClientConnecting && !isPartyCasting && !prevProjectionActive) {
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    broadcastPhoneMicState(false, errMsg)
                    return START_NOT_STICKY
                }
                releaseWifiLockIfUnused()
                refreshAdpfHintSession()
                broadcastPhoneMicState(false, errMsg)
                return START_STICKY
            }
            // FGS promotion succeeded: symmetrically tear down any active or
            // in-flight Party Cast before claiming the shared native transmitter.
            val previousCaster = activeCaster
            activeCaster = null
            projectionActive = false
            activePartyPin = ""
            isPartyCastMuted = false
            runCatching { nativeSetPartyCastMuted(false) }
            partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
            applyLocalPartySpeakerMute(false)
            previousCaster?.stopCastingAsync()
            broadcastPartyCastState(false)
            micTargetAddr = nextMicTargetAddr
            micIsUsb = nextMicIsUsb
            currentHostAddr = probeHostAddr
            currentIsUsb = probeIsUsb
            // Phone mic always starts unmuted (decoupled from PC speaker mute).
            isMicMuted = false
            // targetSdk 34 requires the MICROPHONE foreground-service type to
            // be active BEFORE AAudio opens the input. Publish FGS synchronously
            // on main, then serialize native start on `engineExecutor` so it
            // never races `ACTION_STOP_PHONE_MIC` or blocks the UI thread.
            val gen = micGen.incrementAndGet()
            micCaptureActive = true
            acquireRealtimeHardwareLocks()
            startBluetoothRouteMonitoring()
            registerBecomingNoisyReceiver()
            runOnEngine {
                previousCaster?.stopCasting()
                if (prevProjectionActive) {
                    mainHandler.post {
                        if (!serviceDestroyed && !serviceStopped && !projectionActive) {
                            runCatching {
                                startForegroundNotification(
                                    currentHostAddr,
                                    currentIsUsb,
                                    includeMicType = micCaptureActive,
                                    includeProjectionType = false
                                )
                            }
                        }
                    }
                }
                if (serviceDestroyed || gen != micGen.get()) return@runOnEngine
                val started = runCatching { nativeStartPhoneMic(target, true, pin) }.getOrDefault(false)
                if (started) {
                    runCatching { nativeSetPartyCastMuted(false) }
                    val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                    syncSidetoneConfig(
                        this,
                        prefs.getBoolean("sidetone_enabled", false),
                        prefs.getInt("sidetone_gain_pct", 50)
                    )
                    syncPhoneMicProcessingConfig(
                        prefs.getInt("mic_pickup_mode", 0),
                        prefs.getInt("mic_gate_threshold_db", -45),
                        prefs.getBoolean("mic_rnnoise_enabled", false)
                    )
                }
                mainHandler.post {
                    if (serviceDestroyed || gen != micGen.get()) return@post
                    if (!started) {
                        micCaptureActive = false
                        micTargetAddr = ""
                        micIsUsb = false
                        broadcastPhoneMicState(
                            false,
                            "Unable to start phone mic for '$target' — select a valid PC host IP or USB first"
                        )
                        if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive) {
                            stopStreamAndService()
                        } else {
                            if (!isStreaming && !isClientConnecting) {
                                unregisterRouteAndNoisyMonitoring()
                            }
                            releaseWifiLockIfUnused()
                            startForegroundNotification(
                                currentHostAddr,
                                currentIsUsb,
                                includeMicType = false
                            )
                            refreshAdpfHintSession()
                        }
                        return@post
                    }
                    broadcastPhoneMicState(true)
                    startForegroundNotification(currentHostAddr, currentIsUsb, includeMicType = true)
                    refreshAdpfHintSession()
                    scheduleAdpfRefresh()
                }
            }
            // A mic-only session has no peer to reconnect to after process
            // death, so do not request a sticky restart for it.
            return if (isStreaming || isClientConnecting) START_STICKY else START_NOT_STICKY
        }
        if (intent?.action == ACTION_STOP_PHONE_MIC) {
            val keepAlive = isStreaming || isClientConnecting || isPartyCasting || projectionActive
            if (!micCaptureActive && (isPartyCasting || projectionActive)) {
                isMicMuted = false
                broadcastPhoneMicState(false)
                return START_STICKY
            }
            val gen = micGen.incrementAndGet()
            isMicMuted = false
            runOnEngine {
                if (gen == micGen.get()) {
                    nativeStopPhoneMic()
                }
                mainHandler.post {
                    if (serviceDestroyed || gen != micGen.get()) return@post
                    micCaptureActive = false
                    micTargetAddr = ""
                    micIsUsb = false
                    broadcastPhoneMicState(false)
                    if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive) {
                        stopStreamAndService()
                    } else {
                        if (!isStreaming && !isClientConnecting) {
                            unregisterRouteAndNoisyMonitoring()
                        }
                        releaseWifiLockIfUnused()
                        startForegroundNotification(
                            currentHostAddr,
                            currentIsUsb,
                            includeMicType = false
                        )
                        refreshAdpfHintSession()
                    }
                }
            }
            return if (keepAlive) START_STICKY else START_NOT_STICKY
        }
        if (intent?.action == ACTION_SET_BT_OFFSET) {
            reportBluetoothRoute()
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_CLEAR_LOCAL_MUTE) {
            // The UI's preamp slider or Unmute button restores PC speaker audio.
            // Re-claim audio focus too so future phone calls trigger focus loss.
            if (isLocallyMuted) {
                isLocallyMuted = false
                focusAttenuated = false
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                val savedGain = prefs.getFloat("gain_db", currentGainDb)
                currentGainDb = savedGain
                nativeSetGainDb(savedGain)
                if (isStreaming) {
                    val hadFocusLoss = lostAudioFocus
                    requestAudioFocus(dolbyEffects)
                    if (hadFocusLoss && !dolbyEffects) {
                        lostAudioFocus = false
                        runCatching { nativeRequestExclusiveMmapReclaim() }
                    }
                }
                if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                QuickConnectWidgetProvider.requestWidgetUpdate(this)
            }
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_SET_SLEEP_TIMER) {
            val mins = intent.getIntExtra("MINUTES", 0).coerceAtLeast(0)
            sleepHandler.removeCallbacks(sleepTickRunnable)
            if (mins > 0) {
                sleepDeadlineElapsedMs = SystemClock.elapsedRealtime() + mins * 60_000L
                broadcastSleepTimer(mins)
                sleepHandler.postDelayed(sleepTickRunnable, 60_000L)
            } else {
                sleepDeadlineElapsedMs = 0L
                broadcastSleepTimer(0)
                if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                    stopSelf()
                    return START_NOT_STICKY
                }
            }
            return START_STICKY
        }
        if (intent?.action == ACTION_TOGGLE_MUTE) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                stopSelf()
                return START_NOT_STICKY
            }
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            val savedGain = prefs.getFloat("gain_db", 0.0f)
            isLocallyMuted = !isLocallyMuted
            nativeSetGainDb(if (isLocallyMuted) -96.0f else savedGain)
            if (!isLocallyMuted && isStreaming) {
                focusAttenuated = false
                val hadFocusLoss = lostAudioFocus
                // Re-claim audio focus so the app that stole it pauses instead
                // of playing over us after the user unmutes.
                requestAudioFocus(dolbyEffects)
                if (hadFocusLoss && !dolbyEffects) {
                    lostAudioFocus = false
                    runCatching { nativeRequestExclusiveMmapReclaim() }
                }
            }
            startForegroundNotification(currentHostAddr, currentIsUsb)
            QuickConnectWidgetProvider.requestWidgetUpdate(this)
            return START_STICKY
        }
        if (intent?.action == ACTION_REMOTE_PLAY_PAUSE || intent?.action == ACTION_MEDIA_PLAY_PAUSE) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopSelf()
                return START_NOT_STICKY
            }
            if (!isStreaming) return START_STICKY
            updateMediaSessionPlaybackState(!remoteMediaPlaying)
            nativeSendMediaCommand(10)
            startForegroundNotification(currentHostAddr, currentIsUsb)
            return START_STICKY
        }
        if (intent?.action == ACTION_MEDIA_PREV) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopSelf()
                return START_NOT_STICKY
            }
            if (!isStreaming) return START_STICKY
            nativeSendMediaCommand(12)
            return START_STICKY
        }
        if (intent?.action == ACTION_MEDIA_NEXT) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopSelf()
                return START_NOT_STICKY
            }
            if (!isStreaming) return START_STICKY
            nativeSendMediaCommand(11)
            return START_STICKY
        }

        val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
        val hostAddr = intent?.getStringExtra("HOST_ADDR")
            ?: prefs.getString("last_host_addr", "192.168.42.129:65530")
            ?: "192.168.42.129:65530"
        // `getBooleanExtra(..., false)` returns false, not null, when the
        // extra is absent, so an Elvis fallback would never run. Check for the
        // extra explicitly so manual entry, QR scans and the quick-settings
        // tile still get USB auto-detection.
        val isUsb = intent?.let {
            if (it.hasExtra("IS_USB")) {
                it.getBooleanExtra("IS_USB", false)
            } else {
                isUsbHost(hostAddr)
            }
        } ?: isUsbHost(hostAddr)
        val isLoopback = isLoopbackHost(hostAddr) || MainActivity.isLoopbackAddress(hostAddr)
        if (!isLoopback &&
            Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(this)
        ) {
            isClientConnecting = false
            val errMsg = "Local Network permission is required for Wi-Fi streaming."
            if (!isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopStreamAndService()
                broadcastStreamState(false, errMsg)
                return START_NOT_STICKY
            }
            broadcastStreamState(false, errMsg)
            return START_STICKY
        }
        val gainDb = intent?.getFloatExtra("GAIN_DB", prefs.getFloat("gain_db", 0.0f)) ?: 0.0f
        val pin = intent?.getStringExtra("PIN") ?: HostPinStore.getPin(prefs, hostAddr)
        val prevHostAddr = currentHostAddr
        val prevIsUsb = currentIsUsb
        val prevActiveHostAddr = activeHostAddr
        val prevActiveStreamIsUsb = activeStreamIsUsb
        val prevDolbyEffects = dolbyEffects
        val prevGainDb = currentGainDb
        val prevLocallyMuted = isLocallyMuted
        val prevLostAudioFocus = lostAudioFocus
        val prevFocusAttenuated = focusAttenuated
        dolbyEffects = prefs.getBoolean("dolby_fx", false)
        currentGainDb = gainDb
        currentHostAddr = hostAddr
        currentIsUsb = isUsb
        activeStreamIsUsb = isUsb
        activeHostAddr = hostAddr
        isLocallyMuted = false
        lostAudioFocus = false
        focusAttenuated = false
        resetProtocolMismatchState()
        idleDtxWifiRelaxed = false
        isClientConnecting = true
        QuickConnectWidgetProvider.requestWidgetUpdate(this)
        QuickConnectTileService.requestTileUpdate(this, immediate = true)

        setupHardwareBluetoothMediaSession()
        if (!startForegroundNotification(hostAddr, isUsb)) {
            isClientConnecting = false
            val errMsg = "Unable to start foreground audio service (Android background restriction)"
            mediaSession?.isActive = false
            mediaSession?.release()
            mediaSession = null
            if (!isPartyCasting && !projectionActive && !micCaptureActive) {
                stopStreamAndService()
                broadcastStreamState(false, errMsg)
                return START_NOT_STICKY
            }
            dolbyEffects = prevDolbyEffects
            currentGainDb = prevGainDb
            currentHostAddr = prevHostAddr
            currentIsUsb = prevIsUsb
            activeHostAddr = prevActiveHostAddr
            activeStreamIsUsb = prevActiveStreamIsUsb
            isLocallyMuted = prevLocallyMuted
            lostAudioFocus = prevLostAudioFocus
            focusAttenuated = prevFocusAttenuated
            startForegroundNotification(currentHostAddr, currentIsUsb)
            broadcastStreamState(false, errMsg)
            return START_STICKY
        }
        acquireRealtimeHardwareLocks()
        requestAudioFocus(dolbyEffects)
        startBluetoothRouteMonitoring()
        startNetworkMonitoring()
        registerBecomingNoisyReceiver()

        if (!screenWakeReceiverRegistered) {
            try {
                val wakeFilter = IntentFilter().apply {
                    addAction(Intent.ACTION_SCREEN_ON)
                    addAction(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        addAction(PowerManager.ACTION_DEVICE_LIGHT_IDLE_MODE_CHANGED)
                    }
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    registerReceiver(
                        screenWakeReceiver,
                        wakeFilter,
                        Context.RECEIVER_NOT_EXPORTED
                    )
                } else {
                    @Suppress("DEPRECATION")
                    registerReceiver(screenWakeReceiver, wakeFilter)
                }
                screenWakeReceiverRegistered = true
            } catch (_: Exception) {}
        }

        // Snapshot saved DSP, gaming-lock, preset, quality, and bitrate settings
        // before spawning the native RX thread so connect, reconnect, and
        // QuickConnectTile launches never desync host and UI.
        val bassDb = prefs.getFloat("bass_db", 0.0f)
        val vocalDb = prefs.getFloat("vocal_db", 0.0f)
        val trebleDb = prefs.getFloat("treble_db", 0.0f)
        val channelRole = prefs.getInt("channel_role", 0)
        val crossfeed = prefs.getBoolean("crossfeed", false)
        val nightMode = prefs.getBoolean("night_mode", false)
        // Connect host-authoritatively: do not push stale local stream_preset,
        // quality_mode, gaming_lock, or target_bitrate_kbps onto the PC host on
        // join. The host immediately sends its authoritative ASULHST3 state, and
        // any mid-session tap on Android still updates the host live.

        // Creating the native AAudio client blocks while the stream is
        // negotiated. The foreground notification is already up (synchronously,
        // on main), so the blocking work can safely move to the engine thread.
        val preserveStartupPrefs =
            intent?.getBooleanExtra(EXTRA_PRESERVE_STARTUP_PREFS, false) ?: false
        val gen = connectGen.incrementAndGet()
        runOnEngine {
            if (!preserveStartupPrefs) {
                runCatching {
                    nativeSetStartupPreferences(0, 0, 0)
                }
            }
            val started = runCatching {
                nativeStartClientConfigured(
                    hostAddr,
                    isUsb,
                    gainDb,
                    pin,
                    dolbyEffects,
                    bassDb,
                    vocalDb,
                    trebleDb,
                    channelRole,
                    crossfeed,
                    nightMode,
                    false
                )
            }.getOrDefault(false)
            mainHandler.post {
                handleClientStartResult(
                    started,
                    hostAddr,
                    gen,
                    prevHostAddr,
                    prevIsUsb,
                    prevActiveHostAddr
                )
            }
        }
        return START_STICKY
    }

    /** Called on the main looper after the blocking native client start finishes. */
    private fun handleClientStartResult(
        started: Boolean,
        hostAddr: String,
        gen: Long,
        prevHostAddr: String,
        prevIsUsb: Boolean,
        prevActiveHostAddr: String
    ) {
        // A teardown or a newer connect may have happened while JNI was blocking.
        if (serviceDestroyed || gen != connectGen.get()) return
        isClientConnecting = false
        isStreaming = started
        if (!started) {
            activeStreamIsUsb = false
            activeHostAddr = ""
            syncScannerPauseState(this)
            // Stop any previously-running ClientEngine (e.g. if the user tried
            // switching to an invalid host address while Party/Mic was active,
            // `android_start_stream` returned Err before stopping the old client).
            resetProtocolMismatchState()
            releaseClientPlaybackResources(keepMicMonitoring = micCaptureActive)
            runOnEngine {
                if (gen == connectGen.get()) {
                    nativeStopClient()
                }
            }
            if (!isPartyCasting && !projectionActive && !micCaptureActive) {
                // stopStreamAndService() emits a clean false state; send the
                // error AFTER teardown so the Snackbar text is not overwritten.
                stopStreamAndService()
                broadcastStreamState(
                    false,
                    "Unable to connect to $hostAddr (check IP, firewall, or USB)"
                )
                return
            }
            // nativeStopClient() stopped any previously active PC stream, so
            // activeHostAddr/activeStreamIsUsb stay cleared. Only restore
            // currentHostAddr if it was not pointing at that stopped PC host.
            if (prevActiveHostAddr.isEmpty()) {
                currentHostAddr = prevHostAddr
                currentIsUsb = prevIsUsb
            } else if (prevHostAddr != prevActiveHostAddr) {
                currentHostAddr = prevHostAddr
                currentIsUsb = false
            } else {
                currentHostAddr = when {
                    isPartyCasting -> "Party Audio Broadcast"
                    micCaptureActive -> micTargetAddr
                    else -> ""
                }
                currentIsUsb = if (!isPartyCasting && micCaptureActive) micIsUsb else false
            }
            startForegroundNotification(currentHostAddr, currentIsUsb)
            broadcastStreamState(
                false,
                "Unable to connect to $hostAddr (check IP, firewall, or USB)"
            )
            return
        }
        broadcastStreamState(true, null)
        // Refresh notification now that `isStreaming == true` so PC Stream
        // controls (Pause PC / Mute / Disconnect) appear even if Party/Mic was
        // already running before the stream connected.
        startForegroundNotification(currentHostAddr, currentIsUsb)
        syncScannerPauseState(this)
        scheduleSilenceWatchdog()
        scheduleMetadataPoll()
        // Re-apply the active Bluetooth route delay now that the native
        // ClientEngine exists, and refresh DSP prefs in case the user adjusted
        // controls while the AAudio open was blocking.
        reportBluetoothRoute(forceSync = true)
        applyDspFromPrefs(gamingLock = liveGamingLockFromTelemetry())
        refreshAdpfHintSession()
        scheduleAdpfRefresh()
    }

    /**
     * Updates the active [MediaSession] "Now Playing" title/artist metadata and
     * playback state, refreshing the lock-screen [Notification.MediaStyle]
     * transport notification cleanly while deduping identical updates and
     * throttling rapid bursts.
     */
    internal fun liveGamingLockFromTelemetry(): Boolean {
        val raw = runCatching { nativeGetTelemetry() }.getOrNull() ?: return false
        val hostPacked = if (raw.size > 28) raw[28] else 0L
        return hostPacked != 0L && (((hostPacked ushr 12) and 1L) != 0L)
    }

    internal fun applyDspFromPrefs(gamingLock: Boolean = false) {
        runCatching {
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            AudioEngineService.nativeConfigureDsp(
                prefs.getFloat("bass_db", 0.0f),
                prefs.getFloat("vocal_db", 0.0f),
                prefs.getFloat("treble_db", 0.0f),
                prefs.getInt("channel_role", 0),
                prefs.getBoolean("crossfeed", false),
                prefs.getBoolean("night_mode", false),
                gamingLock,
                prefs.getBoolean("dolby_fx", dolbyEffects)
            )
        }
    }

    override fun onAudioFocusChange(focusChange: Int) {
        val focusLabel = when (focusChange) {
            AudioManager.AUDIOFOCUS_GAIN -> "GAIN"
            AudioManager.AUDIOFOCUS_LOSS -> "LOSS"
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> "LOSS_TRANSIENT"
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> "LOSS_TRANSIENT_CAN_DUCK"
            else -> "OTHER($focusChange)"
        }
        runCatching {
            nativeLogEvent(
                if (focusChange == AudioManager.AUDIOFOCUS_GAIN) 0 else 1,
                "audio-focus",
                "Audio focus change: $focusLabel"
            )
        }
        if (focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT ||
            focusChange == AudioManager.AUDIOFOCUS_LOSS ||
            focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK
        ) {
            lostAudioFocus = true
        }
        if (focusChange == AudioManager.AUDIOFOCUS_GAIN) {
            focusAttenuated = false
        }
        if (isLocallyMuted) {
            // Never unmute a user-muted or headphone-unplugged stream when a
            // transient notification finishes and returns AUDIOFOCUS_GAIN.
            return
        }
        val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
        val liveGainDb = prefs.getFloat("gain_db", currentGainDb)
        currentGainDb = liveGainDb
        when (focusChange) {
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                focusAttenuated = true
                nativeSetGainDb(-96.0f) // Auto-mute during phone call
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                // Permanent loss outlives the focus transition: keep the mute
                // sticky so a later AUDIOFOCUS_GAIN cannot silently unmute us.
                focusAttenuated = false
                isLocallyMuted = true
                nativeSetGainDb(-96.0f)
                if (foregroundStarted) {
                    startForegroundNotification(currentHostAddr, currentIsUsb)
                }
                QuickConnectWidgetProvider.requestWidgetUpdate(this)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                focusAttenuated = true
                nativeSetGainDb((liveGainDb - 12.0f).coerceAtLeast(-96.0f))
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                focusAttenuated = false
                nativeSetGainDb(liveGainDb)
                val shouldReclaim = lostAudioFocus && isStreaming && !dolbyEffects
                lostAudioFocus = false
                if (shouldReclaim) {
                    runCatching { nativeRequestExclusiveMmapReclaim() }
                }
            }
        }
    }

    /** Run a blocking engine call off the main thread, tolerating shutdown. */
    internal fun runOnEngine(block: () -> Unit) {
        runCatching {
            engineExecutor.execute {
                try {
                    block()
                } catch (_: Exception) {
                }
            }
        }
    }

    internal fun registerBecomingNoisyReceiver() {
        if (noisyReceiverRegistered) return
        try {
            val noisyFilter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(
                    becomingNoisyReceiver,
                    noisyFilter,
                    Context.RECEIVER_NOT_EXPORTED
                )
            } else {
                @Suppress("DEPRECATION")
                registerReceiver(becomingNoisyReceiver, noisyFilter)
            }
            noisyReceiverRegistered = true
        } catch (_: Exception) {}
    }

    internal fun unregisterBecomingNoisyReceiver() {
        if (!noisyReceiverRegistered) return
        try {
            unregisterReceiver(becomingNoisyReceiver)
        } catch (_: Exception) {}
        noisyReceiverRegistered = false
    }

    internal fun unregisterRouteAndNoisyMonitoring() {
        audioDeviceCallback?.let { callback ->
            try {
                val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
                am.unregisterAudioDeviceCallback(callback)
            } catch (_: Exception) {
            }
        }
        audioDeviceCallback = null
        mainHandler.removeCallbacks(btRouteRecheckRunnable)
        mainHandler.removeCallbacks(btRoutePollRunnable)
        lastServiceOutputRouteName = null
        unregisterBecomingNoisyReceiver()
    }

    /**
     * Stopping an FGS that never reached startForeground() violates the
     * foreground-service contract, so publish a minimal notification first.
     */
    private fun releaseClientPlaybackResources(
        keepMicMonitoring: Boolean = false,
        forceStopNetworkMonitoring: Boolean = false
    ) {
        focusRequest?.let { audioManager?.abandonAudioFocusRequest(it) }
        focusRequest = null
        lostAudioFocus = false
        focusAttenuated = false
        if (!keepMicMonitoring) {
            unregisterRouteAndNoisyMonitoring()
        }
        stopMetadataPoll()
        audioManager = null
        val keepWifiMonitoring = !forceStopNetworkMonitoring &&
            (isPartyCasting || (isPhoneMicActive && !micIsUsb))
        if (!keepWifiMonitoring) {
            stopNetworkMonitoring()
        }
        if (screenWakeReceiverRegistered) {
            try {
                unregisterReceiver(screenWakeReceiver)
            } catch (_: Exception) {}
            screenWakeReceiverRegistered = false
        }
        mainHandler.removeCallbacks(metadataNotificationRefreshRunnable)
        currentTrackTitle = ""
        currentTrackArtist = ""
        activeTrackTitle = ""
        activeTrackArtist = ""
        lastMetadataNotificationRefreshElapsedMs = 0L
        mediaSession?.isActive = false
        mediaSession?.release()
        mediaSession = null
    }

    internal fun stopStreamAndService(stopStartId: Int? = null) {
        if (serviceStopped) {
            if (stopStartId != null) {
                runCatching { stopForeground(STOP_FOREGROUND_REMOVE) }
                runCatching { stopSelf(stopStartId) }
                runCatching { stopSelf() }
            }
            return
        }
        serviceStopped = true
        // Invalidate any in-flight native-start postback before teardown.
        val cGen = connectGen.incrementAndGet()
        val mGen = micGen.incrementAndGet()
        // Drop the caster before stopping the foreground service so a late
        // projection callback cannot re-enter teardown.
        val caster = activeCaster
        activeCaster = null
        projectionActive = false
        activePartyPin = ""
        isPartyCastMuted = false
        isMicMuted = false
        isLocallyMuted = false
        remoteMediaPlaying = true
        resetProtocolMismatchState()
        runCatching { nativeSetPartyCastMuted(false) }
        partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
        applyLocalPartySpeakerMute(false)
        caster?.stopCastingAsync()
        releaseClientPlaybackResources(forceStopNetworkMonitoring = true)
        // Process-wide single-thread executor + generation guard ensures a
        // rapid Service destroy/recreate can NEVER let Instance #1's async
        // teardown kill Instance #2's freshly started Rust engine.
        runOnEngine {
            caster?.stopCasting()
            if (mGen == micGen.get()) nativeStopPhoneMic()
            if (cGen == connectGen.get()) nativeStopClient()
        }
        isClientConnecting = false
        isStreaming = false
        activeStreamIsUsb = false
        activeHostAddr = ""
        syncScannerPauseState(this)
        sleepDeadlineElapsedMs = 0L
        sleepHandler.removeCallbacks(sleepTickRunnable)
        stopSilenceWatchdog()
        broadcastSleepTimer(0)
        broadcastStreamState(false, null)
        micCaptureActive = false
        micTargetAddr = ""
        micIsUsb = false
        idleDtxWifiRelaxed = false
        broadcastPartyCastState(false)
        broadcastPhoneMicState(false)
        foregroundStarted = false
        adpfHandler.removeCallbacks(adpfRefreshRunnable)
        closeAdpfHintSession()
        stopThermalMonitoring()
        syncServiceMulticastLock(false)
        runCatching { wifiLock?.let { if (it.isHeld) it.release() } }
        runCatching { highPerfWifiLock?.let { if (it.isHeld) it.release() } }
        runCatching { wakeLock?.let { if (it.isHeld) it.release() } }
        runCatching { stopForeground(STOP_FOREGROUND_REMOVE) }
        if (stopStartId != null) {
            runCatching { stopSelf(stopStartId) }
        }
        stopSelf()
    }

    /**
     * Android 15+ (API 35+) foreground-service timeout hook.
     * Gracefully tears down active capture, broadcast, mic, and listen loops,
     * releases wake/Wi-Fi locks and FGS state, and stops the service for
     * [startId] so the system never raises ForegroundServiceDidNotStopInTimeException.
     */
    @RequiresApi(Build.VERSION_CODES.VANILLA_ICE_CREAM)
    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(
            "AudioEngineService",
            "Foreground service timeout (startId=$startId, fgsType=$fgsType) — stopping cleanly"
        )
        runCatching {
            nativeLogEvent(
                1,
                "fgs",
                "Foreground service timeout (startId=$startId, fgsType=$fgsType) — stopping cleanly"
            )
        }
        stopStreamAndService(stopStartId = startId)
    }

    override fun onDestroy() {
        serviceDestroyed = true
        syncServiceMulticastLock(false)
        if (activeService === this) {
            activeService = null
        }
        stopStreamAndService()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}

internal fun shouldRelaxIdleDtxWifi(silenceSec: Long, serverDtxSilent: Long): Boolean =
    silenceSec >= 15L && serverDtxSilent != 0L
