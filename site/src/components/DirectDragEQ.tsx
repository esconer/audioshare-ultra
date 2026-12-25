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

  const areaPath = () => `${curvePath()} L ${W} ${dbToY(0)} L 0 ${dbToY(0)} Z`;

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

  const isPreset = (b: number, m: number, a: number) =>
    props.bass() === b && props.mid() === m && props.air() === a;

  return (
    <div class="border border-[var(--line)] bg-[var(--surface-solid)]">
      <div class="px-4 py-2.5 border-b border-[var(--line)] flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
        <span class="tracking-widest text-[var(--phosphor)] font-bold">
          DIRECT-DRAG 3-BAND EQ // LIVE 3D WARP
        </span>
        <div class="flex flex-wrap gap-1.5">
          {[
            { name: "FLAT", v: [0, 0, 0] },
            { name: "SUB BASS", v: [8, -1, 3] },
            { name: "FPS STEPS", v: [-3, 7, 5] },
            { name: "VOCAL", v: [2, 5, 4] },
          ].map((p) => (
            <button
              type="button"
              onClick={() => applyPreset(p.v[0], p.v[1], p.v[2])}
              class={`px-2 py-0.5 border cursor-pointer text-[10px] transition ${
                isPreset(p.v[0], p.v[1], p.v[2])
                  ? "border-[var(--signal)] text-[var(--signal)] bg-[var(--signal)]/10 font-bold"
                  : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--ink)]"
              }`}
            >
              {p.name}
            </button>
          ))}
        </div>
      </div>

      <div class="p-3 sm:p-4 select-none">
        <svg
          ref={svgRef}
          viewBox={`0 0 ${W} ${H}`}
          class="w-full h-44 sm:h-48 touch-none cursor-crosshair block"
          onPointerMove={(e) => updateFromPointer(e.clientY)}
          onPointerUp={() => setDragging(null)}
          onPointerCancel={() => setDragging(null)}
          onLostPointerCapture={() => setDragging(null)}
          onPointerLeave={() => setDragging(null)}
        >
          <defs>
            <linearGradient id="eqAreaGrad" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stop-color="var(--phosphor)" stop-opacity="0.22" />
              <stop offset="100%" stop-color="var(--phosphor)" stop-opacity="0.02" />
            </linearGradient>
          </defs>

          {/* Oscilloscope graticule */}
          <line x1="0" y1={dbToY(12)} x2={W} y2={dbToY(12)} stroke="var(--line)" stroke-dasharray="3 4" />
          <line x1="0" y1={dbToY(6)} x2={W} y2={dbToY(6)} stroke="var(--line)" stroke-dasharray="2 6" opacity="0.5" />
          <line x1="0" y1={dbToY(0)} x2={W} y2={dbToY(0)} stroke="var(--line-strong)" />
          <line x1="0" y1={dbToY(-6)} x2={W} y2={dbToY(-6)} stroke="var(--line)" stroke-dasharray="2 6" opacity="0.5" />
          <line x1="0" y1={dbToY(-12)} x2={W} y2={dbToY(-12)} stroke="var(--line)" stroke-dasharray="3 4" />

          <text x="6" y={dbToY(12) - 5} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            +12dB
          </text>
          <text x="6" y={dbToY(0) - 5} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            0dB
          </text>
          <text x="6" y={dbToY(-12) - 5} fill="var(--ink-dim)" font-size="10" font-family="JetBrains Mono, monospace">
            -12dB
          </text>

          {/* Subtle translucent fill under curve */}
          <path d={areaPath()} fill="url(#eqAreaGrad)" />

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
              role="slider"
              tabindex={0}
              aria-label={`${n.label} EQ band`}
              aria-valuemin={-12}
              aria-valuemax={12}
              aria-valuenow={n.db}
              aria-valuetext={`${n.db > 0 ? "+" : ""}${n.db} dB`}
              class="cursor-grab active:cursor-grabbing focus:outline-none"
              onPointerDown={(e) => {
                e.currentTarget.setPointerCapture(e.pointerId);
                setDragging(n.id);
              }}
              onPointerCancel={() => setDragging(null)}
              onLostPointerCapture={() => setDragging(null)}
              onKeyDown={(e) => {
                const step = e.shiftKey ? 3 : 1;
                if (e.key === "ArrowUp" || e.key === "ArrowRight") {
                  e.preventDefault();
                  props.onChange(n.id, Math.min(12, n.db + step));
                } else if (e.key === "ArrowDown" || e.key === "ArrowLeft") {
                  e.preventDefault();
                  props.onChange(n.id, Math.max(-12, n.db - step));
                } else if (e.key === "Home") {
                  e.preventDefault();
                  props.onChange(n.id, -12);
                } else if (e.key === "End") {
                  e.preventDefault();
                  props.onChange(n.id, 12);
                }
              }}
            >
              <line x1={n.x} y1={dbToY(0)} x2={n.x} y2={n.y} stroke="var(--signal)" stroke-width="1.5" stroke-dasharray="2 2" />
              <circle cx={n.x} cy={n.y} r="15" fill="transparent" />
              <rect
                x={n.x - 7}
                y={n.y - 7}
                width="14"
                height="14"
                fill="var(--bg)"
                stroke={dragging() === n.id ? "var(--signal)" : "var(--phosphor)"}
                stroke-width="2.4"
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
