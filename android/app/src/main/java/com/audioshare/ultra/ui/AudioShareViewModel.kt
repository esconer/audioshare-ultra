package com.audioshare.ultra.ui

import android.app.Application
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.compose.runtime.Immutable
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.widget.QuickConnectWidgetProvider
import com.audioshare.ultra.service.SnapshotExportResult
import com.audioshare.ultra.service.UsbHandoffCandidate
import com.audioshare.ultra.service.UsbHandoffMonitor
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch
import java.util.concurrent.atomic.AtomicBoolean

@Immutable
data class DiscoveredHostItem(
    val name: String,
    val addr: String,
    val isUsb: Boolean,
    val encrypted: Boolean
)

@Immutable
data class PartyPeerUiState(
    val ip: String,
    val delayMs: Int,
    val gainDb: Float = 0f,
    val delayTrimMs: Int = 0,
    val fecPermille: Int = 0
)

enum class AudioOutputRoute(val displayLabel: String) {
    SPEAKER("Speaker"),
    WIRED("Wired DAC"),
    BLUETOOTH("Bluetooth");

    companion object {
        fun fromRouteLabel(label: String): AudioOutputRoute = when (label.trim().lowercase()) {
            "bluetooth", "bt" -> BLUETOOTH
            "wired", "usb", "wired dac" -> WIRED
            else -> SPEAKER
        }
    }
}

@Immutable
data class RouteAudioProfile(
    val bassDb: Float = 0f,
    val midDb: Float = 0f,
    val trebleDb: Float = 0f,
    val preampDb: Float = 0f,
    val crossfeed: Boolean = false,
    val nightMode: Boolean = false
) {
    fun serialize(): String =
        "$bassDb|$midDb|$trebleDb|$preampDb|${if (crossfeed) 1 else 0}|${if (nightMode) 1 else 0}"

    companion object {
        fun deserialize(raw: String?): RouteAudioProfile? {
            if (raw.isNullOrBlank()) return null
            val parts = raw.split('|')
            if (parts.size < 6) return null
            val bass = parts[0].toFloatOrNull()?.takeIf { it.isFinite() }?.coerceIn(-12f, 12f) ?: return null
            val mid = parts[1].toFloatOrNull()?.takeIf { it.isFinite() }?.coerceIn(-12f, 12f) ?: return null
            val treble = parts[2].toFloatOrNull()?.takeIf { it.isFinite() }?.coerceIn(-12f, 12f) ?: return null
            val preamp = parts[3].toFloatOrNull()?.takeIf { it.isFinite() }?.coerceIn(-12f, 24f) ?: return null
            val crossfeed = parts[4] == "1" || parts[4].equals("true", ignoreCase = true)
            val nightMode = parts[5] == "1" || parts[5].equals("true", ignoreCase = true)
            return RouteAudioProfile(
                bassDb = bass,
                midDb = mid,
                trebleDb = treble,
                preampDb = preamp,
                crossfeed = crossfeed,
                nightMode = nightMode
            )
        }

        fun legacyRouteKeys(route: AudioOutputRoute): List<String> = when (route) {
            AudioOutputRoute.BLUETOOTH -> listOf("Bluetooth")
            AudioOutputRoute.WIRED -> listOf("Wired", "USB")
            AudioOutputRoute.SPEAKER -> listOf("Speaker")
        }

        fun loadFromPrefs(
            prefs: android.content.SharedPreferences,
            route: AudioOutputRoute
        ): RouteAudioProfile? {
            deserialize(prefs.getString("route_profile_${route.name}", null))?.let { return it }
            for (legacyKey in legacyRouteKeys(route)) {
                if (prefs.getBoolean("route_prof_${legacyKey}_saved", false)) {
                    return RouteAudioProfile(
                        bassDb = prefs.getFloat("route_prof_${legacyKey}_bass", 0f)
                            .let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
                        midDb = prefs.getFloat("route_prof_${legacyKey}_vocal", 0f)
                            .let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
                        trebleDb = prefs.getFloat("route_prof_${legacyKey}_treble", 0f)
                            .let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
                        preampDb = prefs.getFloat("route_prof_${legacyKey}_preamp", 0f)
                            .let { if (it.isFinite()) it.coerceIn(-12f, 24f) else 0f },
                        crossfeed = false,
                        nightMode = false
                    )
                }
            }
            return null
        }
    }
}

@Immutable
data class RouteDspProfile(
    val preampGainDb: Float,
    val bassDb: Float,
    val vocalDb: Float,
    val trebleDb: Float,
    val crossfeed: Boolean = false,
    val nightMode: Boolean = false
)

enum class ActiveSheet {
    NONE, SPATIAL, EQ, TELEMETRY, PRO, MANUAL_PIN
}

@Immutable
sealed interface PendingLocalNetworkAction {
    @Immutable
    data class Connect(val addr: String, val isUsb: Boolean?, val pin: String) : PendingLocalNetworkAction
    @Immutable
    data class WakeWol(val host: WolHostEntry) : PendingLocalNetworkAction
    data object PhoneMic : PendingLocalNetworkAction
    data object PartyCast : PendingLocalNetworkAction
}

/**
 * Immutable, Compose-friendly view of the 25-slot JNI telemetry array plus
 * v1.1 extended hooks (`stereoVuLeft`, `stereoVuRight`, `wireProtocolMismatch`).
 *
 * Every slot is a primitive, so [TelemetrySnapshot] is safe to pass into
 * leaf composables: a 16 Hz telemetry tick only re-executes the leaves that
 * actually read the snapshot, not the whole screen.
 */
@Immutable
data class TelemetrySnapshot(
    val rxPackets: Long = 0L,
    val losslessFrames: Long = 0L,
    val fecHealed: Long = 0L,
    val wsolaPlc: Long = 0L,
    val clockDriftPpm: Long = 0L,
    val authErrors: Long = 0L,
    val hostSilenceSec: Long = 0L,
    val dtxSilent: Long = 0L,
    val hostVolumePct: Long = 0L,
    val groupDelayMs: Long = 0L,
    val dacMs: Long = 0L,
    val packetizationUs: Long = 0L,
    val jitterUs: Long = 0L,
    val adaptiveUs: Long = 0L,
    val targetFifoUs: Long = 0L,
    val bufferedUs: Long = 0L,
    val groupSyncUs: Long = 0L,
    val btMs: Long = 0L,
    val prebufferReady: Long = 0L,
    val codecMode: Long = 0L,
    val estimatedLatencyTenthsMs: Long = 0L,
    val codecLookaheadTenthsMs: Long = 0L,
    val partyPacked: Long = 0L,
    val partySyncMs: Long = 0L,
    val vuPeak: Long = 0L,
    // v1.1 hooks (gracefully default to vuPeak / false until Wave 1B extends the JNI array)
    val stereoVuLeft: Long = vuPeak,
    val stereoVuRight: Long = vuPeak,
    val wireProtocolMismatch: Boolean = false,
    val hostSyncedStatePacked: Long = 0L
) {
    operator fun get(index: Int): Long = when (index) {
        0 -> rxPackets
        1 -> losslessFrames
        2 -> fecHealed
        3 -> wsolaPlc
        4 -> clockDriftPpm
        5 -> authErrors
        6 -> hostSilenceSec
        7 -> dtxSilent
        8 -> hostVolumePct
        9 -> groupDelayMs
        10 -> dacMs
        11 -> packetizationUs
        12 -> jitterUs
        13 -> adaptiveUs
        14 -> targetFifoUs
        15 -> bufferedUs
        16 -> groupSyncUs
        17 -> btMs
        18 -> prebufferReady
        19 -> codecMode
        20 -> estimatedLatencyTenthsMs
        21 -> codecLookaheadTenthsMs
        22 -> partyPacked
        23 -> partySyncMs
        24 -> vuPeak
        25 -> stereoVuLeft
        26 -> stereoVuRight
        27 -> if (wireProtocolMismatch) 1L else 0L
        28 -> hostSyncedStatePacked
        else -> 0L
    }

    /** Drop-in replacement for the old `LongArray.getOrElse(i) { default }` reads. */
    fun getOrElse(index: Int, defaultValue: () -> Long): Long =
        if (index in 0..28) get(index) else defaultValue()

    companion object {
        fun fromRaw(raw: LongArray): TelemetrySnapshot {
            val peak = raw.getOrElse(24) { 0L }
            val vuL = if (raw.size > 25) raw[25] else peak
            val vuR = if (raw.size > 26) raw[26] else peak
            val mismatch = if (raw.size > 27) raw[27] != 0L else false
            val hostSynced = if (raw.size > 28) raw[28] else 0L
            return TelemetrySnapshot(
                rxPackets = raw.getOrElse(0) { 0L },
                losslessFrames = raw.getOrElse(1) { 0L },
                fecHealed = raw.getOrElse(2) { 0L },
                wsolaPlc = raw.getOrElse(3) { 0L },
                clockDriftPpm = raw.getOrElse(4) { 0L },
                authErrors = raw.getOrElse(5) { 0L },
                hostSilenceSec = raw.getOrElse(6) { 0L },
                dtxSilent = raw.getOrElse(7) { 0L },
                hostVolumePct = raw.getOrElse(8) { 0L },
                groupDelayMs = raw.getOrElse(9) { 0L },
                dacMs = raw.getOrElse(10) { 0L },
                packetizationUs = raw.getOrElse(11) { 0L },
                jitterUs = raw.getOrElse(12) { 0L },
                adaptiveUs = raw.getOrElse(13) { 0L },
                targetFifoUs = raw.getOrElse(14) { 0L },
                bufferedUs = raw.getOrElse(15) { 0L },
                groupSyncUs = raw.getOrElse(16) { 0L },
                btMs = raw.getOrElse(17) { 0L },
                prebufferReady = raw.getOrElse(18) { 0L },
                codecMode = raw.getOrElse(19) { 0L },
                estimatedLatencyTenthsMs = raw.getOrElse(20) { 0L },
                codecLookaheadTenthsMs = raw.getOrElse(21) { 0L },
                partyPacked = raw.getOrElse(22) { 0L },
                partySyncMs = raw.getOrElse(23) { 0L },
                vuPeak = peak,
                stereoVuLeft = vuL,
                stereoVuRight = vuR,
                wireProtocolMismatch = mismatch,
                hostSyncedStatePacked = hostSynced
            )
        }
    }
}

@Immutable
data class AudioShareUiState(
    val selectedTab: Int = 0, // 0 = Listen, 1 = Broadcast (in Live Stage)
    val hostAddress: String = "192.168.42.129:65530",
    val pinCode: String = "",
    val isConnected: Boolean = false,
    val sharePhoneMic: Boolean = false,
    val sidetoneEnabled: Boolean = false,
    val sidetoneGainPct: Int = 50,
    val micPickupMode: Int = 0, // 0=Auto, 1=Close, 2=Far, 3=Raw
    val micGateThresholdDb: Int = -45, // -65..-30 dBFS (used in Close mode)
    val micRnnoiseEnabled: Boolean = false,
    val headsetConnected: Boolean = false,
    val castPhoneInternalAudio: Boolean = false,
    val sleepRemainingMins: Int = 0,
    val preampGainDb: Float = 0f,
    val bassDb: Float = 0f,
    val vocalDb: Float = 0f,
    val trebleDb: Float = 0f,
    val nightMode: Boolean = false,
    val crossfeed: Boolean = false,
    val gamingLock: Boolean = false,
    val dolbyEffects: Boolean = false,
    val latencyDebug: Boolean = false,
    val channelRole: Int = 0,
    val streamPreset: Int = 0,
    val qualityMode: Int = 0,
    val compressedBitrateKbps: Int = 256,
    val btDelayOverrideMs: Int = 0,
    val forwardPartyToPc: Boolean = false,
    val muteHostSpeakerInParty: Boolean = true,
    val partyCodecProfile: Int = 0,
    val partyBitrateKbps: Int = 256,
    val partyCapturePackages: Set<String> = emptySet(),
    val useMaterialYou: Boolean = false,
    val m3ColorSeed: String = MaterialYouSeed.SAGE.key,
    val exclusiveAudioFocus: Boolean = true,
    val stopOnDisconnect: Boolean = true,
    val mediaStyleNotification: Boolean = true,
    val perRouteProfilesEnabled: Boolean = false,
    val activeOutputRoute: String = "Speaker",
    val activeAudioOutputRoute: AudioOutputRoute = AudioOutputRoute.SPEAKER,
    val showLiveStageOverride: Boolean = false,
    val wireProtocolMismatch: Boolean = false,
    val savedWolHosts: List<WolHostEntry> = emptyList(),
    val discoveredHosts: List<DiscoveredHostItem> = emptyList(),
    val btEarbudsDetected: Boolean = false,
    val pendingInternalAudioCast: Boolean = false,
    val partySilenceWarning: Boolean = false,
    // Hoisted rotation-safe UI workflow state (survives configuration changes)
    val activeSheet: ActiveSheet = ActiveSheet.NONE,
    val awaitingConnectResult: Boolean = false,
    val connectAttemptId: Int = 0,
    val lastHandledAuthFailures: Long = 0L,
    val promptedSilentRejectAttempt: Int = -1,
    val pendingAuthFailureAbort: Boolean = false,
    val manualAuthError: String? = null,
    val manualAuthInfo: String? = null,
    val manualPinTargetOnly: Boolean = false,
    val manualPinUserEdited: Boolean = false,
    val protocolMismatchDismissed: Boolean = false,
    val pendingLocalNetworkAction: PendingLocalNetworkAction? = null,
    val lastObservedRoute: String? = null,
    val autoCheckUpdates: Boolean = false,
    val updateUiState: UpdateUiState = UpdateUiState.Idle
)

/** Rotation-safe state holder for the modular Compose UI. */
class AudioShareViewModel(app: Application) : AndroidViewModel(app) {
    companion object {
        private const val KEY_AUTO_CHECK_UPDATES = "auto_check_updates"
        private const val KEY_LAST_UPDATE_CHECK_MS = "last_update_check_ms"
    }

    private val prefs = app.getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
    private var autoCheckAttempted = false
    private val updateCheckInFlight = AtomicBoolean(false)
    private val updateDownloadInFlight = AtomicBoolean(false)

    private val _uiState = MutableStateFlow(loadInitial())
    val uiState: StateFlow<AudioShareUiState> = _uiState.asStateFlow()

    private val _telemetry = MutableStateFlow(TelemetrySnapshot())
    val telemetry: StateFlow<TelemetrySnapshot> = _telemetry.asStateFlow()

    private val _vuState = MutableStateFlow(TelemetryVuState())
    val vuState: StateFlow<TelemetryVuState> = _vuState.asStateFlow()

    private val _latencyHistory = MutableStateFlow<List<Float>>(emptyList())
    val latencyHistory: StateFlow<List<Float>> = _latencyHistory.asStateFlow()

    private val _partyPeers = MutableStateFlow<List<PartyPeerUiState>>(emptyList())
    val partyPeers: StateFlow<List<PartyPeerUiState>> = _partyPeers.asStateFlow()

    private val telemetryThrottleGate = TelemetryThrottleGate(TELEMETRY_READOUT_INTERVAL_MS)

    private val usbHandoffMonitor = UsbHandoffMonitor(
        context = app,
        initialAutoEnabled = prefs.getBoolean("auto_usb_handoff_enabled", true)
    )
    val usbHandoffAvailable: StateFlow<UsbHandoffCandidate?> = usbHandoffMonitor.availableCandidate
    val autoUsbHandoffEnabled: StateFlow<Boolean> = usbHandoffMonitor.autoUsbHandoffEnabled

    init {
        usbHandoffMonitor.start(
            scope = viewModelScope,
            portProvider = { UsbHandoffMonitor.extractPort(_uiState.value.hostAddress) },
            discoveredUsbHostIpProvider = {
                _uiState.value.discoveredHosts.firstOrNull { it.isUsb }?.addr
            },
            shouldProbeAdb = {
                val snap = _uiState.value
                !(snap.isConnected &&
                    (AudioEngineService.activeStreamIsUsb ||
                        AudioEngineService.isLoopbackHost(snap.hostAddress)))
            },
            isConnectedProvider = { _uiState.value.isConnected },
            isAlreadyOnUsbProvider = {
                val snap = _uiState.value
                snap.isConnected &&
                    (AudioEngineService.activeStreamIsUsb ||
                        AudioEngineService.isLoopbackHost(snap.hostAddress))
            }
        )
    }

    fun setUiVisible(visible: Boolean) {
        usbHandoffMonitor.setUiVisible(visible)
    }

    fun setAutoUsbHandoffEnabled(enabled: Boolean) {
        prefs.edit().putBoolean("auto_usb_handoff_enabled", enabled).apply()
        usbHandoffMonitor.setAutoUsbHandoffEnabled(enabled)
    }

    /**
     * Switches from the current Wi-Fi host to the detected USB-C endpoint
     * (`127.0.0.1` ADB reverse or USB tethering gateway) while preserving
     * pairing PIN, gain, and stream preset, and nudging fast socket rebind.
     */
    fun triggerUsbFastHandoff(context: Context = getApplication()): Boolean {
        val state = _uiState.value
        val candidate = UsbHandoffMonitor.planWifiToUsbHandoff(
            currentHostAddress = state.hostAddress,
            candidate = usbHandoffAvailable.value
        ) ?: return false

        val prevHostAddr = state.hostAddress
        val prevPinCode = state.pinCode
        val port = UsbHandoffMonitor.extractPort(state.hostAddress)
        val targetAddr = candidate.toHostAddress(port)
        val cleanPin = state.pinCode.trim().ifEmpty {
            HostPinStore.getPin(prefs, targetAddr).trim()
        }

        runCatching {
            AudioEngineService.nativeSetStartupPreferences(
                state.streamPreset,
                AudioEngineService.qualityModeToMediaCmd(state.qualityMode),
                AudioEngineService.bitrateKbpsToMediaCmd(state.compressedBitrateKbps)
            )
        }

        _uiState.update {
            it.copy(
                hostAddress = targetAddr,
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
            putExtra("HOST_ADDR", targetAddr)
            putExtra("IS_USB", true)
            putExtra("GAIN_DB", state.preampGainDb)
            putExtra("PIN", cleanPin)
            putExtra(AudioEngineService.EXTRA_PRESERVE_STARTUP_PREFS, true)
        }
        val started = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
            true
        }.getOrDefault(false)
        if (!started) {
            _uiState.update {
                it.copy(
                    hostAddress = prevHostAddr,
                    pinCode = prevPinCode,
                    awaitingConnectResult = false
                )
            }
            return false
        }
        AudioEngineService.resetProtocolMismatchState()
        val keepPartyOrMicTelemetry = state.castPhoneInternalAudio ||
            state.sharePhoneMic ||
            AudioEngineService.isPartyCasting ||
            AudioEngineService.isPhoneMicActive
        if (keepPartyOrMicTelemetry) {
            resetClientTelemetry()
        } else {
            resetTelemetry()
        }
        prefs.edit().putString("last_host_addr", targetAddr).apply()
        if (cleanPin.isNotEmpty()) {
            HostPinStore.savePin(prefs, targetAddr, cleanPin)
        }
        QuickConnectWidgetProvider.requestWidgetUpdate(context)
        usbHandoffMonitor.clearAvailableCandidate()
        return true
    }

    override fun onCleared() {
        usbHandoffMonitor.stop()
        super.onCleared()
    }

    private fun loadInitial(): AudioShareUiState {
        val savedBitrate = prefs.getInt("target_bitrate_kbps", 256).let {
            if (it == 96 || it == 160 || it == 256 || it == 320 || it == 510) it else 256
        }
        val savedPartyCodec = prefs.getInt("party_codec_profile", 0).let {
            if (it in 0..3) it else 0
        }
        val savedPartyBitrate = prefs.getInt("party_bitrate_kbps", 256).let {
            if (it == 96 || it == 160 || it == 256 || it == 320) it else 256
        }
        val hud = prefs.getBoolean("latency_debug", false)
        val savedHost =
            prefs.getString("last_host_addr", "192.168.42.129:65530") ?: "192.168.42.129:65530"
        val savedSeed = prefs.getString("m3_color_seed", MaterialYouSeed.SAGE.key)
            ?: MaterialYouSeed.SAGE.key
        return AudioShareUiState(
            hostAddress = savedHost,
            pinCode = HostPinStore.getPin(prefs, savedHost),
            isConnected = AudioEngineService.isStreaming,
            sharePhoneMic = AudioEngineService.isPhoneMicActive,
            sidetoneEnabled = prefs.getBoolean("sidetone_enabled", false),
            sidetoneGainPct = prefs.getInt("sidetone_gain_pct", 50).coerceIn(0, 100),
            micPickupMode = prefs.getInt("mic_pickup_mode", 0).coerceIn(0, 3),
            micGateThresholdDb = prefs.getInt("mic_gate_threshold_db", -45).coerceIn(-65, -30),
            micRnnoiseEnabled = prefs.getBoolean("mic_rnnoise_enabled", false),
            headsetConnected = run {
                val am = getApplication<Application>().getSystemService(Context.AUDIO_SERVICE)
                    as? android.media.AudioManager
                am != null && AudioEngineService.hasHeadsetOutput(am)
            },
            castPhoneInternalAudio = AudioEngineService.isPartyCasting || AudioEngineService.isPartyCastStarting,
            sleepRemainingMins = AudioEngineService.sleepRemainingMinutes,
            preampGainDb = prefs.getFloat("gain_db", 0f).let { if (it.isFinite()) it.coerceIn(-12f, 24f) else 0f },
            bassDb = prefs.getFloat("bass_db", 0f).let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
            vocalDb = prefs.getFloat("vocal_db", 0f).let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
            trebleDb = prefs.getFloat("treble_db", 0f).let { if (it.isFinite()) it.coerceIn(-12f, 12f) else 0f },
            nightMode = prefs.getBoolean("night_mode", false),
            crossfeed = prefs.getBoolean("crossfeed", false),
            gamingLock = prefs.getBoolean("gaming_lock", false),
            dolbyEffects = prefs.getBoolean("dolby_fx", false),
            latencyDebug = hud,
            channelRole = prefs.getInt("channel_role", 0),
            streamPreset = prefs.getInt("stream_preset", 0).coerceIn(0, 2),
            qualityMode = prefs.getInt("quality_mode", 0),
            compressedBitrateKbps = savedBitrate,
            btDelayOverrideMs = prefs.getInt("bt_delay_override_ms", 0),
            forwardPartyToPc = prefs.getBoolean("party_forward_pc", false),
            muteHostSpeakerInParty = prefs.getBoolean("party_mute_local", true),
            partyCodecProfile = savedPartyCodec,
            partyBitrateKbps = savedPartyBitrate,
            partyCapturePackages = prefs.getStringSet("party_capture_packages", emptySet())?.toSet() ?: emptySet(),
            useMaterialYou = prefs.getBoolean("material_you_enabled", false),
            m3ColorSeed = savedSeed,
            exclusiveAudioFocus = prefs.getBoolean("exclusive_audio_focus", true),
            stopOnDisconnect = prefs.getBoolean("stop_on_disconnect", true),
            mediaStyleNotification = prefs.getBoolean("media_style_notification", true),
            perRouteProfilesEnabled = prefs.getBoolean("per_route_profiles_enabled", false),
            savedWolHosts = WakeOnLanHelper.loadSavedHosts(prefs),
            autoCheckUpdates = prefs.getBoolean(KEY_AUTO_CHECK_UPDATES, false)
        )
    }

    fun update(block: (AudioShareUiState) -> AudioShareUiState) {
        _uiState.update(block)
    }

    fun setMaterialYouEnabled(enabled: Boolean) {
        prefs.edit().putBoolean("material_you_enabled", enabled).apply()
        _uiState.update { it.copy(useMaterialYou = enabled) }
    }

    fun setM3ColorSeed(seed: String) {
        prefs.edit().putString("m3_color_seed", seed).apply()
        _uiState.update { it.copy(m3ColorSeed = seed) }
    }

    fun setExclusiveAudioFocus(enabled: Boolean) {
        prefs.edit().putBoolean("exclusive_audio_focus", enabled).apply()
        _uiState.update { it.copy(exclusiveAudioFocus = enabled) }
    }

    fun setStopOnDisconnect(enabled: Boolean) {
        prefs.edit().putBoolean("stop_on_disconnect", enabled).apply()
        _uiState.update { it.copy(stopOnDisconnect = enabled) }
    }

    fun setMediaStyleNotification(enabled: Boolean) {
        prefs.edit().putBoolean("media_style_notification", enabled).apply()
        _uiState.update { it.copy(mediaStyleNotification = enabled) }
    }

    fun setAutoCheckUpdates(enabled: Boolean) {
        prefs.edit().putBoolean(KEY_AUTO_CHECK_UPDATES, enabled).apply()
        _uiState.update { it.copy(autoCheckUpdates = enabled) }
    }

    fun maybeAutoCheckForUpdates() {
        if (autoCheckAttempted) return
        val snap = _uiState.value
        if (!snap.autoCheckUpdates) return
        val isIdle = !snap.isConnected &&
            !snap.castPhoneInternalAudio &&
            !snap.sharePhoneMic &&
            !AudioEngineService.isClientConnecting
        if (!isIdle) return
        autoCheckAttempted = true
        val lastCheckMs = prefs.getLong(KEY_LAST_UPDATE_CHECK_MS, 0L)
        val nowMs = System.currentTimeMillis()
        if (nowMs >= lastCheckMs && nowMs - lastCheckMs < UpdateChecker.CHECK_INTERVAL_MS) return
        checkForUpdatesNow()
    }

    fun checkForUpdatesNow() {
        if (!updateCheckInFlight.compareAndSet(false, true)) return
        _uiState.update { it.copy(updateUiState = UpdateUiState.Checking) }
        val appContext = getApplication<Application>()
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val installedVersion = UpdateChecker.getInstalledVersionName(appContext)
                val result = UpdateChecker.fetchLatestUpdate(installedVersion)
                if (result is UpdateUiState.UpToDate || result is UpdateUiState.Available) {
                    prefs.edit().putLong(KEY_LAST_UPDATE_CHECK_MS, System.currentTimeMillis()).apply()
                }
                _uiState.update { it.copy(updateUiState = result) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val msg = e.message?.takeIf { it.isNotBlank() } ?: "Update check failed."
                _uiState.update { it.copy(updateUiState = UpdateUiState.Error(msg)) }
            } finally {
                updateCheckInFlight.set(false)
            }
        }
    }

    fun downloadPendingUpdate() {
        val current = _uiState.value.updateUiState
        if (current !is UpdateUiState.Available) return
        if (!updateDownloadInFlight.compareAndSet(false, true)) return
        val offer = current.offer
        val appContext = getApplication<Application>()
        viewModelScope.launch(Dispatchers.IO) {
            try {
                val result = UpdateChecker.enqueueApkDownloadOrBrowserUrl(appContext, offer)
                val browserOutcome = result.fold(
                    onSuccess = { outcome ->
                        when (outcome) {
                            UpdateChecker.DownloadStartResult.EnqueuedInDownloadManager -> Result.success(false)
                            is UpdateChecker.DownloadStartResult.OpenBrowserUrl -> {
                                kotlinx.coroutines.withContext(Dispatchers.Main) {
                                    UpdateChecker.openInBrowser(appContext, outcome.url)
                                }
                            }
                        }
                    },
                    onFailure = { err -> Result.failure(err) }
                )
                browserOutcome.fold(
                    onSuccess = { viaBrowser ->
                        _uiState.update {
                            it.copy(updateUiState = UpdateUiState.DownloadEnqueued(offer.version, viaBrowser))
                        }
                    },
                    onFailure = { err ->
                        val msg = err.message?.takeIf { it.isNotBlank() } ?: "Unable to start update download."
                        _uiState.update { it.copy(updateUiState = UpdateUiState.Error(msg)) }
                    }
                )
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val msg = e.message?.takeIf { it.isNotBlank() } ?: "Unable to start update download."
                _uiState.update { it.copy(updateUiState = UpdateUiState.Error(msg)) }
            } finally {
                updateDownloadInFlight.set(false)
            }
        }
    }

    fun refreshHeadsetConnected(): Boolean {
        val am = getApplication<Application>().getSystemService(Context.AUDIO_SERVICE)
            as? android.media.AudioManager
        val connected = am != null && AudioEngineService.hasHeadsetOutput(am)
        if (_uiState.value.headsetConnected != connected) {
            _uiState.update { it.copy(headsetConnected = connected) }
        }
        return connected
    }

    fun setSidetoneEnabled(enabled: Boolean) {
        val gainPct = _uiState.value.sidetoneGainPct.coerceIn(0, 100)
        prefs.edit().putBoolean("sidetone_enabled", enabled).apply()
        val headset = AudioEngineService.syncSidetoneConfig(getApplication(), enabled, gainPct)
        _uiState.update { it.copy(sidetoneEnabled = enabled, headsetConnected = headset) }
    }

    fun setSidetoneGainPct(gainPct: Int) {
        val clamped = gainPct.coerceIn(0, 100)
        val enabled = _uiState.value.sidetoneEnabled
        prefs.edit().putInt("sidetone_gain_pct", clamped).apply()
        val headset = AudioEngineService.syncSidetoneConfig(getApplication(), enabled, clamped)
        _uiState.update { it.copy(sidetoneGainPct = clamped, headsetConnected = headset) }
    }

    private var lastHostMicCfgGen: Long = 0L
    private var lastLocalMicEditMs: Long = 0L

    fun setMicPickupMode(mode: Int) {
        val clamped = mode.coerceIn(0, 3)
        val cur = _uiState.value
        if (clamped == cur.micPickupMode) return
        lastLocalMicEditMs = android.os.SystemClock.elapsedRealtime()
        prefs.edit().putInt("mic_pickup_mode", clamped).apply()
        AudioEngineService.syncPhoneMicProcessingConfig(
            clamped,
            cur.micGateThresholdDb,
            cur.micRnnoiseEnabled
        )
        _uiState.update { it.copy(micPickupMode = clamped) }
    }

    fun setMicGateThresholdDb(db: Int, persist: Boolean = false) {
        val clamped = db.coerceIn(-65, -30)
        val cur = _uiState.value
        if (clamped == cur.micGateThresholdDb) {
            if (persist) {
                prefs.edit().putInt("mic_gate_threshold_db", clamped).apply()
            }
            return
        }
        lastLocalMicEditMs = android.os.SystemClock.elapsedRealtime()
        if (persist) {
            prefs.edit().putInt("mic_gate_threshold_db", clamped).apply()
        }
        AudioEngineService.syncPhoneMicProcessingConfig(
            cur.micPickupMode,
            clamped,
            cur.micRnnoiseEnabled
        )
        _uiState.update { it.copy(micGateThresholdDb = clamped) }
    }

    fun setMicRnnoiseEnabled(enabled: Boolean) {
        val cur = _uiState.value
        if (enabled == cur.micRnnoiseEnabled) return
        lastLocalMicEditMs = android.os.SystemClock.elapsedRealtime()
        prefs.edit().putBoolean("mic_rnnoise_enabled", enabled).apply()
        AudioEngineService.syncPhoneMicProcessingConfig(
            cur.micPickupMode,
            cur.micGateThresholdDb,
            enabled
        )
        _uiState.update { it.copy(micRnnoiseEnabled = enabled) }
    }

    fun applyHostMicProcessingPacked(packed: Long) {
        val hostGen = (packed ushr 24) and 0xFFFF_FFFFL
        if (hostGen == 0L || hostGen == lastHostMicCfgGen) return
        val mode = (packed and 0x03L).toInt().coerceIn(0, 3)
        val gateDb = ((packed ushr 8) and 0xFFL).toByte().toInt().coerceIn(-65, -30)
        val rnnoise = ((packed ushr 16) and 0x01L) != 0L
        val cur = _uiState.value
        val nowMs = android.os.SystemClock.elapsedRealtime()
        val recentlyEdited = lastLocalMicEditMs != 0L && (nowMs - lastLocalMicEditMs) < 500L
        if (recentlyEdited &&
            (cur.micPickupMode != mode ||
                cur.micGateThresholdDb != gateDb ||
                cur.micRnnoiseEnabled != rnnoise)
        ) {
            return
        }
        lastHostMicCfgGen = hostGen
        if (cur.micPickupMode != mode ||
            cur.micGateThresholdDb != gateDb ||
            cur.micRnnoiseEnabled != rnnoise
        ) {
            prefs.edit()
                .putInt("mic_pickup_mode", mode)
                .putInt("mic_gate_threshold_db", gateDb)
                .putBoolean("mic_rnnoise_enabled", rnnoise)
                .apply()
            _uiState.update {
                it.copy(
                    micPickupMode = mode,
                    micGateThresholdDb = gateDb,
                    micRnnoiseEnabled = rnnoise
                )
            }
        }
    }

    fun setPerRouteProfilesEnabled(enabled: Boolean) {
        prefs.edit().putBoolean("per_route_profiles_enabled", enabled).apply()
        _uiState.update { it.copy(perRouteProfilesEnabled = enabled) }
        if (enabled && loadRouteAudioProfile(_uiState.value.activeAudioOutputRoute) == null) {
            saveCurrentDspToActiveRoute()
        }
    }

    fun setActiveOutputRoute(route: String) {
        val mapped = AudioOutputRoute.fromRouteLabel(route)
        val cur = _uiState.value
        if (cur.activeOutputRoute != route || cur.activeAudioOutputRoute != mapped) {
            _uiState.update { it.copy(activeOutputRoute = route, activeAudioOutputRoute = mapped) }
        }
    }

    private fun routeProfilePrefKey(route: AudioOutputRoute): String = "route_profile_${route.name}"

    private fun legacyRouteKeys(route: AudioOutputRoute): List<String> =
        RouteAudioProfile.legacyRouteKeys(route)

    fun loadRouteAudioProfile(route: AudioOutputRoute): RouteAudioProfile? =
        RouteAudioProfile.loadFromPrefs(prefs, route)

    fun saveRouteAudioProfile(route: AudioOutputRoute, profile: RouteAudioProfile) {
        prefs.edit().putString(routeProfilePrefKey(route), profile.serialize()).apply()
    }

    fun saveCurrentDspToActiveRoute() {
        val snap = _uiState.value
        saveRouteAudioProfile(
            snap.activeAudioOutputRoute,
            RouteAudioProfile(
                bassDb = snap.bassDb,
                midDb = snap.vocalDb,
                trebleDb = snap.trebleDb,
                preampDb = snap.preampGainDb,
                crossfeed = snap.crossfeed,
                nightMode = snap.nightMode
            )
        )
    }

    fun resetRouteAudioProfile(route: AudioOutputRoute) {
        prefs.edit().apply {
            remove(routeProfilePrefKey(route))
            for (legacyKey in legacyRouteKeys(route)) {
                remove("route_prof_${legacyKey}_saved")
                remove("route_prof_${legacyKey}_preamp")
                remove("route_prof_${legacyKey}_bass")
                remove("route_prof_${legacyKey}_vocal")
                remove("route_prof_${legacyKey}_treble")
            }
        }.apply()
    }

    fun loadRouteProfile(route: String): RouteDspProfile? {
        val prof = loadRouteAudioProfile(AudioOutputRoute.fromRouteLabel(route)) ?: return null
        return RouteDspProfile(
            preampGainDb = prof.preampDb,
            bassDb = prof.bassDb,
            vocalDb = prof.midDb,
            trebleDb = prof.trebleDb,
            crossfeed = prof.crossfeed,
            nightMode = prof.nightMode
        )
    }

    fun saveRouteProfile(
        route: String,
        preamp: Float,
        bass: Float,
        vocal: Float,
        treble: Float,
        crossfeed: Boolean = _uiState.value.crossfeed,
        nightMode: Boolean = _uiState.value.nightMode
    ) {
        saveRouteAudioProfile(
            AudioOutputRoute.fromRouteLabel(route),
            RouteAudioProfile(
                bassDb = bass,
                midDb = vocal,
                trebleDb = treble,
                preampDb = preamp,
                crossfeed = crossfeed,
                nightMode = nightMode
            )
        )
    }

    fun resetRouteProfile(route: String) {
        resetRouteAudioProfile(AudioOutputRoute.fromRouteLabel(route))
    }

    fun saveWolHost(name: String, mac: String, lastIp: String = ""): Boolean {
        if (WakeOnLanHelper.parseMacBytes(mac) == null) return false
        val updated = WakeOnLanHelper.saveHost(prefs, name, mac, lastIp)
        _uiState.update { it.copy(savedWolHosts = updated) }
        return true
    }

    fun removeWolHost(mac: String) {
        val updated = WakeOnLanHelper.removeHost(prefs, mac)
        _uiState.update { it.copy(savedWolHosts = updated) }
    }

    /**
     * Auto-captures a Wake-on-LAN MAC address advertised by a discovered PC
     * host when not already saved (or when its LAN IP changed).
     */
    fun autoCaptureDiscoveredWolMac(name: String, hostAddr: String, mac: String) {
        val normalizedMac = WakeOnLanHelper.normalizeMac(mac) ?: return
        val cleanIp = AudioEngineService.extractHostAddress(hostAddr)
        if (cleanIp.isBlank() || AudioEngineService.isLoopbackHost(cleanIp)) return
        val existing = _uiState.value.savedWolHosts.firstOrNull {
            it.mac.equals(normalizedMac, ignoreCase = true)
        }
        if (existing != null && existing.lastIp == cleanIp && existing.name == WakeOnLanHelper.sanitizeName(name)) {
            return
        }
        val updated = WakeOnLanHelper.saveHost(prefs, name, normalizedMac, cleanIp)
        _uiState.update { it.copy(savedWolHosts = updated) }
    }

    /** v1.1 hook: plays a 1 kHz speaker identification chime. */
    fun triggerPingChime(): Boolean = AudioEngineService.triggerPingChime()

    /** Exports a 30s rolling audio snapshot WAV to Music/AudioShareUltra (MediaStore on Q+). */
    fun exportSnapshotWav(context: Context): SnapshotExportResult =
        AudioEngineService.exportSnapshotWav(context)

    fun updateDiscoveredHosts(hosts: List<DiscoveredHostItem>) {
        if (_uiState.value.discoveredHosts != hosts) {
            _uiState.update { it.copy(discoveredHosts = hosts) }
        }
    }

    /**
     * JNI CSV rows are `name|addr|USB|enc` — the 4th field is the beacon's
     * `enc=0/1` flag (absent on older hosts, which are treated as open).
     */
    fun parseDiscoveredCsv(csv: String): List<DiscoveredHostItem> =
        csv.lines().filter { it.isNotBlank() }.mapNotNull { line ->
            val parts = line.split("|")
            val name = parts.getOrNull(0) ?: return@mapNotNull null
            val addr = parts.getOrNull(1) ?: return@mapNotNull null
            val isUsb = parts.getOrNull(2).equals("USB", ignoreCase = true)
            val enc = parts.getOrNull(3) == "1"
            DiscoveredHostItem(name, addr, isUsb, enc)
        }

    /**
     * Parses pipe-delimited rows from [AudioEngineService.getPartyPeersSnapshot]:
     * `ip|delay_ms|gain_db|delay_trim_ms|fec_permille`.
     */
    fun parsePartyPeersSnapshot(snapshot: String): List<PartyPeerUiState> =
        snapshot.lines().filter { it.isNotBlank() }.mapNotNull { line ->
            val parts = line.split("|")
            val ip = parts.getOrNull(0)?.trim()?.takeIf { it.isNotEmpty() } ?: return@mapNotNull null
            val delayMs = parts.getOrNull(1)?.trim()?.toIntOrNull()?.coerceIn(0, 2000) ?: 0
            val gainDb = parts.getOrNull(2)?.trim()?.toFloatOrNull()?.let {
                if (it.isFinite()) {
                    it.coerceIn(
                        AudioEngineService.PARTY_PEER_GAIN_MIN_DB,
                        AudioEngineService.PARTY_PEER_GAIN_MAX_DB
                    )
                } else {
                    0f
                }
            } ?: 0f
            val delayTrimMs = parts.getOrNull(3)?.trim()?.toIntOrNull()?.coerceIn(
                AudioEngineService.PARTY_PEER_DELAY_TRIM_MIN_MS,
                AudioEngineService.PARTY_PEER_DELAY_TRIM_MAX_MS
            ) ?: 0
            val fecPermille = parts.getOrNull(4)?.trim()?.toIntOrNull()?.coerceAtLeast(0) ?: 0
            PartyPeerUiState(
                ip = ip,
                delayMs = delayMs,
                gainDb = gainDb,
                delayTrimMs = delayTrimMs,
                fecPermille = fecPermille
            )
        }

    fun refreshPartyPeers() {
        val parsed = parsePartyPeersSnapshot(AudioEngineService.getPartyPeersSnapshot())
        if (_partyPeers.value != parsed) {
            _partyPeers.value = parsed
        }
    }

    fun clearPartyPeers() {
        if (_partyPeers.value.isNotEmpty()) {
            _partyPeers.value = emptyList()
        }
    }

    fun updatePartyPeerTrim(peerIp: String, gainDb: Float, delayTrimMs: Int) {
        val cleanIp = peerIp.trim()
        if (cleanIp.isEmpty()) return
        val safeGain = if (gainDb.isFinite()) {
            gainDb.coerceIn(
                AudioEngineService.PARTY_PEER_GAIN_MIN_DB,
                AudioEngineService.PARTY_PEER_GAIN_MAX_DB
            )
        } else {
            0f
        }
        val safeDelay = delayTrimMs.coerceIn(
            AudioEngineService.PARTY_PEER_DELAY_TRIM_MIN_MS,
            AudioEngineService.PARTY_PEER_DELAY_TRIM_MAX_MS
        )
        AudioEngineService.setPartyPeerTrim(cleanIp, safeGain, safeDelay)
        _partyPeers.update { list ->
            list.map { peer ->
                if (peer.ip == cleanIp) {
                    peer.copy(gainDb = safeGain, delayTrimMs = safeDelay)
                } else {
                    peer
                }
            }
        }
    }

    fun hasStaleTelemetry(): Boolean =
        _telemetry.value != TelemetrySnapshot() ||
            _vuState.value != TelemetryVuState() ||
            _latencyHistory.value.isNotEmpty() ||
            _uiState.value.wireProtocolMismatch ||
            _uiState.value.btEarbudsDetected ||
            telemetryThrottleGate.hasState() ||
            hostSyncTracker.hasState()

    fun resetTelemetry() {
        _telemetry.value = TelemetrySnapshot()
        _vuState.value = TelemetryVuState()
        _latencyHistory.value = emptyList()
        telemetryThrottleGate.reset()
        hostSyncTracker.reset()
        if (_uiState.value.wireProtocolMismatch || _uiState.value.btEarbudsDetected) {
            _uiState.update {
                it.copy(
                    wireProtocolMismatch = false,
                    btEarbudsDetected = false
                )
            }
        }
    }

    /**
     * Resets PC-client telemetry fields (counters, sparkline history, mismatch/BT flags)
     * while preserving active Party Cast / Phone Mic VU and party sync metrics.
     */
    fun resetClientTelemetry() {
        _telemetry.update { cur ->
            TelemetrySnapshot(
                partyPacked = cur.partyPacked,
                partySyncMs = cur.partySyncMs
            )
        }
        _vuState.update { cur -> TelemetryVuState(partyVu = cur.partyVu) }
        _latencyHistory.value = emptyList()
        telemetryThrottleGate.reset()
        hostSyncTracker.reset()
        if (_uiState.value.wireProtocolMismatch || _uiState.value.btEarbudsDetected) {
            _uiState.update {
                it.copy(
                    wireProtocolMismatch = false,
                    btEarbudsDetected = false
                )
            }
        }
    }

    /**
     * Ingests a 16 Hz (~60 ms) native telemetry tick:
     * - Updates [vuState] immediately on every tick so VU meters stay smooth at 16 Hz.
     * - Propagates discrete state changes immediately into [uiState] and [telemetry].
     * - Throttles pure numeric telemetry readouts and [latencyHistory] sparkline
     *   samples to ~2.78 Hz (effective 360 ms under 60 ms ticks; threshold
     *   [TELEMETRY_READOUT_INTERVAL_MS] = 330 ms).
     */
    private val hostSyncTracker = HostSyncStateTracker()

    fun updateTelemetry(
        raw: LongArray,
        nowMs: Long = android.os.SystemClock.elapsedRealtime()
    ) {
        val isConnectedNow = _uiState.value.isConnected
        val rawSnap = TelemetrySnapshot.fromRaw(raw)
        // When PC client is disconnected (e.g. Party Cast or Phone Mic stays active while
        // nativeStopClient() tears down asynchronously), strip PC-client fields so stale
        // native telemetry cannot repopulate PC VU, counters, BT/mismatch flags, or sparkline.
        val snap = if (isConnectedNow) {
            rawSnap
        } else {
            TelemetrySnapshot(
                partyPacked = rawSnap.partyPacked,
                partySyncMs = rawSnap.partySyncMs
            )
        }
        val partyVu = ((snap.partyPacked ushr 40) and 0xFFL).toInt().coerceIn(0, 100)
        _vuState.value = TelemetryVuState(
            vuPeak = snap.vuPeak,
            stereoVuLeft = snap.stereoVuLeft,
            stereoVuRight = snap.stereoVuRight,
            partyVu = partyVu
        )

        val btDetected = snap.btMs > 0L
        val mismatch = snap.wireProtocolMismatch
        val hostPacked = snap.hostSyncedStatePacked
        val hostSync = hostSyncTracker.evaluate(
            isConnectedNow = isConnectedNow,
            hostSyncedStatePacked = hostPacked
        )
        val justConnected = hostSync.justConnected
        val applyHostState = hostSync.applyHostState

        val discreteState = TelemetryDiscreteState(
            isConnected = isConnectedNow,
            hasRxPackets = snap.rxPackets > 0L,
            dtxSilent = snap.dtxSilent != 0L,
            codecMode = snap.codecMode,
            prebufferReady = snap.prebufferReady != 0L,
            btActive = btDetected,
            wireProtocolMismatch = mismatch,
            authRejected = snap.authErrors > AUTH_ERROR_WARNING_THRESHOLD,
            hostSilentAlert = snap.hostSilenceSec >= 3L,
            partyPeers = (snap.partyPacked and 0xFFL).toInt(),
            partyCodec = (snap.partyPacked ushr 8) and 0xFFL,
            partyPort = ((snap.partyPacked ushr 16) and 0xFFFFL).toInt(),
            hostSyncedStatePacked = hostPacked
        )
        val decision = telemetryThrottleGate.evaluate(
            nowMs = nowMs,
            discreteState = discreteState,
            latencyTenthsMs = snap.estimatedLatencyTenthsMs
        )
        if (decision.emitNumeric) {
            _telemetry.value = snap
        }
        if (!isConnectedNow) {
            if (_latencyHistory.value.isNotEmpty()) {
                _latencyHistory.value = emptyList()
            }
        } else if (decision.pushSparkline) {
            val ms = snap.estimatedLatencyTenthsMs / 10f
            _latencyHistory.update { hist ->
                appendSparklineSample(hist, ms, maxSamples = SPARKLINE_MAX_SAMPLES)
            }
        }

        // On a fresh connect before ASULHST3 arrives (or on legacy hosts that
        // never send ASULHST3), align live session UI to the native engine's
        // neutral startup state (Balanced, Auto, gamingLock=false) without
        // modifying SharedPreferences.
        val resetForFreshConnect = justConnected && !applyHostState
        val hostPreset = (hostPacked and 0x0FL).toInt().coerceIn(0, 2)
        val hostQuality = ((hostPacked ushr 4) and 0x0FL).toInt().coerceIn(0, 4)
        val hostGamingLock = ((hostPacked ushr 12) and 0x1L) != 0L

        if (applyHostState ||
            resetForFreshConnect ||
            _uiState.value.btEarbudsDetected != btDetected ||
            _uiState.value.wireProtocolMismatch != mismatch
        ) {
            _uiState.update { st ->
                st.copy(
                    btEarbudsDetected = btDetected,
                    wireProtocolMismatch = mismatch,
                    streamPreset = when {
                        applyHostState -> hostPreset
                        resetForFreshConnect -> 0
                        else -> st.streamPreset
                    },
                    qualityMode = when {
                        applyHostState -> hostQuality
                        resetForFreshConnect -> 0
                        else -> st.qualityMode
                    },
                    gamingLock = when {
                        applyHostState -> hostGamingLock
                        resetForFreshConnect -> false
                        else -> st.gamingLock
                    }
                )
            }
        }
    }
}
