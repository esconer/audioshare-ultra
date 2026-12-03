package com.audioshare.ultra.ui

import android.content.SharedPreferences

/**
 * Per-host PIN persistence backed by `SharedPreferences`.
 *
 * Switching between multiple PCs (for example Linux <-> Windows) keeps each
 * host's pairing PIN isolated under `host_pin_v1_<host>`, while migrating any
 * legacy global `pin_code` entry once into `host_pin_v1_<last_host_addr>` so
 * existing single-host users keep their saved PIN without cross-host leaks.
 */
internal object HostPinStore {
    private const val PREFIX = "host_pin_v1_"
    private const val LEGACY_KEY = "pin_code"
    private const val LAST_HOST_KEY = "last_host_addr"

    internal fun normalizeHost(host: String): String {
        val raw = host.trim().lowercase()
        if (raw.isEmpty()) return ""
        if (raw.startsWith("[")) {
            val closeIdx = raw.indexOf(']')
            if (closeIdx < 0) return raw
            val hostPart = raw.substring(0, closeIdx + 1)
            val afterBracket = raw.substring(closeIdx + 1)
            val port = if (afterBracket.startsWith(":")) afterBracket.substring(1).trim() else ""
            return if (port.isNotEmpty()) "$hostPart:$port" else "$hostPart:65530"
        }
        val colonCount = raw.count { it == ':' }
        return when {
            colonCount == 0 -> "$raw:65530"
            colonCount == 1 -> {
                val base = raw.substringBefore(':').trim()
                val port = raw.substringAfter(':').trim()
                if (base.isEmpty()) "" else if (port.isNotEmpty()) "$base:$port" else "$base:65530"
            }
            else -> "[$raw]:65530"
        }
    }

    private fun keyFor(host: String): String = PREFIX + normalizeHost(host)

    /**
     * Migrates any legacy global `pin_code` once into `host_pin_v1_<last_host_addr>`
     * and deletes `LEGACY_KEY` so it can never leak onto another host.
     */
    private fun migrateLegacyPinIfNeeded(prefs: SharedPreferences) {
        if (!prefs.contains(LEGACY_KEY)) return
        val legacyPin = (prefs.getString(LEGACY_KEY, "") ?: "").trim()
        val lastHost = normalizeHost(prefs.getString(LAST_HOST_KEY, "") ?: "")
        if (lastHost.isEmpty()) return
        prefs.edit().apply {
            val targetKey = keyFor(lastHost)
            if (!prefs.contains(targetKey)) {
                putString(targetKey, legacyPin)
            }
            remove(LEGACY_KEY)
        }.apply()
    }

    /**
     * Returns the saved PIN for [host], or `null` if no PIN has ever been
     * stored for this host.
     */
    fun getSavedPinForHost(prefs: SharedPreferences, host: String): String? {
        migrateLegacyPinIfNeeded(prefs)
        val normHost = normalizeHost(host)
        if (normHost.isEmpty()) return null
        return prefs.getString(keyFor(normHost), null)
    }

    /**
     * Returns the saved PIN for [host], or `""` when [host] is blank or has no
     * saved PIN.
     */
    fun getPin(prefs: SharedPreferences, host: String): String {
        migrateLegacyPinIfNeeded(prefs)
        val cleanHost = host.trim()
        if (cleanHost.isEmpty()) {
            return ""
        }
        return getSavedPinForHost(prefs, cleanHost) ?: ""
    }

    /**
     * Saves [pin] strictly under the per-host key for [host] without touching
     * the deprecated global `pin_code` key.
     */
    fun savePin(prefs: SharedPreferences, host: String, pin: String) {
        migrateLegacyPinIfNeeded(prefs)
        val normHost = normalizeHost(host)
        val cleanPin = pin.trim()
        if (normHost.isEmpty()) return
        prefs.edit().putString(keyFor(normHost), cleanPin).apply()
    }
}
