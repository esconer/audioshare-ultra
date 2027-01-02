import { createSignal, onCleanup } from "solid-js";
import { dspEngine } from "../audio/dspEngine";

export function LatencyTapPad() {
  const [mode, setMode] = createSignal<"compare" | "ultra" | "bt">("compare");
  const [tapCount, setTapCount] = createSignal(0);
  const [ultraLit, setUltraLit] = createSignal(false);
  const [btLit, setBtLit] = createSignal(false);
  const [soundEnabled, setSoundEnabled] = createSignal(true);

  const timers = new Set<number>();
  const schedule = (fn: () => void, ms: number) => {
    const id = window.setTimeout(() => {
      timers.delete(id);
      fn();
    }, ms);
    timers.add(id);
  };
  onCleanup(() => {
    timers.forEach((id) => window.clearTimeout(id));
    timers.clear();
  });

  const fireTrigger = () => {
    setTapCount((c) => c + 1);
    const m = mode();

    if (m === "compare" || m === "ultra") {
      if (soundEnabled()) dspEngine.triggerLatencyClick(17.5, true);
      schedule(() => {
        setUltraLit(true);
        schedule(() => setUltraLit(false), 120);
      }, 18);
    }

    if (m === "compare" || m === "bt") {
      if (soundEnabled()) dspEngine.triggerLatencyClick(180, false);
      schedule(() => {
        setBtLit(true);
        schedule(() => setBtLit(false), 140);
      }, 180);
    }
  };

  return (
    <div class="border-t border-[var(--line)] bg-[var(--surface-solid)] p-5 sm:px-8">
      <div class="flex flex-col lg:flex-row lg:items-center justify-between gap-4">
        <div class="min-w-0">
          <div class="flex flex-wrap items-center gap-2 font-mono text-[10px] tracking-[0.14em]">
            <span class="text-[var(--signal)] font-bold">INTERACTIVE LATENCY FEEL TEST</span>
            <span class="text-[var(--ink-dim)]">// Δ +162.5 ms DRIFT (~10 FRAMES @ 60 FPS)</span>
          </div>
          <p class="mt-1 text-xs text-[var(--ink-muted)]">
            Tap the trigger pad to hear <strong class="text-[var(--ink)]">17.5 ms best-case USB</strong> (typical <strong class="text-[var(--ink)]">17.5–30 ms</strong> depending on phone &amp; HAL) vs <strong class="text-[var(--ink)]">180 ms Bluetooth</strong>.
          </p>
        </div>

        <div class="flex flex-wrap items-center gap-2 font-mono text-[10px]">
          {(
            [
              ["compare", "BOTH"],
              ["ultra", "17.5ms USB"],
              ["bt", "180ms BT"],
            ] as const
          ).map(([id, label]) => (
            <button
              type="button"
              onClick={() => setMode(id)}
              class={`px-2.5 py-1.5 border cursor-pointer transition ${
                mode() === id
                  ? "border-[var(--usb)] text-[var(--usb)] bg-[var(--usb)]/12 font-bold"
                  : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--line-strong)]"
              }`}
            >
              {label}
            </button>
          ))}
          <button
            type="button"
            onClick={() => setSoundEnabled((s) => !s)}
            class="px-2.5 py-1.5 border border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--ink)] cursor-pointer"
          >
            {soundEnabled() ? "CLICK: ON" : "CLICK: MUTE"}
          </button>
        </div>
      </div>

      <div class="mt-4 grid grid-cols-1 md:grid-cols-12 gap-3 items-stretch">
        <button
          id="latency-tap-btn"
          type="button"
          onClick={fireTrigger}
          class="md:col-span-4 py-3.5 px-4 bg-[var(--signal)] text-white font-mono text-xs font-bold tracking-[0.12em] cursor-pointer hover:opacity-90 active:scale-[0.99] transition flex items-center justify-between"
        >
          <span>⚡ TAP TO FEEL LATENCY</span>
          <span class="opacity-80 text-[10px]">TAPS: {tapCount()}</span>
        </button>

        {/* Channel A: AudioShare Ultra USB (17.5–30 ms typical) */}
        <div
          id="latency-lamp-ultra"
          class={`md:col-span-4 px-4 py-3 border font-mono transition-colors duration-75 flex items-center justify-between ${
            ultraLit()
              ? "border-[var(--usb)] bg-[var(--usb)]/25 text-[var(--ink)]"
              : "border-[var(--line)] bg-[var(--bg)] text-[var(--ink-muted)]"
          }`}
        >
          <div>
            <div class="text-[10px] text-[var(--usb)] font-bold">CH-A · AUDIOSHARE ULTRA</div>
            <div class="text-xs font-bold mt-0.5">17.5 ms · TYP. 17.5–30 ms USB</div>
          </div>
          <span
            class={`w-3.5 h-3.5 border transition-all duration-75 ${
              ultraLit()
                ? "bg-[var(--usb)] border-[var(--usb)] scale-110"
                : "bg-transparent border-[var(--line-strong)]"
            }`}
          />
        </div>

        {/* Channel B: Bluetooth 180 ms */}
        <div
          id="latency-lamp-bt"
          class={`md:col-span-4 px-4 py-3 border font-mono transition-colors duration-75 flex items-center justify-between ${
            btLit()
              ? "border-[var(--warn)] bg-[var(--warn)]/25 text-[var(--ink)]"
              : "border-[var(--line)] bg-[var(--bg)] text-[var(--ink-muted)]"
          }`}
        >
          <div>
            <div class="text-[10px] text-[var(--warn)] font-bold">CH-B · BLUETOOTH AAC</div>
            <div class="text-xs font-bold mt-0.5">180.0 ms · DELAYED LAG</div>
          </div>
          <span
            class={`w-3.5 h-3.5 border transition-all duration-75 ${
              btLit()
                ? "bg-[var(--warn)] border-[var(--warn)] scale-110"
                : "bg-transparent border-[var(--line-strong)]"
            }`}
          />
        </div>
      </div>
    </div>
  );
}
