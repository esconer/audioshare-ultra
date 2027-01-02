package com.audioshare.ultra.ui

import androidx.compose.runtime.Immutable

/**
 * Target cadence for numeric telemetry readouts and sparkline history updates.
 * The 330 ms threshold sits inside the 2–4 Hz (250–500 ms) window; under the
 * 60 ms (~16.6 Hz) poll loop it emits every 6 ticks = 360 ms (~2.78 Hz) while
 * VU meters keep updating on every tick.
 */
const val TELEMETRY_READOUT_INTERVAL_MS: Long = 330L

/**
 * Rolling sparkline sample cap. At the effective 360 ms (~2.78 Hz) cadence
 * under 60 ms polling ticks, 36 samples represent ~12.96 seconds of latency
 * history (nominal 36 × 330 ms ≈ 11.88 s).
 */
const val SPARKLINE_MAX_SAMPLES: Int = 36

/**
 * Sustained HMAC auth-rejection threshold for top-level status indicators
 * (top status bar dot, hero card warning, and immediate throttle bypass).
 * Raw counter tiles in TelemetrySheet and the PIN re-entry prompt react at > 0.
 */
const val AUTH_ERROR_WARNING_THRESHOLD: Long = 5L

/**
 * Lightweight primitive-only VU state updated on every 16 Hz (~60 ms) poll tick
 * so audio-reactive meters stay smooth without recomposing numeric telemetry cards.
 */
@Immutable
data class TelemetryVuState(
    val vuPeak: Long = 0L,
    val stereoVuLeft: Long = vuPeak,
    val stereoVuRight: Long = vuPeak,
    val partyVu: Int = 0
)

/**
 * Discrete state fields extracted from each poll tick. Any change in these fields
 * bypasses the 330 ms telemetry throttle and propagates immediately to the UI.
 */
data class TelemetryDiscreteState(
    val isConnected: Boolean = false,
    val hasRxPackets: Boolean = false,
    val dtxSilent: Boolean = false,
    val codecMode: Long = 0L,
    val prebufferReady: Boolean = false,
    val btActive: Boolean = false,
    val wireProtocolMismatch: Boolean = false,
    val authRejected: Boolean = false,
    val hostSilentAlert: Boolean = false,
    val partyPeers: Int = 0,
    val partyCodec: Long = 0L,
    val partyPort: Int = 0,
    val hostSyncedStatePacked: Long = 0L
)

/** Decision produced by [TelemetryThrottleGate.evaluate] for a single poll tick. */
data class TelemetryThrottleDecision(
    val emitNumeric: Boolean,
    val pushSparkline: Boolean,
    val immediateStateChange: Boolean
)

/**
 * Pure-Kotlin throttle gate separating ~16 Hz VU updates from ~3 Hz numeric
 * telemetry readouts and sparkline updates, while letting discrete state changes
 * pass through immediately.
 */
class TelemetryThrottleGate(
    private val minIntervalMs: Long = TELEMETRY_READOUT_INTERVAL_MS
) {
    private var hasEmitted: Boolean = false
    private var lastEmitMs: Long = 0L
    private var hasSparklineSample: Boolean = false
    private var lastSparklineMs: Long = 0L
    private var lastDiscreteState: TelemetryDiscreteState? = null

    fun hasState(): Boolean = hasEmitted || hasSparklineSample || lastDiscreteState != null

    fun reset() {
        hasEmitted = false
        lastEmitMs = 0L
        hasSparklineSample = false
        lastSparklineMs = 0L
        lastDiscreteState = null
    }

    fun evaluate(
        nowMs: Long,
        discreteState: TelemetryDiscreteState,
        latencyTenthsMs: Long
    ): TelemetryThrottleDecision {
        val isFirst = !hasEmitted
        val stateChanged = lastDiscreteState != null && lastDiscreteState != discreteState
        val elapsed = nowMs - lastEmitMs
        val clockMovedBack = hasEmitted && elapsed < 0L
        val intervalElapsed = hasEmitted && elapsed >= minIntervalMs
        val emitNumeric = isFirst || stateChanged || intervalElapsed || clockMovedBack

        if (emitNumeric) {
            hasEmitted = true
            lastEmitMs = nowMs
            lastDiscreteState = discreteState
        }

        // Evaluate sparkline cadence independently of lastEmitMs so an intervening
        // immediate discrete state change does not delay the next sparkline sample.
        val sparklineElapsed = !hasSparklineSample ||
            nowMs < lastSparklineMs ||
            (nowMs - lastSparklineMs) >= minIntervalMs
        val pushSparkline = latencyTenthsMs > 0L && sparklineElapsed
        if (pushSparkline) {
            hasSparklineSample = true
            lastSparklineMs = nowMs
        }

        return TelemetryThrottleDecision(
            emitNumeric = emitNumeric,
            pushSparkline = pushSparkline,
            immediateStateChange = stateChanged
        )
    }
}

/** Decision produced by [HostSyncStateTracker.evaluate] for a single poll tick. */
data class HostSyncDecision(
    val justConnected: Boolean,
    val applyHostState: Boolean,
    val hostRev: Long
)

/**
 * Pure-Kotlin tracker for host-synced state (`ASULHST3`) revision transitions
 * across connect, disconnect, and fast host-to-host switches.
 */
class HostSyncStateTracker {
    var lastAppliedRev: Long = 0L
        private set
    var wasConnected: Boolean = false
        private set

    fun hasState(): Boolean = lastAppliedRev != 0L || wasConnected

    fun reset() {
        lastAppliedRev = 0L
        wasConnected = false
    }

    fun evaluate(isConnectedNow: Boolean, hostSyncedStatePacked: Long): HostSyncDecision {
        val justConnected = isConnectedNow && !wasConnected
        wasConnected = isConnectedNow
        if (!isConnectedNow || hostSyncedStatePacked == 0L) {
            lastAppliedRev = 0L
        }
        val hostRev = (hostSyncedStatePacked ushr 16) and 0xFFFFL
        val applyHostState = isConnectedNow &&
            hostRev != 0L &&
            hostRev != lastAppliedRev
        if (applyHostState) {
            lastAppliedRev = hostRev
        }
        return HostSyncDecision(
            justConnected = justConnected,
            applyHostState = applyHostState,
            hostRev = hostRev
        )
    }
}

/** Appends a latency sample to the rolling sparkline buffer capped at [maxSamples]. */
fun appendSparklineSample(
    history: List<Float>,
    sampleMs: Float,
    maxSamples: Int = SPARKLINE_MAX_SAMPLES
): List<Float> {
    if (maxSamples <= 0) return emptyList()
    return if (history.size >= maxSamples) {
        history.drop(history.size - (maxSamples - 1)) + sampleMs
    } else {
        history + sampleMs
    }
}
