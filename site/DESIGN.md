# AudioShare Ultra — Design System (`DESIGN.md`)

**Selected Direction:** Direction C — Patchbay Hardware (Brushed Anodized Aluminum Eurorack Faceplate + Recessed Matte-Black OLED Instrument Bay)  
**Surface Mode:** `Persuade` + `Experience` (hardware launch, interactive acoustic instrument, 3-OS binary dispenser)  
**Stack:** SolidJS v2 + Three.js + Tailwind CSS v4 + Vite 8 (Bun 1.5)

---

## Layer 1 — Primitives (Raw Hardware Palette)

```yaml
# Anodized aluminum chassis & milled metal steps
aluminum-50: "#F4F5F2"
aluminum-100: "#ECEEE9"
aluminum-200: "#E3E5E0"
aluminum-300: "#D5D8D1"
aluminum-400: "#B8BDC4"
aluminum-500: "#7B828B"
aluminum-700: "#474D54"
aluminum-900: "#121417"

# Recessed matte-black OLED instrument screen
oled-950: "#0D1014"
oled-900: "#141920"
oled-800: "#1E252E"
oled-text: "#EDF1F5"
oled-muted: "#96A2AE"

# Anodized hardware accents (WCAG AA >= 4.5:1 verified)
signal-orange-600: "#B83B12"
signal-orange-700: "#992F0D"
signal-orange-oled: "#FF6833"
cobalt-600: "#184B84"
cobalt-700: "#123A68"
cobalt-oled: "#5CAEFF"
phosphor-600: "#0E6E4D"
phosphor-oled: "#38E59A"
amber-oled: "#F5B841"
white: "#FFFFFF"
```

---

## Layer 2 — Semantic Roles (WCAG 2.1 AA Verified)

```yaml
canvas: "#E3E5E0"
surface: "#ECEEE9"
surface-recessed: "#D5D8D1"
ink: "#121417"
ink-muted: "#474D54"
primary: "#B83B12"
on-primary: "#FFFFFF"
secondary: "#184B84"
on-secondary: "#FFFFFF"
accent: "#0E6E4D"
on-accent: "#FFFFFF"
border: "#C3C7BF"
border-strong: "#9EA49B"
```

### Contrast Verification
- `ink` (`#121417`) on `canvas` (`#E3E5E0`): **14.3:1** (AAA)
- `ink` (`#121417`) on `surface` (`#ECEEE9`): **15.5:1** (AAA)
- `ink-muted` (`#474D54`) on `canvas` (`#E3E5E0`): **6.5:1** (AA+)
- `on-primary` (`#FFFFFF`) on `primary` (`#B83B12`): **6.0:1** (AA+)
- `on-secondary` (`#FFFFFF`) on `secondary` (`#184B84`): **8.8:1** (AAA)
- `on-accent` (`#FFFFFF`) on `accent` (`#0E6E4D`): **6.0:1** (AA+)
- `oled-text` (`#EDF1F5`) on `oled-950` (`#0D1014`): **16.7:1** (AAA)
- `oled-muted` (`#96A2AE`) on `oled-950` (`#0D1014`): **7.1:1** (AAA)

---

## Layer 3 — Component & Craft Tokens

### Typography
- **Display & Hardware Silkscreen (`--font-display`):** `Space Grotesk`, system-ui, sans-serif (tight tracking `-0.025em`, `700` weight).
- **Technical Manual Prose (`--font-sans`):** `Inter`, system-ui, sans-serif (`15px–16px` body, `1.6` line-height).
- **Instrument Readouts & CLI (`--font-mono`):** `JetBrains Mono`, ui-monospace, monospace — strictly reserved for real data (latency `ms`, bit-depth, frequencies, SHA-256/SLSA commands, OLED HUD). Always paired with `font-variant-numeric: tabular-nums`.

### Physical Hardware Elevation & Borders
- **Rack Faceplate:** `1px solid var(--color-border-strong)`, inset top highlight `inset 0 1px 0 rgba(255,255,255,0.75)`, grounded drop shadow `0 12px 32px rgba(18,20,23,0.08)`.
- **Recessed OLED Screen:** `background: var(--color-oled-950)`, machined bevel `inset 0 2px 10px rgba(0,0,0,0.65), 0 1px 0 rgba(255,255,255,0.8)`, border `1px solid #2A313B`.
- **Hardware Keycap Button:** Crisp 2px bottom mechanical lip; `:active` translates `1px` downward (`120ms var(--ease-out)`).
- **Patch Jack Socket:** Circular knurled aluminum collar (`border-radius: 9999px`) with recessed dark bore and anodized orange/cobalt plug indicator.

### Motion & Mobile-Native Contract (`emil-skills`)
- **Curves:** `--ease-out: cubic-bezier(0.23, 1, 0.32, 1)`, `--ease-in-out: cubic-bezier(0.77, 0, 0.175, 1)`.
- **Properties:** Composite-only (`transform`, `opacity`, `background-color`, `border-color`). Never `transition: all`.
- **Press Feedback:** Instant `:active` response (`120ms`) on all buttons, patch jacks, and tabs; `:hover` strictly gated under `@media (hover: hover) and (pointer: fine)`.
- **Reduced Motion:** `@media (prefers-reduced-motion: reduce)` disables non-essential transforms/transitions and slows WebGL animation to a calm static-like crawl.
- **Mobile-Native:** `viewport-fit=cover`, `env(safe-area-inset-*)`, `-webkit-tap-highlight-color: transparent`, `touch-action: manipulation` on controls, `touch-action: none` on EQ drag canvas, `100svh`/`100dvh` (never raw `100vh`), `user-select: none` on buttons only (never `body`).

### Anti-Slop Guardrails (Zero Tolerance)
- Zero `01 / 02 / 03` decorative section numbers.
- Zero tracked-uppercase kickers above every heading.
- Zero gradient text (`bg-clip-text`) and zero glassmorphic blur wallpaper.
- Zero Unicode emoji standing in for icons — use authored `assets/icons/*.svg` and minimal geometric hardware SVGs.
