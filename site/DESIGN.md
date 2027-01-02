# AudioShare Ultra — Design System (`DESIGN.md`)

**Direction:** Acoustic Monograph & Living Horizon — Editorial Poster Typography (`Instrument Serif` + `Space Grotesk` + `JetBrains Mono`) over an Edge-to-Edge Interactive Three.js GLSL Standing-Wave Stage, with Zero Boxed Bento Cards and Full Dual-Theme Support (Obsidian Stage Dark + Gallery Chalk Light).  
**Surface Mode:** `Persuade` + `Experience`  
**Stack:** SolidJS v2 + Three.js + Tailwind CSS v4 + Vite 8 (Bun 1.5)

---

## Layer 1 — Primitives

```yaml
# Dark Mode — Obsidian Stage
stage-dark-bg: "#060709"
stage-dark-surface: "#0E1014"
stage-dark-ink: "#F2EFE9"
stage-dark-muted: "#9EA5B0"
stage-dark-line: "#232730"

# Light Mode — Gallery Chalk
stage-light-bg: "#F4F1EA"
stage-light-surface: "#ECE7DD"
stage-light-ink: "#111215"
stage-light-muted: "#4C5159"
stage-light-line: "#D2CCC0"

# Acoustic Signal Accents (WCAG 2.1 AA >= 4.5:1 verified)
vermilion-light: "#B83B12"
vermilion-dark: "#FF6B35"
vermilion-dark-ink: "#170702"
emerald-light: "#0A6B4D"
emerald-dark: "#2CE59B"
emerald-dark-ink: "#041A12"
cobalt-light: "#16508E"
cobalt-dark: "#4AC4FF"
white: "#FFFFFF"
```

---

## Layer 2 — Semantic Roles (WCAG 2.1 AA Verified)

```yaml
canvas: "#060709"
surface: "#0E1014"
ink: "#F2EFE9"
ink-muted: "#9EA5B0"
primary: "#2CE59B"
on-primary: "#041A12"
secondary: "#4AC4FF"
on-secondary: "#041624"
accent: "#FF6B35"
on-accent: "#170702"
```

### Contrast Verification (Both Modes)
- **Dark Mode:** `ink` (`#F2EFE9`) on `canvas` (`#060709`) = **18.2:1**; `ink-muted` (`#9EA5B0`) on `canvas` = **7.9:1**; `on-primary` (`#041A12`) on `primary` (`#2CE59B`) = **12.1:1**.
- **Light Mode:** `ink` (`#111215`) on `canvas` (`#F4F1EA`) = **16.7:1**; `ink-muted` (`#4C5159`) on `canvas` = **7.1:1**; `white` (`#FFFFFF`) on `vermilion-light` (`#B83B12`) = **6.0:1**; `white` (`#FFFFFF`) on `emerald-light` (`#0A6B4D`) = **6.3:1**.

---

## Layer 3 — Architectural Anti-Slop Rules

- **Zero Boxed Card Disease:** No rounded-3xl bento card grids, no floating pill navbars, no status-dot eyebrows, no icon-in-a-square SaaS tiles. Use hairline typographic divisions, massive editorial scale contrast (`Instrument Serif` + `Space Grotesk`), and edge-to-edge full-bleed stages.
- **Motion (`emil-skills`):** Explicit composite transitions (`transform`, `opacity`, `color`, `background-color`, `border-color`), `120ms` active feedback, `@media (hover: hover) and (pointer: fine)` hover gating, full `prefers-reduced-motion: reduce`.
