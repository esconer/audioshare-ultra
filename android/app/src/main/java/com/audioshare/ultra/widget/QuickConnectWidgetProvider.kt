package com.audioshare.ultra.widget

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.Log
import android.widget.RemoteViews
import com.audioshare.ultra.MainActivity
import com.audioshare.ultra.R
import com.audioshare.ultra.service.AudioEngineService
import com.audioshare.ultra.ui.HostPinStore
import java.security.MessageDigest
import java.security.SecureRandom

/**
 * Zero-dependency Home Screen Quick-Connect widget (API 26-37 safe).
 * Reuses [com.audioshare.ultra.service.QuickConnectTileService]'s prefs and
 * PIN lookup pattern, guards against stale "Stop" taps after OS kill/reboot,
 * and handles background foreground-service start restrictions gracefully.
 */
class QuickConnectWidgetProvider : AppWidgetProvider() {

    companion object {
        const val ACTION_TOGGLE_CONNECT = "com.audioshare.ultra.widget.ACTION_TOGGLE_CONNECT"
        private const val TAG = "QuickConnectWidget"
        private const val PREFS_NAME = "audioshare_ultra_prefs"
        private const val KEY_WIDGET_ACTION_TOKEN = "widget_action_token"
        private const val KEY_WIDGET_RENDERED_CONNECTED = "widget_rendered_connected"
        private const val EXTRA_WIDGET_TOKEN = "com.audioshare.ultra.widget.EXTRA_WIDGET_TOKEN"
        private const val TOKEN_BYTES = 16
        private const val TOKEN_HEX_LENGTH = TOKEN_BYTES * 2

        private fun getOrCreateWidgetToken(context: Context): String {
            synchronized(this) {
                val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                val existing = prefs.getString(KEY_WIDGET_ACTION_TOKEN, null)
                if (!existing.isNullOrEmpty() && existing.length == TOKEN_HEX_LENGTH) {
                    return existing
                }
                val bytes = ByteArray(TOKEN_BYTES)
                SecureRandom().nextBytes(bytes)
                val sb = StringBuilder(TOKEN_HEX_LENGTH)
                for (b in bytes) {
                    sb.append(String.format("%02x", b))
                }
                val token = sb.toString()
                prefs.edit().putString(KEY_WIDGET_ACTION_TOKEN, token).apply()
                return token
            }
        }

        private fun isValidWidgetToken(context: Context, provided: String?): Boolean {
            if (provided.isNullOrEmpty()) return false
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val stored = prefs.getString(KEY_WIDGET_ACTION_TOKEN, null)
            if (stored.isNullOrEmpty() || stored.length != TOKEN_HEX_LENGTH) return false
            return MessageDigest.isEqual(
                stored.toByteArray(Charsets.UTF_8),
                provided.toByteArray(Charsets.UTF_8)
            )
        }

        fun requestWidgetUpdate(context: Context, statusOverride: String? = null) {
            val appCtx = context.applicationContext ?: context
            val mgr = AppWidgetManager.getInstance(appCtx) ?: return
            val ids = mgr.getAppWidgetIds(
                ComponentName(appCtx, QuickConnectWidgetProvider::class.java)
            )
            if (ids.isEmpty()) return
            for (id in ids) {
                updateWidget(appCtx, mgr, id, statusOverride)
            }
        }

        private fun updateWidget(
            context: Context,
            appWidgetManager: AppWidgetManager,
            appWidgetId: Int,
            statusOverride: String? = null
        ) {
            val views = RemoteViews(context.packageName, R.layout.widget_quick_connect)
            val isActive = AudioEngineService.isStreaming || AudioEngineService.isClientConnecting
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            prefs.edit().putBoolean(KEY_WIDGET_RENDERED_CONNECTED, isActive).apply()
            val lastHost = prefs.getString("last_host_addr", "")?.trim().orEmpty()

            val statusText = when {
                statusOverride != null -> statusOverride
                AudioEngineService.isStreaming -> {
                    val transport = if (AudioEngineService.activeStreamIsUsb) "USB" else "Wi-Fi"
                    val title = AudioEngineService.activeTrackTitle
                    val artist = AudioEngineService.activeTrackArtist
                    when {
                        AudioEngineService.isLocallyMutedState -> "Muted · $transport"
                        title.isNotBlank() && artist.isNotBlank() -> "♪ $title — $artist"
                        title.isNotBlank() -> "♪ $title"
                        else -> "Connected · $transport"
                    }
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
                putExtra(EXTRA_WIDGET_TOKEN, getOrCreateWidgetToken(context))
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
        when (intent.action) {
            Intent.ACTION_MY_PACKAGE_REPLACED,
            Intent.ACTION_BOOT_COMPLETED -> {
                context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .putBoolean(KEY_WIDGET_RENDERED_CONNECTED, false)
                    .apply()
                requestWidgetUpdate(context)
            }
            ACTION_TOGGLE_CONNECT -> {
                if (!isValidWidgetToken(context, intent.getStringExtra(EXTRA_WIDGET_TOKEN))) {
                    return
                }
                handleToggleConnect(context)
            }
        }
    }

    private fun handleToggleConnect(context: Context) {
        val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val lastHost = prefs.getString("last_host_addr", "")?.trim().orEmpty()
        val serviceIntent = Intent(context, AudioEngineService::class.java)

        if (AudioEngineService.isStreaming || AudioEngineService.isClientConnecting) {
            serviceIntent.action = AudioEngineService.ACTION_STOP_CLIENT_ONLY
            runCatching { context.startService(serviceIntent) }
            return
        }

        // If the widget was still rendering "Stop" after an OS process kill or
        // reboot, reset it to idle rather than unexpectedly initiating a new stream.
        if (prefs.getBoolean(KEY_WIDGET_RENDERED_CONNECTED, false)) {
            prefs.edit().putBoolean(KEY_WIDGET_RENDERED_CONNECTED, false).apply()
            requestWidgetUpdate(context)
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
            Log.w(TAG, "Unable to start foreground service from widget: ${e.message}")
            requestWidgetUpdate(context, statusOverride = "Open app to connect")
            launchMainActivity(context)
        }
    }

    private fun launchMainActivity(context: Context) {
        val launchIntent = Intent(context, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        runCatching { context.startActivity(launchIntent) }
    }
}
