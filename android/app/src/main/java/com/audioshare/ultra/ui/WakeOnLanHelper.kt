package com.audioshare.ultra.ui

import android.content.SharedPreferences
import androidx.compose.runtime.Immutable
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress

@Immutable
data class WolHostEntry(
    val name: String,
    val mac: String,
    val lastIp: String = ""
)

/**
 * Pure Kotlin Wake-on-LAN (WoL) helper + SharedPreferences store for sleeping PCs.
 *
 * Sends the standard 102-byte AMD Magic Packet (`6 x 0xFF` + `16 x 6-byte MAC`)
 * over UDP broadcast (`255.255.255.255:9`) on [Dispatchers.IO].
 */
object WakeOnLanHelper {
    private const val PREF_KEY = "wol_saved_hosts_v1"
    private const val MAGIC_PACKET_SIZE = 102
    private val NAME_FORBIDDEN_REGEX = Regex("[|\\p{Cntrl}]+")
    private val WHITESPACE_REGEX = Regex("\\s+")
    private val IP_FORBIDDEN_REGEX = Regex("[|\\p{Cntrl}\\s]+")
    private val MAC_REGEX = Regex(
        "^(?:[0-9a-fA-F]{2}(?::[0-9a-fA-F]{2}){5}|[0-9a-fA-F]{2}(?:-[0-9a-fA-F]{2}){5}|[0-9a-fA-F]{12})$"
    )

    /** Parses a colon- or hyphen-separated MAC address (or 12 raw hex digits) into 6 bytes, or null if invalid. */
    fun parseMacBytes(mac: String): ByteArray? {
        val trimmed = mac.trim()
        if (!MAC_REGEX.matches(trimmed)) return null
        val hexOnly = trimmed.replace(":", "").replace("-", "")
        val out = ByteArray(6)
        for (i in 0 until 6) {
            val pair = hexOnly.substring(i * 2, i * 2 + 2)
            val byteVal = pair.toIntOrNull(16) ?: return null
            out[i] = byteVal.toByte()
        }
        return out
    }

    /** Formats a valid MAC string as uppercase `AA:BB:CC:DD:EE:FF`, or returns null if invalid. */
    fun normalizeMac(mac: String): String? {
        val bytes = parseMacBytes(mac) ?: return null
        return bytes.joinToString(":") { "%02X".format(it.toInt() and 0xFF) }
    }

    /** Builds the 102-byte Wake-on-LAN magic packet (`6x0xFF + 16xMAC`). */
    fun buildMagicPacket(macBytes: ByteArray): ByteArray {
        require(macBytes.size == 6) { "MAC address must be 6 bytes" }
        val packet = ByteArray(MAGIC_PACKET_SIZE)
        for (i in 0 until 6) {
            packet[i] = 0xFF.toByte()
        }
        var offset = 6
        repeat(16) {
            System.arraycopy(macBytes, 0, packet, offset, 6)
            offset += 6
        }
        return packet
    }

    /**
     * Derives a `/24` subnet-directed IPv4 broadcast address from [lastIp]
     * (e.g. `"192.168.1.42"` or `"192.168.1.42:65530"` -> `"192.168.1.255"`).
     * Returns `null` for blank, IPv6, loopback, unspecified, multicast, or invalid strings.
     */
    fun deriveSubnetBroadcast(lastIp: String): String? {
        val trimmed = lastIp.trim()
        if (trimmed.isEmpty() || trimmed.startsWith("[")) return null
        val colonCount = trimmed.count { it == ':' }
        if (colonCount > 1) return null // Reject IPv6
        val host = if (colonCount == 1) trimmed.substringBefore(':') else trimmed
        val parts = host.split(".")
        if (parts.size != 4) return null
        val octets = IntArray(4)
        for (i in 0 until 4) {
            val part = parts[i]
            if (part.isEmpty() || part.length > 3 || !part.all { it.isDigit() }) return null
            val v = part.toIntOrNull() ?: return null
            if (v !in 0..255) return null
            octets[i] = v
        }
        // Reject unspecified (0.x.x.x), loopback (127.x.x.x), multicast/reserved (>=224.x.x.x)
        if (octets[0] == 0 || octets[0] == 127 || octets[0] >= 224) return null
        return "${octets[0]}.${octets[1]}.${octets[2]}.255"
    }

    /**
     * Sends a UDP Wake-on-LAN magic packet on [Dispatchers.IO] to both the derived
     * `/24` subnet-directed broadcast address (when [lastIp] is a valid IPv4 host)
     * and the [broadcastAddress] (`255.255.255.255`) fallback.
     */
    suspend fun sendMagicPacket(
        mac: String,
        lastIp: String = "",
        broadcastAddress: String = "255.255.255.255",
        port: Int = 9
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val macBytes = parseMacBytes(mac)
                ?: throw IllegalArgumentException("Invalid MAC address: $mac")
            val payload = buildMagicPacket(macBytes)
            val targets = buildList {
                deriveSubnetBroadcast(lastIp)?.let { add(it) }
                if (broadcastAddress.isNotBlank() && !contains(broadcastAddress)) {
                    add(broadcastAddress)
                }
            }
            if (targets.isEmpty()) {
                throw IllegalArgumentException("No valid broadcast target address")
            }
            var sentAny = false
            var lastError: Throwable? = null
            DatagramSocket().use { socket ->
                socket.broadcast = true
                for (addrStr in targets) {
                    runCatching {
                        val target = InetAddress.getByName(addrStr)
                        val datagram = DatagramPacket(payload, payload.size, target, port)
                        socket.send(datagram)
                        sentAny = true
                    }.onFailure { err ->
                        lastError = err
                    }
                }
            }
            if (!sentAny) {
                throw (lastError ?: IllegalStateException("Failed to send Wake-on-LAN packet"))
            }
        }
    }

    fun loadSavedHosts(prefs: SharedPreferences): List<WolHostEntry> {
        val raw = prefs.getString(PREF_KEY, "").orEmpty()
        if (raw.isBlank()) return emptyList()
        return raw.lines()
            .filter { it.isNotBlank() }
            .mapNotNull { line ->
                val parts = line.split("|")
                val name = parts.getOrNull(0)?.trim().orEmpty()
                val normMac = normalizeMac(parts.getOrNull(1)?.trim().orEmpty())
                val ip = parts.getOrNull(2)?.trim().orEmpty()
                if (name.isEmpty() || normMac == null) null
                else WolHostEntry(name = name, mac = normMac, lastIp = ip)
            }
    }

    internal fun sanitizeName(name: String): String =
        name.replace(NAME_FORBIDDEN_REGEX, " ")
            .replace(WHITESPACE_REGEX, " ")
            .trim()
            .ifEmpty { "Studio PC" }

    internal fun sanitizeIp(lastIp: String): String =
        lastIp.replace(IP_FORBIDDEN_REGEX, "")

    fun saveHost(prefs: SharedPreferences, name: String, mac: String, lastIp: String = ""): List<WolHostEntry> {
        val normMac = normalizeMac(mac) ?: return loadSavedHosts(prefs)
        val cleanName = sanitizeName(name)
        val cleanIp = sanitizeIp(lastIp)
        val current = loadSavedHosts(prefs).filterNot { it.mac.equals(normMac, ignoreCase = true) }
        val updated = listOf(WolHostEntry(cleanName, normMac, cleanIp)) + current
        persistHosts(prefs, updated)
        return updated
    }

    fun removeHost(prefs: SharedPreferences, mac: String): List<WolHostEntry> {
        val targetMac = normalizeMac(mac) ?: mac.trim()
        val updated = loadSavedHosts(prefs).filterNot { it.mac.equals(targetMac, ignoreCase = true) }
        persistHosts(prefs, updated)
        return updated
    }

    private fun persistHosts(prefs: SharedPreferences, hosts: List<WolHostEntry>) {
        val serialized = hosts.joinToString("\n") { "${it.name}|${it.mac}|${it.lastIp}" }
        prefs.edit().putString(PREF_KEY, serialized).apply()
    }
}
