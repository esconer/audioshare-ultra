import { createSignal } from "solid-js";

export interface DirectDragEQProps {
  bass: () => number;
  mid: () => number;
  air: () => number;
  onChange: (band: "bass" | "mid" | "air", val: number) => void;
}

const W = 520;
const H = 196;
const PAD_X = 56;
const PAD_Y = 28;

function dbToY(db: number): number {
  const norm = (12 - db) / 24;
  return PAD_Y + norm * (H - PAD_Y * 2);
}

function yToDb(y: number): number {
  const norm = (y - PAD_Y) / (H - PAD_Y * 2);
  const raw = 12 - norm * 24;
  return Math.max(-12, Math.min(12, Math.round(raw)));
}

export function DirectDragEQ(props: DirectDragEQProps) {
  let svgRef!: SVGSVGElement;
  const [dragging, setDragging] = createSignal<"bass" | "mid" | "air" | null>(null);

  const nodes = () => [
    { id: "bass" as const, label: "90 Hz", x: PAD_X + 20, y: dbToY(props.bass()), db: props.bass() },
    { id: "mid" as const, label: "2.5 kHz", x: W / 2, y: dbToY(props.mid()), db: props.mid() },
    { id: "air" as const, label: "10 kHz", x: W - PAD_X - 20, y: dbToY(props.air()), db: props.air() },
  ];

  const curvePath = () => {
    const [n0, n1, n2] = nodes();
    return `M 0 ${dbToY(props.bass() * 0.65)} C ${n0.x * 0.5} ${n0.y}, ${n0.x - 24} ${n0.y}, ${n0.x} ${n0.y} S ${(n0.x + n1.x) / 2} ${n1.y}, ${n1.x} ${n1.y} S ${(n1.x + n2.x) / 2} ${n2.y}, ${n2.x} ${n2.y} C ${n2.x + 24} ${n2.y}, ${W - 12} ${dbToY(props.air() * 0.65)}, ${W} ${dbToY(props.air() * 0.55)}`;
  };

  const updateFromPointer = (clientY: number) => {
    const active = dragging();
    if (!active || !svgRef) return;
    const rect = svgRef.getBoundingClientRect();
    const relY = ((clientY - rect.top) / Math.max(1, rect.height)) * H;
    props.onChange(active, yToDb(relY));
  };

  const applyPreset = (b: number, m: number, a: number) => {
    props.onChange("bass", b);
    props.onChange("mid", m);
    props.onChange("air", a);
  };

  return (
    <div class="oled-screen rounded-lg overflow-hidden">
      <div class="px-4 py-3 border-b border-[var(--color-oled-800)] flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2 min-w-0">
          <span class="w-2 h-2 rounded-full bg-[var(--color-phosphor-oled)] shrink-0" aria-hidden="true" />
          <span class="font-mono text-xs font-medium text-[var(--color-oled-text)]">
            Direct-Drag 3-Band Parametric EQ
          </span>
        </div>
        <div class="flex flex-wrap gap-1.5">
          <button
            type="button"
            onClick={() => applyPreset(0, 0, 0)}
            class="px-2.5 py-1 rounded text-[11px] font-mono bg-[var(--color-oled-900)] text-[var(--color-oled-muted)] border border-[var(--color-oled-800)] cursor-pointer hover:text-[var(--color-oled-text)] hover:border-[var(--color-oled-muted)]"
          >
            Flat
          </button>
          <button
            type="button"
            onClick={() => applyPreset(8, -1, 3)}
            class="px-2.5 py-1 rounded text-[11px] font-mono bg-[var(--color-oled-900)] text-[var(--color-oled-muted)] border border-[var(--color-oled-800)] cursor-pointer hover:text-[var(--color-oled-text)] hover:border-[var(--color-oled-muted)]"
          >
            Sub Bass
          </button>
          <button
            type="button"
            onClick={() => applyPreset(-3, 7, 5)}
            class="px-2.5 py-1 rounded text-[11px] font-mono bg-[var(--color-oled-900)] text-[var(--color-oled-muted)] border border-[var(--color-oled-800)] cursor-pointer hover:text-[var(--color-oled-text)] hover:border-[var(--color-oled-muted)]"
          >
            FPS Steps
          </button>
          <button
            type="button"
            onClick={() => applyPreset(2, 5, 4)}
            class="px-2.5 py-1 rounded text-[11px] font-mono bg-[var(--color-oled-900)] text-[var(--color-oled-muted)] border border-[var(--color-oled-800)] cursor-pointer hover:text-[var(--color-oled-text)] hover:border-[var(--color-oled-muted)]"
          >
            Vocal
          </button>
        </div>
      </div>

      <div class="p-3 sm:p-4 select-none">
        <svg
          ref={svgRef}
          viewBox={`0 0 ${W} ${H}`}
          role="img"
          aria-label="Interactive 3-band parametric equalizer curve for 90 Hz, 2.5 kHz, and 10 kHz"
          class="w-full h-44 sm:h-48 touch-none cursor-crosshair block"
          onPointerMove={(e) => updateFromPointer(e.clientY)}
          onPointerUp={() => setDragging(null)}
          onPointerLeave={() => setDragging(null)}
        >
          {/* Oscilloscope graticule */}
          <line x1="0" y1={dbToY(12)} x2={W} y2={dbToY(12)} stroke="#1E252E" stroke-dasharray="3 4" />
          <line x1="0" y1={dbToY(0)} x2={W} y2={dbToY(0)} stroke="#2D3744" />
          <line x1="0" y1={dbToY(-12)} x2={W} y2={dbToY(-12)} stroke="#1E252E" stroke-dasharray="3 4" />

          <text x="8" y={dbToY(12) - 5} fill="#96A2AE" font-size="10" font-family="JetBrains Mono, monospace">
            +12 dB
          </text>
          <text x="8" y={dbToY(0) - 5} fill="#96A2AE" font-size="10" font-family="JetBrains Mono, monospace">
            0 dB
          </text>
          <text x="8" y={dbToY(-12) - 5} fill="#96A2AE" font-size="10" font-family="JetBrains Mono, monospace">
            -12 dB
          </text>

          {/* Parametric curve */}
          <path
            d={curvePath()}
            fill="none"
            stroke="#38E59A"
            stroke-width="2.5"
            stroke-linecap="round"
          />

          {/* Draggable hardware nodes */}
          {nodes().map((n) => (
            <g
              class="cursor-grab active:cursor-grabbing"
              onPointerDown={(e) => {
                e.currentTarget.setPointerCapture(e.pointerId);
                setDragging(n.id);
              }}
            >
              <line
                x1={n.x}
                y1={dbToY(0)}
                x2={n.x}
                y2={n.y}
                stroke="#FF6833"
                stroke-width="1.5"
                stroke-dasharray="2 2"
              />
              <circle cx={n.x} cy={n.y} r="15" fill="transparent" />
              <circle
                cx={n.x}
                cy={n.y}
                r="7.5"
                fill="#0D1014"
                stroke={dragging() === n.id ? "#FF6833" : "#38E59A"}
                stroke-width="2.5"
              />
              <text
                x={n.x}
                y={n.y - 14}
                text-anchor="middle"
                fill="#EDF1F5"
                font-size="11"
                font-weight="700"
                font-family="JetBrains Mono, monospace"
              >
                {n.db > 0 ? `+${n.db}` : n.db} dB
              </text>
              <text
                x={n.x}
                y={H - 5}
                text-anchor="middle"
                fill="#96A2AE"
                font-size="10"
                font-family="JetBrains Mono, monospace"
              >
                {n.label}
              </text>
            </g>
          ))}
        </svg>
      </div>
      <div class="px-4 py-2 border-t border-[var(--color-oled-800)] flex items-center justify-between text-[11px] font-mono text-[var(--color-oled-muted)]">
        <span>Drag nodes vertically to warp the 3D OLED field</span>
        <span class="tabular-nums text-[var(--color-phosphor-oled)]">
          {props.bass() >= 0 ? `+${props.bass()}` : props.bass()} / {props.mid() >= 0 ? `+${props.mid()}` : props.mid()} / {props.air() >= 0 ? `+${props.air()}` : props.air()} dB
        </span>
      </div>
    </div>
  );
}
