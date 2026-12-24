import { createSignal } from "solid-js";

export interface DirectDragEQProps {
  bass: () => number;
  mid: () => number;
  air: () => number;
  onChange: (band: "bass" | "mid" | "air", val: number) => void;
}

const W = 520;
const H = 190;
const PAD_X = 56;
const PAD_Y = 26;

function dbToY(db: number): number {
  const norm = (12 - db) / 24; // +12 at top, -12 at bottom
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

  // Smooth cubic curve through all 3 EQ nodes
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
    <div class="border border-[var(--line)] bg-[var(--surface-solid)]">
      <div class="px-4 py-2.5 border-b border-[var(--line)] flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
        <span class="tracking-widest text-[var(--phosphor)]">
          DIRECT-DRAG 3-BAND EQ // WARPS 3D TERRAIN LIVE
        </span>
        <div class="flex flex-wrap gap-1.5">
          <button
            type="button"
            onClick={() => applyPreset(0, 0, 0)}
            class="px-2 py-0.5 border border-[var(--line)] hover:border-[var(--ink)] cursor-pointer text-[10px]"
          >
            FLAT
          </button>
          <button
            type="button"
            onClick={() => applyPreset(8, -1, 3)}
            class="px-2 py-0.5 border border-[var(--line)] hover:border-[var(--ink)] cursor-pointer text-[10px]"
          >
            SUB BASS
          </button>
          <button
            type="button"
            onClick={() => applyPreset(-3, 7, 5)}
            class="px-2 py-0.5 border border-[var(--line)] hover:border-[var(--ink)] cursor-pointer text-[10px]"
          >
            FPS STEPS
          </button>
          <button
            type="button"
            onClick={() => applyPreset(2, 5, 4)}
            class="px-2 py-0.5 border border-[var(--line)] hover:border-[var(--ink)] cursor-pointer text-[10px]"
          >
            VOCAL
          </button>
        </div>
      </div>

      <div class="p-3 sm:p-4 select-none">
        <svg
          ref={svgRef}
          viewBox={`0 0 ${W} ${H}`}
          class="w-full h-44 sm:h-48 touch-none cursor-crosshair block"
          onPointerMove={(e) => updateFromPointer(e.clientY)}
          onPointerUp={() => setDragging(null)}
          onPointerLeave={() => setDragging(null)}
        >
          {/* Oscilloscope graticule */}
          <line x1="0" y1={dbToY(12)} x2={W} y2={dbToY(12)} stroke="var(--line)" stroke-dasharray="3 4" />
          <line x1="0" y1={dbToY(0)} x2={W} y2={dbToY(0)} stroke="var(--line-strong)" />
          <line x1="0" y1={dbToY(-12)} x2={W} y2={dbToY(-12)} stroke="var(--line)" stroke-dasharray="3 4" />

          <text x="6" y={dbToY(12) - 4} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            +12dB
          </text>
          <text x="6" y={dbToY(0) - 4} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            0dB
          </text>
          <text x="6" y={dbToY(-12) - 4} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            -12dB
          </text>

          {/* Parametric curve */}
          <path
            d={curvePath()}
            fill="none"
            stroke="var(--phosphor)"
            stroke-width="2.5"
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
              <line x1={n.x} y1={dbToY(0)} x2={n.x} y2={n.y} stroke="var(--signal)" stroke-width="1.5" stroke-dasharray="2 2" />
              <circle cx={n.x} cy={n.y} r="13" fill="transparent" />
              <rect
                x={n.x - 7}
                y={n.y - 7}
                width="14"
                height="14"
                fill="var(--bg)"
                stroke={dragging() === n.id ? "var(--signal)" : "var(--phosphor)"}
                stroke-width="2.2"
              />
              <text
                x={n.x}
                y={n.y - 13}
                text-anchor="middle"
                fill="var(--ink)"
                font-size="11"
                font-weight="700"
                font-family="JetBrains Mono, monospace"
              >
                {n.db > 0 ? `+${n.db}` : n.db}dB
              </text>
              <text
                x={n.x}
                y={H - 4}
                text-anchor="middle"
                fill="var(--ink-muted)"
                font-size="10"
                font-family="JetBrains Mono, monospace"
              >
                {n.label}
              </text>
            </g>
          ))}
        </svg>
      </div>
    </div>
  );
}
