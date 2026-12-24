import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { AcousticField3D } from "./components/AcousticField3D";
import { DirectDragEQ } from "./components/DirectDragEQ";
import {
  ANDROID_SHOTS,
  DESKTOP_SHOTS,
  DIRECTIONS,
  PATCHBAY_MODULES,
  PLATFORM_DOWNLOADS,
  PRESETS,
  type DirectionId,
  type DownloadArtifact,
  type OSId,
  type PresetId,
  type ScreenshotItem,
} from "./data/content";

const REPO_URL = "https://github.com/esconer/audioshare-ultra";
const RELEASES_PAGE = `${REPO_URL}/releases/latest`;
const RELEASES_API = "https://api.github.com/repos/esconer/audioshare-ultra/releases/latest";
const APP_ICON_SRC = "./assets/icons/app-icon-studio-bridge.svg";

interface ReleaseAsset {
  name: string;
  browser_download_url: string;
  size: number;
}

interface ReleasePayload {
  tag_name?: string;
  html_url?: string;
  assets?: ReleaseAsset[];
}

function detectUserOS(): OSId {
  if (typeof navigator === "undefined") return "windows";
  const ua = (navigator.userAgent || "").toLowerCase();
  if (ua.includes("android")) return "android";
  if (ua.includes("linux") && !ua.includes("android")) return "linux";
  return "windows";
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const mb = bytes / (1024 * 1024);
  return `${mb.toFixed(1)} MB`;
}

function RackScrew(props: { class?: string }) {
  return (
    <svg
      viewBox="0 0 16 16"
      aria-hidden="true"
      class={`w-3.5 h-3.5 shrink-0 text-[var(--color-aluminum-500)] ${props.class ?? ""}`}
    >
      <circle cx="8" cy="8" r="6.5" fill="#D5D8D1" stroke="#9EA49B" stroke-width="1.2" />
      <line x1="4.2" y1="8" x2="11.8" y2="8" stroke="#687079" stroke-width="1.4" stroke-linecap="round" />
      <line x1="8" y1="4.2" x2="8" y2="11.8" stroke="#687079" stroke-width="1.4" stroke-linecap="round" />
    </svg>
  );
}

function DownloadGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <path
        d="M10 3.5v9m0 0l-3.5-3.5M10 12.5l3.5-3.5M4 15.5h12"
        stroke="currentColor"
        stroke-width="1.8"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

function CopyGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-3.5 h-3.5 shrink-0">
      <rect x="7" y="7" width="9" height="9" rx="1.5" stroke="currentColor" stroke-width="1.6" />
      <path
        d="M13 7V5.5A1.5 1.5 0 0 0 11.5 4h-6A1.5 1.5 0 0 0 4 5.5v6A1.5 1.5 0 0 0 5.5 13H7"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
      />
    </svg>
  );
}

function CheckGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-3.5 h-3.5 shrink-0">
      <path
        d="M4.5 10.5l3.5 3.5 7.5-8"
        stroke="currentColor"
        stroke-width="1.9"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

function ExpandGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <path
        d="M7 3.5H3.5V7m9.5-3.5h3.5V7M7 16.5H3.5V13m9.5 3.5h3.5V13"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

export function App() {
  const detectedOS = detectUserOS();

  const [preset, setPreset] = createSignal<PresetId>("balanced");
  const [direction, setDirection] = createSignal<DirectionId>("pc-to-phone");
  const [usbPlugged, setUsbPlugged] = createSignal<boolean>(true);
  const [yankTick, setYankTick] = createSignal<number>(0);
  const [failoverBanner, setFailoverBanner] = createSignal<string | null>(null);

  const [bass, setBass] = createSignal<number>(2);
  const [mid, setMid] = createSignal<number>(0);
  const [air, setAir] = createSignal<number>(3);

  const [activeModuleId, setActiveModuleId] = createSignal<string>(PATCHBAY_MODULES[0].id);
  const [galleryTab, setGalleryTab] = createSignal<"desktop" | "android">("desktop");
  const [selectedShotIdx, setSelectedShotIdx] = createSignal<number>(0);
  const [lightboxShot, setLightboxShot] = createSignal<ScreenshotItem | null>(null);

  const [selectedOS, setSelectedOS] = createSignal<OSId>(detectedOS);
  const [releaseTag, setReleaseTag] = createSignal<string>("Latest Release");
  const [releaseAssets, setReleaseAssets] = createSignal<ReleaseAsset[]>([]);
  const [copiedCmdId, setCopiedCmdId] = createSignal<string | null>(null);

  // Hydrate latest GitHub release metadata (silent fallback offline or on file://)
  createEffect(
    () => undefined,
    () => {
      if (typeof window === "undefined" || window.location.protocol === "file:") return;
      const controller = new AbortController();
      fetch(RELEASES_API, {
        headers: { Accept: "application/vnd.github+json" },
        signal: controller.signal,
      })
        .then((res) => (res.ok ? res.json() : null))
        .then((data: ReleasePayload | null) => {
          if (!data) return;
          if (data.tag_name) setReleaseTag(data.tag_name);
          if (Array.isArray(data.assets)) setReleaseAssets(data.assets);
        })
        .catch(() => {
          // Silent fallback to RELEASES_PAGE
        });

      onCleanup(() => controller.abort());
    }
  );

  // Keyboard navigation for screenshot lightbox (Escape, ArrowLeft, ArrowRight)
  createEffect(
    () => undefined,
    () => {
      const onKeyDown = (e: KeyboardEvent) => {
        const current = lightboxShot();
        if (!current) return;
        if (e.key === "Escape") {
          setLightboxShot(null);
          return;
        }
        const all = [...DESKTOP_SHOTS, ...ANDROID_SHOTS];
        const idx = all.findIndex((s) => s.id === current.id);
        if (idx < 0) return;
        if (e.key === "ArrowRight") {
          setLightboxShot(all[(idx + 1) % all.length]);
        } else if (e.key === "ArrowLeft") {
          setLightboxShot(all[(idx - 1 + all.length) % all.length]);
        }
      };
      window.addEventListener("keydown", onKeyDown);
      onCleanup(() => window.removeEventListener("keydown", onKeyDown));
    }
  );

  const activePreset = createMemo(() => PRESETS[preset()]);
  const activeDirection = createMemo(
    () => DIRECTIONS.find((d) => d.id === direction()) ?? DIRECTIONS[0]
  );
  const activeModule = createMemo(
    () => PATCHBAY_MODULES.find((m) => m.id === activeModuleId()) ?? PATCHBAY_MODULES[0]
  );
  const activeShots = createMemo(() =>
    galleryTab() === "desktop" ? DESKTOP_SHOTS : ANDROID_SHOTS
  );
  const currentShot = createMemo(() => {
    const list = activeShots();
    return list[selectedShotIdx()] ?? list[0];
  });
  const activePlatform = createMemo(() => PLATFORM_DOWNLOADS[selectedOS()]);

  const liveLatencyDisplay = createMemo(() => {
    if (usbPlugged()) {
      return preset() === "gaming" ? "13.4 ms" : preset() === "audiophile" ? "16.2 ms" : "14.8 ms";
    }
    return preset() === "gaming" ? "18.6 ms" : preset() === "audiophile" ? "26.4 ms" : "23.1 ms";
  });

  const liveCodecDisplay = createMemo(() => {
    if (preset() === "audiophile") return "24-BIT LPC";
    if (preset() === "gaming") return "OPUS RLD 2.5ms";
    return usbPlugged() ? "16-BIT LPC" : "SMART AUTO";
  });

  const toggleUsbCord = () => {
    const next = !usbPlugged();
    setUsbPlugged(next);
    setYankTick((t) => t + 1);
    setFailoverBanner(
      next
        ? "USB ADB / Tethering restored — locked to < 17 ms wired path"
        : "USB unplugged — Warm-Standby handed off to 5 GHz Wi-Fi with 0 drops"
    );
  };

  const cycleDirection = () => {
    const order: DirectionId[] = ["pc-to-phone", "phone-to-pc", "dual-tier"];
    const idx = order.indexOf(direction());
    setDirection(order[(idx + 1) % order.length]);
  };

  const handleEqChange = (band: "bass" | "mid" | "air", val: number) => {
    if (band === "bass") setBass(val);
    else if (band === "mid") setMid(val);
    else setAir(val);
  };

  const resolveArtifact = (artifact: DownloadArtifact) => {
    const match = releaseAssets().find((a) => artifact.matcher(a.name));
    return {
      url: match?.browser_download_url ?? RELEASES_PAGE,
      fileName: match?.name ?? artifact.defaultFile,
      sizeLabel: match ? formatBytes(match.size) : "",
    };
  };

  const primaryDetectedArtifact = createMemo(() => {
    const group = PLATFORM_DOWNLOADS[detectedOS];
    const primary = group.artifacts.find((a) => a.primary) ?? group.artifacts[0];
    return { group, artifact: primary, resolved: resolveArtifact(primary) };
  });

  const copyCommand = async (id: string, cmd: string) => {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(cmd);
      } else {
        const ta = document.createElement("textarea");
        ta.value = cmd;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        document.execCommand("copy");
        document.body.removeChild(ta);
      }
      setCopiedCmdId(id);
      window.setTimeout(() => {
        if (copiedCmdId() === id) setCopiedCmdId(null);
      }, 1800);
    } catch {
      setCopiedCmdId(id);
    }
  };

  const switchGalleryTab = (tab: "desktop" | "android") => {
    setGalleryTab(tab);
    setSelectedShotIdx(0);
  };

  return (
    <div class="min-h-[100svh] flex flex-col">
      {/* Top Anodized Rack Header */}
      <header class="sticky top-0 z-30 border-b border-[var(--color-border-strong)] bg-[var(--color-surface)] safe-top">
        <div class="max-w-6xl mx-auto px-4 sm:px-6 py-3 flex items-center justify-between gap-3">
          <a href="#top" class="flex items-center gap-2.5 min-w-0">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra studio bridge icon"
              class="w-8 h-8 rounded-md shrink-0 border border-[var(--color-border-strong)] bg-[var(--color-oled-950)] p-1"
            />
            <div class="min-w-0">
              <div class="font-display font-bold text-base leading-tight text-[var(--color-ink)] truncate">
                AudioShare Ultra
              </div>
              <div class="font-mono text-[11px] text-[var(--color-ink-muted)] truncate">
                REV 4 · PURE RUST
              </div>
            </div>
          </a>

          <nav aria-label="Primary navigation" class="hidden md:flex items-center gap-6 text-sm font-medium text-[var(--color-ink-muted)]">
            <a href="#patchbay" class="hover:text-[var(--color-ink)] transition-colors duration-150">
              Patchbay
            </a>
            <a href="#eq-bench" class="hover:text-[var(--color-ink)] transition-colors duration-150">
              EQ &amp; Modules
            </a>
            <a href="#consoles" class="hover:text-[var(--color-ink)] transition-colors duration-150">
              Console Views
            </a>
            <a href="#download" class="hover:text-[var(--color-ink)] transition-colors duration-150">
              Downloads
            </a>
          </nav>

          <div class="flex items-center gap-2 shrink-0">
            <a
              href={REPO_URL}
              target="_blank"
              rel="noreferrer"
              class="hidden sm:inline-flex items-center px-3 py-1.5 rounded-md text-xs font-mono font-medium hw-keycap-neutral"
            >
              GitHub
            </a>
            <a
              href="#download"
              class="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-md text-xs font-semibold hw-keycap-primary"
            >
              <DownloadGlyph />
              <span>Download</span>
            </a>
          </div>
        </div>
      </header>

      <main id="top" class="flex-1 max-w-6xl w-full mx-auto px-4 sm:px-6 py-4 sm:py-5 space-y-8 sm:space-y-10">
        {/* RACK UNIT 1: HERO EURORACK PATCHBAY FACEPLATE */}
        <section
          id="patchbay"
          aria-labelledby="hero-title"
          class="rack-faceplate rounded-xl p-4 sm:p-5 lg:p-6 relative scroll-mt-20"
        >
          {/* Corner hardware mounting screws */}
          <div class="flex items-center justify-between mb-4">
            <div class="flex items-center gap-2.5 min-w-0">
              <RackScrew />
              <span class="font-mono text-[11px] font-semibold text-[var(--color-ink-muted)] truncate">
                AS-ULTRA // MODEL 4000 ACOUSTIC BRIDGE
              </span>
            </div>
            <div class="flex items-center gap-2.5 shrink-0">
              <span class="font-mono text-[11px] px-2 py-0.5 rounded bg-[var(--color-surface-recessed)] border border-[var(--color-border-strong)] text-[var(--color-ink)] tabular-nums">
                {releaseTag()}
              </span>
              <RackScrew />
            </div>
          </div>

          <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 lg:gap-7 items-stretch">
            {/* Left Silkscreened Identity & Direct OS Trigger */}
            <div class="lg:col-span-5 flex flex-col justify-between gap-5 min-w-0">
              <div class="space-y-4">
                <h1
                  id="hero-title"
                  class="text-3xl sm:text-4xl lg:text-[2.45rem] font-bold leading-[1.06] text-[var(--color-ink)]"
                >
                  Turn your phone into a sub-17 ms wired monitor &amp; RNNoise mic.
                </h1>
                <p class="text-[15px] leading-relaxed text-[var(--color-ink-muted)]">
                  Stream desktop audio to Android over{" "}
                  <strong class="font-semibold text-[var(--color-ink)]">
                    USB ADB or zero-ADB USB Tethering
                  </strong>{" "}
                  with Warm-Standby Wi-Fi failover, 16/24-bit lossless LPC + Opus RLD, and zero
                  kernel drivers.
                </p>
              </div>

              {/* Primary Hardware Keycap Actions */}
              <div class="flex flex-wrap items-center gap-3">
                <a
                  href={primaryDetectedArtifact().resolved.url}
                  target="_blank"
                  rel="noreferrer"
                  class="inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-lg text-sm font-semibold hw-keycap-primary"
                >
                  <DownloadGlyph />
                  <span>{primaryDetectedArtifact().artifact.cta}</span>
                </a>
                <a
                  href="#download"
                  class="inline-flex items-center justify-center px-4 py-2.5 rounded-lg text-sm font-semibold hw-keycap-neutral"
                >
                  Windows · Linux · Android
                </a>
              </div>

              {/* 4 Engraved Spec Plates */}
              <div class="grid grid-cols-2 gap-2.5">
                <div class="rack-well rounded-lg px-3 py-2.5">
                  <div class="font-mono text-base font-bold text-[var(--color-ink)] tabular-nums">
                    &lt; 17 ms
                  </div>
                  <div class="text-xs text-[var(--color-ink-muted)]">USB ADB &amp; Tethering</div>
                </div>
                <div class="rack-well rounded-lg px-3 py-2.5">
                  <div class="font-mono text-base font-bold text-[var(--color-ink)] tabular-nums">
                    0 Heap
                  </div>
                  <div class="text-xs text-[var(--color-ink-muted)]">Real-Time Rust Path</div>
                </div>
                <div class="rack-well rounded-lg px-3 py-2.5">
                  <div class="font-mono text-base font-bold text-[var(--color-ink)] tabular-nums">
                    11 Proofs
                  </div>
                  <div class="text-xs text-[var(--color-ink-muted)]">Kani + 1,100+ Tests</div>
                </div>
                <div class="rack-well rounded-lg px-3 py-2.5">
                  <div class="font-mono text-base font-bold text-[var(--color-ink)]">GPL-3.0</div>
                  <div class="text-xs text-[var(--color-ink-muted)]">Zero Cloud · Local LAN</div>
                </div>
              </div>
            </div>

            {/* Right Recessed Matte-Black OLED Instrument Bay (Three.js Live Engine) */}
            <div class="lg:col-span-7 flex flex-col gap-3 min-w-0">
              <div class="oled-screen rounded-xl overflow-hidden flex flex-col min-h-[270px] sm:min-h-[305px]">
                {/* OLED Top Telemetry Strip */}
                <div class="px-3.5 py-2.5 border-b border-[var(--color-oled-800)] flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
                  <div class="flex items-center gap-2 min-w-0">
                    <span
                      class="w-2 h-2 rounded-full shrink-0"
                      style={{
                        "background-color": usbPlugged()
                          ? "var(--color-cobalt-oled)"
                          : "var(--color-phosphor-oled)",
                      }}
                      aria-hidden="true"
                    />
                    <span class="font-semibold text-[var(--color-oled-text)] truncate">
                      {usbPlugged()
                        ? "USB ADB + TETHERING LOCKED"
                        : "WI-FI 5 GHZ WARM-STANDBY"}
                    </span>
                  </div>
                  <div class="flex items-center gap-3 tabular-nums">
                    <span class="text-[var(--color-oled-muted)]">{liveCodecDisplay()}</span>
                    <span class="font-bold text-[var(--color-phosphor-oled)]">
                      {liveLatencyDisplay()}
                    </span>
                  </div>
                </div>

                {/* Live Three.js WebGL Viewport */}
                <div class="relative flex-1 min-h-[196px] sm:min-h-[224px]">
                  <AcousticField3D
                    preset={preset}
                    direction={direction}
                    usbPlugged={usbPlugged}
                    bass={bass}
                    mid={mid}
                    air={air}
                    yankTick={yankTick}
                  />
                  {/* Corner OLED axis labels (flex row prevents mobile overlap) */}
                  <div class="pointer-events-none absolute top-2 left-3 right-3 flex items-center justify-between gap-2 font-mono text-[10px] text-[var(--color-oled-muted)]">
                    <span class="truncate">PC · WASAPI / PIPEWIRE</span>
                    <span class="truncate text-right">ANDROID · AAUDIO</span>
                  </div>
                  <div class="pointer-events-none absolute bottom-2.5 left-3 right-3 flex flex-wrap items-center justify-between gap-2 font-mono text-[10px] text-[var(--color-oled-muted)]">
                    <span>FLOW: {activeDirection().label}</span>
                    <span>PRESET: {activePreset().label.toUpperCase()} ({activePreset().tag})</span>
                  </div>
                </div>

                {/* Live Cord-Pull Failover Event Strip */}
                <Show when={failoverBanner()}>
                  {(msg) => (
                    <div
                      role="status"
                      aria-live="polite"
                      class="px-3.5 py-2 border-t border-[var(--color-oled-800)] bg-[var(--color-oled-900)] font-mono text-[11px] flex items-center justify-between gap-2"
                    >
                      <span class="text-[var(--color-signal-orange-oled)] font-medium">
                        {msg()}
                      </span>
                      <button
                        type="button"
                        onClick={() => setFailoverBanner(null)}
                        class="text-[var(--color-oled-muted)] hover:text-[var(--color-oled-text)] cursor-pointer shrink-0"
                        aria-label="Dismiss failover notification"
                      >
                        Dismiss
                      </button>
                    </div>
                  )}
                </Show>
              </div>
            </div>
          </div>

          {/* Bottom Hardware Patchbay Strip: Stream Feel Switches + Physical Patch Jacks */}
          <div class="mt-4 pt-4 border-t border-[var(--color-border-strong)] grid grid-cols-1 lg:grid-cols-12 gap-3.5 items-center">
            {/* 3-Position Stream Feel Bank */}
            <div class="lg:col-span-6 space-y-2 min-w-0">
              <div class="flex items-center justify-between gap-2 text-xs">
                <span class="font-display font-semibold text-[var(--color-ink)]">
                  Stream Feel Preset
                </span>
                <span class="font-mono text-[11px] text-[var(--color-ink-muted)] truncate">
                  {activePreset().codec}
                </span>
              </div>
              <div class="grid grid-cols-3 gap-2" role="group" aria-label="Stream Feel presets">
                <For each={(["balanced", "gaming", "audiophile"] as PresetId[])}>
                  {(id) => {
                    const spec = PRESETS[id];
                    const isActive = () => preset() === id;
                    return (
                      <button
                        type="button"
                        aria-pressed={isActive() ? "true" : "false"}
                        onClick={() => setPreset(id)}
                        class={`px-3 py-2.5 rounded-lg text-left cursor-pointer border ${
                          isActive()
                            ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)] border-[var(--color-ink)]"
                            : "hw-keycap-neutral"
                        }`}
                      >
                        <div class="flex items-center justify-between gap-1.5">
                          <span class="font-display font-semibold text-xs sm:text-sm truncate">
                            {spec.label}
                          </span>
                          <span
                            class="w-2 h-2 rounded-full shrink-0"
                            style={{
                              "background-color": isActive()
                                ? id === "audiophile"
                                  ? "var(--color-amber-oled)"
                                  : id === "gaming"
                                    ? "var(--color-cobalt-oled)"
                                    : "var(--color-phosphor-oled)"
                                : "var(--color-aluminum-400)",
                            }}
                            aria-hidden="true"
                          />
                        </div>
                        <div
                          class={`font-mono text-[10px] mt-0.5 truncate ${
                            isActive()
                              ? "text-[var(--color-oled-muted)]"
                              : "text-[var(--color-ink-muted)]"
                          }`}
                        >
                          {spec.tag}
                        </div>
                      </button>
                    );
                  }}
                </For>
              </div>
            </div>

            {/* Physical Clickable Patch Jacks (USB Unplug + Signal Direction) */}
            <div class="lg:col-span-6 grid grid-cols-1 sm:grid-cols-2 gap-3">
              {/* Orange Jack: USB Cord-Pull Failover */}
              <button
                type="button"
                onClick={toggleUsbCord}
                class="rack-well rounded-lg px-3.5 py-2.5 flex items-center gap-3 text-left cursor-pointer hw-module-btn"
              >
                <span
                  class={`patch-jack w-10 h-10 rounded-full shrink-0 flex items-center justify-center border-2 ${
                    usbPlugged()
                      ? "bg-[var(--color-primary)] border-[var(--color-ink)] text-[var(--color-on-primary)]"
                      : "bg-[var(--color-oled-950)] border-[var(--color-primary)] text-[var(--color-signal-orange-oled)]"
                  }`}
                  aria-hidden="true"
                >
                  <span class="w-3.5 h-3.5 rounded-full bg-[var(--color-oled-950)] border-2 border-current" />
                </span>
                <div class="min-w-0">
                  <div class="font-display font-bold text-xs sm:text-sm text-[var(--color-ink)]">
                    {usbPlugged() ? "Unplug USB Cable" : "Replug USB Cable"}
                  </div>
                  <div class="font-mono text-[11px] text-[var(--color-ink-muted)] truncate">
                    {usbPlugged() ? "Test Cord-Pull Failover" : "Wi-Fi Standby Active"}
                  </div>
                </div>
              </button>

              {/* Cobalt Jack: Bidirectional Routing */}
              <button
                type="button"
                onClick={cycleDirection}
                class="rack-well rounded-lg px-3.5 py-2.5 flex items-center gap-3 text-left cursor-pointer hw-module-btn"
              >
                <span
                  class="patch-jack w-10 h-10 rounded-full shrink-0 flex items-center justify-center bg-[var(--color-secondary)] border-2 border-[var(--color-ink)] text-[var(--color-on-secondary)]"
                  aria-hidden="true"
                >
                  <span class="w-3.5 h-3.5 rounded-full bg-[var(--color-oled-950)] border-2 border-current" />
                </span>
                <div class="min-w-0">
                  <div class="font-display font-bold text-xs sm:text-sm text-[var(--color-ink)] truncate">
                    {activeDirection().label}
                  </div>
                  <div class="font-mono text-[11px] text-[var(--color-ink-muted)] truncate">
                    Tap to cycle RX / Mic / Dual
                  </div>
                </div>
              </button>
            </div>
          </div>

          <div class="flex items-center justify-between mt-4 pt-3 border-t border-[var(--color-border)] text-[11px] font-mono text-[var(--color-ink-muted)]">
            <RackScrew />
            <span class="truncate px-2">
              {activeDirection().desc}
            </span>
            <RackScrew />
          </div>
        </section>

        {/* RACK UNIT 2: DIRECT-DRAG EQ & 6-MODULE SIGNAL CHAIN INSPECTOR */}
        <section
          id="eq-bench"
          aria-labelledby="eq-section-title"
          class="rack-faceplate rounded-xl p-4 sm:p-6 lg:p-7 scroll-mt-20"
        >
          <div class="flex flex-wrap items-end justify-between gap-4 mb-6">
            <div class="space-y-1 max-w-2xl">
              <h2
                id="eq-section-title"
                class="text-2xl sm:text-3xl font-bold text-[var(--color-ink)]"
              >
                DSP bench &amp; modular signal chain
              </h2>
              <p class="text-sm sm:text-[15px] text-[var(--color-ink-muted)]">
                Every stage runs lock-free in pure Rust—drag the 3-band EQ nodes to sculpt the 3D
                OLED field above, or inspect any hardware module below.
              </p>
            </div>
            <div class="hidden sm:flex items-center gap-2 font-mono text-[11px] text-[var(--color-ink-muted)]">
              <RackScrew />
              <span>6 VERIFIED SUBSYSTEMS</span>
            </div>
          </div>

          <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 items-start">
            {/* Left: Interactive Direct-Drag 3-Band EQ + Active Module Detail Bay */}
            <div class="lg:col-span-7 space-y-5 min-w-0">
              <DirectDragEQ
                bass={bass}
                mid={mid}
                air={air}
                onChange={handleEqChange}
              />

              {/* Recessed Detail Plate for Selected Patchbay Module */}
              <div class="rack-well rounded-xl p-4 sm:p-5 space-y-4">
                <div class="flex items-start justify-between gap-3">
                  <div class="flex items-center gap-3 min-w-0">
                    <div class="w-10 h-10 rounded-lg bg-[var(--color-oled-950)] border border-[var(--color-oled-border)] flex items-center justify-center shrink-0 p-1.5">
                      <img
                        src={activeModule().icon}
                        alt={`${activeModule().title} icon`}
                        class="w-full h-full object-contain"
                      />
                    </div>
                    <div class="min-w-0">
                      <h3 class="text-lg font-bold text-[var(--color-ink)] leading-snug">
                        {activeModule().title}
                      </h3>
                      <div class="text-xs text-[var(--color-ink-muted)]">
                        {activeModule().subtitle}
                      </div>
                    </div>
                  </div>
                  <span class="font-mono text-[11px] font-semibold px-2.5 py-1 rounded bg-[var(--color-oled-950)] text-[var(--color-phosphor-oled)] shrink-0">
                    {activeModule().badge}
                  </span>
                </div>

                <p class="text-sm leading-relaxed text-[var(--color-ink-muted)]">
                  {activeModule().summary}
                </p>

                {/* 4-Stage Signal Chain */}
                <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                  <For each={activeModule().chain}>
                    {(stage, i) => (
                      <>
                        <span class="px-2.5 py-1 rounded bg-[var(--color-surface)] border border-[var(--color-border-strong)] text-[var(--color-ink)]">
                          {stage}
                        </span>
                        <Show when={i() < activeModule().chain.length - 1}>
                          <span class="text-[var(--color-ink-muted)]" aria-hidden="true">
                            →
                          </span>
                        </Show>
                      </>
                    )}
                  </For>
                </div>

                {/* 3 Verified Metrics */}
                <div class="grid grid-cols-3 gap-2.5 pt-1">
                  <For each={activeModule().metrics}>
                    {(metric) => (
                      <div class="rounded-lg bg-[var(--color-surface)] border border-[var(--color-border)] px-3 py-2 min-w-0">
                        <div class="font-mono text-xs sm:text-sm font-bold text-[var(--color-ink)] truncate tabular-nums">
                          {metric.value}
                        </div>
                        <div class="text-[11px] text-[var(--color-ink-muted)] truncate">
                          {metric.label}
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </div>
            </div>

            {/* Right: 6-Module Patchbay Selector Rack */}
            <div class="lg:col-span-5 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-1 gap-2.5">
              <For each={PATCHBAY_MODULES}>
                {(mod) => {
                  const selected = () => activeModuleId() === mod.id;
                  return (
                    <button
                      type="button"
                      aria-pressed={selected() ? "true" : "false"}
                      onClick={() => setActiveModuleId(mod.id)}
                      class={`w-full text-left rounded-lg p-3.5 border cursor-pointer hw-module-btn flex items-center gap-3 ${
                        selected()
                          ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)] border-[var(--color-ink)]"
                          : "bg-[var(--color-aluminum-50)] text-[var(--color-ink)] border-[var(--color-border-strong)]"
                      }`}
                    >
                      <div class="w-9 h-9 rounded-md bg-[var(--color-oled-950)] border border-[var(--color-oled-border)] flex items-center justify-center shrink-0 p-1.5">
                        <img
                          src={mod.icon}
                          alt={`${mod.title} module glyph`}
                          class="w-full h-full object-contain"
                        />
                      </div>
                      <div class="min-w-0 flex-1">
                        <div class="flex items-center justify-between gap-2">
                          <span class="font-display font-semibold text-sm truncate">
                            {mod.title}
                          </span>
                          <span
                            class="w-2 h-2 rounded-full shrink-0"
                            style={{
                              "background-color": selected()
                                ? "var(--color-signal-orange-oled)"
                                : "var(--color-aluminum-400)",
                            }}
                            aria-hidden="true"
                          />
                        </div>
                        <div
                          class={`text-xs truncate mt-0.5 ${
                            selected()
                              ? "text-[var(--color-oled-muted)]"
                              : "text-[var(--color-ink-muted)]"
                          }`}
                        >
                          {mod.subtitle}
                        </div>
                      </div>
                    </button>
                  );
                }}
              </For>
            </div>
          </div>
        </section>

        {/* RACK UNIT 3: CONSOLE VIEWS (ALL 11 REAL SCREENSHOTS + LIGHTBOX) */}
        <section
          id="consoles"
          aria-labelledby="consoles-title"
          class="rack-faceplate rounded-xl p-4 sm:p-6 lg:p-7 scroll-mt-20"
        >
          <div class="flex flex-wrap items-center justify-between gap-4 mb-5">
            <div class="space-y-1">
              <h2 id="consoles-title" class="text-2xl sm:text-3xl font-bold text-[var(--color-ink)]">
                Real console &amp; Android interfaces
              </h2>
              <p class="text-sm sm:text-[15px] text-[var(--color-ink-muted)]">
                Unretouched captures from Desktop Studio Console v4 and the Jetpack Compose Android
                app. Click any frame to inspect full-screen.
              </p>
            </div>

            <div class="inline-flex p-1 rounded-lg rack-well gap-1" role="tablist" aria-label="Screenshot platform selector">
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "desktop" ? "true" : "false"}
                onClick={() => switchGalleryTab("desktop")}
                class={`px-3.5 py-2 rounded-md text-xs sm:text-sm font-semibold cursor-pointer ${
                  galleryTab() === "desktop"
                    ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)]"
                    : "text-[var(--color-ink-muted)] hover:text-[var(--color-ink)]"
                }`}
              >
                Desktop Console (4)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "android" ? "true" : "false"}
                onClick={() => switchGalleryTab("android")}
                class={`px-3.5 py-2 rounded-md text-xs sm:text-sm font-semibold cursor-pointer ${
                  galleryTab() === "android"
                    ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)]"
                    : "text-[var(--color-ink-muted)] hover:text-[var(--color-ink)]"
                }`}
              >
                Android Companion (7)
              </button>
            </div>
          </div>

          <div class="grid grid-cols-1 lg:grid-cols-12 gap-5 items-start">
            {/* Main Recessed Screenshot Inspection Bay */}
            <div class="lg:col-span-8 oled-screen rounded-xl overflow-hidden">
              <div class="px-4 py-2.5 border-b border-[var(--color-oled-800)] flex items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="font-display font-semibold text-sm text-[var(--color-oled-text)] truncate">
                    {currentShot().title}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setLightboxShot(currentShot())}
                  class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded text-xs font-mono bg-[var(--color-oled-900)] text-[var(--color-oled-text)] border border-[var(--color-oled-800)] cursor-pointer shrink-0 hover:border-[var(--color-oled-muted)]"
                >
                  <ExpandGlyph />
                  <span>Full View</span>
                </button>
              </div>

              <button
                type="button"
                onClick={() => setLightboxShot(currentShot())}
                class="w-full bg-[var(--color-oled-950)] p-3 sm:p-5 flex items-center justify-center cursor-zoom-in"
                aria-label={`Open full-screen view of ${currentShot().title}`}
              >
                <img
                  src={currentShot().src}
                  alt={currentShot().title}
                  class={
                    galleryTab() === "desktop"
                      ? "w-full max-h-[420px] object-contain rounded-md border border-[var(--color-oled-800)]"
                      : "max-h-[440px] w-auto object-contain rounded-xl border border-[var(--color-oled-800)]"
                  }
                />
              </button>

              <div class="px-4 py-3 border-t border-[var(--color-oled-800)] bg-[var(--color-oled-900)] text-xs sm:text-sm text-[var(--color-oled-muted)] leading-relaxed">
                {currentShot().caption}
              </div>
            </div>

            {/* Thumbnail Selector Strip */}
            <div class="lg:col-span-4 grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-1 gap-2">
              <For each={activeShots()}>
                {(shot, index) => {
                  const isSelected = () => selectedShotIdx() === index();
                  return (
                    <button
                      type="button"
                      aria-pressed={isSelected() ? "true" : "false"}
                      onClick={() => setSelectedShotIdx(index())}
                      class={`p-2.5 rounded-lg border text-left cursor-pointer hw-module-btn flex items-center gap-3 ${
                        isSelected()
                          ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)] border-[var(--color-ink)]"
                          : "bg-[var(--color-aluminum-50)] text-[var(--color-ink)] border-[var(--color-border-strong)]"
                      }`}
                    >
                      <img
                        src={shot.src}
                        alt={`${shot.label} thumbnail`}
                        class="w-12 h-10 rounded object-cover shrink-0 border border-[var(--color-oled-800)] bg-[var(--color-oled-950)]"
                      />
                      <div class="min-w-0">
                        <div class="font-display font-semibold text-xs sm:text-sm truncate">
                          {shot.label}
                        </div>
                        <div
                          class={`text-[11px] truncate ${
                            isSelected()
                              ? "text-[var(--color-oled-muted)]"
                              : "text-[var(--color-ink-muted)]"
                          }`}
                        >
                          {shot.short}
                        </div>
                      </div>
                    </button>
                  );
                }}
              </For>
            </div>
          </div>
        </section>

        {/* RACK UNIT 4: INTEGRATED 3-OS BINARY DISPENSER */}
        <section
          id="download"
          aria-labelledby="download-title"
          class="rack-faceplate rounded-xl p-4 sm:p-6 lg:p-7 scroll-mt-20"
        >
          <div class="flex flex-wrap items-end justify-between gap-4 mb-6">
            <div class="space-y-1 max-w-2xl">
              <h2 id="download-title" class="text-2xl sm:text-3xl font-bold text-[var(--color-ink)]">
                Download for Windows, Linux &amp; Android
              </h2>
              <p class="text-sm sm:text-[15px] text-[var(--color-ink-muted)]">
                {activePlatform().subtitle}
              </p>
            </div>

            {/* 3-OS Hardware Selector Keys */}
            <div class="inline-flex p-1 rounded-lg rack-well gap-1" role="tablist" aria-label="Operating system downloads">
              <For each={(["windows", "linux", "android"] as OSId[])}>
                {(os) => {
                  const isActive = () => selectedOS() === os;
                  return (
                    <button
                      type="button"
                      role="tab"
                      aria-selected={isActive() ? "true" : "false"}
                      onClick={() => setSelectedOS(os)}
                      class={`px-4 py-2 rounded-md text-xs sm:text-sm font-semibold cursor-pointer ${
                        isActive()
                          ? "bg-[var(--color-oled-950)] text-[var(--color-oled-text)]"
                          : "text-[var(--color-ink-muted)] hover:text-[var(--color-ink)]"
                      }`}
                    >
                      {PLATFORM_DOWNLOADS[os].label}
                      <Show when={os === detectedOS}>
                        <span class="ml-1.5 font-mono text-[10px] text-[var(--color-phosphor-oled)]">
                          ●
                        </span>
                      </Show>
                    </button>
                  );
                }}
              </For>
            </div>
          </div>

          {/* Artifact Cards */}
          <div
            class={`grid grid-cols-1 gap-4 ${
              activePlatform().artifacts.length === 1
                ? "md:grid-cols-1 max-w-2xl"
                : "md:grid-cols-3"
            }`}
          >
            <For each={activePlatform().artifacts}>
              {(artifact) => {
                const resolved = createMemo(() => resolveArtifact(artifact));
                return (
                  <div class="rack-well rounded-xl p-4 sm:p-5 flex flex-col justify-between gap-4 min-w-0">
                    <div class="space-y-2.5 min-w-0">
                      <div class="flex items-center justify-between gap-2">
                        <span class="font-mono text-[11px] font-semibold px-2 py-0.5 rounded bg-[var(--color-surface)] border border-[var(--color-border-strong)] text-[var(--color-ink)]">
                          {artifact.format}
                        </span>
                        <Show when={resolved().sizeLabel}>
                          <span class="font-mono text-[11px] text-[var(--color-ink-muted)] tabular-nums">
                            {resolved().sizeLabel}
                          </span>
                        </Show>
                      </div>
                      <h3 class="text-lg font-bold text-[var(--color-ink)]">{artifact.title}</h3>
                      <p class="text-sm text-[var(--color-ink-muted)] leading-relaxed">
                        {artifact.desc}
                      </p>
                      <div class="font-mono text-[11px] text-[var(--color-ink-muted)] break-all">
                        {resolved().fileName}
                      </div>
                    </div>

                    <a
                      href={resolved().url}
                      target="_blank"
                      rel="noreferrer"
                      class={`inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-lg text-sm font-semibold ${
                        artifact.primary ? "hw-keycap-primary" : "hw-keycap-secondary"
                      }`}
                    >
                      <DownloadGlyph />
                      <span>{artifact.cta}</span>
                    </a>
                  </div>
                );
              }}
            </For>
          </div>

          {/* Recessed OLED Verification & Install Terminal Bay */}
          <div class="mt-6 oled-screen rounded-xl p-4 sm:p-5 space-y-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="font-display font-semibold text-sm text-[var(--color-oled-text)]">
                Install &amp; Supply-Chain Verification (SHA-256 · GitHub SLSA · Sigstore Cosign)
              </div>
              <a
                href={RELEASES_PAGE}
                target="_blank"
                rel="noreferrer"
                class="font-mono text-xs text-[var(--color-cobalt-oled)] hover:underline"
              >
                All Release Assets &amp; SHA256SUMS →
              </a>
            </div>

            <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
              <For each={activePlatform().commands}>
                {(item) => {
                  const isCopied = () => copiedCmdId() === item.id;
                  return (
                    <div class="rounded-lg bg-[var(--color-oled-900)] border border-[var(--color-oled-800)] p-3 flex flex-col justify-between gap-2 min-w-0">
                      <div class="flex items-center justify-between gap-2">
                        <span class="font-mono text-[11px] text-[var(--color-oled-muted)]">
                          {item.label}
                        </span>
                        <button
                          type="button"
                          onClick={() => copyCommand(item.id, item.cmd)}
                          class="inline-flex items-center gap-1 px-2 py-1 rounded text-[11px] font-mono bg-[var(--color-oled-950)] text-[var(--color-oled-text)] border border-[var(--color-oled-800)] cursor-pointer shrink-0 hover:border-[var(--color-oled-muted)]"
                        >
                          <Show when={isCopied()} fallback={<CopyGlyph />}>
                            <CheckGlyph />
                          </Show>
                          <span>{isCopied() ? "Copied" : "Copy"}</span>
                        </button>
                      </div>
                      <code class="font-mono text-xs text-[var(--color-phosphor-oled)] break-all leading-relaxed">
                        {item.cmd}
                      </code>
                    </div>
                  );
                }}
              </For>
            </div>
          </div>
        </section>
      </main>

      {/* Engraved Hardware Footer */}
      <footer class="border-t border-[var(--color-border-strong)] bg-[var(--color-surface)] mt-8 safe-bottom">
        <div class="max-w-6xl mx-auto px-4 sm:px-6 py-6 flex flex-wrap items-center justify-between gap-4 text-xs text-[var(--color-ink-muted)]">
          <div class="flex items-center gap-2.5">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra mark"
              class="w-6 h-6 rounded bg-[var(--color-oled-950)] p-0.5 shrink-0"
            />
            <span>
              <strong class="font-semibold text-[var(--color-ink)]">AudioShare Ultra</strong> ·
              GPL-3.0 Open Source · Local LAN &amp; USB only · Zero telemetry
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-4 font-mono">
            <a href={REPO_URL} target="_blank" rel="noreferrer" class="hover:text-[var(--color-ink)]">
              Repository
            </a>
            <a href={RELEASES_PAGE} target="_blank" rel="noreferrer" class="hover:text-[var(--color-ink)]">
              Releases
            </a>
            <a href="#top" class="hover:text-[var(--color-ink)]">
              Top ↑
            </a>
          </div>
        </div>
      </footer>

      {/* Fullscreen Screenshot Lightbox */}
      <Show when={lightboxShot()}>
        {(shot) => (
          <div
            role="dialog"
            aria-modal="true"
            aria-label={shot().title}
            class="fixed inset-0 z-50 hw-lightbox-backdrop flex flex-col items-center justify-center p-4 sm:p-6"
            onClick={(e) => {
              if (e.target === e.currentTarget) setLightboxShot(null);
            }}
          >
            <div class="w-full max-w-5xl oled-screen rounded-xl overflow-hidden flex flex-col max-h-[90dvh]">
              <div class="px-4 py-3 border-b border-[var(--color-oled-800)] flex items-center justify-between gap-3">
                <div class="min-w-0">
                  <div class="font-display font-semibold text-sm sm:text-base text-[var(--color-oled-text)] truncate">
                    {shot().title}
                  </div>
                  <div class="font-mono text-[11px] text-[var(--color-oled-muted)] truncate">
                    {shot().badge}
                  </div>
                </div>
                <button
                  type="button"
                  onClick={() => setLightboxShot(null)}
                  class="px-3 py-1.5 rounded-md font-mono text-xs bg-[var(--color-oled-900)] text-[var(--color-oled-text)] border border-[var(--color-oled-800)] cursor-pointer shrink-0 hover:border-[var(--color-oled-muted)]"
                >
                  Close (Esc)
                </button>
              </div>
              <div class="flex-1 overflow-auto p-4 flex items-center justify-center bg-[var(--color-oled-950)]">
                <img
                  src={shot().src}
                  alt={shot().title}
                  class="max-h-[70dvh] w-auto max-w-full object-contain rounded-lg"
                />
              </div>
              <div class="px-4 py-3 border-t border-[var(--color-oled-800)] bg-[var(--color-oled-900)] text-xs sm:text-sm text-[var(--color-oled-muted)]">
                {shot().caption}
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
export default App;
