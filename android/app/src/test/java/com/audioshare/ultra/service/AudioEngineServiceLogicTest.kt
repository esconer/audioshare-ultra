package com.audioshare.ultra.service

import android.media.AudioDeviceInfo
import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioEngineServiceLogicTest {
    @Test
    fun shouldRelaxIdleDtxWifi_rejectsPacketLossBlackout() {
        assertFalse(shouldRelaxIdleDtxWifi(silenceSec = 0L, serverDtxSilent = 0L))
        assertFalse(shouldRelaxIdleDtxWifi(silenceSec = 15L, serverDtxSilent = 0L))
        assertFalse(shouldRelaxIdleDtxWifi(silenceSec = 120L, serverDtxSilent = 0L))
    }

    @Test
    fun shouldRelaxIdleDtxWifi_allowsConfirmedHostDtxSilenceAfterThreshold() {
        assertFalse(shouldRelaxIdleDtxWifi(silenceSec = 14L, serverDtxSilent = 1L))
        assertTrue(shouldRelaxIdleDtxWifi(silenceSec = 15L, serverDtxSilent = 1L))
        assertTrue(shouldRelaxIdleDtxWifi(silenceSec = 90L, serverDtxSilent = 1L))
    }

    @Test
    fun shouldTrackLinkPropertiesChange_ignoresUnrelatedNetworks() {
        assertTrue(shouldTrackLinkPropertiesChange(handle = 42L, lastActiveNetworkHandle = -1L))
        assertTrue(shouldTrackLinkPropertiesChange(handle = 42L, lastActiveNetworkHandle = 42L))
        assertFalse(shouldTrackLinkPropertiesChange(handle = 99L, lastActiveNetworkHandle = 42L))
    }

    @Test
    fun selectPreferredBluetoothRoute_prefersA2dpOverSco() {
        assertEquals(
            SelectedBluetoothRoute(index = 1, delayMs = 145, mode = "A2DP"),
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLUETOOTH_A2DP),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
        assertEquals(
            SelectedBluetoothRoute(index = 0, delayMs = 145, mode = "A2DP"),
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP, AudioDeviceInfo.TYPE_BLUETOOTH_SCO),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
    }

    @Test
    fun selectPreferredBluetoothRoute_prefersBleAudioOverHearingAidAndSco() {
        assertEquals(
            SelectedBluetoothRoute(index = 1, delayMs = 50, mode = "BLE-Audio"),
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
        assertEquals(
            SelectedBluetoothRoute(index = 2, delayMs = 50, mode = "BLE-Audio"),
            selectPreferredBluetoothRoute(
                listOf(
                    AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
                    AudioDeviceInfo.TYPE_HEARING_AID,
                    AudioDeviceInfo.TYPE_BLE_BROADCAST,
                ),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
    }

    @Test
    fun selectPreferredBluetoothRoute_prefersHearingAidOverSco() {
        assertEquals(
            SelectedBluetoothRoute(index = 1, delayMs = 65, mode = "Hearing-Aid"),
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_HEARING_AID),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
    }

    @Test
    fun selectPreferredBluetoothRoute_returnsScoWhenOnlyScoPresent() {
        assertEquals(
            SelectedBluetoothRoute(index = 0, delayMs = 60, mode = "SCO"),
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
    }

    @Test
    fun selectPreferredBluetoothRoute_returnsNullWhenNoBluetoothDevice() {
        assertNull(
            selectPreferredBluetoothRoute(
                listOf(AudioDeviceInfo.TYPE_BUILTIN_SPEAKER),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
        assertNull(
            selectPreferredBluetoothRoute(
                emptyList(),
                apiLevel = Build.VERSION_CODES.TIRAMISU,
            ),
        )
    }
}
