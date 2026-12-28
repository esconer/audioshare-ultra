package com.audioshare.ultra.ui

import androidx.compose.runtime.Immutable

/**
 * Target cadence for numeric telemetry readouts and sparkline history updates.
 * 330 ms ≈ 3.0 Hz (inside the 2–4 Hz / 250–500 ms window) while VU meters keep
 * updating at the full 16 Hz (~60 ms) polling rate.
 */
const val TELEMETRY_READOUT_INTERVAL_MS: Long = 330L

/**
 * Rolling sparkline sample cap. At ~330 ms (~3 Hz), 36 samples represent
 * ~11.9 seconds of smooth latency history (matching the previous 48 × 240 ms ≈ 11.5 s window).
 */
const val SPARKLINE_MAX_SAMPLES: Int = 36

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
