package com.audioshare.ultra.service

import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.ui.HostPinStore
import java.util.concurrent.atomic.AtomicReference

class QuickConnectTileService : TileService() {

    companion object {
        private data class TileStateKey(
            val isStreaming: Boolean,
            val isClientConnecting: Boolean,
            val isUsb: Boolean,
            val hostAddr: String
        )

        private val lastRequestedState = AtomicReference<TileStateKey?>(null)

        /**
         * Requests a Quick Settings tile refresh on API 24+ only when discrete
         * stream state changes (connected/disconnected, connecting, transport
         * mode, or host address). Live latency is read on-demand in
         * [onStartListening] when the user opens the Quick Settings shade.
         */
        @Suppress("UNUSED_PARAMETER")
        fun requestTileUpdate(context: Context, immediate: Boolean = false) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) return
            val nextState = TileStateKey(
                isStreaming = AudioEngineService.isStreaming,
                isClientConnecting = AudioEngineService.isClientConnecting,
                isUsb = AudioEngineService.activeStreamIsUsb,
                hostAddr = AudioEngineService.activeHostAddr
            )
            val prevState = lastRequestedState.getAndSet(nextState)
            if (prevState == nextState) return
            val appCtx = context.applicationContext ?: context
            runCatching {
                TileService.requestListeningState(
                    appCtx,
                    ComponentName(appCtx, QuickConnectTileService::class.java)
                )
            }
        }
    }

    override fun onStartListening() {
        super.onStartListening()
        syncTileState(AudioEngineService.isStreaming || AudioEngineService.isClientConnecting)
    }

    override fun onClick() {
        super.onClick()
        val prefs = getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
        val lastHost = prefs.getString("last_host_addr", "")?.trim().orEmpty()

        val intent = Intent(this, AudioEngineService::class.java)
        if (AudioEngineService.isStreaming || AudioEngineService.isClientConnecting) {
            intent.action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
            runCatching { startService(intent) }
            syncTileState(false)
        } else {
            val isLoopback = MainActivity.isLoopbackAddress(lastHost) ||
                AudioEngineService.isLoopbackHost(lastHost)
            val missingLocalNetworkPerm = !isLoopback &&
                Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
                !MainActivity.hasLocalNetworkPermission(this)
            if (lastHost.isBlank() || missingLocalNetworkPerm) {
                launchMainActivityAndCollapse()
                syncTileState(false)
                return
            }
            intent.putExtra("HOST_ADDR", lastHost)
            intent.putExtra("PIN", HostPinStore.getPin(prefs, lastHost))
            val launched = runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    startForegroundService(intent)
                } else {
                    startService(intent)
                }
            }.isSuccess
            syncTileState(launched)
        }
    }

    private fun launchMainActivityAndCollapse() {
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                val pendingIntent = PendingIntent.getActivity(
                    this,
                    0,
                    launchIntent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
                startActivityAndCollapse(pendingIntent)
            } else {
                @Suppress("DEPRECATION")
                startActivityAndCollapse(launchIntent)
            }
        }
    }

    private fun syncTileState(streaming: Boolean) {
        val tile = qsTile ?: return
        if (streaming) {
            tile.state = Tile.STATE_ACTIVE
            tile.label = "PC Audio: ON"
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val isConnected = AudioEngineService.isStreaming
                val latencyMs = if (isConnected) {
                    val cached = AudioEngineService.latestLatencyMs
                    if (cached > 0) {
                        cached
                    } else {
                        runCatching { AudioEngineService.nativeGetTelemetry() }
                            .getOrNull()
                            ?.let { AudioEngineService.updateLiveLatencyFromTelemetry(it) }
                            ?: 0
                    }
                } else {
                    0
                }
                tile.subtitle = when {
                    !isConnected -> "Connecting…"
                    latencyMs > 0 -> {
                        val transport = if (AudioEngineService.activeStreamIsUsb) "USB" else "Wi-Fi"
                        "$latencyMs ms • $transport"
                    }
                    else -> "Streaming"
                }
            }
        } else {
            tile.state = Tile.STATE_INACTIVE
            tile.label = "PC Audio"
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                tile.subtitle = "Tap to connect"
            }
        }
        tile.updateTile()
    }
}
