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
 * Studio Obsidian default + Material You Dynamic Color expressive mode.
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

val StudioObsidianTokens = StudioThemeTokens(
    phoneBg = Color(0xFF080B10),
    surface1 = Color(0xFF10151E),
    surface2 = Color(0xFF171E2B),
    surface3 = Color(0xFF20293A),
    borderHair = Color(0x14FFFFFF),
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

private val StudioObsidianColorScheme = darkColorScheme(
    primary = Color(0xFF10B981),
    onPrimary = Color(0xFF05100B),
    primaryContainer = Color(0xFF064E3B),
    onPrimaryContainer = Color(0xFFD1FAE5),
    secondary = Color(0xFF38BDF8),
    onSecondary = Color(0xFF061520),
    secondaryContainer = Color(0xFF171E2B),
    onSecondaryContainer = Color(0xFFE0F2FE),
    tertiary = Color(0xFFA855F7),
    onTertiary = Color(0xFF1C0A2E),
    background = Color(0xFF080B10),
    onBackground = Color(0xFFF5F8FC),
    surface = Color(0xFF10151E),
    onSurface = Color(0xFFF5F8FC),
    surfaceVariant = Color(0xFF171E2B),
    onSurfaceVariant = Color(0xFF9AA7BD),
    outline = Color(0x29FFFFFF),
    error = Color(0xFFF43F5E),
    onError = Color(0xFFFFFFFF)
)

/** Graceful fallback palette when Material You is toggled on Android < 12. */
private val MaterialYouFallbackColorScheme = darkColorScheme(
    primary = Color(0xFF7DDC9B),
    onPrimary = Color(0xFF072110),
    primaryContainer = Color(0xFF1B3B25),
    onPrimaryContainer = Color(0xFFC8F7D6),
    secondary = Color(0xFFA8EBD0),
    onSecondary = Color(0xFF082118),
    secondaryContainer = Color(0xFF212C24),
    onSecondaryContainer = Color(0xFFEEF6EF),
    tertiary = Color(0xFFD2AAFF),
    background = Color(0xFF0E130F),
    onBackground = Color(0xFFEEF6EF),
    surface = Color(0xFF171F19),
    onSurface = Color(0xFFEEF6EF),
    surfaceVariant = Color(0xFF212C24),
    onSurfaceVariant = Color(0xFFA8BBAE),
    outline = Color(0x40BAF0C6),
    error = Color(0xFFF43F5E),
    onError = Color(0xFFFFFFFF)
)

private fun tokensFromDynamicScheme(scheme: ColorScheme): StudioThemeTokens = StudioThemeTokens(
    phoneBg = scheme.background,
    surface1 = scheme.surface,
    surface2 = scheme.surfaceVariant,
    surface3 = scheme.secondaryContainer,
    borderHair = scheme.onSurface.copy(alpha = 0.10f),
    borderStrong = scheme.onSurface.copy(alpha = 0.22f),
    specular = scheme.primary.copy(alpha = 0.16f),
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
    cardRadius = 26.dp,
    innerRadius = 18.dp
)

val LocalStudioTokens = staticCompositionLocalOf { StudioObsidianTokens }

@Composable
fun AudioShareStudioTheme(
    useMaterialYou: Boolean = false,
    content: @Composable () -> Unit
) {
    val context = LocalContext.current
    val colorScheme = if (useMaterialYou) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            dynamicDarkColorScheme(context)
        } else {
            MaterialYouFallbackColorScheme
        }
    } else {
        StudioObsidianColorScheme
    }
    val tokens = if (useMaterialYou) {
        tokensFromDynamicScheme(colorScheme)
    } else {
        StudioObsidianTokens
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
