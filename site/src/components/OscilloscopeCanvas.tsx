import { createEffect, onCleanup } from "solid-js";

export interface OscilloscopeProps {
  accent: () => string;
  bass: () => number;
  mid: () => number;
  air: () => number;
  theme: () => "dark" | "light";
}

export function OscilloscopeCanvas(props: OscilloscopeProps) {
  let canvasRef!: HTMLCanvasElement;

  createEffect(() => undefined, () => {
    const canvas = canvasRef;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;

    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    let phase = 0;
    let raf = 0;

    function draw() {
      if (!ctx) return;
      const w = canvas.width;
      const h = canvas.height;
      const isLight = props.theme() === "light";
      const accent = props.accent();
      const b = 1 + props.bass() / 14;
      const m = 1 + props.mid() / 16;
      const a = 1 + props.air() / 16;

      ctx.clearRect(0, 0, w, h);

      // Subtle scope graticule
      ctx.strokeStyle = isLight ? "rgba(15,23,42,0.08)" : "rgba(148,163,184,0.1)";
      ctx.lineWidth = 1;
      for (let x = 0; x <= w; x += 40) {
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
      }
      ctx.beginPath();
      ctx.moveTo(0, h / 2);
      ctx.lineTo(w, h / 2);
      ctx.stroke();

      // Harmonic waveform
      ctx.beginPath();
      ctx.strokeStyle = accent;
      ctx.lineWidth = 2.2;
      for (let x = 0; x <= w; x += 2) {
        const u = x / w;
        const env = Math.sin(u * Math.PI);
        const y =
          h / 2 +
          (Math.sin(u * Math.PI * 4 - phase) * 16 * b +
            Math.sin(u * Math.PI * 9 + phase * 1.4) * 9 * m +
            Math.cos(u * Math.PI * 19 - phase * 2.1) * 4 * a) *
            env;
        if (x === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();

      if (!reducedMotion) {
        phase += 0.065;
        raf = requestAnimationFrame(draw);
      }
    }

    draw();
    onCleanup(() => cancelAnimationFrame(raf));
  });

  return (
    <canvas
      ref={canvasRef}
      width={440}
      height={96}
      class="w-full h-24 rounded-xl border border-[var(--border)] bg-black/25"
    />
  );
}
