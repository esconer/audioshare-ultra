package com.audioshare.ultra.ui

import android.os.Build
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/**
 * Design tokens faithfully matching the AudioShare Ultra flagship prototype:
 * Studio Obsidian default + Material You (4 selectable dark seeds + optional Android 12+ System).
 */
@Immutable
data class StudioThemeTokens(
    val phoneBg: Color,
    val surface1: Color,
    val surface2: Color,
    val surface3: Color,
    val borderHair: Color,
    val borderStrong: Color,
    val specular: Color,
    val textPrimary: Color,
    val textSecondary: Color,
    val textMuted: Color,
    val accent: Color,
    val onAccent: Color,
    val accentSoft: Color,
    val accentGlow: Color,
    val accent2: Color,
    val party: Color,
    val partySoft: Color,
    val partyText: Color,
    val warn: Color,
    val warnSoft: Color,
    val danger: Color,
    val dangerSoft: Color,
    val dangerText: Color,
    val cardRadius: Dp,
    val innerRadius: Dp
)

enum class MaterialYouSeed(
    val key: String,
    val label: String,
    val swatchBg: Color,
    val swatchAccent: Color
) {
    SAGE("m3-sage", "Sage", Color(0xFF171F19), Color(0xFF7DDC9B)),
    COBALT("m3-cobalt", "Cobalt", Color(0xFF161C2B), Color(0xFF8AB4FF)),
    CLAY("m3-terracotta", "Clay", Color(0xFF211816), Color(0xFFFFB49A)),
    VIOLET("m3-amethyst", "Violet", Color(0xFF1D1627), Color(0xFFD2AAFF));

    companion object {
        const val KEY_SYSTEM = "system"

        fun fromKey(key: String?): MaterialYouSeed =
            entries.firstOrNull { it.key == key } ?: SAGE
    }
}

val StudioObsidianTokens = StudioThemeTokens(
    phoneBg = Color(0xFF080B10),
    surface1 = Color(0xFF10151E),
    surface2 = Color(0xFF171E2B),
    surface3 = Color(0xFF20293A),
    borderHair = Color(0x13FFFFFF),
    borderStrong = Color(0x29FFFFFF),
    specular = Color(0x24FFFFFF),
    textPrimary = Color(0xFFF5F8FC),
    textSecondary = Color(0xFF9AA7BD),
    textMuted = Color(0xFF627086),
    accent = Color(0xFF10B981),
    onAccent = Color(0xFF05100B),
    accentSoft = Color(0x2410B981),
    accentGlow = Color(0x6110B981),
    accent2 = Color(0xFF38BDF8),
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 22.dp,
    innerRadius = 16.dp
)

private val M3SageTokens = StudioThemeTokens(
    phoneBg = Color(0xFF0E130F),
    surface1 = Color(0xFF171F19),
    surface2 = Color(0xFF212C24),
    surface3 = Color(0xFF2C3A30),
    borderHair = Color(0x1FBAF0C6),
    borderStrong = Color(0x40BAF0C6),
    specular = Color(0x2ED2FFDC),
    textPrimary = Color(0xFFEEF6EF),
    textSecondary = Color(0xFFA8BBAE),
    textMuted = Color(0xFF738878),
    accent = Color(0xFF7DDC9B),
    onAccent = Color(0xFF072110),
    accentSoft = Color(0x2E7DDC9B),
    accentGlow = Color(0x577DDC9B),
    accent2 = Color(0xFFA8EBD0),
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 18.dp
)

private val M3CobaltTokens = StudioThemeTokens(
    phoneBg = Color(0xFF0D111A),
    surface1 = Color(0xFF161C2B),
    surface2 = Color(0xFF20293E),
    surface3 = Color(0xFF2A3652),
    borderHair = Color(0x1FADC8FF),
    borderStrong = Color(0x40ADC8FF),
    specular = Color(0x2ECDDEFF),
    textPrimary = Color(0xFFEEF3FF),
    textSecondary = Color(0xFFA7B6D6),
    textMuted = Color(0xFF7080A4),
    accent = Color(0xFF8AB4FF),
    onAccent = Color(0xFF071936),
    accentSoft = Color(0x2E8AB4FF),
    accentGlow = Color(0x5C8AB4FF),
    accent2 = Color(0xFFC6D9FF),
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 18.dp
)

private val M3ClayTokens = StudioThemeTokens(
    phoneBg = Color(0xFF15100F),
    surface1 = Color(0xFF211816),
    surface2 = Color(0xFF2E221E),
    surface3 = Color(0xFF3D2D28),
    borderHair = Color(0x1FFFC4AD),
    borderStrong = Color(0x40FFC4AD),
    specular = Color(0x2EFFDACA),
    textPrimary = Color(0xFFFCF1ED),
    textSecondary = Color(0xFFCBAAA0),
    textMuted = Color(0xFF96776E),
    accent = Color(0xFFFFB49A),
    onAccent = Color(0xFF2B1208),
    accentSoft = Color(0x2EFFB49A),
    accentGlow = Color(0x5CFFB49A),
    accent2 = Color(0xFFFFD7C7),
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 18.dp
)

private val M3VioletTokens = StudioThemeTokens(
    phoneBg = Color(0xFF120E18),
    surface1 = Color(0xFF1D1627),
    surface2 = Color(0xFF281F36),
    surface3 = Color(0xFF352947),
    borderHair = Color(0x1FDBBCFF),
    borderStrong = Color(0x40DBBCFF),
    specular = Color(0x2EEBD4FF),
    textPrimary = Color(0xFFF7F0FD),
    textSecondary = Color(0xFFBAA9CE),
    textMuted = Color(0xFF84729B),
    accent = Color(0xFFD2AAFF),
    onAccent = Color(0xFF1E0B33),
    accentSoft = Color(0x2ED2AAFF),
    accentGlow = Color(0x5CD2AAFF),
    accent2 = Color(0xFFEAD6FF),
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 18.dp
)

private fun colorSchemeFromTokens(t: StudioThemeTokens): ColorScheme = darkColorScheme(
    primary = t.accent,
    onPrimary = t.onAccent,
    primaryContainer = t.surface3,
    onPrimaryContainer = t.textPrimary,
    secondary = t.accent2,
    onSecondary = t.onAccent,
    secondaryContainer = t.surface2,
    onSecondaryContainer = t.textPrimary,
    tertiary = t.party,
    onTertiary = Color(0xFF1C0A2E),
    background = t.phoneBg,
    onBackground = t.textPrimary,
    surface = t.surface1,
    onSurface = t.textPrimary,
    surfaceVariant = t.surface2,
    onSurfaceVariant = t.textSecondary,
    outline = t.borderStrong,
    error = t.danger,
    onError = Color(0xFFFFFFFF)
)

private val StudioObsidianColorScheme = colorSchemeFromTokens(StudioObsidianTokens)

private fun seedTokens(seedKey: String): StudioThemeTokens = when (MaterialYouSeed.fromKey(seedKey)) {
    MaterialYouSeed.SAGE -> M3SageTokens
    MaterialYouSeed.COBALT -> M3CobaltTokens
    MaterialYouSeed.CLAY -> M3ClayTokens
    MaterialYouSeed.VIOLET -> M3VioletTokens
}

private fun tokensFromDynamicScheme(scheme: ColorScheme): StudioThemeTokens = StudioThemeTokens(
    phoneBg = scheme.background,
    surface1 = scheme.surface,
    surface2 = scheme.surfaceVariant,
    surface3 = scheme.secondaryContainer,
    borderHair = scheme.onSurface.copy(alpha = 0.12f),
    borderStrong = scheme.onSurface.copy(alpha = 0.25f),
    specular = scheme.primary.copy(alpha = 0.18f),
    textPrimary = scheme.onSurface,
    textSecondary = scheme.onSurfaceVariant,
    textMuted = scheme.onSurfaceVariant.copy(alpha = 0.72f),
    accent = scheme.primary,
    onAccent = scheme.onPrimary,
    accentSoft = scheme.primary.copy(alpha = 0.18f),
    accentGlow = scheme.primary.copy(alpha = 0.36f),
    accent2 = scheme.secondary,
    party = Color(0xFFA855F7),
    partySoft = Color(0x29A855F7),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = scheme.error,
    dangerSoft = scheme.error.copy(alpha = 0.16f),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 18.dp
)

val LocalStudioTokens = staticCompositionLocalOf { StudioObsidianTokens }

@Composable
fun AudioShareStudioTheme(
    useMaterialYou: Boolean = false,
    m3ColorSeed: String = MaterialYouSeed.SAGE.key,
    content: @Composable () -> Unit
) {
    val context = LocalContext.current
    val useSystemDynamic = useMaterialYou &&
        m3ColorSeed == MaterialYouSeed.KEY_SYSTEM &&
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S

    val colorScheme: ColorScheme
    val tokens: StudioThemeTokens
    if (!useMaterialYou) {
        tokens = StudioObsidianTokens
        colorScheme = StudioObsidianColorScheme
    } else if (useSystemDynamic) {
        colorScheme = dynamicDarkColorScheme(context)
        tokens = tokensFromDynamicScheme(colorScheme)
    } else {
        tokens = seedTokens(m3ColorSeed)
        colorScheme = colorSchemeFromTokens(tokens)
    }

    CompositionLocalProvider(LocalStudioTokens provides tokens) {
        MaterialTheme(
            colorScheme = colorScheme,
            content = content
        )
    }
}

/**
 * Elevated glass-rim card surface matching `.card-surface` in the prototype:
 * subtle top-down tonal sheen + hairline specular border.
 */
@Composable
fun FlagshipCard(
    modifier: Modifier = Modifier,
    borderColor: Color? = null,
    contentPadding: Dp = 14.dp,
    contentSpacing: Dp = 10.dp,
    content: @Composable ColumnScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    val shape = RoundedCornerShape(tokens.cardRadius)
    val rimBrush = if (borderColor == null) {
        Brush.verticalGradient(listOf(tokens.specular, tokens.borderHair))
    } else {
        Brush.verticalGradient(listOf(borderColor, borderColor.copy(alpha = 0.25f)))
    }
    Box(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(
                Brush.verticalGradient(
                    listOf(
                        tokens.surface2.copy(alpha = 0.42f),
                        tokens.surface1
                    )
                )
            )
            .border(1.dp, rimBrush, shape)
    ) {
        Column(
            modifier = Modifier.padding(contentPadding),
            verticalArrangement = Arrangement.spacedBy(contentSpacing),
            content = content
        )
    }
}

/** Secondary nested surface matching `.card-surface-2` in the prototype. */
@Composable
fun FlagshipSubCard(
    modifier: Modifier = Modifier,
    borderColor: Color? = null,
    contentPadding: Dp = 12.dp,
    contentSpacing: Dp = 8.dp,
    content: @Composable ColumnScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    val shape = RoundedCornerShape(tokens.innerRadius)
    Box(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(tokens.surface2)
            .border(BorderStroke(1.dp, borderColor ?: tokens.borderHair), shape)
    ) {
        Column(
            modifier = Modifier.padding(contentPadding),
            verticalArrangement = Arrangement.spacedBy(contentSpacing),
            content = content
        )
    }
}
