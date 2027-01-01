package com.audioshare.ultra.ui

import org.junit.Assert.assertEquals
import org.junit.Test

class ResolveWolTargetAddressTest {
    @Test
    fun preservesExistingPortForMatchingIpv4() {
        assertEquals(
            "192.168.1.42:65531",
            resolveWolTargetAddress("192.168.1.42:65531", "192.168.1.42")
        )
    }

    @Test
    fun preservesExistingPortForMatchingBracketedIpv6() {
        assertEquals(
            "[fe80::1]:65530",
            resolveWolTargetAddress("[fe80::1]:65530", "fe80::1")
        )
    }

    @Test
    fun replacesAddressWhenIpDiffersOrNoPort() {
        assertEquals(
            "192.168.1.99",
            resolveWolTargetAddress("192.168.1.42:65531", "192.168.1.99")
        )
        assertEquals(
            "192.168.1.42",
            resolveWolTargetAddress("192.168.1.42", "192.168.1.42")
        )
        assertEquals(
            "10.0.0.5:65530",
            resolveWolTargetAddress("10.0.0.5:65530", "   ")
        )
    }
}
