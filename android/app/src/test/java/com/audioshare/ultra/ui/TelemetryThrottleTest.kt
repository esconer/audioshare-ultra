package com.audioshare.ultra.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TelemetryThrottleTest {
    private val baseState = TelemetryDiscreteState(
        isConnected = true,
        hasRxPackets = true,
        dtxSilent = false,
        codecMode = 0L,
        prebufferReady = true,
        btActive = false,
        wireProtocolMismatch = false,
        authRejected = false,
        hostSilentAlert = false,
        partyPeers = 0,
        partyCodec = 0L,
        partyPort = 0,
        hostSyncedStatePacked = 0L
    )

    @Test
    fun firstSampleEmitsImmediately() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        val decision = gate.evaluate(nowMs = 1_000L, discreteState = baseState, latencyTenthsMs = 120L)
        assertTrue(decision.emitNumeric)
        assertTrue(decision.pushSparkline)
        assertFalse(decision.immediateStateChange)
    }

    @Test
    fun numericReadoutsAndSparklineThrottleTo3HzUnder16HzTicks() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        var numericCount = 0
        var sparklineCount = 0
        // Simulate 1 second of 60 ms (~16.6 Hz) polling ticks (17 ticks: 0..960 ms)
        for (tick in 0 until 17) {
            val nowMs = tick * 60L
            val d = gate.evaluate(nowMs = nowMs, discreteState = baseState, latencyTenthsMs = 100L + tick)
            if (d.emitNumeric) numericCount++
            if (d.pushSparkline) sparklineCount++
        }
        // Emits at 0 ms, 360 ms, 720 ms => 3 emissions in ~1s (3 Hz)
        assertEquals(3, numericCount)
        assertEquals(3, sparklineCount)
    }

    @Test
    fun discreteStateChangeBypassesThrottleImmediately() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        gate.evaluate(nowMs = 0L, discreteState = baseState, latencyTenthsMs = 100L)

        // 60 ms later: same discrete state => throttled
        val throttled = gate.evaluate(nowMs = 60L, discreteState = baseState, latencyTenthsMs = 110L)
        assertFalse(throttled.emitNumeric)
        assertFalse(throttled.pushSparkline)

        // 120 ms later: codec switch => immediate pass-through
        val codecChanged = gate.evaluate(
            nowMs = 120L,
            discreteState = baseState.copy(codecMode = 2L),
            latencyTenthsMs = 115L
        )
        assertTrue(codecChanged.emitNumeric)
        assertTrue(codecChanged.immediateStateChange)
        // Sparkline should NOT spam a duplicate/early point before the 330 ms interval
        assertFalse(codecChanged.pushSparkline)

        // 180 ms later: gamingLock / preset / quality change => immediate pass-through
        val hostSyncChanged = gate.evaluate(
            nowMs = 180L,
            discreteState = baseState.copy(codecMode = 2L, hostSyncedStatePacked = (1L shl 16) or (1L shl 12)),
            latencyTenthsMs = 120L
        )
        assertTrue(hostSyncChanged.emitNumeric)
        assertTrue(hostSyncChanged.immediateStateChange)
    }

    @Test
    fun resetAllowsImmediateEmitAfterDisconnect() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        gate.evaluate(nowMs = 1_000L, discreteState = baseState, latencyTenthsMs = 100L)
        assertFalse(gate.evaluate(nowMs = 1_060L, discreteState = baseState, latencyTenthsMs = 105L).emitNumeric)

        gate.reset()
        val afterReset = gate.evaluate(nowMs = 1_080L, discreteState = baseState, latencyTenthsMs = 110L)
        assertTrue(afterReset.emitNumeric)
        assertTrue(afterReset.pushSparkline)
        assertFalse(afterReset.immediateStateChange)
    }

    @Test
    fun stateChangeDoesNotDelayNextSparklineSample() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        val first = gate.evaluate(nowMs = 0L, discreteState = baseState, latencyTenthsMs = 100L)
        assertTrue(first.emitNumeric)
        assertTrue(first.pushSparkline)

        // Discrete state change at t = 120 ms emits immediately without pushing an early sparkline point.
        val changedState = baseState.copy(codecMode = 2L)
        val stateChange = gate.evaluate(nowMs = 120L, discreteState = changedState, latencyTenthsMs = 115L)
        assertTrue(stateChange.emitNumeric)
        assertTrue(stateChange.immediateStateChange)
        assertFalse(stateChange.pushSparkline)

        // At t = 360 ms (360 ms since last sparkline at t = 0, but only 240 ms since t = 120),
        // the sparkline sample MUST still be pushed on schedule.
        val nextSparkline = gate.evaluate(nowMs = 360L, discreteState = changedState, latencyTenthsMs = 125L)
        assertTrue(nextSparkline.pushSparkline)
        assertFalse(nextSparkline.immediateStateChange)
    }

    @Test
    fun appendSparklineSampleCapsHistoryLength() {
        var hist = emptyList<Float>()
        for (i in 1..45) {
            hist = appendSparklineSample(hist, i.toFloat(), maxSamples = SPARKLINE_MAX_SAMPLES)
        }
        assertEquals(SPARKLINE_MAX_SAMPLES, hist.size)
        assertEquals(10f, hist.first(), 0.001f)
        assertEquals(45f, hist.last(), 0.001f)
    }

    @Test
    fun throttleGateHasStateTracksEvaluateAndReset() {
        val gate = TelemetryThrottleGate(minIntervalMs = 330L)
        assertFalse(gate.hasState())

        // Zero-latency tick still seeds throttle state (hasEmitted / lastDiscreteState).
        gate.evaluate(nowMs = 100L, discreteState = baseState.copy(hasRxPackets = false), latencyTenthsMs = 0L)
        assertTrue(gate.hasState())

        gate.reset()
        assertFalse(gate.hasState())
    }

    @Test
    fun hostSyncTrackerResetsOnDisconnectAndHostSwitchWithSameRev() {
        val tracker = HostSyncStateTracker()
        assertFalse(tracker.hasState())

        val rev1Packed = 1L shl 16
        val first = tracker.evaluate(isConnectedNow = true, hostSyncedStatePacked = rev1Packed)
        assertTrue(first.justConnected)
        assertTrue(first.applyHostState)
        assertEquals(1L, first.hostRev)
        assertTrue(tracker.hasState())

        // Same revision on same host is suppressed.
        val dup = tracker.evaluate(isConnectedNow = true, hostSyncedStatePacked = rev1Packed)
        assertFalse(dup.justConnected)
        assertFalse(dup.applyHostState)

        // Fast host-to-host switch calls reset(): host B's rev=1 MUST be accepted as a fresh connect.
        tracker.reset()
        assertFalse(tracker.hasState())
        assertEquals(0L, tracker.lastAppliedRev)
        assertFalse(tracker.wasConnected)

        val hostB = tracker.evaluate(isConnectedNow = true, hostSyncedStatePacked = rev1Packed)
        assertTrue(hostB.justConnected)
        assertTrue(hostB.applyHostState)
        assertEquals(1L, hostB.hostRev)

        // Zero packed payload clears lastAppliedRev while remaining connected.
        val zeroed = tracker.evaluate(isConnectedNow = true, hostSyncedStatePacked = 0L)
        assertFalse(zeroed.applyHostState)
        assertEquals(0L, tracker.lastAppliedRev)
        assertTrue(tracker.wasConnected)

        // Disconnect clears both revision and connection state.
        val disc = tracker.evaluate(isConnectedNow = false, hostSyncedStatePacked = rev1Packed)
        assertFalse(disc.justConnected)
        assertFalse(disc.applyHostState)
        assertFalse(tracker.hasState())
    }
}
