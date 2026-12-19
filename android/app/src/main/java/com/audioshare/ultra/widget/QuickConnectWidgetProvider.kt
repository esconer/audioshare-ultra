package com.audioshare.ultra.widget

import android.app.ForegroundServiceStartNotAllowedException
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.widget.RemoteViews
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.R
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.ui.HostPinStore

/**
 * Zero-dependency Home Screen Quick-Connect widget (API 26-37 safe).
 * Reuses [com.audioshare.ultra.service.QuickConnectTileService]'s prefs and
 * PIN lookup pattern and guards `startForegroundService()` against
 * [ForegroundServiceStartNotAllowedException] on API 31+.
 */
class QuickConnectWidgetProvider : AppWidgetProvider() {

    companion object {
        const val ACTION_TOGGLE_CONNECT = "com.audioshare.ultra.widget.ACTION_TOGGLE_CONNECT"

        fun requestWidgetUpdate(context: Context) {
            val appCtx = context.applicationContext ?: context
            val mgr = AppWidgetManager.getInstance(appCtx) ?: return
            val ids = mgr.getAppWidgetIds(
                ComponentName(appCtx, QuickConnectWidgetProvider::class.java)
            )
            if (ids.isEmpty()) return
            for (id in ids) {
                updateWidget(appCtx, mgr, id)
            }
        }

        private fun updateWidget(
            context: Context,
            appWidgetManager: AppWidgetManager,
            appWidgetId: Int
        ) {
            val views = RemoteViews(context.packageName, R.layout.widget_quick_connect)
            val isActive = AudioEngineService.isStreaming || AudioEngineService.isClientConnecting
            val prefs = context.getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
            val lastHost = prefs.getString("last_host_addr", "")?.trim().orEmpty()

            val statusText = when {
                AudioEngineService.isStreaming -> {
                    val latencyMs = AudioEngineService.latestLatencyMs
                    val transport = if (AudioEngineService.activeStreamIsUsb) "USB" else "Wi-Fi"
                    if (latencyMs > 0) "Connected · ${latencyMs} ms · $transport" else "Connected · $transport"
                }
                AudioEngineService.isClientConnecting -> "Connecting…"
                lastHost.isNotEmpty() -> lastHost
                else -> "Tap to configure host"
            }

            views.setTextViewText(R.id.widget_title, "AudioShare Ultra")
            views.setTextViewText(R.id.widget_status, statusText)
            views.setTextViewText(R.id.widget_action_btn, if (isActive) "Stop" else "Connect")

            val toggleIntent = Intent(context, QuickConnectWidgetProvider::class.java).apply {
                action = ACTION_TOGGLE_CONNECT
            }
            val pendingFlags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            val togglePendingIntent = PendingIntent.getBroadcast(
                context,
                appWidgetId,
                toggleIntent,
                pendingFlags
            )
            views.setOnClickPendingIntent(R.id.widget_action_btn, togglePendingIntent)

            val launchIntent = Intent(context, MainActivity::class.java).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            }
            val launchPendingIntent = PendingIntent.getActivity(
                context,
                0,
                launchIntent,
                pendingFlags
            )
            views.setOnClickPendingIntent(R.id.widget_root, launchPendingIntent)

            appWidgetManager.updateAppWidget(appWidgetId, views)
        }
    }

    override fun onUpdate(
        context: Context,
        appWidgetManager: AppWidgetManager,
        appWidgetIds: IntArray
    ) {
        for (appWidgetId in appWidgetIds) {
            updateWidget(context, appWidgetManager, appWidgetId)
        }
    }

    override fun onReceive(context: Context, intent: Intent) {
        super.onReceive(context, intent)
        if (intent.action == ACTION_TOGGLE_CONNECT) {
            handleToggleConnect(context)
            requestWidgetUpdate(context)
        }
    }

    private fun handleToggleConnect(context: Context) {
        val prefs = context.getSharedPreferences("audioshare_ultra_prefs", Context.MODE_PRIVATE)
        val lastHost = prefs.getString("last_host_addr", "")?.trim().orEmpty()
        val serviceIntent = Intent(context, AudioEngineService::class.java)

        if (AudioEngineService.isStreaming || AudioEngineService.isClientConnecting) {
            serviceIntent.action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
            runCatching { context.startService(serviceIntent) }
            return
        }

        val isLoopback = MainActivity.isLoopbackAddress(lastHost) ||
            AudioEngineService.isLoopbackHost(lastHost)
        val missingLocalNetworkPerm = !isLoopback &&
            Build.VERSION.SDK_INT >= MainActivity.API_LEVEL_ANDROID_17 &&
            !MainActivity.hasLocalNetworkPermission(context)

        if (lastHost.isBlank() || missingLocalNetworkPerm) {
            launchMainActivity(context)
            return
        }

        serviceIntent.putExtra("HOST_ADDR", lastHost)
        serviceIntent.putExtra("PIN", HostPinStore.getPin(prefs, lastHost))

        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(serviceIntent)
            } else {
                context.startService(serviceIntent)
            }
        } catch (e: RuntimeException) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                e is ForegroundServiceStartNotAllowedException
            ) {
                launchMainActivity(context)
            } else {
                launchMainActivity(context)
            }
        }
    }

    private fun launchMainActivity(context: Context) {
        val launchIntent = Intent(context, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        runCatching { context.startActivity(launchIntent) }
    }
}
