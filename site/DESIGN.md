# AudioShare Ultra — Design System (`DESIGN.md`)

**Direction:** Sonora Kinetic Atelier — Dual-Theme Acoustic Marketing Experience (Anechoic Obsidian Dark + Studio Alabaster Light)  
**Surface Mode:** `Persuade` + `Experience` (flagship product marketing site, interactive 3D acoustic sculpture, effortless 3-OS download hub)  
**Stack:** SolidJS v2 + Three.js + Tailwind CSS v4 + Vite 8 (Bun 1.5)

---

## Layer 1 — Primitives

```yaml
# Dark Mode — Anechoic Obsidian
obsidian-950: "#07090C"
obsidian-900: "#0E1218"
obsidian-850: "#141A23"
obsidian-800: "#1D2633"
obsidian-border: "#263142"
alabaster-50: "#F3F2EE"
alabaster-300: "#A3AEBE"

# Light Mode — Studio Alabaster
ivory-50: "#F6F4EF"
ivory-100: "#FFFFFF"
ivory-200: "#EBE8E0"
ivory-border: "#D4CFC3"
ink-950: "#101318"
ink-600: "#4A525E"

# Acoustic Signal Accents (WCAG 2.1 AA >= 4.5:1 verified)
emerald-dark-btn: "#10B981"
emerald-dark-ink: "#041A12"
emerald-light-btn: "#0B6E50"
cobalt-light-btn: "#165296"
copper-signal: "#C23B13"
copper-bright: "#FF6B35"
cyan-bright: "#3CC8FF"
emerald-bright: "#28E6A0"
amber-bright: "#F5B841"
white: "#FFFFFF"
```

---

## Layer 2 — Semantic Roles (WCAG 2.1 AA Verified)

```yaml
# Default Dark Theme Roles (linted by design_lint.py)
canvas: "#07090C"
surface: "#0E1218"
ink: "#F3F2EE"
ink-muted: "#A3AEBE"
primary: "#28E6A0"
on-primary: "#041A12"
secondary: "#3CC8FF"
on-secondary: "#041624"
accent: "#FF6B35"
on-accent: "#160702"
```

### Verified Contrast Ratios (Both Modes)
- **Dark Mode:**
  - `ink` (`#F3F2EE`) on `canvas` (`#07090C`): **17.9:1** (AAA)
  - `ink-muted` (`#A3AEBE`) on `surface` (`#0E1218`): **8.3:1** (AAA)
  - `on-primary` (`#041A12`) on `primary` (`#28E6A0`): **12.2:1** (AAA)
  - `on-secondary` (`#041624`) on `secondary` (`#3CC8FF`): **9.8:1** (AAA)
- **Light Mode:**
  - `ink` (`#101318`) on `canvas` (`#F6F4EF`): **16.9:1** (AAA)
  - `ink-muted` (`#4A525E`) on `surface` (`#FFFFFF`): **7.9:1** (AAA)
  - `on-primary` (`#FFFFFF`) on `primary` (`#0B6E50`): **6.0:1** (AA+)
  - `on-secondary` (`#FFFFFF`) on `secondary` (`#165296`): **7.8:1** (AAA)
  - `on-accent` (`#FFFFFF`) on `accent` (`#C23B13`): **5.4:1** (AA+)

---

## Layer 3 — Typography, Motion & Anti-Slop Contract

- **Display (`--font-display`):** `Syne` (700/800) for hero & section headlines (`letter-spacing: -0.03em`).
- **Body & UI (`--font-sans`):** `Plus Jakarta Sans` (400/500/600/700) for crisp marketing copy and controls.
- **Telemetry & CLI (`--font-mono`):** `JetBrains Mono` strictly for latency ms, frequencies, filenames, and verification commands (`tabular-nums`).
- **Motion (`emil-skills`):** Composite-only (`transform`, `opacity`, `background-color`, `border-color`), `--ease-out: cubic-bezier(0.23, 1, 0.32, 1)`, press feedback `120ms`, `:hover` gated behind `@media (hover: hover) and (pointer: fine)`, full `prefers-reduced-motion: reduce`.
- **Anti-Slop Floor:** Zero gradient text, zero `transition: all`, zero `blur() > 20px`, zero `01/02/03` decorative section counters, zero Unicode emoji icons (authored `assets/icons/*.svg` only).
