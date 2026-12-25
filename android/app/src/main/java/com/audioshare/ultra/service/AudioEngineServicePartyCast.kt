package com.audioshare.ultra.service

import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_PARTY_CAST_STATE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_PHONE_MIC_STATE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_SLEEP_TIMER_STATE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_STREAM_STATE
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_PARTY_CAST_ACTIVE
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_PARTY_CAST_ERROR
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_PHONE_MIC_ACTIVE
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_PHONE_MIC_ERROR
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_SLEEP_REMAINING_MINS
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_STREAM_ACTIVE
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_STREAM_ERROR
import com.audioshare.ultra.service.AudioEngineService.Companion.EXTRA_TARGET_UIDS
import com.audioshare.ultra.service.AudioEngineService.Companion.activePartyPin
import com.audioshare.ultra.service.AudioEngineService.Companion.isClientConnecting
import com.audioshare.ultra.service.AudioEngineService.Companion.isPartyCastStarting
import com.audioshare.ultra.service.AudioEngineService.Companion.isPartyCasting
import com.audioshare.ultra.service.AudioEngineService.Companion.isPhoneMicActive
import com.audioshare.ultra.service.AudioEngineService.Companion.isStreaming
import com.audioshare.ultra.service.AudioEngineService.Companion.micGen
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeLogEvent
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeSetPartyCastMuted
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeSetPartyCodecConfig
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeStopPhoneMic
import com.audioshare.ultra.service.AudioEngineService.Companion.sleepRemainingMinutes
import android.app.*
import android.content.Context
import android.content.Intent
import android.media.AudioManager
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.util.Log
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.ui.HostPinStore
import com.audioshare.ultra.widget.QuickConnectWidgetProvider

internal fun AudioEngineService.startPartyCast(intent: Intent): Int {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
        broadcastPartyCastState(false)
        if (isStreaming || isClientConnecting || micCaptureActive) return Service.START_STICKY
        ensureForegroundBeforeStop()
        stopStreamAndService()
        return Service.START_NOT_STICKY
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
        if (isStreaming || isClientConnecting || micCaptureActive) return Service.START_STICKY
        ensureForegroundBeforeStop()
        stopStreamAndService()
        return Service.START_NOT_STICKY
    }
    if (Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
        !MainActivity.hasLocalNetworkPermission(this)
    ) {
        val errMsg = "Local Network permission is required for Party Mode."
        if (isStreaming || isClientConnecting || micCaptureActive) {
            broadcastPartyCastState(false, errMsg)
            return Service.START_STICKY
        }
        ensureForegroundBeforeStop()
        stopStreamAndService()
        broadcastPartyCastState(false, errMsg)
        return Service.START_NOT_STICKY
    }

    val prevProjectionActive = projectionActive || activeCaster != null
    val prevMicActive = micCaptureActive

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

    val probeHostAddr = if (!isStreaming && !isClientConnecting) {
        "Party Audio Broadcast"
    } else {
        currentHostAddr
    }
    val probeIsUsb = if (!isStreaming && !isClientConnecting) false else currentIsUsb

    // Probe MediaProjection foreground-service promotion BEFORE tearing down
    // any active Party Cast or Phone Mic session so a rejected/restricted start
    // leaves the existing session intact (mirroring ACTION_START_PHONE_MIC).
    if (!startForegroundNotification(
            probeHostAddr,
            probeIsUsb,
            includeProjectionType = true,
            includeMicType = prevMicActive
        )
    ) {
        val errMsg =
            "Unable to start MediaProjection foreground service (permission or Android FGS restriction)"
        if (prevProjectionActive) {
            // Keep existing Party Cast state live and only surface the error message.
            val errIntent = Intent(ACTION_PARTY_CAST_STATE).apply {
                setPackage(packageName)
                putExtra(EXTRA_PARTY_CAST_ACTIVE, true)
                putExtra(EXTRA_PARTY_CAST_ERROR, errMsg)
            }
            sendBroadcast(errIntent)
        } else {
            broadcastPartyCastState(false, errMsg)
        }
        val keepAlive = isStreaming || isClientConnecting || prevMicActive || prevProjectionActive
        if (!keepAlive) {
            ensureForegroundBeforeStop()
            stopStreamAndService()
            return Service.START_NOT_STICKY
        }
        return Service.START_STICKY
    }

    // A repeated toggle can leave the previous caster alive. Signal it to
    // stop without blocking the main looper; the engine thread joins it
    // before starting the replacement projection.
    val previous = activeCaster
    activeCaster = null
    projectionActive = false
    previous?.stopCastingAsync()

    if (!isStreaming && !isClientConnecting) {
        currentHostAddr = probeHostAddr
        currentIsUsb = probeIsUsb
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
            if (it in 0..3) it else 0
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
                if (prevMicActive) {
                    // nativeStopPhoneMic() has already finished on engineExecutor;
                    // safe to drop FOREGROUND_SERVICE_TYPE_MICROPHONE now.
                    startForegroundNotification(
                        currentHostAddr,
                        currentIsUsb,
                        includeProjectionType = true,
                        includeMicType = false
                    )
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
        return if (isStreaming || isClientConnecting) Service.START_STICKY else Service.START_NOT_STICKY
    } catch (e: Exception) {
        runCatching { projection?.stop() }
        Log.e("AudioEngineService", "Unable to start party cast", e)
        ensureForegroundBeforeStop()
        return failPartyCastStart("Party Mode failed: ${e.message ?: "unexpected error"}")
    }
}


internal fun AudioEngineService.failPartyCastStart(reason: String = "Unable to start Party Mode"): Int {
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
        return Service.START_STICKY
    }
    stopStreamAndService()
    broadcastPartyCastState(false, reason)
    return Service.START_NOT_STICKY
}


internal fun AudioEngineService.stopPartyCast(): Int {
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
        return Service.START_STICKY
    }
    stopStreamAndService()
    return Service.START_NOT_STICKY
}


internal fun AudioEngineService.handlePartyCastStopped() {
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

internal fun AudioEngineService.applyLocalPartySpeakerMute(mute: Boolean) {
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


internal fun AudioEngineService.broadcastPartyCastState(active: Boolean, error: String? = null) {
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


internal fun AudioEngineService.broadcastPhoneMicState(active: Boolean, error: String? = null) {
    isPhoneMicActive = active
    val intent = Intent(ACTION_PHONE_MIC_STATE).apply {
        setPackage(packageName)
        putExtra(EXTRA_PHONE_MIC_ACTIVE, active)
        if (!error.isNullOrBlank()) putExtra(EXTRA_PHONE_MIC_ERROR, error)
    }
    sendBroadcast(intent)
}


internal fun AudioEngineService.broadcastSleepTimer(minutes: Int) {
    sleepRemainingMinutes = minutes
    val intent = Intent(ACTION_SLEEP_TIMER_STATE).apply {
        setPackage(packageName)
        putExtra(EXTRA_SLEEP_REMAINING_MINS, minutes)
    }
    sendBroadcast(intent)
}


internal fun AudioEngineService.broadcastStreamState(active: Boolean, error: String?) {
    val intent = Intent(ACTION_STREAM_STATE).apply {
        setPackage(packageName)
        putExtra(EXTRA_STREAM_ACTIVE, active)
        if (error != null) putExtra(EXTRA_STREAM_ERROR, error)
    }
    sendBroadcast(intent)
    // The tile only refreshes while it is listening, so nudge it immediately
    // whenever the stream state changes (including the async connect result).
    QuickConnectTileService.requestTileUpdate(this, immediate = true)
    QuickConnectWidgetProvider.requestWidgetUpdate(this)
}
