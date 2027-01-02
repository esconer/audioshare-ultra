package com.audioshare.ultra.service

import com.audioshare.ultra.service.AudioEngineService.Companion.BT_DELAY_OVERRIDE_AUTO_MS
import com.audioshare.ultra.service.AudioEngineService.Companion.BT_DELAY_OVERRIDE_MAX_MS
import com.audioshare.ultra.service.AudioEngineService.Companion.BT_DELAY_OVERRIDE_MIN_MS
import com.audioshare.ultra.service.AudioEngineService.Companion.classifyOutputRoute
import com.audioshare.ultra.service.AudioEngineService.Companion.extractHostAddress
import com.audioshare.ultra.service.AudioEngineService.Companion.getMediaOutputDevices
import com.audioshare.ultra.service.AudioEngineService.Companion.isClientConnecting
import com.audioshare.ultra.service.AudioEngineService.Companion.isLoopbackHost
import com.audioshare.ultra.service.AudioEngineService.Companion.isPartyCasting
import com.audioshare.ultra.service.AudioEngineService.Companion.isPhoneMicActive
import com.audioshare.ultra.service.AudioEngineService.Companion.isStreaming
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeGetRealtimeTids
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeLogEvent
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeReportBluetoothDelayMs
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeRequestExclusiveMmapReclaim
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeSendMediaCommand
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeSetGainDb
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeTriggerSocketRebind
import com.audioshare.ultra.service.AudioEngineService.Companion.resolveOutputLatencyMethod
import com.audioshare.ultra.service.AudioEngineService.Companion.sanitizeBtDelayOverrideMs
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.Build
import android.os.PerformanceHintManager
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.KeyEvent
import androidx.annotation.RequiresApi
import com.audioshare.ultra.ui.AudioOutputRoute
import com.audioshare.ultra.ui.RouteAudioProfile
import com.audioshare.ultra.widget.QuickConnectWidgetProvider

internal fun AudioEngineService.updateNowPlayingMetadata(title: String, artist: String, isPlaying: Boolean?) {
    val cleanTitle = sanitizeMetadataText(title)
    val cleanArtist = sanitizeMetadataText(artist)
    val effectiveIsPlaying = isPlaying ?: remoteMediaPlaying
    val playbackStateChanged = effectiveIsPlaying != remoteMediaPlaying
    if (cleanTitle == currentTrackTitle &&
        cleanArtist == currentTrackArtist &&
        !playbackStateChanged
    ) {
        return
    }
    currentTrackTitle = cleanTitle
    currentTrackArtist = cleanArtist
    AudioEngineService.activeTrackTitle = cleanTitle
    AudioEngineService.activeTrackArtist = cleanArtist

    val displayTitle = cleanTitle.ifBlank { "AudioShare Ultra" }
    val displayArtist = cleanArtist.ifBlank { "PC Audio" }
    mediaSession?.setMetadata(
        MediaMetadata.Builder()
            .putString(MediaMetadata.METADATA_KEY_TITLE, displayTitle)
            .putString(MediaMetadata.METADATA_KEY_ARTIST, displayArtist)
            .build()
    )
    updateMediaSessionPlaybackState(effectiveIsPlaying)
    QuickConnectWidgetProvider.requestWidgetUpdate(this)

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


internal fun AudioEngineService.updateMediaSessionPlaybackState(playing: Boolean) {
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


internal fun AudioEngineService.setupHardwareBluetoothMediaSession() {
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
                if (!remoteMediaPlaying) {
                    updateMediaSessionPlaybackState(true)
                    nativeSendMediaCommand(10)
                    if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                }
            }
            override fun onPause() {
                if (remoteMediaPlaying) {
                    updateMediaSessionPlaybackState(false)
                    nativeSendMediaCommand(10)
                    if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                }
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
                        KeyEvent.KEYCODE_MEDIA_PLAY -> {
                            if (!remoteMediaPlaying) {
                                updateMediaSessionPlaybackState(true)
                                nativeSendMediaCommand(10)
                                if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                            }
                            return true
                        }
                        KeyEvent.KEYCODE_MEDIA_PAUSE -> {
                            if (remoteMediaPlaying) {
                                updateMediaSessionPlaybackState(false)
                                nativeSendMediaCommand(10)
                                if (foregroundStarted) startForegroundNotification(currentHostAddr, currentIsUsb)
                            }
                            return true
                        }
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
        updateMediaSessionPlaybackState(remoteMediaPlaying)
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

internal fun AudioEngineService.startBluetoothRouteMonitoring() {
    if (audioDeviceCallback == null) {
        val callback = object : AudioDeviceCallback() {
            override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>) {
                reportBluetoothRoute()
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                AudioEngineService.syncSidetoneConfig(
                    this@startBluetoothRouteMonitoring,
                    prefs.getBoolean("sidetone_enabled", false),
                    prefs.getInt("sidetone_gain_pct", 50)
                )
                mainHandler.removeCallbacks(btRouteRecheckRunnable)
                mainHandler.postDelayed(btRouteRecheckRunnable, 350L)
            }

            override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>) {
                reportBluetoothRoute()
                val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
                AudioEngineService.syncSidetoneConfig(
                    this@startBluetoothRouteMonitoring,
                    prefs.getBoolean("sidetone_enabled", false),
                    prefs.getInt("sidetone_gain_pct", 50)
                )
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


internal fun AudioEngineService.hasActiveWifiAudioSession(): Boolean =
    (isStreaming && !currentIsUsb) || (isPhoneMicActive && !micIsUsb) || isPartyCasting

internal fun AudioEngineService.hasFailoverEligibleUsbSession(): Boolean =
    isStreaming && currentIsUsb

internal fun shouldTrackLinkPropertiesChange(
    handle: Long,
    lastActiveNetworkHandle: Long
): Boolean = (handle == lastActiveNetworkHandle) || (lastActiveNetworkHandle == -1L)


internal fun AudioEngineService.startNetworkMonitoring() {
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
                        if (hasActiveWifiAudioSession() || hasFailoverEligibleUsbSession()) {
                            if (hasActiveWifiAudioSession()) {
                                nativeTriggerSocketRebind()
                            } else {
                                nativeLogEvent(
                                    1,
                                    "usb-failover",
                                    "Wi-Fi network available while on USB; warm-standby failover ready"
                                )
                            }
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
                val isTrackedNetwork = shouldTrackLinkPropertiesChange(handle, lastActiveNetworkHandle)
                if (isTrackedNetwork && currentAddresses.isNotEmpty() && previousAddresses != currentAddresses) {
                    lastNetworkLinkAddresses = currentAddresses
                    if (previousAddresses.isNotEmpty()) {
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
                if (lastActiveNetworkHandle == -1L && currentAddresses.isNotEmpty()) {
                    lastActiveNetworkHandle = handle
                }
            }

            override fun onLost(network: Network) {
                val handle = networkHandleOf(network)
                if (handle == lastActiveNetworkHandle) {
                    lastActiveNetworkHandle = -1L
                    lastNetworkLinkAddresses = emptySet()
                    runCatching {
                        nativeLogEvent(1, "net-roam", "Active network lost during stream")
                    }
                }
            }
        }
        cm.registerNetworkCallback(request, cb)
        networkCallback = cb
    }
}


internal fun AudioEngineService.stopNetworkMonitoring() {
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


internal data class SelectedBluetoothRoute(
    val index: Int,
    val delayMs: Int,
    val mode: String,
)

internal fun selectPreferredBluetoothRoute(
    deviceTypes: List<Int>,
    apiLevel: Int = Build.VERSION.SDK_INT,
): SelectedBluetoothRoute? {
    var best: SelectedBluetoothRoute? = null
    var bestPriority = Int.MAX_VALUE
    for ((index, type) in deviceTypes.withIndex()) {
        val candidatePriority: Int
        val delayMs: Int
        val mode: String
        when {
            type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> {
                candidatePriority = 0
                delayMs = 145
                mode = "A2DP"
            }
            (apiLevel >= Build.VERSION_CODES.S &&
                (type == AudioDeviceInfo.TYPE_BLE_HEADSET ||
                    type == AudioDeviceInfo.TYPE_BLE_SPEAKER)) ||
                (apiLevel >= Build.VERSION_CODES.TIRAMISU &&
                    type == AudioDeviceInfo.TYPE_BLE_BROADCAST) -> {
                candidatePriority = 1
                delayMs = 50
                mode = "BLE-Audio"
            }
            apiLevel >= Build.VERSION_CODES.P && type == AudioDeviceInfo.TYPE_HEARING_AID -> {
                candidatePriority = 2
                delayMs = 65
                mode = "Hearing-Aid"
            }
            type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> {
                candidatePriority = 3
                delayMs = 60
                mode = "SCO"
            }
            else -> continue
        }
        if (candidatePriority < bestPriority) {
            bestPriority = candidatePriority
            best = SelectedBluetoothRoute(index = index, delayMs = delayMs, mode = mode)
            if (bestPriority == 0) break
        }
    }
    return best
}


internal fun AudioEngineService.reportBluetoothRoute(forceSync: Boolean = false) {
    runCatching {
    val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
    var matchedDevice: AudioDeviceInfo? = null
    val (fallbackBtDelayMs, routeMode) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        val devices = AudioEngineService.getMediaOutputDevices(am)
        val selected = selectPreferredBluetoothRoute(
            deviceTypes = devices.map { it.type },
            apiLevel = Build.VERSION.SDK_INT,
        )
        if (selected != null) {
            matchedDevice = devices[selected.index]
            selected.delayMs to selected.mode
        } else {
            0 to "None"
        }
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


internal fun AudioEngineService.detectCurrentOutputRoute(am: AudioManager): AudioOutputRoute {
    val deviceTypes = getMediaOutputDevices(am).map { it.type }
    @Suppress("DEPRECATION")
    val scoActiveLegacy = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU &&
        runCatching { am.isBluetoothScoOn }.getOrDefault(false)
    return classifyOutputRoute(deviceTypes, Build.VERSION.SDK_INT, scoActiveLegacy)
}


internal fun AudioEngineService.checkAndApplyPerRouteAudioProfile(am: AudioManager) {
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
internal fun AudioEngineService.findActiveA2dpDeviceApi31(am: AudioManager): AudioDeviceInfo? =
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
internal fun AudioEngineService.estimateA2dpCodecDelayMsApi31(device: AudioDeviceInfo?): Int {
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


internal fun AudioEngineService.requestAudioFocus(@Suppress("UNUSED_PARAMETER") useDolby: Boolean) {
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

internal fun AudioEngineService.needsWifiLock(): Boolean {
    val isPureUsbListen = currentIsUsb || isLoopbackHost(currentHostAddr)
    return ((isStreaming || isClientConnecting) && !isPureUsbListen && !idleDtxWifiRelaxed) ||
        isPartyCasting ||
        projectionActive ||
        (micCaptureActive && !micIsUsb)
}


internal fun AudioEngineService.releaseWifiLockIfUnused() {
    if (!needsWifiLock()) {
        runCatching { wifiLock?.let { if (it.isHeld) it.release() } }
        runCatching { highPerfWifiLock?.let { if (it.isHeld) it.release() } }
    }
}


internal fun AudioEngineService.updateIdleDtxPowerState(relaxed: Boolean) {
    val allowRelax = relaxed &&
        isStreaming &&
        !isPartyCasting &&
        !projectionActive &&
        !isPhoneMicActive
    if (idleDtxWifiRelaxed == allowRelax) return
    idleDtxWifiRelaxed = allowRelax
    if (allowRelax) {
        releaseWifiLockIfUnused()
    } else {
        if (!serviceDestroyed && !serviceStopped) {
            acquireRealtimeHardwareLocks()
            reschedulePowerAwarePollsNow()
        }
    }
}


internal fun AudioEngineService.acquireRealtimeHardwareLocks() {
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


internal fun AudioEngineService.startThermalMonitoring() {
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


internal fun AudioEngineService.stopThermalMonitoring() {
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


internal fun AudioEngineService.closeAdpfHintSession() {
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


internal fun AudioEngineService.refreshAdpfHintSession() {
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


internal fun AudioEngineService.scheduleAdpfRefresh() {
    adpfHandler.removeCallbacks(adpfRefreshRunnable)
    adpfHandler.postDelayed(adpfRefreshRunnable, 500L)
}


internal fun AudioEngineService.isUsbHost(hostAddr: String): Boolean {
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
