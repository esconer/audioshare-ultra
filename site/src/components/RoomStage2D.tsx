import { createSignal } from "solid-js";

export interface RoomStage2DProps {
  stageX: () => number; // -1..+1 (left..right)
  stageY: () => number; // -1..+1 (front..rear)
  crossfeed: () => boolean;
  onChange: (x: number, y: number) => void;
  onToggleCrossfeed: () => void;
}

const W = 520;
const H = 196;
const CX = W / 2;
const CY = H / 2;
const RX = 170;
const RY = 74;

export function RoomStage2D(props: RoomStage2DProps) {
  let svgRef!: SVGSVGElement;
  const [dragging, setDragging] = createSignal(false);

  const nodeX = () => CX + props.stageX() * RX;
  const nodeY = () => CY + props.stageY() * RY;

  const angleDeg = () => Math.round((Math.atan2(props.stageX(), -props.stageY()) * 180) / Math.PI);
  const distMeters = () =>
    (0.5 + Math.min(1, Math.hypot(props.stageX(), props.stageY())) * 2.5).toFixed(1);

  const leftGainPct = () => {
    const pan = props.crossfeed() ? props.stageX() * 0.68 : props.stageX();
    return Math.round(Math.max(12, Math.min(100, (1 - Math.max(0, pan)) * 100)));
  };
  const rightGainPct = () => {
    const pan = props.crossfeed() ? props.stageX() * 0.68 : props.stageX();
    return Math.round(Math.max(12, Math.min(100, (1 + Math.min(0, pan)) * 100)));
  };

  const updateFromPointer = (clientX: number, clientY: number) => {
    if (!dragging() || !svgRef) return;
    const rect = svgRef.getBoundingClientRect();
    const sx = ((clientX - rect.left) / Math.max(1, rect.width)) * W;
    const sy = ((clientY - rect.top) / Math.max(1, rect.height)) * H;
    const nx = Math.max(-1, Math.min(1, (sx - CX) / RX));
    const ny = Math.max(-1, Math.min(1, (sy - CY) / RY));
    props.onChange(Number(nx.toFixed(2)), Number(ny.toFixed(2)));
  };

  return (
    <div class="border border-[var(--line)] bg-[var(--surface-solid)]">
      <div class="px-4 py-2.5 border-b border-[var(--line)] flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
        <span class="tracking-widest text-[var(--usb)] font-bold">
          2D ROOM STAGE // DRAG PHONE SPEAKER
        </span>
        <div class="flex flex-wrap gap-1.5">
          {[
            { name: "CENTER", x: 0, y: -0.55 },
            { name: "WIDE L", x: -0.82, y: -0.25 },
            { name: "DESK R", x: 0.72, y: -0.35 },
          ].map((p) => (
            <button
              type="button"
              onClick={() => props.onChange(p.x, p.y)}
              class="px-2 py-0.5 border border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--ink)] cursor-pointer text-[10px]"
            >
              {p.name}
            </button>
          ))}
          <button
            type="button"
            onClick={props.onToggleCrossfeed}
            class={`px-2 py-0.5 border cursor-pointer text-[10px] font-bold transition ${
              props.crossfeed()
                ? "border-[var(--phosphor)] text-[var(--phosphor)] bg-[var(--phosphor)]/12"
                : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--ink)]"
            }`}
          >
            BAUER: {props.crossfeed() ? "ON" : "OFF"}
          </button>
        </div>
      </div>

      <div class="p-3 sm:p-4 select-none">
        <svg
          ref={svgRef}
          viewBox={`0 0 ${W} ${H}`}
          class="w-full h-44 sm:h-48 touch-none cursor-crosshair block"
          onPointerMove={(e) => updateFromPointer(e.clientX, e.clientY)}
          onPointerUp={() => setDragging(false)}
          onPointerCancel={() => setDragging(false)}
          onLostPointerCapture={() => setDragging(false)}
          onPointerLeave={() => setDragging(false)}
        >
          {/* Polar range rings */}
          <ellipse cx={CX} cy={CY} rx={RX} ry={RY} fill="none" stroke="var(--line)" stroke-dasharray="3 4" />
          <ellipse cx={CX} cy={CY} rx={RX * 0.55} ry={RY * 0.55} fill="none" stroke="var(--line)" stroke-dasharray="2 5" />
          <line x1={CX - RX - 18} y1={CY} x2={CX + RX + 18} y2={CY} stroke="var(--line)" />
          <line x1={CX} y1={14} x2={CX} y2={H - 14} stroke="var(--line)" />

          <text x={CX} y={13} text-anchor="middle" fill="var(--ink-dim)" font-size="9" font-family="JetBrains Mono, monospace">
            FRONT (0°)
          </text>
          <text x="10" y={CY - 4} fill="var(--ink-dim)" font-size="9" font-family="JetBrains Mono, monospace">
            L {leftGainPct()}%
          </text>
          <text x={W - 10} y={CY - 4} text-anchor="end" fill="var(--ink-dim)" font-size="9" font-family="JetBrains Mono, monospace">
            R {rightGainPct()}%
          </text>

          {/* Acoustic vector beam from listener to draggable Android node */}
          <line
            x1={CX}
            y1={CY}
            x2={nodeX()}
            y2={nodeY()}
            stroke="var(--usb)"
            stroke-width="1.8"
            stroke-dasharray="4 3"
          />

          {/* Center Listener Head */}
          <circle cx={CX} cy={CY} r="12" fill="var(--bg)" stroke="var(--line-strong)" stroke-width="1.8" />
          <polygon points={`${CX},${CY - 16} ${CX - 4},${CY - 10} ${CX + 4},${CY - 10}`} fill="var(--phosphor)" />
          <text x={CX} y={CY + 3.5} text-anchor="middle" fill="var(--ink)" font-size="8" font-weight="700" font-family="JetBrains Mono, monospace">
            YOU
          </text>

          {/* Draggable Android Speaker Node */}
          <g
            role="slider"
            tabindex={0}
            aria-label="Phone speaker 2D room position"
            aria-valuemin={-100}
            aria-valuemax={100}
            aria-valuenow={Math.round(props.stageX() * 100)}
            aria-valuetext={`${angleDeg()} degrees, ${distMeters()} meters`}
            class="cursor-grab active:cursor-grabbing focus:outline-none"
            onPointerDown={(e) => {
              try {
                e.currentTarget.setPointerCapture(e.pointerId);
              } catch {
                // Ignore synthetic or non-capturable pointers.
              }
              setDragging(true);
            }}
            onPointerCancel={() => setDragging(false)}
            onLostPointerCapture={() => setDragging(false)}
            onKeyDown={(e) => {
              const step = e.shiftKey ? 0.15 : 0.05;
              let nx = props.stageX();
              let ny = props.stageY();
              if (e.key === "ArrowLeft") {
                nx = Math.max(-1, nx - step);
              } else if (e.key === "ArrowRight") {
                nx = Math.min(1, nx + step);
              } else if (e.key === "ArrowUp") {
                ny = Math.max(-1, ny - step);
              } else if (e.key === "ArrowDown") {
                ny = Math.min(1, ny + step);
              } else if (e.key === "Home") {
                nx = 0;
                ny = -0.55;
              } else {
                return;
              }
              e.preventDefault();
              props.onChange(Number(nx.toFixed(2)), Number(ny.toFixed(2)));
            }}
          >
            <circle cx={nodeX()} cy={nodeY()} r="20" fill="transparent" />
            <circle
              cx={nodeX()}
              cy={nodeY()}
              r="11"
              fill="var(--bg)"
              stroke={dragging() ? "var(--signal)" : "var(--usb)"}
              stroke-width="2.4"
            />
            <circle cx={nodeX()} cy={nodeY()} r="3.5" fill="var(--signal)" />
            <text
              x={nodeX()}
              y={nodeY() - 16}
              text-anchor="middle"
              fill="var(--ink)"
              font-size="10"
              font-weight="700"
              font-family="JetBrains Mono, monospace"
            >
              RX · {angleDeg()}° · {distMeters()}m
            </text>
          </g>
        </svg>
      </div>
    </div>
  );
}
