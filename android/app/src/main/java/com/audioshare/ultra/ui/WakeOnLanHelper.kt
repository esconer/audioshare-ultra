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

    /** Parses a colon- or hyphen-separated MAC address into 6 raw bytes, or null if invalid. */
    fun parseMacBytes(mac: String): ByteArray? {
        val hexOnly = mac.trim().replace(":", "").replace("-", "")
        if (hexOnly.length != 12) return null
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

    /** Sends a UDP Wake-on-LAN magic packet on [Dispatchers.IO]. */
    suspend fun sendMagicPacket(
        mac: String,
        broadcastAddress: String = "255.255.255.255",
        port: Int = 9
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val macBytes = parseMacBytes(mac)
                ?: throw IllegalArgumentException("Invalid MAC address: $mac")
            val payload = buildMagicPacket(macBytes)
            val target = InetAddress.getByName(broadcastAddress)
            DatagramSocket().use { socket ->
                socket.broadcast = true
                val datagram = DatagramPacket(payload, payload.size, target, port)
                socket.send(datagram)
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
                val mac = parts.getOrNull(1)?.trim().orEmpty()
                val ip = parts.getOrNull(2)?.trim().orEmpty()
                if (name.isEmpty() || parseMacBytes(mac) == null) null
                else WolHostEntry(name = name, mac = mac, lastIp = ip)
            }
    }

    fun saveHost(prefs: SharedPreferences, name: String, mac: String, lastIp: String = ""): List<WolHostEntry> {
        val normMac = normalizeMac(mac) ?: return loadSavedHosts(prefs)
        val cleanName = name.trim().replace("|", " ").ifEmpty { "Studio PC" }
        val cleanIp = lastIp.trim().replace("|", "")
        val current = loadSavedHosts(prefs).filterNot { it.mac.equals(normMac, ignoreCase = true) }
        val updated = listOf(WolHostEntry(cleanName, normMac, cleanIp)) + current
        persistHosts(prefs, updated)
        return updated
    }

    fun removeHost(prefs: SharedPreferences, mac: String): List<WolHostEntry> {
        val updated = loadSavedHosts(prefs).filterNot { it.mac.equals(mac, ignoreCase = true) }
        persistHosts(prefs, updated)
        return updated
    }

    private fun persistHosts(prefs: SharedPreferences, hosts: List<WolHostEntry>) {
        val serialized = hosts.joinToString("\n") { "${it.name}|${it.mac}|${it.lastIp}" }
        prefs.edit().putString(PREF_KEY, serialized).apply()
    }
}
