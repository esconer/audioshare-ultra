package com.audioshare.ultra.service

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.ui.HostPinStore

class QuickConnectTileService : TileService() {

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
        } else {
            tile.state = Tile.STATE_INACTIVE
            tile.label = "PC Audio"
        }
        tile.updateTile()
    }
}
