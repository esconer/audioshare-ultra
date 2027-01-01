package com.audioshare.ultra.service

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioEngineServiceLogicTest {
    @Test
    fun shouldRelaxIdleDtxWifi_rejectsPacketLossBlackout() {
        assertFalse(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 0L, serverDtxSilent = 0L))
        assertFalse(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 15L, serverDtxSilent = 0L))
        assertFalse(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 120L, serverDtxSilent = 0L))
    }

    @Test
    fun shouldRelaxIdleDtxWifi_allowsConfirmedHostDtxSilenceAfterThreshold() {
        assertFalse(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 14L, serverDtxSilent = 1L))
        assertTrue(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 15L, serverDtxSilent = 1L))
        assertTrue(AudioEngineService.shouldRelaxIdleDtxWifi(silenceSec = 90L, serverDtxSilent = 1L))
    }

    @Test
    fun shouldTrackLinkPropertiesChange_ignoresUnrelatedNetworks() {
        assertTrue(shouldTrackLinkPropertiesChange(handle = 42L, lastActiveNetworkHandle = -1L))
        assertTrue(shouldTrackLinkPropertiesChange(handle = 42L, lastActiveNetworkHandle = 42L))
        assertFalse(shouldTrackLinkPropertiesChange(handle = 99L, lastActiveNetworkHandle = 42L))
    }
}
