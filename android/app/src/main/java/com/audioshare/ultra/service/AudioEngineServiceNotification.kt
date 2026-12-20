package com.audioshare.ultra.service

import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_MEDIA_NEXT
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_MEDIA_PLAY_PAUSE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_MEDIA_PREV
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_REMOTE_PLAY_PAUSE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_STOP_PARTY_CAST
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_STOP_PHONE_MIC
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_TOGGLE_MIC_MUTE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_TOGGLE_MUTE
import com.audioshare.ultra.service.AudioEngineService.Companion.ACTION_TOGGLE_PARTY_MUTE
import com.audioshare.ultra.service.AudioEngineService.Companion.isClientConnecting
import com.audioshare.ultra.service.AudioEngineService.Companion.isPartyCasting
import com.audioshare.ultra.service.AudioEngineService.Companion.isStreaming
import com.audioshare.ultra.service.AudioEngineService.Companion.nativeLogEvent
import android.app.*
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.R

internal fun AudioEngineService.startForegroundNotification(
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


internal fun AudioEngineService.postForegroundNotification(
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


internal fun AudioEngineService.ensureForegroundBeforeStop() {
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
