package com.audioshare.ultra.ui

import android.os.Build
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.TextFieldColors
import androidx.compose.material3.SheetState
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.abs
import kotlin.math.roundToInt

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
) {
    /** Translucent unselected pill fill (`bg-white/5`) inside elevated cards. */
    val unselectedPill: Color
        get() = Color.White.copy(alpha = 0.05f)

    /** High-contrast foreground ink on amber/warning chips and buttons. */
    val onWarn: Color
        get() = Color(0xFF1A1000)
}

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
    phoneBg = Color(0xFF07080A),
    surface1 = Color(0xFF12151A),
    surface2 = Color(0xFF191D24),
    surface3 = Color(0xFF212730),
    borderHair = Color(0x18FFFFFF),
    borderStrong = Color(0x2BFFFFFF),
    specular = Color(0x1EFFFFFF),
    textPrimary = Color(0xFFF2F4F7),
    textSecondary = Color(0xFF9BA3B0),
    textMuted = Color(0xFF8A94A3),
    accent = Color(0xFF16C784),
    onAccent = Color(0xFF05100B),
    accentSoft = Color(0x2416C784),
    accentGlow = Color(0x6116C784),
    accent2 = Color(0xFF29B6F6),
    party = Color(0xFFA78BFA),
    partySoft = Color(0x29A78BFA),
    partyText = Color(0xFFD8B4FE),
    warn = Color(0xFFF5A623),
    warnSoft = Color(0x26F5A623),
    danger = Color(0xFFEF4444),
    dangerSoft = Color(0x26EF4444),
    dangerText = Color(0xFFFCA5A5),
    cardRadius = 20.dp,
    innerRadius = 14.dp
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
    innerRadius = 22.dp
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
    innerRadius = 22.dp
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
    innerRadius = 22.dp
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
    party = Color(0xFFEC4899),
    partySoft = Color(0x29EC4899),
    partyText = Color(0xFFF9A8D4),
    warn = Color(0xFFF59E0B),
    warnSoft = Color(0x26F59E0B),
    danger = Color(0xFFF43F5E),
    dangerSoft = Color(0x26F43F5E),
    dangerText = Color(0xFFFDA4AF),
    cardRadius = 28.dp,
    innerRadius = 22.dp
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
private val M3SageColorScheme = colorSchemeFromTokens(M3SageTokens)
private val M3CobaltColorScheme = colorSchemeFromTokens(M3CobaltTokens)
private val M3ClayColorScheme = colorSchemeFromTokens(M3ClayTokens)
private val M3VioletColorScheme = colorSchemeFromTokens(M3VioletTokens)

private fun seedThemePair(seedKey: String): Pair<ColorScheme, StudioThemeTokens> =
    when (MaterialYouSeed.fromKey(seedKey)) {
        MaterialYouSeed.SAGE -> M3SageColorScheme to M3SageTokens
        MaterialYouSeed.COBALT -> M3CobaltColorScheme to M3CobaltTokens
        MaterialYouSeed.CLAY -> M3ClayColorScheme to M3ClayTokens
        MaterialYouSeed.VIOLET -> M3VioletColorScheme to M3VioletTokens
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
    innerRadius = 22.dp
)

val LocalStudioTokens = staticCompositionLocalOf { StudioObsidianTokens }

@Composable
fun AudioShareStudioTheme(
    useMaterialYou: Boolean = false,
    m3ColorSeed: String = MaterialYouSeed.SAGE.key,
    content: @Composable () -> Unit
) {
    val context = LocalContext.current
    val (colorScheme, tokens) = remember(useMaterialYou, m3ColorSeed, context) {
        val useSystemDynamic = useMaterialYou &&
            m3ColorSeed == MaterialYouSeed.KEY_SYSTEM &&
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
        when {
            !useMaterialYou -> StudioObsidianColorScheme to StudioObsidianTokens
            useSystemDynamic -> {
                val dyn = dynamicDarkColorScheme(context)
                dyn to tokensFromDynamicScheme(dyn)
            }
            else -> seedThemePair(m3ColorSeed)
        }
    }

    CompositionLocalProvider(LocalStudioTokens provides tokens) {
        MaterialTheme(
            colorScheme = colorScheme,
            content = content
        )
    }
}

/**
 * Shared `.card-surface` modifier matching the prototype:
 * `linear-gradient(180deg, color-mix(in srgb, var(--surface-1) 96%, white 4%), var(--surface-1))`,
 * top specular rim, hairline border, and soft ambient drop shadow.
 */
@Composable
fun Modifier.flagshipSurface(
    shape: Shape,
    borderColor: Color? = null,
    elevation: Dp = 6.dp
): Modifier {
    val tokens = LocalStudioTokens.current
    val bgBrush = remember(tokens.surface1) {
        val topSheen = lerp(tokens.surface1, Color.White, 0.04f)
        Brush.verticalGradient(listOf(topSheen, tokens.surface1))
    }
    val rimBrush = remember(borderColor, tokens.specular, tokens.borderHair) {
        if (borderColor == null) {
            Brush.verticalGradient(listOf(tokens.specular, tokens.borderHair))
        } else {
            Brush.verticalGradient(listOf(borderColor, borderColor.copy(alpha = 0.25f)))
        }
    }
    return this
        .then(
            if (elevation > 0.dp) {
                Modifier.shadow(
                    elevation = elevation,
                    shape = shape,
                    ambientColor = Color.Black.copy(alpha = 0.35f),
                    spotColor = Color.Black.copy(alpha = 0.35f)
                )
            } else {
                Modifier
            }
        )
        .clip(shape)
        .background(bgBrush)
        .border(1.dp, rimBrush, shape)
}

/**
 * Elevated glass-rim card surface matching `.card-surface` in the prototype:
 * subtle top-down 4% white sheen + hairline specular border + ambient shadow.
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
    Box(
        modifier = modifier
            .fillMaxWidth()
            .flagshipSurface(shape = shape, borderColor = borderColor, elevation = 8.dp)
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

/**
 * Custom 42x24dp studio toggle switch matching `.toggle-switch` in the prototype.
 */
@Composable
fun StudioToggleSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    checkedTrackColor: Color? = null,
    checkedThumbColor: Color? = null
) {
    val tokens = LocalStudioTokens.current
    val activeTrack = checkedTrackColor ?: tokens.accent
    val activeThumb = checkedThumbColor ?: tokens.onAccent
    val trackColor by animateColorAsState(
        targetValue = if (checked) activeTrack else tokens.surface3,
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "toggleTrack"
    )
    val borderColor by animateColorAsState(
        targetValue = if (checked) activeTrack else tokens.borderStrong,
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "toggleBorder"
    )
    val thumbColor by animateColorAsState(
        targetValue = if (checked) activeThumb else Color.White,
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "toggleThumb"
    )
    val thumbOffset by animateDpAsState(
        targetValue = if (checked) 20.dp else 2.dp,
        animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessMedium),
        label = "toggleOffset"
    )

    Box(
        modifier = modifier
            .widthIn(min = 48.dp)
            .heightIn(min = 48.dp)
            .toggleable(
                value = checked,
                enabled = enabled,
                role = Role.Switch,
                onValueChange = onCheckedChange
            ),
        contentAlignment = Alignment.Center
    ) {
        Box(
            modifier = Modifier
                .alpha(if (enabled) 1f else 0.45f)
                .width(42.dp)
                .height(24.dp)
                .clip(CircleShape)
                .background(trackColor)
                .border(1.dp, borderColor, CircleShape),
            contentAlignment = Alignment.CenterStart
        ) {
            Box(
                modifier = Modifier
                    .offset(x = thumbOffset)
                    .size(18.dp)
                    .shadow(2.dp, CircleShape, ambientColor = Color.Black.copy(alpha = 0.35f), spotColor = Color.Black.copy(alpha = 0.35f))
                    .clip(CircleShape)
                    .background(thumbColor)
            )
        }
    }
}

/**
 * Custom studio slider matching `.studio-slider` in the prototype:
 * 8dp pill track (`--surface-3` + `1dp --border-hair`) and 20dp circular thumb
 * (`--text-primary` fill, 3dp `--accent` ring, soft shadow & `--accent-glow` halo).
 */
@Composable
fun StudioSlider(
    value: Float,
    onValueChange: (Float) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    valueRange: ClosedFloatingPointRange<Float> = 0f..1f,
    steps: Int = 0,
    onValueChangeFinished: (() -> Unit)? = null,
    accentColor: Color? = null,
    glowColor: Color? = null,
    centerZero: Boolean = false,
    defaultValue: Float? = null
) {
    val tokens = LocalStudioTokens.current
    val haptic = LocalHapticFeedback.current
    val ringColor = accentColor ?: tokens.accent
    val haloColor = glowColor ?: tokens.accentGlow
    val safeValue = if (value.isFinite()) {
        value.coerceIn(valueRange.start, valueRange.endInclusive)
    } else {
        valueRange.start
    }
    val rangeSpan = (valueRange.endInclusive - valueRange.start).coerceAtLeast(1e-6f)
    val coercedFraction = ((safeValue - valueRange.start) / rangeSpan).coerceIn(0f, 1f)
    val hasZeroDetent = centerZero && valueRange.start < 0f && valueRange.endInclusive > 0f
    val zeroFraction = if (hasZeroDetent) ((0f - valueRange.start) / rangeSpan).coerceIn(0f, 1f) else 0f

    val currentOnValueChange by rememberUpdatedState(onValueChange)
    val currentOnFinished by rememberUpdatedState(onValueChangeFinished)
    val currentRange by rememberUpdatedState(valueRange)
    val currentSteps by rememberUpdatedState(steps)
    val currentHasZeroDetent by rememberUpdatedState(hasZeroDetent)
    val currentDefaultValue by rememberUpdatedState(defaultValue)
    val lastEmittedRef = remember { mutableFloatStateOf(safeValue) }
    val isDraggingRef = remember { mutableStateOf(false) }
    LaunchedEffect(safeValue) {
        if (!isDraggingRef.value) {
            lastEmittedRef.floatValue = safeValue
        }
    }
    val insetPx = with(LocalDensity.current) { 13.dp.toPx() }

    fun mapXToValue(x: Float, width: Float): Float {
        val trackW = (width - 2f * insetPx).coerceAtLeast(1f)
        val rawFrac = ((x - insetPx) / trackW).coerceIn(0f, 1f)
        val snappedFrac = if (currentSteps > 0) {
            (rawFrac * (currentSteps + 1)).roundToInt().toFloat() / (currentSteps + 1)
        } else {
            rawFrac
        }
        val mapped = currentRange.start + snappedFrac * (currentRange.endInclusive - currentRange.start)
        return if (currentHasZeroDetent && abs(mapped) < 0.25f) 0f else mapped
    }

    fun emitWithDetent(nextVal: Float) {
        val prev = lastEmittedRef.floatValue
        if (currentHasZeroDetent) {
            val crossedZero = (prev < 0f && nextVal >= 0f) || (prev > 0f && nextVal <= 0f) || (prev != 0f && nextVal == 0f)
            if (crossedZero) {
                haptic.performHapticFeedback(HapticFeedbackType.TextHandleMove)
            }
        }
        lastEmittedRef.floatValue = nextVal
        currentOnValueChange(nextVal)
    }

    Canvas(
        modifier = modifier
            .fillMaxWidth()
            .height(48.dp)
            .alpha(if (enabled) 1f else 0.45f)
            .semantics {
                val coercedValue = value.coerceIn(valueRange.start, valueRange.endInclusive)
                progressBarRangeInfo = ProgressBarRangeInfo(
                    current = coercedValue,
                    range = valueRange
                )
                stateDescription = "${coercedValue.roundToInt()}"
                setProgress { target ->
                    if (!enabled) return@setProgress false
                    val clamped = target.coerceIn(currentRange.start, currentRange.endInclusive)
                    emitWithDetent(clamped)
                    currentOnFinished?.invoke()
                    true
                }
            }
            .pointerInput(enabled, defaultValue != null) {
                if (!enabled) return@pointerInput
                detectTapGestures(
                    onTap = { offset ->
                        emitWithDetent(mapXToValue(offset.x, size.width.toFloat()))
                        currentOnFinished?.invoke()
                    },
                    onDoubleTap = if (defaultValue != null) {
                        {
                            currentDefaultValue?.let { defVal ->
                                val target = defVal.coerceIn(currentRange.start, currentRange.endInclusive)
                                haptic.performHapticFeedback(HapticFeedbackType.LongPress)
                                lastEmittedRef.floatValue = target
                                currentOnValueChange(target)
                                currentOnFinished?.invoke()
                            }
                        }
                    } else {
                        null
                    }
                )
            }
            .pointerInput(enabled) {
                if (!enabled) return@pointerInput
                var dragX = 0f
                try {
                    detectHorizontalDragGestures(
                        onDragStart = { offset ->
                            isDraggingRef.value = true
                            dragX = offset.x
                            emitWithDetent(mapXToValue(dragX, size.width.toFloat()))
                        },
                        onHorizontalDrag = { change, dragAmount ->
                            change.consume()
                            dragX += dragAmount
                            emitWithDetent(mapXToValue(dragX, size.width.toFloat()))
                        },
                        onDragEnd = {
                            isDraggingRef.value = false
                            currentOnFinished?.invoke()
                        },
                        onDragCancel = {
                            isDraggingRef.value = false
                            currentOnFinished?.invoke()
                        }
                    )
                } finally {
                    isDraggingRef.value = false
                }
            }
    ) {
        val cy = size.height / 2f
        val trackH = 8.dp.toPx()
        val trackStart = insetPx
        val trackEnd = (size.width - insetPx).coerceAtLeast(trackStart + 1f)
        val trackW = trackEnd - trackStart
        val corner = CornerRadius(trackH / 2f, trackH / 2f)

        // Base track (`--surface-3`)
        drawRoundRect(
            color = tokens.surface3,
            topLeft = Offset(trackStart, cy - trackH / 2f),
            size = Size(trackW, trackH),
            cornerRadius = corner
        )

        val thumbX = trackStart + coercedFraction * trackW

        // Filled segment: bidirectional from 0 dB detent when centerZero == true, else from trackStart
        if (hasZeroDetent) {
            val zeroX = trackStart + zeroFraction * trackW
            val fillStart = minOf(zeroX, thumbX)
            val fillW = abs(thumbX - zeroX)
            if (fillW > 1f) {
                drawRoundRect(
                    color = ringColor.copy(alpha = 0.34f),
                    topLeft = Offset(fillStart, cy - trackH / 2f),
                    size = Size(fillW, trackH),
                    cornerRadius = corner
                )
            }
            // Crisp 0 dB center detent tick
            val tickH = 14.dp.toPx()
            drawLine(
                color = tokens.textSecondary.copy(alpha = 0.65f),
                start = Offset(zeroX, cy - tickH / 2f),
                end = Offset(zeroX, cy + tickH / 2f),
                strokeWidth = 2.dp.toPx()
            )
        } else {
            val activeW = (thumbX - trackStart).coerceAtLeast(0f)
            if (activeW > 1f) {
                drawRoundRect(
                    color = ringColor.copy(alpha = 0.28f),
                    topLeft = Offset(trackStart, cy - trackH / 2f),
                    size = Size(activeW, trackH),
                    cornerRadius = corner
                )
            }
        }

        // Hairline track border (`--border-hair`)
        drawRoundRect(
            color = tokens.borderHair,
            topLeft = Offset(trackStart, cy - trackH / 2f),
            size = Size(trackW, trackH),
            cornerRadius = corner,
            style = Stroke(width = 1.dp.toPx())
        )

        // Outer accent glow halo (`0 0 0 3px var(--accent-glow)`)
        val thumbRadius = 10.dp.toPx()
        drawCircle(
            color = haloColor,
            radius = thumbRadius + 3.dp.toPx(),
            center = Offset(thumbX, cy)
        )
        // Soft drop shadow (`0 2px 8px rgba(0, 0, 0, 0.45)`)
        drawCircle(
            color = Color.Black.copy(alpha = 0.42f),
            radius = thumbRadius,
            center = Offset(thumbX, cy + 1.5.dp.toPx())
        )
        // Main thumb fill (`--text-primary`)
        drawCircle(
            color = tokens.textPrimary,
            radius = thumbRadius,
            center = Offset(thumbX, cy)
        )
        // 3dp accent border ring (`3px solid var(--accent)`)
        val ringStroke = 3.dp.toPx()
        drawCircle(
            color = ringColor,
            radius = thumbRadius - ringStroke / 2f,
            center = Offset(thumbX, cy),
            style = Stroke(width = ringStroke)
        )
    }
}

/**
 * Glowing primary CTA button matching `.primary-btn` in the prototype (`rounded-2xl`,
 * `--accent` fill, `--on-accent` text, `--accent-glow` drop shadow).
 */
@Composable
fun FlagshipPrimaryButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    containerColor: Color? = null,
    contentColor: Color? = null,
    glowColor: Color? = null,
    contentPadding: PaddingValues = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
    content: @Composable RowScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    val bg = containerColor ?: tokens.accent
    val fg = contentColor ?: tokens.onAccent
    val glow = glowColor ?: tokens.accentGlow
    val shape = RoundedCornerShape(16.dp)
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed && enabled) 0.97f else 1f,
        animationSpec = spring(dampingRatio = 0.7f, stiffness = Spring.StiffnessHigh),
        label = "primaryBtnScale"
    )

    Box(
        modifier = modifier
            .graphicsLayer(scaleX = scale, scaleY = scale)
            .alpha(if (enabled) 1f else 0.48f)
            .then(
                if (enabled) {
                    Modifier.shadow(
                        elevation = 10.dp,
                        shape = shape,
                        ambientColor = glow,
                        spotColor = glow
                    )
                } else {
                    Modifier
                }
            )
            .clip(shape)
            .background(bg)
            .clickable(
                interactionSource = interactionSource,
                indication = null,
                enabled = enabled,
                role = Role.Button,
                onClick = onClick
            )
            .heightIn(min = 48.dp)
            .padding(contentPadding),
        contentAlignment = Alignment.Center
    ) {
        CompositionLocalProvider(LocalContentColor provides fg) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.Center,
                content = content
            )
        }
    }
}

/**
 * Secondary surface button matching `.card-surface-2` action buttons in the prototype
 * (`--surface-2` fill, `1dp --border-hair` border, `--text-primary` content, `rounded-2xl`).
 */
@Composable
fun FlagshipSecondaryButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    borderColor: Color? = null,
    contentColor: Color? = null,
    contentPadding: PaddingValues = PaddingValues(horizontal = 14.dp, vertical = 10.dp),
    content: @Composable RowScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    val shape = RoundedCornerShape(16.dp)
    val fg = contentColor ?: tokens.textPrimary
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed && enabled) 0.97f else 1f,
        animationSpec = spring(dampingRatio = 0.7f, stiffness = Spring.StiffnessHigh),
        label = "secondaryBtnScale"
    )

    Box(
        modifier = modifier
            .graphicsLayer(scaleX = scale, scaleY = scale)
            .alpha(if (enabled) 1f else 0.48f)
            .clip(shape)
            .background(tokens.surface2)
            .border(1.dp, borderColor ?: tokens.borderHair, shape)
            .clickable(
                interactionSource = interactionSource,
                indication = null,
                enabled = enabled,
                role = Role.Button,
                onClick = onClick
            )
            .heightIn(min = 48.dp)
            .padding(contentPadding),
        contentAlignment = Alignment.Center
    ) {
        CompositionLocalProvider(LocalContentColor provides fg) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.Center,
                content = content
            )
        }
    }
}

val FlagshipSheetShape = RoundedCornerShape(topStart = 30.dp, topEnd = 30.dp)
val FlagshipSheetScrim = Color.Black.copy(alpha = 0.65f)

/**
 * Unified prototype `.bottom-sheet` wrapper:
 * `30dp` top radius, `1dp` top `--border-strong` rim, `rgba(0, 0, 0, 0.65)` scrim,
 * and centered `40x4dp` `bg-white/20` drag handle.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FlagshipModalBottomSheet(
    onDismissRequest: () -> Unit,
    sheetState: SheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    content: @Composable ColumnScope.() -> Unit
) {
    val tokens = LocalStudioTokens.current
    ModalBottomSheet(
        onDismissRequest = onDismissRequest,
        sheetState = sheetState,
        shape = FlagshipSheetShape,
        containerColor = tokens.surface1,
        contentColor = tokens.textPrimary,
        scrimColor = FlagshipSheetScrim,
        dragHandle = null
    ) {
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .border(
                    width = 1.dp,
                    brush = Brush.verticalGradient(
                        listOf(tokens.borderStrong, Color.Transparent)
                    ),
                    shape = FlagshipSheetShape
                )
        ) {
            Column(modifier = Modifier.fillMaxWidth()) {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 12.dp, bottom = 8.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Box(
                        modifier = Modifier
                            .width(40.dp)
                            .height(4.dp)
                            .clip(CircleShape)
                            .background(tokens.textPrimary.copy(alpha = 0.20f))
                    )
                }
                content()
            }
        }
    }
}

/** Unified surface2 input field colors for sheets and dialogs. */
@Composable
fun flagshipTextFieldColors(): TextFieldColors {
    val tokens = LocalStudioTokens.current
    return OutlinedTextFieldDefaults.colors(
        focusedContainerColor = tokens.surface2,
        unfocusedContainerColor = tokens.surface2,
        focusedBorderColor = tokens.accent,
        unfocusedBorderColor = tokens.borderStrong,
        focusedTextColor = tokens.textPrimary,
        unfocusedTextColor = tokens.textPrimary,
        focusedLabelColor = tokens.accent,
        unfocusedLabelColor = tokens.textSecondary,
        cursorColor = tokens.accent,
        focusedPlaceholderColor = tokens.textMuted,
        unfocusedPlaceholderColor = tokens.textMuted
    )
}
