package com.audioshare.ultra.service

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbManager
import android.os.BatteryManager
import android.os.SystemClock
import androidx.compose.runtime.Immutable
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.net.Inet4Address
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.Socket

/**
 * Candidate USB-C transport endpoint discovered on the Android device for
 * Wi-Fi -> USB fast-rebind handoff.
 */
@Immutable
sealed interface UsbHandoffCandidate {
    val hostIp: String
    val displayLabel: String

    fun toHostAddress(port: Int = UsbHandoffMonitor.DEFAULT_HOST_PORT): String = "$hostIp:$port"

    @Immutable
    data object AdbLoopback : UsbHandoffCandidate {
        override val hostIp: String = "127.0.0.1"
        override val displayLabel: String = "USB-C ADB"
    }

    @Immutable
    data class UsbTethering(
        val gatewayIp: String,
        val interfaceName: String = "rndis0"
    ) : UsbHandoffCandidate {
        override val hostIp: String get() = gatewayIp
        override val displayLabel: String = "USB-C Tether"
    }
}

/**
 * Pure, clock-injectable debouncer that requires a candidate transition to
 * remain stable for [debounceMs] before promoting it, preventing rapid cable
 * or interface-bringup flapping from interrupting live playback.
 */
class UsbHandoffDebouncer(
    private val debounceMs: Long = UsbHandoffMonitor.DEBOUNCE_MS
) {
    private var confirmed: UsbHandoffCandidate? = null
    private var pending: UsbHandoffCandidate? = null
    private var pendingSinceMs: Long = 0L

    fun update(rawCandidate: UsbHandoffCandidate?, nowElapsedMs: Long): UsbHandoffCandidate? {
        if (rawCandidate == confirmed) {
            pending = confirmed
            pendingSinceMs = nowElapsedMs
            return confirmed
        }
        if (rawCandidate != pending) {
            pending = rawCandidate
            pendingSinceMs = nowElapsedMs
            return confirmed
        }
        if (nowElapsedMs - pendingSinceMs >= debounceMs) {
            confirmed = rawCandidate
        }
        return confirmed
    }

    fun reset() {
        confirmed = null
        pending = null
        pendingSinceMs = 0L
    }
}

/**
 * Monitors Android USB-C transport readiness (ADB reverse loopback on
 * `127.0.0.1` and active USB tethering interfaces `rndis0`/`ncm0`/`usb0`)
 * with debounce and opt-in auto-handoff gating.
 */
class UsbHandoffMonitor(
    private val context: Context,
    initialAutoEnabled: Boolean = true,
    debounceMs: Long = DEBOUNCE_MS,
    private val pollIntervalMs: Long = POLL_INTERVAL_MS
) {
    private val appContext = context.applicationContext
    private val debouncerLock = Any()
    private val debouncer = UsbHandoffDebouncer(debounceMs)
    private var monitorJob: Job? = null

    private val _availableCandidate = MutableStateFlow<UsbHandoffCandidate?>(null)
    val availableCandidate: StateFlow<UsbHandoffCandidate?> = _availableCandidate.asStateFlow()

    private val _autoUsbHandoffEnabled = MutableStateFlow(initialAutoEnabled)
    val autoUsbHandoffEnabled: StateFlow<Boolean> = _autoUsbHandoffEnabled.asStateFlow()

    @Volatile
    var lastWifiHostAddr: String = ""
        private set

    private val uiVisibleFlow = MutableStateFlow(true)

    fun setAutoUsbHandoffEnabled(enabled: Boolean) {
        _autoUsbHandoffEnabled.value = enabled
    }

    fun setUiVisible(visible: Boolean) {
        uiVisibleFlow.value = visible
    }

    fun recordWifiHostAddr(hostAddr: String) {
        val trimmed = hostAddr.trim()
        if (trimmed.isNotEmpty() && !AudioEngineService.isLoopbackHost(trimmed)) {
            lastWifiHostAddr = trimmed
        }
    }

    fun clearLastWifiHostAddr() {
        lastWifiHostAddr = ""
    }

    fun start(
        scope: CoroutineScope,
        portProvider: () -> Int = { DEFAULT_HOST_PORT },
        discoveredUsbHostIpProvider: () -> String? = { null },
        shouldProbeAdb: () -> Boolean = { true },
        isConnectedProvider: () -> Boolean = { false },
        isAlreadyOnUsbProvider: () -> Boolean = { false }
    ) {
        synchronized(debouncerLock) {
            if (monitorJob?.isActive == true) return
            monitorJob = scope.launch(Dispatchers.IO) {
                while (isActive) {
                    if (!uiVisibleFlow.value) {
                        uiVisibleFlow.first { it }
                        if (!isActive) break
                    }
                    if (isAlreadyOnUsbProvider()) {
                        synchronized(debouncerLock) {
                            if (!isActive || monitorJob != coroutineContext[Job]) return@synchronized
                            debouncer.reset()
                            if (_availableCandidate.value != null) {
                                _availableCandidate.value = null
                            }
                        }
                        delay(IDLE_POLL_INTERVAL_MS)
                        continue
                    }
                    val port = portProvider().takeIf { it in 1..65535 } ?: DEFAULT_HOST_PORT
                    val raw = probeRawCandidate(
                        port = port,
                        discoveredUsbHostIp = discoveredUsbHostIpProvider(),
                        shouldProbeAdb = shouldProbeAdb()
                    )
                    synchronized(debouncerLock) {
                        if (!isActive || monitorJob != coroutineContext[Job]) return@synchronized
                        val stable = debouncer.update(raw, SystemClock.elapsedRealtime())
                        if (_availableCandidate.value != stable) {
                            _availableCandidate.value = stable
                        }
                    }
                    val nextDelayMs = if (isConnectedProvider()) pollIntervalMs else IDLE_POLL_INTERVAL_MS
                    delay(nextDelayMs)
                }
            }
        }
    }

    fun stop() {
        val jobToCancel = synchronized(debouncerLock) {
            val job = monitorJob
            monitorJob = null
            debouncer.reset()
            _availableCandidate.value = null
            job
        }
        jobToCancel?.cancel()
    }

    fun clearAvailableCandidate() {
        synchronized(debouncerLock) {
            debouncer.reset()
            _availableCandidate.value = null
        }
    }

    /**
     * Performs an immediate raw probe (intended for background/IO execution)
     * and publishes the result if valid.
     */
    fun probeRawCandidate(
        port: Int = DEFAULT_HOST_PORT,
        discoveredUsbHostIp: String? = null,
        shouldProbeAdb: Boolean = true
    ): UsbHandoffCandidate? {
        if (shouldProbeAdb && isUsbCableAttached(appContext) && probeAdbLoopbackReachable(port)) {
            return UsbHandoffCandidate.AdbLoopback
        }
        return detectActiveUsbTethering(discoveredUsbHostIp)
    }

    companion object {
        const val DEFAULT_HOST_PORT: Int = 65530
        const val DEBOUNCE_MS: Long = 1_500L
        const val POLL_INTERVAL_MS: Long = 1_500L
        const val IDLE_POLL_INTERVAL_MS: Long = 5_000L
        private const val ADB_PROBE_TIMEOUT_MS: Int = 150

        fun isUsbTetherInterfaceName(name: String): Boolean {
            val lower = name.trim().lowercase()
            return lower == "rndis0" ||
                lower == "ncm0" ||
                lower == "usb0" ||
                lower.startsWith("rndis") ||
                lower.startsWith("ncm") ||
                lower.startsWith("usb")
        }

        /**
         * Returns `true` when [context] reports an attached USB data/power cable
         * via [BatteryManager.BATTERY_PLUGGED_USB] or an active [UsbManager]
         * device attachment.
         */
        fun isUsbCableAttached(context: Context): Boolean {
            val pluggedUsb = runCatching {
                val batteryIntent = context.registerReceiver(
                    null,
                    IntentFilter(Intent.ACTION_BATTERY_CHANGED)
                )
                val plugged = batteryIntent?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0
                (plugged and BatteryManager.BATTERY_PLUGGED_USB) != 0
            }.getOrDefault(false)
            if (pluggedUsb) return true
            return runCatching {
                val usbManager = context.getSystemService(Context.USB_SERVICE) as? UsbManager
                usbManager?.deviceList?.isNotEmpty() == true
            }.getOrDefault(false)
        }

        /**
         * Checks whether a desktop `adb reverse tcp:<port> tcp:<port>` tunnel is
         * actively accepting local TCP connections on `127.0.0.1:<port>`.
         */
        fun probeAdbLoopbackReachable(
            port: Int = DEFAULT_HOST_PORT,
            timeoutMs: Int = ADB_PROBE_TIMEOUT_MS
        ): Boolean = runCatching {
            Socket().use { socket ->
                socket.connect(InetSocketAddress("127.0.0.1", port), timeoutMs)
                true
            }
        }.getOrDefault(false)

        /**
         * Enumerates active OS network interfaces for USB tethering links
         * (`rndis0`, `ncm0`, `usb0`) with an RFC1918 IPv4 address.
         * Requires a real discovered host beacon (`discoveredUsbHostIp`) on the
         * USB tethering subnet; never synthesizes a speculative `.1` IP.
         */
        fun detectActiveUsbTethering(
            discoveredUsbHostIp: String? = null
        ): UsbHandoffCandidate.UsbTethering? = runCatching {
            if (discoveredUsbHostIp.isNullOrBlank()) return@runCatching null
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return@runCatching null
            while (ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                val name = iface.name ?: continue
                if (!iface.isUp || iface.isLoopback || !isUsbTetherInterfaceName(name)) {
                    continue
                }
                val addrs = iface.inetAddresses
                while (addrs.hasMoreElements()) {
                    val addr = addrs.nextElement()
                    if (addr is Inet4Address &&
                        !addr.isLoopbackAddress &&
                        !addr.isLinkLocalAddress &&
                        addr.isSiteLocalAddress
                    ) {
                        val localIp = addr.hostAddress ?: continue
                        val gateway = deriveUsbTetherGatewayIp(localIp, discoveredUsbHostIp)
                            ?: continue
                        return@runCatching UsbHandoffCandidate.UsbTethering(
                            gatewayIp = gateway,
                            interfaceName = name
                        )
                    }
                }
            }
            null
        }.getOrNull()

        /**
         * Parses an IPv4 dotted-quad into 4 octets (`0..255`), or `null` if invalid.
         */
        internal fun parseIpv4Octets(ip: String): IntArray? {
            val parts = ip.trim().split(".")
            if (parts.size != 4) return null
            val out = IntArray(4)
            for (i in 0 until 4) {
                val v = parts[i].toIntOrNull() ?: return null
                if (v !in 0..255) return null
                out[i] = v
            }
            return out
        }

        private fun isPrivateIpv4(octets: IntArray): Boolean {
            val a = octets[0]
            val b = octets[1]
            return a == 10 ||
                (a == 172 && b in 16..31) ||
                (a == 192 && b == 168)
        }

        /**
         * Validates that [ip] is either ADB loopback (`127.0.0.1`) or an RFC1918
         * private IPv4 address suitable for USB tethering, rejecting unspecified,
         * multicast, broadcast, link-local, and public addresses.
         */
        fun isValidUsbCandidateIp(ip: String): Boolean {
            val octets = parseIpv4Octets(ip) ?: return false
            val a = octets[0]
            val b = octets[1]
            val c = octets[2]
            val d = octets[3]
            if (a == 0 && b == 0 && c == 0 && d == 0) return false
            if (a == 255 && b == 255 && c == 255 && d == 255) return false
            if (a in 224..239) return false
            if (a == 169 && b == 254) return false
            if (a == 127) return true
            return isPrivateIpv4(octets)
        }

        /**
         * Resolves the PC host IP on a USB tethering `/24` subnet.
         * Returns the discovered USB host IP only when a real host beacon was
         * discovered on the same RFC1918 `/24` subnet; returns `null` otherwise
         * instead of synthesizing a speculative `.1`/`.2` IP.
         */
        fun deriveUsbTetherGatewayIp(
            localIp: String,
            discoveredUsbHostIp: String? = null
        ): String? {
            val local = parseIpv4Octets(localIp) ?: return null
            if (!isPrivateIpv4(local)) return null
            if (discoveredUsbHostIp.isNullOrBlank()) return null
            val bareDiscovered = AudioEngineService.extractHostAddress(discoveredUsbHostIp)
            val disc = parseIpv4Octets(bareDiscovered) ?: return null
            if (isPrivateIpv4(disc) &&
                disc[0] == local[0] &&
                disc[1] == local[1] &&
                disc[2] == local[2] &&
                disc[3] != local[3]
            ) {
                return bareDiscovered
            }
            return null
        }

        /**
         * Extracts the port from `host:port` or `[ipv6]:port`, falling back to
         * [fallbackPort] when absent or out of range.
         */
        fun extractPort(hostAddress: String, fallbackPort: Int = DEFAULT_HOST_PORT): Int {
            val trimmed = hostAddress.trim()
            if (trimmed.isEmpty()) return fallbackPort
            val portStr = if (trimmed.startsWith("[")) {
                val closeIdx = trimmed.indexOf("]:")
                if (closeIdx >= 0) trimmed.substring(closeIdx + 2) else return fallbackPort
            } else {
                val firstColon = trimmed.indexOf(':')
                val lastColon = trimmed.lastIndexOf(':')
                if (firstColon != -1 && firstColon == lastColon) {
                    trimmed.substring(lastColon + 1)
                } else {
                    return fallbackPort
                }
            }
            return portStr.toIntOrNull()?.takeIf { it in 1..65535 } ?: fallbackPort
        }

        /**
         * Returns `true` when [currentHostAddress] is already using ADB loopback
         * or the same `/24` USB tethering subnet as [candidate].
         */
        fun isAlreadyOnUsb(
            currentHostAddress: String,
            candidate: UsbHandoffCandidate? = null
        ): Boolean {
            if (AudioEngineService.isLoopbackHost(currentHostAddress)) return true
            val currentIp = AudioEngineService.extractHostAddress(currentHostAddress)
            val cand = candidate ?: return false
            if (currentIp.equals(cand.hostIp, ignoreCase = true)) return true
            if (cand is UsbHandoffCandidate.UsbTethering) {
                val curOctets = parseIpv4Octets(currentIp)
                val candOctets = parseIpv4Octets(cand.gatewayIp)
                if (curOctets != null &&
                    candOctets != null &&
                    isPrivateIpv4(curOctets) &&
                    isPrivateIpv4(candOctets) &&
                    curOctets[0] == candOctets[0] &&
                    curOctets[1] == candOctets[1] &&
                    curOctets[2] == candOctets[2]
                ) {
                    return true
                }
            }
            return false
        }

        /**
         * Pure Wi-Fi -> USB handoff decision helper. Returns [candidate] when
         * transitioning from a Wi-Fi host to a valid USB-C endpoint, or `null`
         * when already on USB/loopback or [candidate] is invalid.
         */
        fun planWifiToUsbHandoff(
            currentHostAddress: String,
            candidate: UsbHandoffCandidate?
        ): UsbHandoffCandidate? {
            if (candidate == null) return null
            if (!isValidUsbCandidateIp(candidate.hostIp)) return null
            if (isAlreadyOnUsb(currentHostAddress, candidate)) return null
            return candidate
        }

        /**
         * Pure gating helper for automatic (unprompted) Wi-Fi -> USB handoff:
         * requires opt-in [autoEnabled], an active [isConnected] stream, and a
         * valid non-redundant Wi-Fi -> USB transition.
         */
        fun shouldAutoTriggerHandoff(
            currentHostAddress: String,
            isConnected: Boolean,
            autoEnabled: Boolean,
            candidate: UsbHandoffCandidate?
        ): UsbHandoffCandidate? {
            if (!autoEnabled || !isConnected) return null
            return planWifiToUsbHandoff(currentHostAddress, candidate)
        }

        /**
         * Pure warm-standby USB -> Wi-Fi cord-pull failover helper.
         * Returns [lastWifiHostAddress] when currently on USB/loopback and the
         * cached Wi-Fi host is a valid non-loopback LAN address; returns `null`
         * otherwise so failover never loops back onto a dead ADB tunnel.
         */
        fun planUsbToWifiFailover(
            currentHostAddress: String,
            lastWifiHostAddress: String?
        ): String? {
            if (!isAlreadyOnUsb(currentHostAddress)) return null
            val fallback = lastWifiHostAddress?.trim().orEmpty()
            if (fallback.isEmpty()) return null
            if (AudioEngineService.isLoopbackHost(fallback)) return null
            val ip = AudioEngineService.extractHostAddress(fallback)
            val octets = parseIpv4Octets(ip)
            if (octets != null) {
                val a = octets[0]
                val b = octets[1]
                val c = octets[2]
                val d = octets[3]
                if (a == 0 && b == 0 && c == 0 && d == 0) return null
                if (a == 255 && b == 255 && c == 255 && d == 255) return null
                if (a in 224..239) return null
                if (a == 169 && b == 254) return null
                if (a == 127) return null
            } else if (ip.equals("::", ignoreCase = true) || ip.equals("::1", ignoreCase = true)) {
                return null
            }
            return fallback
        }
    }
}
