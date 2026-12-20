package com.audioshare.ultra.service

import com.audioshare.ultra.service.AudioEngineService.Companion.isLoopbackHost
import android.content.ContentValues
import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFormat
import android.net.LinkProperties
import android.net.Network
import android.os.Build
import android.os.Environment
import android.provider.MediaStore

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

internal fun sanitizeMetadataText(raw: String, maxChars: Int = 80): String {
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


internal fun networkHandleOf(network: Network): Long =
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
        network.networkHandle
    } else {
        network.hashCode().toLong()
    }

internal fun extractNonLoopbackLinkAddresses(linkProperties: LinkProperties?): Set<String> {
    if (linkProperties == null) return emptySet()
    return linkProperties.linkAddresses
        .mapNotNull { linkAddr ->
            val addr = linkAddr.address ?: return@mapNotNull null
            if (addr.isLoopbackAddress) return@mapNotNull null
            addr.hostAddress?.takeIf { host -> host.isNotBlank() && !isLoopbackHost(host) }
        }
        .toSet()
}


internal fun parseNumericInetAddress(ip: String): java.net.InetAddress? {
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

internal fun sharesSubnetPrefix(a: ByteArray, b: ByteArray, prefixLength: Short): Boolean {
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


/**
 * Plays a brief 1 kHz calibration chime on the local speaker/headset so the
 * user can identify this phone in the 2D Spatial Room Stage sheet.
 * Invokes the native Rust DSP ping generator first when a client stream is
 * active, falling back to a lightweight Android AudioTrack tone otherwise.
 */
internal fun AudioEngineService.Companion.triggerPingChimeImpl(): Boolean {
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
internal fun AudioEngineService.Companion.exportSnapshotWavImpl(context: Context): SnapshotExportResult {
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
