package com.audioshare.ultra.service

import android.app.*
import android.content.BroadcastReceiver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PerformanceHintManager
import android.os.PowerManager
import android.os.SystemClock
import android.provider.MediaStore
import android.util.Log
import android.view.KeyEvent
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.R
import com.audioshare.ultra.ui.AudioOutputRoute
import com.audioshare.ultra.ui.HostPinStore
import com.audioshare.ultra.ui.RouteAudioProfile
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

sealed interface SnapshotExportResult {
    data class Success(val path: String) : SnapshotExportResult
    data object EmptyBuffer : SnapshotExportResult
    data class Error(val message: String) : SnapshotExportResult
}

/**
 * Immutable snapshot of core AudioEngineService session and control state.
 * Exposed via [AudioEngineService.sessionStateFlow] as the single source of truth
 * while legacy individual companion properties and flows remain delegated.
 */
data class ServiceSessionState(
    val isStreaming: Boolean = false,
    val isClientConnecting: Boolean = false,
    val isPartyCasting: Boolean = false,
    val isPartyCastStarting: Boolean = false,
    val isPhoneMicActive: Boolean = false,
    val sleepRemainingMinutes: Int = 0,
    val isLocallyMuted: Boolean = false,
    val isMicMuted: Boolean = false,
    val isRemotePlaying: Boolean = true,
    val hasLegacyV2Mismatch: Boolean = false
)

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
            private set(value) {
                if (_sessionStateFlow.value.isPartyCasting != value) {
                    updateSessionState { it.copy(isPartyCasting = value) }
                }
            }

        var isPartyCastStarting: Boolean
            get() = _sessionStateFlow.value.isPartyCastStarting
            private set(value) {
                if (_sessionStateFlow.value.isPartyCastStarting != value) {
                    updateSessionState { it.copy(isPartyCastStarting = value) }
                }
            }

        @Volatile
        var activePartyPin: String = ""
            private set

        var isPhoneMicActive: Boolean
            get() = _sessionStateFlow.value.isPhoneMicActive
            private set(value) {
                if (_sessionStateFlow.value.isPhoneMicActive != value) {
                    updateSessionState { it.copy(isPhoneMicActive = value) }
                }
            }

        var sleepRemainingMinutes: Int
            get() = _sessionStateFlow.value.sleepRemainingMinutes
            private set(value) {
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

        @Volatile
        var protocolMismatchCount: Long = 0L
            private set

        @Volatile
        var activeStreamIsUsb: Boolean = false
            private set

        @Volatile
        var activeHostAddr: String = ""
            private set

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
                protocolMismatchCount += 1L
            }
            if (hasLegacyV2Mismatch != mismatch) {
                hasLegacyV2Mismatch = mismatch
            }
        }

        fun resetProtocolMismatchState() {
            protocolMismatchCount = 0L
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
        private val micGen = java.util.concurrent.atomic.AtomicLong(0)
        private val pingChimePlaying = java.util.concurrent.atomic.AtomicBoolean(false)

        private val MEDIA_MUSIC_ATTRS: AudioAttributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()

        @Volatile
        private var outputLatencyMethodResolved: Boolean = false
        @Volatile
        private var cachedOutputLatencyMethod: java.lang.reflect.Method? = null

        private fun resolveOutputLatencyMethod(am: AudioManager): java.lang.reflect.Method? {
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
        external fun nativeSendMediaCommand(cmdCode: Int)

        /** Map persisted `quality_mode` preference (0..4) to wire command (1..5). */
        fun qualityModeToMediaCmd(mode: Int): Int = when (mode) {
            0 -> 1 // Auto
            1 -> 2 // 16-Bit Lossless
            2 -> 3 // Gaming (Opus)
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

        /**
         * Plays a brief 1 kHz calibration chime on the local speaker/headset so the
         * user can identify this phone in the 2D Spatial Room Stage sheet.
         * Invokes the native Rust DSP ping generator first when a client stream is
         * active, falling back to a lightweight Android AudioTrack tone otherwise.
         */
        fun triggerPingChime(): Boolean {
            if (runCatching { nativeTriggerPingChime() }.getOrDefault(false)) {
                return true
            }
            if (!pingChimePlaying.compareAndSet(false, true)) {
                return true
            }
            return runCatching {
                kotlin.concurrent.thread(name = "as-ultra-ping-chime", isDaemon = true) {
                    try {
                        val sampleRate = 48_000
                        val durationMs = 180
                        val numSamples = (sampleRate * durationMs) / 1000
                        val pcm = ShortArray(numSamples)
                        val freqHz = 1000.0
                        val fadeSamples = (sampleRate * 15) / 1000
                        for (i in 0 until numSamples) {
                            val env = when {
                                i < fadeSamples -> i.toDouble() / fadeSamples
                                i > numSamples - fadeSamples -> (numSamples - i).toDouble() / fadeSamples
                                else -> 1.0
                            }
                            val sample = kotlin.math.sin(2.0 * kotlin.math.PI * freqHz * i / sampleRate)
                            pcm[i] = (sample * env * 12_000.0).toInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt()).toShort()
                        }
                        val attrs = AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                            .build()
                        val format = android.media.AudioFormat.Builder()
                            .setEncoding(android.media.AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(sampleRate)
                            .setChannelMask(android.media.AudioFormat.CHANNEL_OUT_MONO)
                            .build()
                        val minBuf = android.media.AudioTrack.getMinBufferSize(
                            sampleRate,
                            android.media.AudioFormat.CHANNEL_OUT_MONO,
                            android.media.AudioFormat.ENCODING_PCM_16BIT
                        ).coerceAtLeast(pcm.size * 2)
                        val track = android.media.AudioTrack.Builder()
                            .setAudioAttributes(attrs)
                            .setAudioFormat(format)
                            .setBufferSizeInBytes(minBuf)
                            .setTransferMode(android.media.AudioTrack.MODE_STATIC)
                            .build()
                        try {
                            if (track.state == android.media.AudioTrack.STATE_INITIALIZED) {
                                track.write(pcm, 0, pcm.size)
                                track.play()
                                Thread.sleep((durationMs + 40).toLong())
                            }
                        } finally {
                            runCatching { track.stop() }
                            runCatching { track.release() }
                        }
                    } catch (_: Throwable) {
                    } finally {
                        pingChimePlaying.set(false)
                    }
                }
                true
            }.onFailure {
                pingChimePlaying.set(false)
            }.getOrDefault(false)
        }

        /**
         * Exports the last 30 seconds of rolling PCM16 stereo audio from the active
         * native client ring buffer to `Music/AudioShareUltra/audioshare_replay_<ts>.wav`
         * via MediaStore on Android 10+ (API 29+), or to app-specific external Music
         * storage (falling back to cacheDir) on older API levels.
         *
         * Returns a user-friendly display path on success, or `null` when no active
         * audio buffer is available or export fails.
         */
        fun exportSnapshotWav(context: Context): SnapshotExportResult {
            return try {
                val wavBytes = nativeExportSnapshotWav()
                if (wavBytes == null) {
                    runCatching {
                        nativeLogEvent(2, "snapshot-wav", "30s replay snapshot export failed (native allocation returned null)")
                    }
                    return SnapshotExportResult.Error("Out of memory while exporting 30s WAV snapshot")
                }
                if (wavBytes.isEmpty()) {
                    runCatching {
                        nativeLogEvent(0, "snapshot-wav", "30s replay snapshot skipped (no active stream or empty buffer)")
                    }
                    return SnapshotExportResult.EmptyBuffer
                }
                val fileName = "audioshare_replay_${System.currentTimeMillis()}.wav"
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    val resolver = context.contentResolver
                    val relativePath = "${Environment.DIRECTORY_MUSIC}/AudioShareUltra"
                    val values = ContentValues().apply {
                        put(MediaStore.Audio.Media.DISPLAY_NAME, fileName)
                        put(MediaStore.Audio.Media.MIME_TYPE, "audio/wav")
                        put(MediaStore.Audio.Media.RELATIVE_PATH, relativePath)
                        put(MediaStore.Audio.Media.IS_PENDING, 1)
                    }
                    val uri = resolver.insert(MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, values)
                        ?: throw java.io.IOException("MediaStore insert returned null")
                    try {
                        val outStream = resolver.openOutputStream(uri)
                            ?: throw java.io.IOException("Failed to open MediaStore output stream")
                        outStream.use { stream ->
                            stream.write(wavBytes)
                            stream.flush()
                        }
                        val publishValues = ContentValues().apply {
                            put(MediaStore.Audio.Media.IS_PENDING, 0)
                        }
                        resolver.update(uri, publishValues, null, null)
                    } catch (e: Exception) {
                        runCatching { resolver.delete(uri, null, null) }
                        throw e
                    }
                    val displayPath = "Music/AudioShareUltra/$fileName"
                    runCatching {
                        nativeLogEvent(0, "snapshot-wav", "Saved 30s WAV snapshot (${wavBytes.size} bytes) -> $displayPath")
                    }
                    SnapshotExportResult.Success(displayPath)
                } else {
                    val baseDir = context.getExternalFilesDir(Environment.DIRECTORY_MUSIC) ?: context.cacheDir
                    val outDir = java.io.File(baseDir, "AudioShareUltra")
                    outDir.mkdirs()
                    val outFile = java.io.File(outDir, fileName)
                    outFile.writeBytes(wavBytes)
                    runCatching {
                        nativeLogEvent(0, "snapshot-wav", "Saved 30s WAV snapshot (${wavBytes.size} bytes) -> ${outFile.absolutePath}")
                    }
                    SnapshotExportResult.Success(outFile.absolutePath)
                }
            } catch (err: Throwable) {
                val msg = err.message?.takeIf { it.isNotBlank() } ?: err.javaClass.simpleName
                runCatching {
                    nativeLogEvent(1, "snapshot-wav", "30s replay snapshot export failed: $msg")
                }
                SnapshotExportResult.Error(msg)
            }
        }
    }

    private var wifiLock: WifiManager.WifiLock? = null
    private var highPerfWifiLock: WifiManager.WifiLock? = null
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

    private var wakeLock: PowerManager.WakeLock? = null
    private var perfHintSession: PerformanceHintManager.Session? = null
    private var thermalStatusListener: PowerManager.OnThermalStatusChangedListener? = null
    @Volatile
    private var thermalThrottled: Boolean = false
    private var lastAdpfPlcCount: Long = -1L
    private var audioManager: AudioManager? = null
    private var focusRequest: AudioFocusRequest? = null
    private var mediaSession: MediaSession? = null
    private var currentTrackTitle: String = ""
    private var currentTrackArtist: String = ""
    private var lastMetadataNotificationRefreshElapsedMs: Long = 0L
    private val metadataNotificationRefreshRunnable = Runnable {
        if (!serviceDestroyed && !serviceStopped && foregroundStarted && (isStreaming || isClientConnecting)) {
            lastMetadataNotificationRefreshElapsedMs = SystemClock.elapsedRealtime()
            startForegroundNotification(currentHostAddr, currentIsUsb)
        }
    }
    private var audioDeviceCallback: AudioDeviceCallback? = null
    // Re-check 350 ms after device add/remove (AudioFlinger often updates
    // getAudioDevicesForAttributes after the callback fires) and poll every
    // 5 s while streaming to catch OS Media Output switches where no device
    // is added or removed.
    private val btRouteRecheckRunnable = Runnable {
        if (!serviceDestroyed && !serviceStopped && audioDeviceCallback != null) {
            reportBluetoothRoute()
        }
    }
    private val btRoutePollRunnable = object : Runnable {
        override fun run() {
            if (serviceDestroyed || serviceStopped || audioDeviceCallback == null) return
            reportBluetoothRoute()
            mainHandler.postDelayed(this, 5000L)
        }
    }
    private var currentGainDb = 0.0f
    private var isLocallyMuted: Boolean = false
        set(value) {
            field = value
            isLocallyMutedState = value
        }
    // Last value handed to native A/V sync. Device callbacks can re-report the
    // same route repeatedly; log only real transitions to keep the report useful.
    private var lastReportedBtDelayMs: Int = -1
    private var lastReportedBtRouteMode: String = ""
    private var lastServiceOutputRouteName: String? = null
    private var currentHostAddr: String = ""
    @Volatile
    private var currentIsUsb: Boolean = false
    private var micTargetAddr: String = ""
    @Volatile
    private var micIsUsb: Boolean = false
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
                else -> false
            }
            if (!shouldRebind) return
            val nowMs = SystemClock.elapsedRealtime()
            if (nowMs - lastWakeRebindElapsedMs < 1500L) return
            lastWakeRebindElapsedMs = nowMs
            runCatching {
                nativeLogEvent(1, "net-roam", "Wake/Doze exit ($action) — triggering socket rebind")
                nativeTriggerSocketRebind()
            }
        }
    }
    private var remoteMediaPlaying: Boolean = true
        set(value) {
            field = value
            isRemotePlayingState = value
        }
    // Raw low-latency output is the default. `true` opts into the shared
    // mixer so OEM post-processing (Dolby Atmos, Dirac, system EQ) applies.
    private var dolbyEffects: Boolean = false
    // Tracks whether audio focus was interrupted (call / notification / loss)
    // so regaining focus triggers one bounded Exclusive MMAP reclaim attempt
    // if AAudio was kicked down to the shared mixer.
    private var lostAudioFocus: Boolean = false
    // Tracks whether playback gain is currently muted (-96 dB) or ducked (-12 dB)
    // due to AUDIOFOCUS_LOSS_TRANSIENT / AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK so
    // turning Exclusive Audio Focus OFF mid-call/duck restores liveGainDb cleanly.
    private var focusAttenuated: Boolean = false
        set(value) {
            field = value
            isFocusAttenuatedState = value
        }
    // Only microphone / internal-audio capture may declare the MICROPHONE
    // foreground-service type. Plain playback must never request it.
    private var micCaptureActive: Boolean = false
    // Internal-audio playback capture is a mediaProjection foreground
    // service, not a microphone one.
    private var projectionActive: Boolean = false
        set(value) {
            field = value
            isPartyCastStarting = value && !isPartyCasting
        }
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile
    private var lastActiveNetworkHandle: Long = -1L
    @Volatile
    private var lastNetworkLinkAddresses: Set<String> = emptySet()
    @Volatile
    private var lastLinkChangeRebindElapsedMs: Long = 0L
    private var activeCaster: PhoneAudioCaster? = null
    private var foregroundStarted: Boolean = false
    // Party-only state owned here (not in Compose) so a screen-off / background
    // host never leaves the phone speaker stuck at volume 0 and peer media keys
    // keep working. Default local-speaker mute is ON (party_mute_local = true).
    private var isPartyCastMuted: Boolean = false
    private var isMicMuted: Boolean = false
        set(value) {
            field = value
            isMicMutedState = value
        }
    private var serviceDestroyed: Boolean = false
    private var serviceStopped: Boolean = false
    private var savedPartyMusicVolume: Int = -1
    private val partyMediaHandler = Handler(Looper.getMainLooper())
    // Polls peer remote media commands (10..12) in the Service so friends can
    // control playback even when the Party Host screen is off.
    private val partyMediaPollRunnable = object : Runnable {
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
    private val adpfHandler = Handler(Looper.getMainLooper())
    private val adpfRefreshRunnable = Runnable { refreshAdpfHintSession() }
    private val adpfReportRunnable = object : Runnable {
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
            adpfHandler.postDelayed(this, 1000L)
        }
    }
    private val sleepHandler = Handler(Looper.getMainLooper())
    private val mainHandler = Handler(Looper.getMainLooper())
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
    // rotation and backgrounding: tick every 15 s and stop cleanly once the host
    // telemetry reports >= 300 s of silence, but only for a plain listening
    // session (no party cast, no phone mic). Native telemetry index 6 is the
    // existing host-silence seconds counter.
    private val silenceHandler = Handler(Looper.getMainLooper())
    private val silenceWatchdogRunnable = object : Runnable {
        override fun run() {
            if (!isStreaming && !isPartyCasting && !projectionActive && !isPhoneMicActive) return
            if (isStreaming && !isPartyCasting && !projectionActive && !isPhoneMicActive) {
                val telemetry = runCatching { nativeGetTelemetry() }.getOrNull()
                if (telemetry != null) {
                    updateProtocolMismatchFromTelemetry(telemetry)
                }
                val silenceSec = telemetry?.getOrElse(6) { 0L } ?: 0L
                if (silenceSec >= 300L) {
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    return
                }
            }
            silenceHandler.postDelayed(this, 15_000L)
        }
    }

    private fun scheduleSilenceWatchdog() {
        silenceHandler.removeCallbacks(silenceWatchdogRunnable)
        silenceHandler.postDelayed(silenceWatchdogRunnable, 15_000L)
    }

    private fun stopSilenceWatchdog() {
        silenceHandler.removeCallbacks(silenceWatchdogRunnable)
    }

    // Polls native discovery beacon metadata (`mac|state|title|artist`) for the
    // active PC host while streaming so lock-screen MediaStyle reflects live
    // SMTC/MPRIS2 Now Playing changes promptly without blocking the main thread.
    private val metadataTelemetryBuf = LongArray(TELEMETRY_ARRAY_LEN)
    private val metadataPollRunnable = object : Runnable {
        override fun run() {
            if (serviceDestroyed || !isStreaming) return
            val hostAddr = currentHostAddr
            if (hostAddr.isNotBlank()) {
                runOnEngine {
                    if (runCatching { nativeFillTelemetry(metadataTelemetryBuf) }.getOrDefault(false)) {
                        updateLiveLatencyFromTelemetry(metadataTelemetryBuf)
                    }
                    val raw = runCatching { nativeGetDiscoveredHostMetadata(hostAddr) }
                        .getOrNull()
                        .orEmpty()
                    if (raw.isNotEmpty()) {
                        val parts = raw.split('|')
                        val stateStr = parts.getOrNull(1).orEmpty()
                        if (stateStr == "0" || stateStr == "1") {
                            val title = parts.getOrNull(2).orEmpty()
                            val artist = parts.getOrNull(3).orEmpty()
                            val playing = stateStr == "1"
                            mainHandler.post {
                                if (!serviceDestroyed && isStreaming) {
                                    updateNowPlayingMetadata(title, artist, playing)
                                }
                            }
                        }
                    }
                }
            }
            mainHandler.postDelayed(this, 2_000L)
        }
    }

    private fun scheduleMetadataPoll() {
        mainHandler.removeCallbacks(metadataPollRunnable)
        mainHandler.postDelayed(metadataPollRunnable, 500L)
    }

    private fun stopMetadataPoll() {
        mainHandler.removeCallbacks(metadataPollRunnable)
    }

    // Auto-mute if wired headphones are unplugged or Bluetooth earbuds disconnect unexpectedly
    private val becomingNoisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY && !serviceStopped && isStreaming) {
                val stopOnDisconnect = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                    .getBoolean("stop_on_disconnect", true)
                if (!stopOnDisconnect) return
                runCatching {
                    nativeLogEvent(1, "audio-noisy", "Audio becoming noisy - output auto-muted")
                }
                isLocallyMuted = true
                nativeSetGainDb(-96.0f)
                reportBluetoothRoute()
                startForegroundNotification(currentHostAddr, currentIsUsb)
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
            releaseClientPlaybackResources()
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
            // Symmetrically tear down any active or in-flight Party Cast before
            // claiming the shared native transmitter for the hardware phone mic.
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
            val pin = intent.getStringExtra("PIN").orEmpty().trim()
            micTargetAddr = target.ifEmpty { "PC Video-Call Mic" }
            micIsUsb = isUsbHost(target)
            if (!isStreaming && !isClientConnecting) {
                currentHostAddr = micTargetAddr
                currentIsUsb = micIsUsb
            }
            // Phone mic always starts unmuted (decoupled from PC speaker mute).
            isMicMuted = false
            // targetSdk 34 requires the MICROPHONE foreground-service type to
            // be active BEFORE AAudio opens the input. Publish FGS synchronously
            // on main, then serialize native start on `engineExecutor` so it
            // never races `ACTION_STOP_PHONE_MIC` or blocks the UI thread.
            val gen = micGen.incrementAndGet()
            micCaptureActive = true
            if (!startForegroundNotification(
                    currentHostAddr,
                    currentIsUsb,
                    includeMicType = true,
                    includeProjectionType = false
                )
            ) {
                micCaptureActive = false
                micTargetAddr = ""
                micIsUsb = false
                val errMsg = "Unable to start microphone foreground service (Android background or permission restriction)"
                if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive) {
                    ensureForegroundBeforeStop()
                    stopStreamAndService()
                    broadcastPhoneMicState(false, errMsg)
                    return START_NOT_STICKY
                }
                runOnEngine {
                    previousCaster?.stopCasting()
                    if (gen == micGen.get()) {
                        nativeStopPhoneMic()
                    }
                }
                runCatching {
                    startForegroundNotification(
                        currentHostAddr,
                        currentIsUsb,
                        includeMicType = false,
                        includeProjectionType = false
                    )
                }
                releaseWifiLockIfUnused()
                refreshAdpfHintSession()
                broadcastPhoneMicState(false, errMsg)
                return START_STICKY
            }
            acquireRealtimeHardwareLocks()
            runOnEngine {
                previousCaster?.stopCasting()
                if (serviceDestroyed || gen != micGen.get()) return@runOnEngine
                val started = runCatching { nativeStartPhoneMic(target, true, pin) }.getOrDefault(false)
                if (started) {
                    runCatching { nativeSetPartyCastMuted(false) }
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
            return START_STICKY
        }
        if (intent?.action == ACTION_REMOTE_PLAY_PAUSE || intent?.action == ACTION_MEDIA_PLAY_PAUSE) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopSelf()
                return START_NOT_STICKY
            }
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
            nativeSendMediaCommand(12)
            return START_STICKY
        }
        if (intent?.action == ACTION_MEDIA_NEXT) {
            if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) {
                ensureForegroundBeforeStop()
                stopSelf()
                return START_NOT_STICKY
            }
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
        isClientConnecting = true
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
            broadcastStreamState(false, errMsg)
            return START_STICKY
        }
        acquireRealtimeHardwareLocks()
        requestAudioFocus(dolbyEffects)
        startBluetoothRouteMonitoring()
        startNetworkMonitoring()
        if (!noisyReceiverRegistered) {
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

        if (!screenWakeReceiverRegistered) {
            try {
                val wakeFilter = IntentFilter().apply {
                    addAction(Intent.ACTION_SCREEN_ON)
                    addAction(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED)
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
            mainHandler.post { handleClientStartResult(started, hostAddr, gen) }
        }
        return START_STICKY
    }

    /** Called on the main looper after the blocking native client start finishes. */
    private fun handleClientStartResult(started: Boolean, hostAddr: String, gen: Long) {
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
            releaseClientPlaybackResources()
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
    fun updateNowPlayingMetadata(title: String, artist: String, isPlaying: Boolean) {
        val cleanTitle = sanitizeMetadataText(title)
        val cleanArtist = sanitizeMetadataText(artist)
        val playbackStateChanged = isPlaying != remoteMediaPlaying
        if (cleanTitle == currentTrackTitle &&
            cleanArtist == currentTrackArtist &&
            !playbackStateChanged
        ) {
            return
        }
        currentTrackTitle = cleanTitle
        currentTrackArtist = cleanArtist

        val displayTitle = cleanTitle.ifBlank { "AudioShare Ultra" }
        val displayArtist = cleanArtist.ifBlank { "PC Audio" }
        mediaSession?.setMetadata(
            MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, displayTitle)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, displayArtist)
                .build()
        )
        updateMediaSessionPlaybackState(isPlaying)

        if (foregroundStarted && (isStreaming || isClientConnecting)) {
            val nowMs = SystemClock.elapsedRealtime()
            val elapsed = nowMs - lastMetadataNotificationRefreshElapsedMs
            val minRefreshIntervalMs = 250L
            mainHandler.removeCallbacks(metadataNotificationRefreshRunnable)
            if (playbackStateChanged || elapsed >= minRefreshIntervalMs) {
                lastMetadataNotificationRefreshElapsedMs = nowMs
                startForegroundNotification(currentHostAddr, currentIsUsb)
            } else {
                mainHandler.postDelayed(
                    metadataNotificationRefreshRunnable,
                    (minRefreshIntervalMs - elapsed).coerceAtLeast(16L)
                )
            }
        }
    }

    private fun sanitizeMetadataText(raw: String, maxChars: Int = 80): String {
        if (raw.isEmpty() || maxChars <= 0) return ""
        val sb = StringBuilder(raw.length.coerceAtMost(maxChars))
        for (ch in raw) {
            if (!ch.isISOControl() && ch != '|') {
                sb.append(ch)
            }
        }
        val trimmed = sb.toString().trim()
        return if (trimmed.length <= maxChars) trimmed else trimmed.take(maxChars).trimEnd()
    }

    private fun updateMediaSessionPlaybackState(playing: Boolean) {
        remoteMediaPlaying = playing
        mediaSession?.setPlaybackState(
            PlaybackState.Builder()
                .setActions(
                    PlaybackState.ACTION_PLAY or
                        PlaybackState.ACTION_PAUSE or
                        PlaybackState.ACTION_PLAY_PAUSE or
                        PlaybackState.ACTION_SKIP_TO_NEXT or
                        PlaybackState.ACTION_SKIP_TO_PREVIOUS
                )
                .setState(
                    if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
                    0L,
                    1.0f
                )
                .build()
        )
    }

    private fun setupHardwareBluetoothMediaSession() {
        runCatching {
            val mediaStyleEnabled = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                .getBoolean("media_style_notification", true)
            if (!mediaStyleEnabled) {
                mediaSession?.isActive = false
                mediaSession?.release()
                mediaSession = null
                return
            }
            if (mediaSession != null) return
            mediaSession = MediaSession(this, "AudioShareUltraMediaSession").apply {
            setMetadata(
                MediaMetadata.Builder()
                    .putString(
                        MediaMetadata.METADATA_KEY_TITLE,
                        currentTrackTitle.ifBlank { "AudioShare Ultra" }
                    )
                    .putString(
                        MediaMetadata.METADATA_KEY_ARTIST,
                        currentTrackArtist.ifBlank { "PC Audio" }
                    )
                    .build()
            )
            setCallback(object : MediaSession.Callback() {
                override fun onPlay() {
                    updateMediaSessionPlaybackState(true)
                    nativeSendMediaCommand(10)
                    if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                }
                override fun onPause() {
                    updateMediaSessionPlaybackState(false)
                    nativeSendMediaCommand(10)
                    if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                }
                override fun onSkipToNext() { nativeSendMediaCommand(11) }
                override fun onSkipToPrevious() { nativeSendMediaCommand(12) }
                override fun onMediaButtonEvent(mediaButtonIntent: Intent): Boolean {
                    @Suppress("DEPRECATION")
                    val event: KeyEvent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        mediaButtonIntent.getParcelableExtra(Intent.EXTRA_KEY_EVENT, KeyEvent::class.java)
                    } else {
                        mediaButtonIntent.getParcelableExtra(Intent.EXTRA_KEY_EVENT)
                    }
                    if (event?.action == KeyEvent.ACTION_DOWN) {
                        when (event.keyCode) {
                            KeyEvent.KEYCODE_MEDIA_PLAY,
                            KeyEvent.KEYCODE_MEDIA_PAUSE,
                            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> {
                                updateMediaSessionPlaybackState(!remoteMediaPlaying)
                                nativeSendMediaCommand(10)
                                if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                                return true
                            }
                            KeyEvent.KEYCODE_MEDIA_NEXT -> {
                                nativeSendMediaCommand(11)
                                return true
                            }
                            KeyEvent.KEYCODE_MEDIA_PREVIOUS -> {
                                nativeSendMediaCommand(12)
                                return true
                            }
                        }
                    }
                    return super.onMediaButtonEvent(mediaButtonIntent)
                }
            })
            isActive = true
            }
            updateMediaSessionPlaybackState(true)
        }.onFailure { err ->
            Log.w("AudioEngineService", "MediaSession setup skipped: ${err.message}")
            runCatching { mediaSession?.release() }
            mediaSession = null
        }
    }

    /// Report the active Bluetooth route independently of the Compose UI.
    ///
    /// `MainScreen` polls the same route while it is visible, but playback can
    /// be started from the Quick Settings tile, the screen can be off, or
    /// another app can be in front. `AudioDeviceCallback` fires on every route
    /// add/remove, so the A2DP allowance stays correct without the UI.
    private fun startBluetoothRouteMonitoring() {
        if (audioDeviceCallback == null) {
            val callback = object : AudioDeviceCallback() {
                override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>) {
                    reportBluetoothRoute()
                    mainHandler.removeCallbacks(btRouteRecheckRunnable)
                    mainHandler.postDelayed(btRouteRecheckRunnable, 350L)
                }

                override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>) {
                    reportBluetoothRoute()
                    mainHandler.removeCallbacks(btRouteRecheckRunnable)
                    mainHandler.postDelayed(btRouteRecheckRunnable, 350L)
                }
            }
            try {
                val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
                am.registerAudioDeviceCallback(callback, mainHandler)
                audioDeviceCallback = callback
            } catch (_: Exception) {
            }
        }
        reportBluetoothRoute()
        mainHandler.removeCallbacks(btRoutePollRunnable)
        mainHandler.postDelayed(btRoutePollRunnable, 5000L)
    }

    private fun networkHandleOf(network: Network): Long =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            network.networkHandle
        } else {
            network.hashCode().toLong()
        }

    private fun extractNonLoopbackLinkAddresses(linkProperties: LinkProperties?): Set<String> {
        if (linkProperties == null) return emptySet()
        return linkProperties.linkAddresses
            .mapNotNull { linkAddr ->
                val addr = linkAddr.address ?: return@mapNotNull null
                if (addr.isLoopbackAddress) return@mapNotNull null
                addr.hostAddress?.takeIf { host -> host.isNotBlank() && !isLoopbackHost(host) }
            }
            .toSet()
    }

    private fun hasActiveWifiAudioSession(): Boolean =
        (isStreaming && !currentIsUsb) || (isPhoneMicActive && !micIsUsb) || isPartyCasting

    private fun startNetworkMonitoring() {
        if (networkCallback != null) return
        runCatching {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
            val request = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .build()
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    val handle = networkHandleOf(network)
                    val currentAddresses = runCatching {
                        extractNonLoopbackLinkAddresses(cm.getLinkProperties(network))
                    }.getOrDefault(emptySet())
                    if (lastActiveNetworkHandle != -1L && lastActiveNetworkHandle != handle) {
                        lastLinkChangeRebindElapsedMs = SystemClock.elapsedRealtime()
                        runCatching {
                            nativeLogEvent(
                                1,
                                "net-roam",
                                "Network changed/roamed (handle=$handle) — triggering <50ms socket rebind"
                            )
                            if (hasActiveWifiAudioSession()) {
                                nativeTriggerSocketRebind()
                            }
                        }
                        mainHandler.post {
                            if (!serviceDestroyed && isStreaming) {
                                reportBluetoothRoute()
                                if (!dolbyEffects) {
                                    runCatching { nativeRequestExclusiveMmapReclaim() }
                                }
                            }
                        }
                    }
                    lastActiveNetworkHandle = handle
                    lastNetworkLinkAddresses = currentAddresses
                }

                override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                    val handle = networkHandleOf(network)
                    val currentAddresses = extractNonLoopbackLinkAddresses(linkProperties)
                    val previousAddresses = lastNetworkLinkAddresses
                    val isTrackedNetwork = (handle == lastActiveNetworkHandle) || previousAddresses.isNotEmpty()
                    if (currentAddresses.isNotEmpty() && previousAddresses != currentAddresses) {
                        lastNetworkLinkAddresses = currentAddresses
                        if (isTrackedNetwork && previousAddresses.isNotEmpty()) {
                            val nowMs = SystemClock.elapsedRealtime()
                            if (!serviceDestroyed &&
                                (nowMs - lastLinkChangeRebindElapsedMs) >= 1000L &&
                                hasActiveWifiAudioSession()
                            ) {
                                lastLinkChangeRebindElapsedMs = nowMs
                                runCatching {
                                    nativeLogEvent(
                                        1,
                                        "net-roam",
                                        "Wi-Fi link addresses changed on mesh/BSSID roam (handle=$handle) — triggering <50ms socket rebind"
                                    )
                                    nativeTriggerSocketRebind()
                                }
                                mainHandler.post {
                                    if (!serviceDestroyed && isStreaming) {
                                        reportBluetoothRoute()
                                        if (!dolbyEffects) {
                                            runCatching { nativeRequestExclusiveMmapReclaim() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if (lastActiveNetworkHandle == -1L) {
                        lastActiveNetworkHandle = handle
                    }
                }

                override fun onLost(network: Network) {
                    val handle = networkHandleOf(network)
                    if (handle == lastActiveNetworkHandle) {
                        lastNetworkLinkAddresses = emptySet()
                    }
                    runCatching {
                        nativeLogEvent(1, "net-roam", "Active network lost during stream")
                    }
                }
            }
            cm.registerNetworkCallback(request, cb)
            networkCallback = cb
        }
    }

    private fun stopNetworkMonitoring() {
        networkCallback?.let { cb ->
            runCatching {
                val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                cm?.unregisterNetworkCallback(cb)
            }
        }
        networkCallback = null
        lastActiveNetworkHandle = -1L
        lastNetworkLinkAddresses = emptySet()
        lastLinkChangeRebindElapsedMs = 0L
    }

    private fun reportBluetoothRoute(forceSync: Boolean = false) {
        runCatching {
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        var matchedDevice: AudioDeviceInfo? = null
        val (fallbackBtDelayMs, routeMode) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            var matched: Pair<Int, String> = 0 to "None"
            for (device in am.getAudioDevicesForAttributes(MEDIA_MUSIC_ATTRS)) {
                val candidate = when (device.type) {
                    AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> 145 to "A2DP"
                    AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> 60 to "SCO"
                    AudioDeviceInfo.TYPE_BLE_HEADSET,
                    AudioDeviceInfo.TYPE_BLE_SPEAKER -> 50 to "BLE-Audio"
                    AudioDeviceInfo.TYPE_HEARING_AID -> 65 to "Hearing-Aid"
                    else -> if (device.type == AudioDeviceInfo.TYPE_BLE_BROADCAST) {
                        50 to "BLE-Audio"
                    } else {
                        null
                    }
                }
                if (candidate != null) {
                    matched = candidate
                    matchedDevice = device
                    break
                }
            }
            matched
        } else {
            @Suppress("DEPRECATION")
            val a2dpRouted = am.isBluetoothA2dpOn
            @Suppress("DEPRECATION")
            val scoRouted = am.isBluetoothScoOn()
            when {
                a2dpRouted -> 145 to "A2DP"
                scoRouted -> 60 to "SCO"
                else -> 0 to "None"
            }
        }
        val reportedDelayMs = if (fallbackBtDelayMs > 0) {
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            val manualOverride = sanitizeBtDelayOverrideMs(
                prefs.getInt("bt_delay_override_ms", BT_DELAY_OVERRIDE_AUTO_MS)
            )
            if (manualOverride in BT_DELAY_OVERRIDE_MIN_MS..BT_DELAY_OVERRIDE_MAX_MS) {
                // Live BT Lip-Sync Calibration slider value wins over the
                // estimate for any active Bluetooth route (A2DP, BLE Audio, SCO).
                manualOverride
            } else if (fallbackBtDelayMs == 145) {
                // Try hidden getOutputLatency first; when blocked on Android 10+,
                // inspect AudioDeviceInfo.audioProfiles (API 31+) to distinguish
                // LE Audio/LC3, aptX LL, SBC, AAC, and LDAC instead of flat 185 ms.
                val avdtpMs = runCatching {
                    val m = resolveOutputLatencyMethod(am)
                    (m?.invoke(am, AudioManager.STREAM_MUSIC) as? Int) ?: 0
                }.getOrDefault(0)
                if (avdtpMs in 35..450) {
                    avdtpMs
                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    estimateA2dpCodecDelayMsApi31(matchedDevice ?: findActiveA2dpDeviceApi31(am))
                } else {
                    185
                }
            } else {
                fallbackBtDelayMs
            }
        } else {
            0
        }
        val delayChanged = reportedDelayMs != lastReportedBtDelayMs
        val routeChanged = routeMode != lastReportedBtRouteMode
        if (delayChanged || routeChanged) {
            lastReportedBtDelayMs = reportedDelayMs
            lastReportedBtRouteMode = routeMode
            runCatching {
                nativeLogEvent(
                    0,
                    "bt-route",
                    "Bluetooth route delay changed to ${reportedDelayMs}ms (mode=${routeMode})",
                )
            }
        }
        if (delayChanged || forceSync) {
            nativeReportBluetoothDelayMs(reportedDelayMs)
        }
        checkAndApplyPerRouteAudioProfile(am)
        }.onFailure { err ->
            Log.w("AudioEngineService", "Bluetooth route query skipped: ${err.message}")
        }
    }

    private fun detectCurrentOutputRoute(am: AudioManager): AudioOutputRoute {
        val deviceTypes = getMediaOutputDevices(am).map { it.type }
        @Suppress("DEPRECATION")
        val scoActiveLegacy = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU &&
            runCatching { am.isBluetoothScoOn }.getOrDefault(false)
        return classifyOutputRoute(deviceTypes, Build.VERSION.SDK_INT, scoActiveLegacy)
    }

    private fun checkAndApplyPerRouteAudioProfile(am: AudioManager) {
        val route = detectCurrentOutputRoute(am)
        val routeName = route.name
        val previousRoute = lastServiceOutputRouteName
        lastServiceOutputRouteName = routeName
        if (previousRoute == null || previousRoute == routeName) return
        val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
        if (!prefs.getBoolean("per_route_profiles_enabled", false)) return
        val prof = RouteAudioProfile.loadFromPrefs(prefs, route) ?: return
        prefs.edit()
            .putFloat("bass_db", prof.bassDb)
            .putFloat("vocal_db", prof.midDb)
            .putFloat("treble_db", prof.trebleDb)
            .putFloat("gain_db", prof.preampDb)
            .putBoolean("crossfeed", prof.crossfeed)
            .putBoolean("night_mode", prof.nightMode)
            .apply()
        if (isStreaming) {
            currentGainDb = prof.preampDb
            if (!isLocallyMuted && !focusAttenuated) {
                runCatching { nativeSetGainDb(prof.preampDb) }
            }
            applyDspFromPrefs(gamingLock = liveGamingLockFromTelemetry())
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun findActiveA2dpDeviceApi31(am: AudioManager): AudioDeviceInfo? =
        runCatching {
            am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
                .firstOrNull { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP }
        }.getOrNull()

    /**
     * Codec-aware Bluetooth A2DP delay fallback for Android 12+ (API 31+) when
     * hidden `AudioManager.getOutputLatency` reflection is blocked.
     * Distinguishes aptX LL (~40 ms), LE Audio/LC3/Opus (~50 ms), AAC-ELD (~90 ms),
     * SBC (~160 ms), AAC (~190 ms), and hi-res LDAC/LHDC (~210 ms).
     */
    @RequiresApi(Build.VERSION_CODES.S)
    private fun estimateA2dpCodecDelayMsApi31(device: AudioDeviceInfo?): Int {
        if (device == null) return 185
        if (device.type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
            device.type == AudioDeviceInfo.TYPE_BLE_SPEAKER ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                device.type == AudioDeviceInfo.TYPE_BLE_BROADCAST)
        ) {
            return 50
        }
        val productHint = device.productName?.toString()?.lowercase().orEmpty()
        if (productHint.contains("aptx ll") ||
            productHint.contains("aptx-ll") ||
            productHint.contains("low latency")
        ) {
            return 40
        }
        if (productHint.contains("lc3") || productHint.contains("le audio")) {
            return 50
        }
        val profiles = runCatching { device.audioProfiles }.getOrDefault(emptyList())
        var sawAac = false
        var sawHiResRate = false
        var sawOpus = false
        var sawAacEld = false
        for (profile in profiles) {
            when (profile.format) {
                AudioFormat.ENCODING_OPUS -> sawOpus = true
                AudioFormat.ENCODING_AAC_ELD -> sawAacEld = true
                AudioFormat.ENCODING_AAC_LC,
                AudioFormat.ENCODING_AAC_HE_V1,
                AudioFormat.ENCODING_AAC_HE_V2 -> sawAac = true
            }
            if (profile.sampleRates.any { it >= 88_200 }) {
                sawHiResRate = true
            }
        }
        return when {
            sawOpus -> 50
            sawAacEld -> 90
            sawHiResRate || productHint.contains("ldac") -> 210
            sawAac || productHint.contains("aac") -> 190
            profiles.isNotEmpty() || productHint.contains("sbc") -> 160
            else -> 185
        }
    }

    private fun requestAudioFocus(@Suppress("UNUSED_PARAMETER") useDolby: Boolean) {
        runCatching {
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        // Reconnects call onStartCommand again; abandon the previous request
        // instead of overwriting it and leaking focus ownership.
        val hadPriorFocus = focusRequest != null
        focusRequest?.let { audioManager?.abandonAudioFocusRequest(it) }
        focusRequest = null
        audioManager = am
        val exclusiveFocus = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            .getBoolean("exclusive_audio_focus", true)
        if (!exclusiveFocus) {
            if ((focusAttenuated || lostAudioFocus) && !isLocallyMuted && isStreaming) {
                val liveGainDb = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                    .getFloat("gain_db", currentGainDb)
                currentGainDb = liveGainDb
                nativeSetGainDb(liveGainDb)
                if (!dolbyEffects) {
                    runCatching { nativeRequestExclusiveMmapReclaim() }
                }
            }
            lostAudioFocus = false
            focusAttenuated = false
            return
        }
        if (hadPriorFocus) {
            lostAudioFocus = false
            focusAttenuated = false
        }
        // Always request MEDIA/MUSIC focus to match the AAudio USAGE_MEDIA /
        // CONTENT_TYPE_MUSIC stream attributes. Using GAME/SONIFICATION caused
        // OEM audio HALs (ColorOS/MIUI/OneUI) to apply quieter UI/game volume
        // curves (~6 dB lower than music apps at 100% media volume). Raw mode
        // still bypasses OEM effects via AAudio EXCLUSIVE + SPATIALIZATION_NEVER.
        val attributes = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes)
            .setOnAudioFocusChangeListener(this)
            .build()
        focusRequest = request
        am.requestAudioFocus(request)
        }.onFailure { err ->
            Log.w("AudioEngineService", "AudioFocus request skipped: ${err.message}")
        }
    }

    /**
     * Reads the live host-authoritative `gaming_lock` bit from native telemetry
     * slot 28 (`hostSyncedStatePacked`). Returns `false` (neutral startup) when
     * no `ASULHST3` packet has been received yet.
     */
    private fun liveGamingLockFromTelemetry(): Boolean {
        val raw = runCatching { nativeGetTelemetry() }.getOrNull() ?: return false
        val hostPacked = if (raw.size > 28) raw[28] else 0L
        return hostPacked != 0L && (((hostPacked ushr 12) and 1L) != 0L)
    }

    private fun applyDspFromPrefs(gamingLock: Boolean = false) {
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

    private fun needsWifiLock(): Boolean =
        ((isStreaming || isClientConnecting) && !currentIsUsb) ||
            isPartyCasting ||
            projectionActive ||
            (micCaptureActive && !micIsUsb)

    private fun releaseWifiLockIfUnused() {
        if (!needsWifiLock()) {
            runCatching { wifiLock?.let { if (it.isHeld) it.release() } }
            runCatching { highPerfWifiLock?.let { if (it.isHeld) it.release() } }
        }
    }

    private fun acquireRealtimeHardwareLocks() {
        if (needsWifiLock()) {
            // onStartCommand can run again for a host switch or a cast-guard
            // restart. Reuse the existing locks instead of overwriting the only
            // reference to an acquired lock.
            val wifiMgr = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            if (wifiLock == null && wifiMgr != null) {
                val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                } else {
                    @Suppress("DEPRECATION")
                    WifiManager.WIFI_MODE_FULL_HIGH_PERF
                }
                wifiLock = wifiMgr.createWifiLock(mode, "AudioShareUltra::LowLatencyWifi").apply {
                    setReferenceCounted(false)
                }
            }
            runCatching { wifiLock?.let { if (!it.isHeld) it.acquire() } }

            // On Android 10-12 (API 29-32), WIFI_MODE_FULL_LOW_LATENCY is suspended
            // once the screen turns off, letting Wi-Fi drop into DTIM power-save.
            // Holding WIFI_MODE_FULL_HIGH_PERF alongside it preserves screen-off
            // UDP responsiveness.
            if (Build.VERSION.SDK_INT in Build.VERSION_CODES.Q..Build.VERSION_CODES.S_V2) {
                if (highPerfWifiLock == null && wifiMgr != null) {
                    @Suppress("DEPRECATION")
                    highPerfWifiLock = wifiMgr.createWifiLock(
                        WifiManager.WIFI_MODE_FULL_HIGH_PERF,
                        "AudioShareUltra::HighPerfWifi"
                    ).apply {
                        setReferenceCounted(false)
                    }
                }
                runCatching { highPerfWifiLock?.let { if (!it.isHeld) it.acquire() } }
            }
        } else {
            runCatching { wifiLock?.let { if (it.isHeld) it.release() } }
            runCatching { highPerfWifiLock?.let { if (it.isHeld) it.release() } }
        }

        runCatching {
            if (wakeLock == null) {
                val powerMgr = getSystemService(Context.POWER_SERVICE) as? PowerManager
                wakeLock = powerMgr?.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK,
                    "AudioShareUltra::RealtimeWakeLock"
                )?.apply {
                    setReferenceCounted(false)
                }
            }
            wakeLock?.let { if (!it.isHeld) it.acquire() }
        }

        // Register API 29+ thermal status monitoring so severe/critical thermal
        // throttling is logged cleanly and ADPF boost hints back off.
        startThermalMonitoring()

        // Android 12+ ADPF (Dynamic Performance Framework): Request a 2.5 ms
        // real-time scheduler hint for native audio threads and report actual
        // work durations periodically while active.
        refreshAdpfHintSession()
    }

    private fun startThermalMonitoring() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        if (thermalStatusListener != null) return
        runCatching {
            val powerMgr = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            val initialStatus = powerMgr.currentThermalStatus
            thermalThrottled = initialStatus >= PowerManager.THERMAL_STATUS_SEVERE
            val listener = PowerManager.OnThermalStatusChangedListener { status ->
                val isSevere = status >= PowerManager.THERMAL_STATUS_SEVERE
                val wasSevere = thermalThrottled
                thermalThrottled = isSevere
                if (isSevere) {
                    val label = when (status) {
                        PowerManager.THERMAL_STATUS_SEVERE -> "SEVERE"
                        PowerManager.THERMAL_STATUS_CRITICAL -> "CRITICAL"
                        PowerManager.THERMAL_STATUS_EMERGENCY -> "EMERGENCY"
                        PowerManager.THERMAL_STATUS_SHUTDOWN -> "SHUTDOWN"
                        else -> "STATUS_$status"
                    }
                    runCatching {
                        nativeLogEvent(
                            1,
                            "thermal",
                            "Thermal throttling active ($label) — pausing ADPF boost"
                        )
                    }
                    mainHandler.post { closeAdpfHintSession() }
                } else if (wasSevere) {
                    runCatching {
                        nativeLogEvent(0, "thermal", "Thermal status recovered (status=$status)")
                    }
                    mainHandler.post {
                        if (!serviceDestroyed && !serviceStopped) {
                            refreshAdpfHintSession()
                        }
                    }
                }
            }
            powerMgr.addThermalStatusListener(listener)
            thermalStatusListener = listener
        }
    }

    private fun stopThermalMonitoring() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        thermalStatusListener?.let { listener ->
            runCatching {
                val powerMgr = getSystemService(Context.POWER_SERVICE) as? PowerManager
                powerMgr?.removeThermalStatusListener(listener)
            }
        }
        thermalStatusListener = null
        thermalThrottled = false
    }

    private fun closeAdpfHintSession() {
        adpfHandler.removeCallbacks(adpfReportRunnable)
        lastAdpfPlcCount = -1L
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            try {
                perfHintSession?.close()
            } catch (_: Exception) {
            }
            perfHintSession = null
        }
    }

    private fun refreshAdpfHintSession() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        closeAdpfHintSession()
        if (thermalThrottled) return
        if (!isStreaming && !isClientConnecting && !isPartyCasting && !projectionActive && !micCaptureActive) return
        try {
            val hintMgr = getSystemService(PerformanceHintManager::class.java)
            val nativeTids = (runCatching { nativeGetRealtimeTids() }.getOrNull() ?: IntArray(0))
                .distinct()
                .toIntArray()
            if (nativeTids.isEmpty()) return
            val session = hintMgr?.createHintSession(nativeTids, 2_500_000L) ?: return
            perfHintSession = session
            // Immediately report an initial healthy work duration and schedule
            // periodic updates so PowerHAL never holds an idle unreported session.
            runCatching { session.reportActualWorkDuration(1_600_000L) }
            adpfHandler.postDelayed(adpfReportRunnable, 1000L)
        } catch (_: Exception) {
        }
    }

    private fun scheduleAdpfRefresh() {
        adpfHandler.removeCallbacks(adpfRefreshRunnable)
        adpfHandler.postDelayed(adpfRefreshRunnable, 500L)
    }

    private fun parseNumericInetAddress(ip: String): java.net.InetAddress? {
        if (ip.isEmpty()) return null
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            return if (android.net.InetAddresses.isNumericAddress(ip)) {
                runCatching { android.net.InetAddresses.parseNumericAddress(ip) }.getOrNull()
            } else {
                null
            }
        }
        val isNumericCandidate = ip.all { ch ->
            ch in '0'..'9' || ch in 'a'..'f' || ch in 'A'..'F' || ch == '.' || ch == ':'
        } && (ip.contains('.') || ip.contains(':'))
        if (!isNumericCandidate) return null
        return runCatching { java.net.InetAddress.getByName(ip) }.getOrNull()
    }

    private fun sharesSubnetPrefix(a: ByteArray, b: ByteArray, prefixLength: Short): Boolean {
        if (a.size != b.size) return false
        val maxBits = a.size * 8
        val bits = prefixLength.toInt().coerceIn(0, maxBits)
        if (bits == 0) return false
        val fullBytes = bits / 8
        for (i in 0 until fullBytes) {
            if (a[i] != b[i]) return false
        }
        val remBits = bits % 8
        if (remBits > 0) {
            val mask = (0xFF shl (8 - remBits)) and 0xFF
            if ((a[fullBytes].toInt() and mask) != (b[fullBytes].toInt() and mask)) {
                return false
            }
        }
        return true
    }

    private fun isUsbHost(hostAddr: String): Boolean {
        val trimmed = hostAddr.trim()
        if (isLoopbackHost(trimmed) ||
            trimmed.startsWith("192.168.42.")
        ) {
            return true
        }
        val rawHost = extractHostAddress(trimmed)
        if (rawHost.isEmpty()) return false
        val hostZone = rawHost.substringAfter('%', "").lowercase()
        val hostIp = rawHost.substringBefore('%')
        val hostBytes = parseNumericInetAddress(hostIp)?.address ?: return false
        return try {
            val ifaces = java.net.NetworkInterface.getNetworkInterfaces() ?: return false
            for (iface in ifaces) {
                val name = iface.name.lowercase()
                val isUsbName = name.contains("rndis") ||
                    name.contains("usb") ||
                    name.contains("ncm") ||
                    name.startsWith("enx") ||
                    (name.startsWith("enp") && name.contains('u'))
                if (isUsbName && iface.isUp) {
                    if (hostZone.isNotEmpty() && hostZone != name) continue
                    for (addr in iface.interfaceAddresses) {
                        val ifaceBytes = addr.address?.address ?: continue
                        if (ifaceBytes.size != hostBytes.size) continue
                        val rawPrefix = addr.networkPrefixLength.toInt()
                        val effectivePrefix = if (rawPrefix in 1..(ifaceBytes.size * 8)) {
                            rawPrefix.toShort()
                        } else {
                            (if (ifaceBytes.size == 4) 24 else 64).toShort()
                        }
                        if (sharesSubnetPrefix(hostBytes, ifaceBytes, effectivePrefix)) {
                            return true
                        }
                    }
                }
            }
            false
        } catch (_: Exception) {
            false
        }
    }

    /**
     * Redeem the one-shot MediaProjection consent in the service, after the
     * MEDIA_PROJECTION foreground-service type is active. Android 14+ throws
     * `SecurityException: Media projections require a foreground service of
     * type ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION` if
     * getMediaProjection() runs first.
     */
    private fun startPartyCast(intent: Intent): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
            broadcastPartyCastState(false)
            if (isStreaming || isClientConnecting) return START_STICKY
            ensureForegroundBeforeStop()
            stopStreamAndService()
            return START_NOT_STICKY
        }

        val resultCode = intent.getIntExtra(
            "PROJECTION_RESULT_CODE",
            Activity.RESULT_CANCELED
        )
        @Suppress("DEPRECATION")
        val resultData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra("PROJECTION_DATA", Intent::class.java)
        } else {
            intent.getParcelableExtra("PROJECTION_DATA")
        }
        if (resultCode != Activity.RESULT_OK || resultData == null) {
            broadcastPartyCastState(false)
            if (isStreaming || isClientConnecting) return START_STICKY
            ensureForegroundBeforeStop()
            stopStreamAndService()
            return START_NOT_STICKY
        }
        if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(this)
        ) {
            val errMsg = "Local Network permission is required for Party Mode."
            if (isStreaming || isClientConnecting || micCaptureActive) {
                broadcastPartyCastState(false, errMsg)
                return START_STICKY
            }
            ensureForegroundBeforeStop()
            stopStreamAndService()
            broadcastPartyCastState(false, errMsg)
            return START_NOT_STICKY
        }

        // A repeated toggle can leave the previous caster alive. Signal it to
        // stop without blocking the main looper; the engine thread joins it
        // before starting the replacement projection.
        val previous = activeCaster
        activeCaster = null
        projectionActive = false
        previous?.stopCastingAsync()

        // Empty is a valid Party target list: the transmitter advertises a
        // beacon and peer phones register themselves by HELLO/feedback. The
        // old 255.255.255.255 fallback was filtered out by the native parser
        // anyway (broadcast destinations burn Wi-Fi airtime), so it only hid
        // the discovery-only case.
        val rawTargets = intent.getStringExtra("TARGET_HOSTS").orEmpty()
        val targets = rawTargets
            .split(',', ';', ' ')
            .map { it.trim() }
            .filter { it.isNotEmpty() }

        if (!isStreaming && !isClientConnecting) {
            currentHostAddr = "Party Audio Broadcast"
            currentIsUsb = false
        }

        // Playback capture is not microphone capture. Bump the shared mic/party
        // generation so any queued ACTION_START_PHONE_MIC is cancelled, then
        // serialize previous-caster join, nativeStopPhoneMic, codec config, and
        // caster.startCasting() on engineExecutor without blocking main.
        val gen = micGen.incrementAndGet()
        broadcastPhoneMicState(false)
        micCaptureActive = false
        projectionActive = true
        var projection: MediaProjection? = null
        try {
            // This must complete BEFORE getMediaProjection(). The consent
            // data is already in hand, so the system can validate the type.
            if (!startForegroundNotification(
                    currentHostAddr,
                    currentIsUsb,
                    includeProjectionType = true
                )
            ) {
                ensureForegroundBeforeStop()
                return failPartyCastStart(
                    "Unable to start MediaProjection foreground service (permission or Android FGS restriction)"
                )
            }
            acquireRealtimeHardwareLocks()

            val mgr = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
            val acquired = mgr.getMediaProjection(resultCode, resultData)
                ?: return failPartyCastStart("MediaProjection permission was revoked or unavailable")
            projection = acquired
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            val pin = (intent.getStringExtra("PIN")
                ?: HostPinStore.getPin(prefs, prefs.getString("last_host_addr", "") ?: "")).trim()
            activePartyPin = pin
            // Snapshot the user's locked Party codec, bitrate, and speaker-mute
            // preference before handing startCasting() to engineExecutor.
            val partyCodecProfile = prefs.getInt("party_codec_profile", 0).let {
                if (it in 0..2) it else 0
            }
            val partyBitrateKbps = prefs.getInt("party_bitrate_kbps", 256).coerceIn(96, 320)
            val muteLocal = prefs.getBoolean("party_mute_local", true)
            val targetUids = intent.getIntArrayExtra(EXTRA_TARGET_UIDS) ?: IntArray(0)

            var casterRef: PhoneAudioCaster? = null
            val caster = PhoneAudioCaster(acquired, targets, pin, targetUids) {
                // Ignore a late callback from a caster that was already
                // replaced or explicitly stopped.
                val stopped = casterRef
                if (stopped != null && activeCaster === stopped) {
                    activeCaster = null
                    handlePartyCastStopped()
                }
            }
            casterRef = caster
            activeCaster = caster

            runOnEngine {
                previous?.stopCasting()
                if (serviceDestroyed || gen != micGen.get()) {
                    caster.stopCasting()
                    runCatching { acquired.stop() }
                    return@runOnEngine
                }
                runCatching { nativeStopPhoneMic() }
                runCatching { nativeSetPartyCodecConfig(partyCodecProfile, partyBitrateKbps) }
                val started = runCatching { caster.startCasting() }.getOrDefault(false)
                if (started) {
                    runCatching { nativeSetPartyCastMuted(false) }
                }
                mainHandler.post {
                    if (serviceDestroyed || gen != micGen.get() || activeCaster !== caster) {
                        if (started) {
                            caster.stopCastingAsync()
                            runOnEngine {
                                caster.stopCasting()
                                if (gen == micGen.get()) runCatching { nativeStopPhoneMic() }
                            }
                        } else {
                            runCatching { acquired.stop() }
                        }
                        return@post
                    }
                    if (!started) {
                        failPartyCastStart("Could not start internal audio capture (check Android AudioRecord/mic availability)")
                        return@post
                    }
                    isPartyCastMuted = false
                    // Default ON: mute this phone's speaker to avoid the ~60 ms
                    // same-room slapback echo; peers/PCs become the synced speakers.
                    if (muteLocal) {
                        applyLocalPartySpeakerMute(true)
                    }
                    // Mark Party Cast active before re-publishing the notification so
                    // Party Host actions (Mute Cast / Stop Party) replace Pause PC.
                    isPartyCasting = true
                    if (!startForegroundNotification(
                            currentHostAddr,
                            currentIsUsb,
                            includeProjectionType = true
                        )
                    ) {
                        isPartyCasting = false
                        runCatching { acquired.stop() }
                        failPartyCastStart(
                            "Unable to maintain MediaProjection foreground service"
                        )
                        return@post
                    }
                    broadcastPartyCastState(true)
                    runCatching {
                        val captureScope = if (targetUids.isEmpty()) "all apps" else "${targetUids.size} app UID(s)"
                        nativeLogEvent(0, "party-cast", "Party cast started (${targets.size} target(s), $captureScope)")
                    }
                    partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
                    partyMediaHandler.postDelayed(partyMediaPollRunnable, 250L)
                    refreshAdpfHintSession()
                    scheduleAdpfRefresh()
                }
            }
            // A projection token cannot be resumed after process death, so a
            // party-cast-only service must not be sticky. A concurrent PC
            // stream keeps its normal sticky restart behavior.
            return if (isStreaming || isClientConnecting) START_STICKY else START_NOT_STICKY
        } catch (e: Exception) {
            runCatching { projection?.stop() }
            Log.e("AudioEngineService", "Unable to start party cast", e)
            ensureForegroundBeforeStop()
            return failPartyCastStart("Party Mode failed: ${e.message ?: "unexpected error"}")
        }
    }

    private fun failPartyCastStart(reason: String = "Unable to start Party Mode"): Int {
        runCatching {
            nativeLogEvent(2, "party-cast", "Party cast start failed: $reason")
        }
        val caster = activeCaster
        activeCaster = null
        caster?.stopCastingAsync()
        projectionActive = false
        activePartyPin = ""
        isPartyCastMuted = false
        runCatching { nativeSetPartyCastMuted(false) }
        partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
        applyLocalPartySpeakerMute(false)
        micCaptureActive = false
        val gen = micGen.incrementAndGet()
        runOnEngine {
            caster?.stopCasting()
            if (gen == micGen.get()) nativeStopPhoneMic()
        }
        if (isStreaming || isClientConnecting) {
            broadcastPartyCastState(false, reason)
            runCatching {
                startForegroundNotification(
                    currentHostAddr,
                    currentIsUsb,
                    includeProjectionType = false
                )
            }
            releaseWifiLockIfUnused()
            refreshAdpfHintSession()
            return START_STICKY
        }
        stopStreamAndService()
        broadcastPartyCastState(false, reason)
        return START_NOT_STICKY
    }

    private fun stopPartyCast(): Int {
        runCatching {
            nativeLogEvent(0, "party-cast", "Party cast stopped (user request)")
        }
        val caster = activeCaster
        activeCaster = null
        projectionActive = false
        activePartyPin = ""
        isPartyCastMuted = false
        runCatching { nativeSetPartyCastMuted(false) }
        partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
        applyLocalPartySpeakerMute(false)
        caster?.stopCastingAsync()
        val gen = micGen.incrementAndGet()
        runOnEngine {
            caster?.stopCasting()
            if (gen == micGen.get()) nativeStopPhoneMic()
        }
        broadcastPartyCastState(false)
        if (isStreaming || isClientConnecting) {
            runCatching {
                startForegroundNotification(
                    currentHostAddr,
                    currentIsUsb,
                    includeProjectionType = false
                )
            }
            releaseWifiLockIfUnused()
            refreshAdpfHintSession()
            scheduleAdpfRefresh()
            return START_STICKY
        }
        stopStreamAndService()
        return START_NOT_STICKY
    }

    private fun handlePartyCastStopped() {
        runCatching {
            nativeLogEvent(1, "party-cast", "Party cast ended (projection revoked or caster stopped)")
        }
        projectionActive = false
        activePartyPin = ""
        isPartyCastMuted = false
        runCatching { nativeSetPartyCastMuted(false) }
        partyMediaHandler.removeCallbacks(partyMediaPollRunnable)
        applyLocalPartySpeakerMute(false)
        val gen = micGen.incrementAndGet()
        runOnEngine {
            if (gen == micGen.get()) nativeStopPhoneMic()
        }
        broadcastPartyCastState(false)
        if ((isStreaming || isClientConnecting) && foregroundStarted) {
            runCatching {
                startForegroundNotification(
                    currentHostAddr,
                    currentIsUsb,
                    includeProjectionType = false
                )
            }
            releaseWifiLockIfUnused()
            refreshAdpfHintSession()
            scheduleAdpfRefresh()
        } else {
            stopStreamAndService()
        }
    }

    /**
     * Service-owned local speaker mute. The saved volume lives here (not in
     * Compose state) so volume is restored on every teardown path, including
     * screen-off notification stops and system projection revocation.
     */
    private fun applyLocalPartySpeakerMute(mute: Boolean) {
        runCatching {
            val am = getSystemService(Context.AUDIO_SERVICE) as AudioManager
            val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            if (mute) {
                val cur = am.getStreamVolume(AudioManager.STREAM_MUSIC)
                if (cur > 0) {
                    savedPartyMusicVolume = cur
                    prefs.edit().putInt("party_saved_music_vol", cur).apply()
                }
                am.setStreamVolume(AudioManager.STREAM_MUSIC, 0, 0)
            } else {
                val volToRestore = if (savedPartyMusicVolume > 0) {
                    savedPartyMusicVolume
                } else {
                    prefs.getInt("party_saved_music_vol", -1)
                }
                if (volToRestore > 0) {
                    // Only restore if the speaker is still muted by us. The user or
                    // another app may have raised music volume while we held it at 0.
                    if (am.getStreamVolume(AudioManager.STREAM_MUSIC) == 0) {
                        am.setStreamVolume(AudioManager.STREAM_MUSIC, volToRestore, 0)
                    }
                }
                savedPartyMusicVolume = -1
                prefs.edit().remove("party_saved_music_vol").apply()
            }
        }
    }

    private fun broadcastPartyCastState(active: Boolean, error: String? = null) {
        isPartyCasting = active
        if (active || !projectionActive) {
            isPartyCastStarting = false
        }
        val intent = Intent(ACTION_PARTY_CAST_STATE).apply {
            setPackage(packageName)
            putExtra(EXTRA_PARTY_CAST_ACTIVE, active)
            if (!error.isNullOrBlank()) putExtra(EXTRA_PARTY_CAST_ERROR, error)
        }
        sendBroadcast(intent)
    }

    private fun broadcastPhoneMicState(active: Boolean, error: String? = null) {
        isPhoneMicActive = active
        val intent = Intent(ACTION_PHONE_MIC_STATE).apply {
            setPackage(packageName)
            putExtra(EXTRA_PHONE_MIC_ACTIVE, active)
            if (!error.isNullOrBlank()) putExtra(EXTRA_PHONE_MIC_ERROR, error)
        }
        sendBroadcast(intent)
    }

    private fun broadcastSleepTimer(minutes: Int) {
        sleepRemainingMinutes = minutes
        val intent = Intent(ACTION_SLEEP_TIMER_STATE).apply {
            setPackage(packageName)
            putExtra(EXTRA_SLEEP_REMAINING_MINS, minutes)
        }
        sendBroadcast(intent)
    }

    private fun broadcastStreamState(active: Boolean, error: String?) {
        val intent = Intent(ACTION_STREAM_STATE).apply {
            setPackage(packageName)
            putExtra(EXTRA_STREAM_ACTIVE, active)
            if (error != null) putExtra(EXTRA_STREAM_ERROR, error)
        }
        sendBroadcast(intent)
        // The tile only refreshes while it is listening, so nudge it immediately
        // whenever the stream state changes (including the async connect result).
        QuickConnectTileService.requestTileUpdate(this, immediate = true)
    }

    private fun startForegroundNotification(
        hostAddr: String,
        isUsb: Boolean,
        includeMicType: Boolean = micCaptureActive,
        includeProjectionType: Boolean = projectionActive
    ): Boolean {
        val channelId = "audioshare_ultra_stream"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val chan = NotificationChannel(
                channelId,
                "AudioShare Ultra Real-Time Stream",
                NotificationManager.IMPORTANCE_LOW
            )
            getSystemService(NotificationManager::class.java)?.createNotificationChannel(chan)
        }

        val openAppIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openAppPending = PendingIntent.getActivity(
            this, 3, openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val playPauseIntent = Intent(this, AudioEngineService::class.java).apply {
            action = ACTION_REMOTE_PLAY_PAUSE
        }
        val playPausePending = PendingIntent.getService(
            this, 2, playPauseIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val stopIntent = Intent(this, AudioEngineService::class.java).apply {
            action = "ACTION_STOP"
        }
        val stopPending = PendingIntent.getService(
            this, 0, stopIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val muteIntent = Intent(this, AudioEngineService::class.java).apply {
            action = ACTION_TOGGLE_MUTE
        }
        val mutePending = PendingIntent.getService(
            this, 1, muteIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val playPauseIcon = if (remoteMediaPlaying) {
            android.R.drawable.ic_media_pause
        } else {
            android.R.drawable.ic_media_play
        }
        val builder = NotificationCompat.Builder(this, channelId)
            .setSmallIcon(R.drawable.ic_qs_tile_audio)
            .setContentIntent(openAppPending)
            .setOngoing(true)
            .setOnlyAlertOnce(true)

        if (isPartyCasting && !isStreaming && !isClientConnecting) {
            // Pause PC / gain Mute are no-ops for a pure Party Host. Expose
            // actions that actually control the phone-hosted broadcast.
            val partyMuteIntent = Intent(this, AudioEngineService::class.java).apply {
                action = ACTION_TOGGLE_PARTY_MUTE
            }
            val partyMutePending = PendingIntent.getService(
                this, 4, partyMuteIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val stopPartyIntent = Intent(this, AudioEngineService::class.java).apply {
                action = ACTION_STOP_PARTY_CAST
            }
            val stopPartyPending = PendingIntent.getService(
                this, 5, stopPartyIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            builder
                .setContentTitle("AudioShare Ultra • Party Broadcast")
                .setContentText(
                    if (isPartyCastMuted) "CAST MUTED • Peers on standby"
                    else "ON AIR • Synced multi-device stream"
                )
                .addAction(
                    android.R.drawable.ic_lock_silent_mode,
                    if (isPartyCastMuted) "Unmute Cast" else "Mute Cast",
                    partyMutePending
                )
                .addAction(
                    android.R.drawable.ic_menu_close_clear_cancel,
                    "Stop Party",
                    stopPartyPending
                )
        } else if (micCaptureActive && !isStreaming && !isClientConnecting) {
            val muteMicIntent = Intent(this, AudioEngineService::class.java).apply {
                action = ACTION_TOGGLE_MIC_MUTE
            }
            val muteMicPending = PendingIntent.getService(
                this, 7, muteMicIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val stopMicIntent = Intent(this, AudioEngineService::class.java).apply {
                action = ACTION_STOP_PHONE_MIC
            }
            val stopMicPending = PendingIntent.getService(
                this, 6, stopMicIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val micLabel = micTargetAddr.ifBlank { hostAddr }
            builder
                .setContentTitle("AudioShare Ultra • Wireless Mic")
                .setContentText(
                    if (isMicMuted) "MIC MUTED • $micLabel (Port 65532)"
                    else "MIC LIVE -> $micLabel (Port 65532)"
                )
                .addAction(
                    android.R.drawable.ic_lock_silent_mode,
                    if (isMicMuted) "Unmute Mic" else "Mute Mic",
                    muteMicPending
                )
                .addAction(
                    android.R.drawable.ic_menu_close_clear_cancel,
                    "Stop Mic",
                    stopMicPending
                )
        } else {
            val badge = if (isUsb) "USB Lossless (<11ms)" else "Wi-Fi Lossless + FEC"
            val statusText = if (isLocallyMuted) "MUTED • $hostAddr" else "Streaming • $hostAddr"
            val micSuffix = if (micCaptureActive) {
                if (isMicMuted) " • MIC MUTED" else " • MIC LIVE"
            } else {
                ""
            }
            val activeMediaSession = mediaSession
            if (activeMediaSession != null) {
                val prevIntent = Intent(this, AudioEngineService::class.java).apply {
                    action = ACTION_MEDIA_PREV
                }
                val prevPending = PendingIntent.getService(
                    this, 8, prevIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
                val mediaPlayPauseIntent = Intent(this, AudioEngineService::class.java).apply {
                    action = ACTION_MEDIA_PLAY_PAUSE
                }
                val mediaPlayPausePending = PendingIntent.getService(
                    this, 9, mediaPlayPauseIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
                val nextIntent = Intent(this, AudioEngineService::class.java).apply {
                    action = ACTION_MEDIA_NEXT
                }
                val nextPending = PendingIntent.getService(
                    this, 10, nextIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
                val notifTitle = if (currentTrackTitle.isNotBlank()) {
                    currentTrackTitle
                } else {
                    "AudioShare Ultra • $badge"
                }
                val notifText = if (currentTrackTitle.isNotBlank() && currentTrackArtist.isNotBlank()) {
                    "$currentTrackArtist • $badge$micSuffix"
                } else {
                    statusText + micSuffix
                }
                val prevAction = Notification.Action.Builder(
                    Icon.createWithResource(this, android.R.drawable.ic_media_previous),
                    "Previous",
                    prevPending
                ).build()
                val playPauseAction = Notification.Action.Builder(
                    Icon.createWithResource(this, playPauseIcon),
                    if (remoteMediaPlaying) "Pause" else "Play",
                    mediaPlayPausePending
                ).build()
                val nextAction = Notification.Action.Builder(
                    Icon.createWithResource(this, android.R.drawable.ic_media_next),
                    "Next",
                    nextPending
                ).build()
                val muteAction = Notification.Action.Builder(
                    Icon.createWithResource(this, android.R.drawable.ic_lock_silent_mode),
                    if (isLocallyMuted) "Unmute" else "Mute",
                    mutePending
                ).build()
                val disconnectAction = Notification.Action.Builder(
                    Icon.createWithResource(this, android.R.drawable.ic_menu_close_clear_cancel),
                    "Disconnect",
                    stopPending
                ).build()
                val mediaNotification = Notification.Builder(this, channelId)
                    .setSmallIcon(R.drawable.ic_qs_tile_audio)
                    .setContentIntent(openAppPending)
                    .setOngoing(true)
                    .setOnlyAlertOnce(true)
                    .setCategory(Notification.CATEGORY_TRANSPORT)
                    .setVisibility(Notification.VISIBILITY_PUBLIC)
                    .setContentTitle(notifTitle)
                    .setContentText(notifText)
                    .addAction(prevAction)
                    .addAction(playPauseAction)
                    .addAction(nextAction)
                    .addAction(muteAction)
                    .addAction(disconnectAction)
                    .setStyle(
                        Notification.MediaStyle()
                            .setMediaSession(activeMediaSession.sessionToken)
                            .setShowActionsInCompactView(0, 1, 2)
                    )
                    .build()
                return postForegroundNotification(mediaNotification, includeMicType, includeProjectionType)
            }
            val playPauseLabel = if (remoteMediaPlaying) "Pause PC" else "Play PC"
            builder
                .setContentTitle("AudioShare Ultra • $badge")
                .setContentText(statusText + micSuffix)
                .addAction(playPauseIcon, playPauseLabel, playPausePending)
                .addAction(
                    android.R.drawable.ic_lock_silent_mode,
                    if (isLocallyMuted) "Unmute" else "Mute",
                    mutePending
                )
                .addAction(android.R.drawable.ic_menu_close_clear_cancel, "Disconnect", stopPending)
        }
        val notification = builder.build()
        return postForegroundNotification(notification, includeMicType, includeProjectionType)
    }

    private fun postForegroundNotification(
        notification: Notification,
        includeMicType: Boolean,
        includeProjectionType: Boolean
    ): Boolean {

        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                // Declare MICROPHONE only while a mic capture actually runs and
                // RECORD_AUDIO is granted. Internal-audio playback capture is a
                // mediaProjection service, not a microphone one.
                val micGranted = checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
                    android.content.pm.PackageManager.PERMISSION_GRANTED
                var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                if (includeMicType) {
                    if (!micGranted) {
                        Log.e("AudioEngineService", "startForeground refused: MICROPHONE FGS requested without RECORD_AUDIO")
                        return false
                    }
                    type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                }
                if (includeProjectionType) {
                    type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                }
                try {
                    startForeground(101, notification, type)
                } catch (sec: SecurityException) {
                    if (includeProjectionType || includeMicType) {
                        // Never silently downgrade MEDIA_PROJECTION or MICROPHONE FGS;
                        // callers must abort Party Cast / Phone Mic cleanly instead of
                        // opening capture without the required foreground-service type.
                        throw sec
                    }
                    if (type != ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK) {
                        startForeground(101, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
                    } else {
                        throw sec
                    }
                }
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                if (includeProjectionType) {
                    type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
                }
                startForeground(101, notification, type)
            } else {
                startForeground(101, notification)
            }
            foregroundStarted = true
            return true
        } catch (err: Exception) {
            Log.e("AudioEngineService", "startForeground failed: ${err.message}", err)
            runCatching { nativeLogEvent(2, "fgs", "startForeground failed: ${err.message}") }
            return false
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
    private fun runOnEngine(block: () -> Unit) {
        runCatching {
            engineExecutor.execute {
                try {
                    block()
                } catch (_: Exception) {
                }
            }
        }
    }

    /**
     * Stopping an FGS that never reached startForeground() violates the
     * foreground-service contract, so publish a minimal notification first.
     */
    private fun ensureForegroundBeforeStop() {
        if (!foregroundStarted) {
            startForegroundNotification(
                currentHostAddr.ifBlank { "Stopping…" },
                currentIsUsb,
                includeMicType = false,
                includeProjectionType = false
            )
        }
    }

    /**
     * Release OS resources that belong exclusively to PC->Phone audio playback
     * (AudioFocus, BT route callback, becoming-noisy receiver, and MediaSession).
     * Called on both full teardown and `ACTION_STOP_CLIENT_ONLY` so an active
     * Party Mode / Phone Mic session never holds a dead MediaSession that
     * hijacks peer media keys.
     */
    private fun releaseClientPlaybackResources() {
        focusRequest?.let { audioManager?.abandonAudioFocusRequest(it) }
        focusRequest = null
        lostAudioFocus = false
        focusAttenuated = false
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
        stopMetadataPoll()
        audioManager = null
        stopNetworkMonitoring()
        if (noisyReceiverRegistered) {
            try {
                unregisterReceiver(becomingNoisyReceiver)
            } catch (_: Exception) {}
            noisyReceiverRegistered = false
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
        lastMetadataNotificationRefreshElapsedMs = 0L
        mediaSession?.isActive = false
        mediaSession?.release()
        mediaSession = null
    }

    private fun stopStreamAndService(stopStartId: Int? = null) {
        if (serviceStopped) {
            if (stopStartId != null) {
                runCatching { stopForeground(STOP_FOREGROUND_REMOVE) }
                runCatching { stopSelf(stopStartId) }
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
        releaseClientPlaybackResources()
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
        } else {
            stopSelf()
        }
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
        stopStreamAndService(stopStartId = null)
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
