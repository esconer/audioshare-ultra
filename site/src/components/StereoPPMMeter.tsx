import { createEffect, createSignal, For, onCleanup } from "solid-js";
import { dspEngine } from "../audio/dspEngine";
import type { PresetId } from "../data/content";

export interface StereoPPMMeterProps {
  preset: () => PresetId;
  usbPlugged: () => boolean;
  bass: () => number;
  mid: () => number;
  air: () => number;
  audioActive?: () => boolean;
  compact?: boolean;
}

const SEGMENTS = 32;

export function StereoPPMMeter(props: StereoPPMMeterProps) {
  const [leftSegs, setLeftSegs] = createSignal(22);
  const [rightSegs, setRightSegs] = createSignal(21);
  const [peakL, setPeakL] = createSignal(26);
  const [peakR, setPeakR] = createSignal(25);
  const [dbfs, setDbfs] = createSignal("-11.4");

  createEffect(
    () => undefined,
    () => {
      const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      let t = 0;
      let pL = 25;
      let pR = 24;

      const tick = () => {
        const live = dspEngine.getLiveLevels();
        let l: number;
        let r: number;
        let dbVal: string;

        if (live) {
          l = Math.max(2, Math.min(SEGMENTS, Math.round(live.leftNorm * SEGMENTS)));
          r = Math.max(2, Math.min(SEGMENTS, Math.round(live.rightNorm * SEGMENTS)));
          dbVal = live.dbfs.toFixed(1);
        } else {
          t += 0.19;
          const eqLift = (props.bass() * 0.4 + props.mid() * 0.35 + props.air() * 0.25) * 0.38;
          const base =
            props.preset() === "audiophile" ? 23 : props.preset() === "gaming" ? 21 : 19;
          const modL = reducedMotion ? 0 : Math.sin(t * 2.3) * 3.8 + Math.cos(t * 5.1) * 1.9;
          const modR = reducedMotion ? 0 : Math.sin(t * 2.1 + 0.65) * 3.6 + Math.cos(t * 4.7) * 2.1;

          l = Math.max(6, Math.min(SEGMENTS, Math.round(base + eqLift + modL)));
          r = Math.max(6, Math.min(SEGMENTS, Math.round(base + eqLift + modR)));
          const avgNorm = (l + r) / (2 * SEGMENTS);
          dbVal = (-48 + avgNorm * 46.8).toFixed(1);
        }

        pL = l >= pL ? l : Math.max(l, pL - 0.45);
        pR = r >= pR ? r : Math.max(r, pR - 0.45);

        setLeftSegs(l);
        setRightSegs(r);
        setPeakL(Math.round(pL));
        setPeakR(Math.round(pR));
        setDbfs(dbVal);
      };

      tick();
      const id = window.setInterval(tick, reducedMotion ? 900 : 60);
      onCleanup(() => window.clearInterval(id));
    }
  );

  const segColor = (idx: number, lit: boolean, isPeak: boolean) => {
    if (!lit && !isPeak) return "var(--meter-off)";
    if (idx >= 28) return "var(--signal)";
    if (idx >= 22) return "var(--warn)";
    return "var(--phosphor)";
  };

  const indices = Array.from({ length: SEGMENTS }, (_, i) => i);

  return (
    <div
      class={
        props.compact
          ? "space-y-1.5"
          : "border border-[var(--line)] bg-[var(--surface-solid)] p-3.5 sm:p-4 space-y-2"
      }
    >
      <div class="flex items-center justify-between font-mono text-[10px] tracking-[0.12em]">
        <span class="text-[var(--ink-dim)]">
          {props.audioActive?.()
            ? "LIVE WEB AUDIO DSP · PPM/VU"
            : props.compact
              ? "32-SEG PPM/VU"
              : "CALIBRATED 32-SEGMENT STEREO PPM/VU"}
        </span>
        <span class="text-[var(--phosphor)] font-bold">
          {dbfs()} dBFS {props.usbPlugged() ? "· 24-BIT" : "· OPUS"}
        </span>
      </div>

      {/* Left Channel */}
      <div class="flex items-center gap-2">
        <span class="font-mono text-[9px] text-[var(--ink-dim)] w-3 shrink-0">L</span>
        <div class="flex-1 grid grid-cols-32 gap-[2px]">
          <For each={indices}>
            {(i) => (
              <span
                class={props.compact ? "h-2 block" : "h-2.5 block"}
                style={{
                  "background-color": segColor(i, i < leftSegs(), i === peakL() - 1),
                }}
              />
            )}
          </For>
        </div>
      </div>

      {/* Right Channel */}
      <div class="flex items-center gap-2">
        <span class="font-mono text-[9px] text-[var(--ink-dim)] w-3 shrink-0">R</span>
        <div class="flex-1 grid grid-cols-32 gap-[2px]">
          <For each={indices}>
            {(i) => (
              <span
                class={props.compact ? "h-2 block" : "h-2.5 block"}
                style={{
                  "background-color": segColor(i, i < rightSegs(), i === peakR() - 1),
                }}
              />
            )}
          </For>
        </div>
      </div>

      {!props.compact && (
        <div class="flex justify-between pl-5 font-mono text-[9px] text-[var(--ink-dim)]">
          <span>-48</span>
          <span>-30</span>
          <span>-18</span>
          <span>-12</span>
          <span class="text-[var(--warn)]">-6</span>
          <span class="text-[var(--signal)]">0 dBFS</span>
        </div>
      )}
    </div>
  );
}
