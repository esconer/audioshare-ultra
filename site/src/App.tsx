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
  assets?: ReleaseAsset[];
}

function detectUserOS(): OSId {
  if (typeof navigator === "undefined") return "windows";
  const ua = (navigator.userAgent || "").toLowerCase();
  if (ua.includes("android")) return "android";
  if (ua.includes("linux") && !ua.includes("android")) return "linux";
  return "windows";
}

function detectInitialTheme(): "dark" | "light" {
  try {
    const saved = window.localStorage.getItem("audioshare-theme");
    if (saved === "light" || saved === "dark") return saved;
  } catch {
    // ignore storage restriction
  }
  return "dark";
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function SunGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <circle cx="10" cy="10" r="3.4" stroke="currentColor" stroke-width="1.6" />
      <path
        d="M10 2.5v2M10 15.5v2M2.5 10h2M15.5 10h2M4.7 4.7l1.4 1.4M13.9 13.9l1.4 1.4M15.3 4.7l-1.4 1.4M6.1 13.9l-1.4 1.4"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
      />
    </svg>
  );
}

function MoonGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <path
        d="M16.2 12.6A6.5 6.5 0 0 1 7.4 3.8a6.5 6.5 0 1 0 8.8 8.8Z"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

function ArrowDownGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <path
        d="M10 4v10m0 0l-3.5-3.5M10 14l3.5-3.5M4.5 16.5h11"
        stroke="currentColor"
        stroke-width="1.75"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

const FEATURE_LEDGER = [
  {
    metric: "< 17 ms",
    unit: "USB ADB + Tethering",
    module: PATCHBAY_MODULES[1],
  },
  {
    metric: "24-bit",
    unit: "0 Heap RT Rust",
    module: PATCHBAY_MODULES[0],
  },
  {
    metric: "< 10 ms",
    unit: "RNNoise Sidetone",
    module: PATCHBAY_MODULES[2],
  },
  {
    metric: "±12 dB",
    unit: "EQ & 2D Room Stage",
    module: PATCHBAY_MODULES[3],
  },
  {
    metric: "Chirp",
    unit: "Acoustic Sonar & Tap",
    module: PATCHBAY_MODULES[4],
  },
  {
    metric: "11 Kani",
    unit: "1,100+ Tests & AEAD",
    module: PATCHBAY_MODULES[5],
  },
];

export function App() {
  const detectedOS = detectUserOS();

  const [theme, setTheme] = createSignal<"dark" | "light">(detectInitialTheme());
  const [preset, setPreset] = createSignal<PresetId>("balanced");
  const [direction, setDirection] = createSignal<DirectionId>("pc-to-phone");
  const [usbPlugged, setUsbPlugged] = createSignal<boolean>(true);
  const [yankTick, setYankTick] = createSignal<number>(0);
  const [failoverNote, setFailoverNote] = createSignal<string | null>(null);

  const [bass, setBass] = createSignal<number>(3);
  const [mid, setMid] = createSignal<number>(0);
  const [air, setAir] = createSignal<number>(4);

  const [galleryTab, setGalleryTab] = createSignal<"desktop" | "android">("desktop");
  const [selectedShotIdx, setSelectedShotIdx] = createSignal<number>(0);
  const [lightboxShot, setLightboxShot] = createSignal<ScreenshotItem | null>(null);

  const [selectedOS, setSelectedOS] = createSignal<OSId>(detectedOS);
  const [releaseTag, setReleaseTag] = createSignal<string>("Latest Release");
  const [releaseAssets, setReleaseAssets] = createSignal<ReleaseAsset[]>([]);
  const [copiedCmdId, setCopiedCmdId] = createSignal<string | null>(null);

  // Sync theme to document root, meta theme-color, and localStorage
  createEffect(
    () => theme(),
    (t) => {
      document.documentElement.setAttribute("data-theme", t);
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta) meta.setAttribute("content", t === "dark" ? "#060709" : "#F4F1EA");
      try {
        window.localStorage.setItem("audioshare-theme", t);
      } catch {
        // ignore storage restriction
      }
    }
  );

  // Hydrate latest GitHub release metadata (silent fallback offline / file://)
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
        .catch(() => {});
      onCleanup(() => controller.abort());
    }
  );

  // Lightbox keyboard navigation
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
        if (e.key === "ArrowRight") setLightboxShot(all[(idx + 1) % all.length]);
        else if (e.key === "ArrowLeft") setLightboxShot(all[(idx - 1 + all.length) % all.length]);
      };
      window.addEventListener("keydown", onKeyDown);
      onCleanup(() => window.removeEventListener("keydown", onKeyDown));
    }
  );

  const activePreset = createMemo(() => PRESETS[preset()]);
  const activeDirection = createMemo(
    () => DIRECTIONS.find((d) => d.id === direction()) ?? DIRECTIONS[0]
  );
  const activeShots = createMemo(() =>
    galleryTab() === "desktop" ? DESKTOP_SHOTS : ANDROID_SHOTS
  );
  const currentShot = createMemo(() => {
    const list = activeShots();
    return list[selectedShotIdx()] ?? list[0];
  });
  const activePlatform = createMemo(() => PLATFORM_DOWNLOADS[selectedOS()]);

  const liveLatency = createMemo(() => {
    if (usbPlugged()) {
      return preset() === "gaming" ? "13.4 ms" : preset() === "audiophile" ? "16.2 ms" : "14.8 ms";
    }
    return preset() === "gaming" ? "18.6 ms" : preset() === "audiophile" ? "26.4 ms" : "23.1 ms";
  });

  const resolveArtifact = (artifact: DownloadArtifact) => {
    const match = releaseAssets().find((a) => artifact.matcher(a.name));
    return {
      url: match?.browser_download_url ?? RELEASES_PAGE,
      fileName: match?.name ?? artifact.defaultFile,
      sizeLabel: match ? formatBytes(match.size) : "",
    };
  };

  const heroDownload = createMemo(() => {
    const group = PLATFORM_DOWNLOADS[selectedOS()];
    const primary = group.artifacts.find((a) => a.primary) ?? group.artifacts[0];
    return { group, artifact: primary, resolved: resolveArtifact(primary) };
  });

  const toggleUsb = () => {
    const next = !usbPlugged();
    setUsbPlugged(next);
    setYankTick((n) => n + 1);
    setFailoverNote(
      next
        ? "USB ADB / Tethering restored — locked to < 17 ms wired path"
        : "USB unplugged — Warm-Standby handed off to 5 GHz Wi-Fi with 0 drops"
    );
  };

  const cycleDirection = () => {
    const order: DirectionId[] = ["pc-to-phone", "phone-to-pc", "dual-tier"];
    setDirection(order[(order.indexOf(direction()) + 1) % order.length]);
  };

  const handleEqChange = (band: "bass" | "mid" | "air", val: number) => {
    if (band === "bass") setBass(val);
    else if (band === "mid") setMid(val);
    else setAir(val);
  };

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

  return (
    <div class="min-h-[100svh] flex flex-col">
      {/* EDGE-TO-EDGE ARCHITECTURAL TOP RAIL (ZERO FLOATING PILL) */}
      <header class="sticky top-0 z-30 bg-[var(--bg-canvas)] border-b border-[var(--line)] safe-top">
        <div class="max-w-7xl mx-auto px-5 sm:px-8 h-14 flex items-center justify-between gap-4">
          <a href="#top" class="flex items-center gap-2.5 min-w-0">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra mark"
              class="w-7 h-7 rounded-sm shrink-0 bg-[#060709] p-0.5"
            />
            <span class="font-medium text-sm tracking-tight text-[var(--text-ink)] truncate">
              AudioShare Ultra
            </span>
          </a>

          <nav aria-label="Primary navigation" class="hidden md:flex items-center gap-8 text-sm text-[var(--text-muted)]">
            <a href="#engine" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Acoustic Engine
            </a>
            <a href="#eq" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Live EQ
            </a>
            <a href="#interfaces" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Interfaces
            </a>
            <a href="#download" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Download
            </a>
          </nav>

          <div class="flex items-center gap-4 shrink-0">
            <button
              type="button"
              onClick={() => setTheme(theme() === "dark" ? "light" : "dark")}
              aria-label={theme() === "dark" ? "Switch to light mode" : "Switch to dark mode"}
              class="inline-flex items-center gap-1.5 text-xs font-mono text-[var(--text-muted)] hover:text-[var(--text-ink)] cursor-pointer py-1.5"
            >
              <Show when={theme() === "dark"} fallback={<MoonGlyph />}>
                <SunGlyph />
              </Show>
              <span class="hidden sm:inline">{theme() === "dark" ? "Light" : "Dark"}</span>
            </button>
            <a
              href="#download"
              class="btn-ink px-4 py-1.5 text-xs font-medium tracking-tight"
            >
              Download
            </a>
          </div>
        </div>
      </header>

      <main id="top" class="flex-1">
        {/* ACT I: MONUMENTAL POSTER TYPOGRAPHY + EDGE-TO-EDGE 3D ACOUSTIC HORIZON */}
        <section class="pt-6 sm:pt-8">
          <div class="max-w-7xl mx-auto px-5 sm:px-8 pb-5 sm:pb-7">
            <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 lg:gap-8 items-end">
              <div class="lg:col-span-8">
                <h1 class="font-editorial text-[3.2rem] sm:text-[4.8rem] lg:text-[6.2rem] leading-[0.94] text-[var(--text-ink)]">
                  <em class="italic">17 milliseconds</em> between your PC and your phone.
                </h1>
              </div>

              <div class="lg:col-span-4 space-y-5 pb-1">
                <p class="text-[15px] sm:text-base leading-relaxed text-[var(--text-muted)]">
                  Pure-Rust wired USB (both{" "}
                  <strong class="font-medium text-[var(--text-ink)]">USB ADB</strong> and{" "}
                  <strong class="font-medium text-[var(--text-ink)]">zero-ADB USB Tethering</strong>)
                  plus automatic Wi-Fi failover, 24-bit lossless audio, and an RNNoise PC microphone.
                </p>

                <div class="flex flex-wrap items-center gap-3">
                  <a
                    href={heroDownload().resolved.url}
                    target="_blank"
                    rel="noreferrer"
                    class="btn-signal inline-flex items-center gap-2 px-5 py-3 text-sm font-semibold"
                  >
                    <ArrowDownGlyph />
                    <span>{heroDownload().artifact.cta}</span>
                  </a>
                  <a
                    href="#download"
                    class="btn-wire px-4 py-3 text-sm font-medium"
                  >
                    All Systems
                  </a>
                </div>

                <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs font-mono text-[var(--text-muted)]">
                  <For each={(["windows", "linux", "android"] as OSId[])}>
                    {(os) => (
                      <button
                        type="button"
                        onClick={() => setSelectedOS(os)}
                        class={`cursor-pointer transition-colors duration-150 ${
                          selectedOS() === os
                            ? "text-[var(--text-ink)] underline underline-offset-4 font-semibold"
                            : "hover:text-[var(--text-ink)]"
                        }`}
                      >
                        {PLATFORM_DOWNLOADS[os].label}
                      </button>
                    )}
                  </For>
                  <span class="text-[var(--text-dim)]">· {releaseTag()} · GPL-3.0</span>
                </div>
              </div>
            </div>
          </div>

          {/* FULL-BLEED EDGE-TO-EDGE THREE.JS ACOUSTIC HORIZON (ZERO CARD CONTAINER) */}
          <div class="w-full border-t border-b border-[var(--line)] relative">
            <div class="relative w-full h-[270px] sm:h-[320px] lg:h-[345px] overflow-hidden">
              <AcousticField3D
                preset={preset}
                direction={direction}
                usbPlugged={usbPlugged}
                theme={theme}
                bass={bass}
                mid={mid}
                air={air}
                yankTick={yankTick}
              />

              {/* Subtle edge telemetry markings directly on the open horizon */}
              <div class="pointer-events-none max-w-7xl mx-auto px-5 sm:px-8 absolute inset-x-0 top-4 flex items-center justify-between gap-2 font-mono text-[11px] text-[var(--text-muted)]">
                <span class="truncate">PC HOST · WASAPI / PIPEWIRE</span>
                <span class="truncate text-right">ANDROID · AAUDIO MMAP</span>
              </div>
            </div>

            {/* Failover Notice Strip */}
            <Show when={failoverNote()}>
              {(msg) => (
                <div
                  role="status"
                  aria-live="polite"
                  class="border-t border-[var(--line)] bg-[var(--bg-surface)]"
                >
                  <div class="max-w-7xl mx-auto px-5 sm:px-8 py-2 font-mono text-xs flex items-center justify-between gap-3">
                    <span class="text-[var(--accent-signal)] font-medium">{msg()}</span>
                    <button
                      type="button"
                      onClick={() => setFailoverNote(null)}
                      class="text-[var(--text-muted)] hover:text-[var(--text-ink)] cursor-pointer shrink-0"
                    >
                      Dismiss
                    </button>
                  </div>
                </div>
              )}
            </Show>

            {/* Minimal Architectural Control Rail below the Horizon */}
            <div class="border-t border-[var(--line)]">
              <div class="max-w-7xl mx-auto px-5 sm:px-8 py-3.5 flex flex-wrap items-center justify-between gap-4">
                <div class="flex flex-wrap items-center gap-5 text-xs font-mono" role="group" aria-label="Stream Feel presets">
                  <For each={(["balanced", "gaming", "audiophile"] as PresetId[])}>
                    {(id) => {
                      const active = () => preset() === id;
                      return (
                        <button
                          type="button"
                          aria-pressed={active() ? "true" : "false"}
                          onClick={() => setPreset(id)}
                          class={`cursor-pointer py-1 transition-colors duration-150 ${
                            active()
                              ? "text-[var(--text-ink)] underline underline-offset-8 decoration-2 font-semibold"
                              : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                          }`}
                        >
                          {PRESETS[id].label}
                        </button>
                      );
                    }}
                  </For>
                </div>

                <div class="flex flex-wrap items-center gap-3 sm:gap-5 text-xs font-mono">
                  <button
                    type="button"
                    onClick={toggleUsb}
                    class="cursor-pointer text-[var(--accent-signal)] hover:underline underline-offset-4 font-semibold"
                  >
                    {usbPlugged() ? "Pull USB Cord →" : "Replug USB Cable →"}
                  </button>
                  <button
                    type="button"
                    onClick={cycleDirection}
                    class="cursor-pointer text-[var(--text-ink)] hover:underline underline-offset-4"
                  >
                    {activeDirection().label}
                  </button>
                  <span class="tabular-nums font-semibold text-[var(--accent-primary)]">
                    {liveLatency()} · {usbPlugged() ? "USB" : "WI-FI"}
                  </span>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* ACT II: FULL-WIDTH ARCHITECTURAL SIGNAL LEDGER (ZERO BENTO CARDS) */}
        <section id="engine" class="max-w-7xl mx-auto px-5 sm:px-8 py-16 sm:py-24 scroll-mt-16">
          <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 items-end mb-12">
            <div class="lg:col-span-7">
              <h2 class="font-editorial text-4xl sm:text-5xl lg:text-6xl leading-[0.98] text-[var(--text-ink)]">
                Six acoustic subsystems, <em class="italic">zero</em> kernel drivers.
              </h2>
            </div>
            <div class="lg:col-span-5 text-sm sm:text-base text-[var(--text-muted)] leading-relaxed">
              Every packet is encoded, paced, encrypted, and recovered in pure Rust with zero
              real-time heap allocations—verified by 1,100+ automated tests and 11 Kani formal
              proofs.
            </div>
          </div>

          <div class="border-b border-[var(--line)]">
            <For each={FEATURE_LEDGER}>
              {(row) => (
                <div class="ledger-row py-7 sm:py-9 px-2 sm:px-3 grid grid-cols-1 lg:grid-cols-12 gap-5 lg:gap-8 items-start">
                  {/* Massive Metric Anchor */}
                  <div class="lg:col-span-3 flex lg:flex-col items-baseline lg:items-start justify-between gap-2">
                    <div class="font-editorial text-4xl sm:text-5xl leading-none text-[var(--text-ink)] tabular-nums">
                      {row.metric}
                    </div>
                    <div class="font-mono text-[11px] text-[var(--text-muted)] mt-1">
                      {row.unit}
                    </div>
                  </div>

                  {/* Feature Identity + Real Authored SVG */}
                  <div class="lg:col-span-4 flex items-start gap-3.5 min-w-0">
                    <img
                      src={row.module.icon}
                      alt={`${row.module.title} icon`}
                      class="w-8 h-8 rounded-sm bg-[#060709] p-1 shrink-0 mt-1"
                    />
                    <div class="min-w-0">
                      <h3 class="text-lg sm:text-xl font-semibold text-[var(--text-ink)] leading-snug">
                        {row.module.title}
                      </h3>
                      <div class="text-xs sm:text-sm text-[var(--text-muted)] mt-0.5">
                        {row.module.subtitle}
                      </div>
                    </div>
                  </div>

                  {/* Real Engineering Proof + 4-Stage Pipeline */}
                  <div class="lg:col-span-5 space-y-3 min-w-0">
                    <p class="text-sm sm:text-[15px] leading-relaxed text-[var(--text-muted)]">
                      {row.module.summary}
                    </p>
                    <div class="font-mono text-[11px] text-[var(--text-dim)] flex flex-wrap items-center gap-x-2 gap-y-1">
                      <For each={row.module.chain}>
                        {(stage, i) => (
                          <>
                            <span class="text-[var(--text-ink)]">{stage}</span>
                            <Show when={i() < row.module.chain.length - 1}>
                              <span aria-hidden="true">→</span>
                            </Show>
                          </>
                        )}
                      </For>
                    </div>
                  </div>
                </div>
              )}
            </For>
          </div>
        </section>

        {/* ACT III: INVERTED ACOUSTIC CHAMBER — LIVE DIRECT-DRAG 3-BAND EQ */}
        <section id="eq" class="w-full bg-[var(--bg-band)] text-[#F2EFE9] py-16 sm:py-24 scroll-mt-16 border-t border-b border-white/10">
          <div class="max-w-7xl mx-auto px-5 sm:px-8 grid grid-cols-1 lg:grid-cols-12 gap-10 lg:gap-12 items-center">
            <div class="lg:col-span-5 space-y-5">
              <h2 class="font-editorial text-4xl sm:text-5xl lg:text-6xl leading-[0.96] text-[#F2EFE9]">
                Touch the curve. <em class="italic">Hear the room.</em>
              </h2>
              <p class="text-sm sm:text-base leading-relaxed text-[#9EA5B0]">
                Drag any frequency node to sculpt the 3D wave at the top of the page in real time.
                On Android, the same lock-free DSP engine powers Night Mode DRC, Bauer Binaural
                Crossfeed, a zero-clipping True-Peak Limiter, and multi-phone 2D Room Stage sync.
              </p>
              <div class="grid grid-cols-2 gap-4 pt-3 border-t border-white/15 font-mono text-xs">
                <div>
                  <div class="text-[#2CE59B] font-semibold">±12 dB 3-Band</div>
                  <div class="text-[#9EA5B0] mt-0.5">Direct-drag biquad EQ</div>
                </div>
                <div>
                  <div class="text-[#4AC4FF] font-semibold">2D Room Stage</div>
                  <div class="text-[#9EA5B0] mt-0.5">Multi-phone spatial sync</div>
                </div>
              </div>
            </div>

            <div class="lg:col-span-7 min-w-0">
              <DirectDragEQ bass={bass} mid={mid} air={air} onChange={handleEqChange} />
            </div>
          </div>
        </section>

        {/* ACT IV: GALLERY EXHIBITION OF ALL 11 REAL INTERFACES */}
        <section id="interfaces" class="max-w-7xl mx-auto px-5 sm:px-8 py-16 sm:py-24 scroll-mt-16">
          <div class="flex flex-wrap items-end justify-between gap-6 pb-6 border-b border-[var(--line)]">
            <h2 class="font-editorial text-4xl sm:text-5xl leading-none text-[var(--text-ink)]">
              Eleven real screens. <em class="italic">Zero mockups.</em>
            </h2>

            <div class="flex items-center gap-6 text-sm font-medium" role="tablist" aria-label="Interface platform tabs">
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "desktop" ? "true" : "false"}
                onClick={() => {
                  setGalleryTab("desktop");
                  setSelectedShotIdx(0);
                }}
                class={`cursor-pointer pb-1 transition-colors duration-150 ${
                  galleryTab() === "desktop"
                    ? "text-[var(--text-ink)] border-b-2 border-[var(--text-ink)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                }`}
              >
                Desktop Studio Console (4)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "android" ? "true" : "false"}
                onClick={() => {
                  setGalleryTab("android");
                  setSelectedShotIdx(0);
                }}
                class={`cursor-pointer pb-1 transition-colors duration-150 ${
                  galleryTab() === "android"
                    ? "text-[var(--text-ink)] border-b-2 border-[var(--text-ink)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                }`}
              >
                Android Companion (7)
              </button>
            </div>
          </div>

          {/* Unboxed Wide Exhibition Stage */}
          <div class="py-8 sm:py-10 grid grid-cols-1 lg:grid-cols-12 gap-8 items-center">
            <div class="lg:col-span-8">
              <button
                type="button"
                onClick={() => setLightboxShot(currentShot())}
                aria-label={`Open full-screen view of ${currentShot().title}`}
                class="w-full bg-[#090B0F] p-4 sm:p-8 flex items-center justify-center cursor-zoom-in border border-[var(--line)]"
              >
                <img
                  src={currentShot().src}
                  alt={currentShot().title}
                  class={
                    galleryTab() === "desktop"
                      ? "w-full max-h-[450px] object-contain"
                      : "max-h-[470px] w-auto object-contain"
                  }
                />
              </button>
            </div>

            <div class="lg:col-span-4 space-y-4">
              <div class="font-mono text-xs text-[var(--accent-primary)]">
                {currentShot().badge}
              </div>
              <h3 class="font-editorial text-3xl sm:text-4xl leading-tight text-[var(--text-ink)]">
                {currentShot().title}
              </h3>
              <p class="text-sm sm:text-base leading-relaxed text-[var(--text-muted)]">
                {currentShot().caption}
              </p>
              <button
                type="button"
                onClick={() => setLightboxShot(currentShot())}
                class="btn-wire px-4 py-2 text-xs font-mono cursor-pointer"
              >
                Inspect Full Resolution ↗
              </button>
            </div>
          </div>

          {/* Horizontal Filmstrip Selector */}
          <div class="grid grid-cols-2 sm:grid-cols-4 lg:grid-cols-7 gap-2.5 pt-4 border-t border-[var(--line)]">
            <For each={activeShots()}>
              {(shot, index) => {
                const isSelected = () => selectedShotIdx() === index();
                return (
                  <button
                    type="button"
                    aria-pressed={isSelected() ? "true" : "false"}
                    onClick={() => setSelectedShotIdx(index())}
                    class={`text-left p-2 border cursor-pointer transition-colors duration-150 ${
                      isSelected()
                        ? "border-[var(--text-ink)] bg-[var(--bg-surface)]"
                        : "border-[var(--line)] hover:border-[var(--line-strong)]"
                    }`}
                  >
                    <img
                      src={shot.src}
                      alt={`${shot.label} thumbnail`}
                      class="w-full h-14 object-cover bg-[#090B0F] mb-2"
                    />
                    <div class="text-xs font-semibold text-[var(--text-ink)] truncate">
                      {shot.label}
                    </div>
                  </button>
                );
              }}
            </For>
          </div>
        </section>

        {/* ACT V: EFFORTLESS 3-OS ARCHITECTURAL DOWNLOAD LEDGER */}
        <section id="download" class="border-t border-[var(--line)] py-16 sm:py-24 scroll-mt-16">
          <div class="max-w-7xl mx-auto px-5 sm:px-8 space-y-10">
            <div class="flex flex-wrap items-end justify-between gap-6">
              <div class="space-y-2">
                <h2 class="font-editorial text-4xl sm:text-6xl leading-none text-[var(--text-ink)]">
                  Pick your system.
                </h2>
                <p class="text-sm sm:text-base text-[var(--text-muted)]">
                  {activePlatform().subtitle}
                </p>
              </div>

              <div class="flex items-center gap-6 sm:gap-8 text-base sm:text-lg font-medium" role="tablist" aria-label="Operating system downloads">
                <For each={(["windows", "linux", "android"] as OSId[])}>
                  {(os) => {
                    const active = () => selectedOS() === os;
                    return (
                      <button
                        type="button"
                        role="tab"
                        aria-selected={active() ? "true" : "false"}
                        onClick={() => setSelectedOS(os)}
                        class={`cursor-pointer pb-1.5 transition-colors duration-150 ${
                          active()
                            ? "text-[var(--text-ink)] border-b-2 border-[var(--accent-primary)] font-semibold"
                            : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                        }`}
                      >
                        {PLATFORM_DOWNLOADS[os].label}
                        <Show when={os === detectedOS}>
                          <span class="ml-1.5 font-mono text-[10px] text-[var(--accent-primary)]">
                            (detected)
                          </span>
                        </Show>
                      </button>
                    );
                  }}
                </For>
              </div>
            </div>

            {/* Hairline-Divided Release Columns (Zero Generic SaaS Pricing Boxes) */}
            <div
              class={`grid grid-cols-1 border-t border-b border-[var(--line)] divide-y md:divide-y-0 md:divide-x divide-[var(--line)] ${
                activePlatform().artifacts.length === 1 ? "md:grid-cols-1 max-w-2xl" : "md:grid-cols-3"
              }`}
            >
              <For each={activePlatform().artifacts}>
                {(artifact) => {
                  const resolved = createMemo(() => resolveArtifact(artifact));
                  return (
                    <div class="py-7 md:px-7 first:md:pl-0 last:md:pr-0 flex flex-col justify-between gap-6 min-w-0">
                      <div class="space-y-3 min-w-0">
                        <div class="flex items-center justify-between gap-2 font-mono text-xs text-[var(--text-muted)]">
                          <span>{artifact.format}</span>
                          <Show when={resolved().sizeLabel}>
                            <span class="tabular-nums">{resolved().sizeLabel}</span>
                          </Show>
                        </div>
                        <h3 class="font-editorial text-3xl text-[var(--text-ink)]">
                          {artifact.title}
                        </h3>
                        <p class="text-sm leading-relaxed text-[var(--text-muted)]">
                          {artifact.desc}
                        </p>
                        <div class="font-mono text-[11px] text-[var(--text-dim)] break-all">
                          {resolved().fileName}
                        </div>
                      </div>

                      <a
                        href={resolved().url}
                        target="_blank"
                        rel="noreferrer"
                        class={`inline-flex items-center justify-center gap-2 px-5 py-3 text-sm font-semibold ${
                          artifact.primary ? "btn-signal" : "btn-ink"
                        }`}
                      >
                        <ArrowDownGlyph />
                        <span>{artifact.cta}</span>
                      </a>
                    </div>
                  );
                }}
              </For>
            </div>

            {/* Clean Copyable Verification Commands */}
            <div class="space-y-4">
              <div class="flex flex-wrap items-center justify-between gap-2 text-xs font-mono text-[var(--text-muted)]">
                <span>INSTALL &amp; VERIFY (SHA-256 · GITHUB SLSA · SIGSTORE COSIGN)</span>
                <a
                  href={RELEASES_PAGE}
                  target="_blank"
                  rel="noreferrer"
                  class="text-[var(--text-ink)] underline underline-offset-4"
                >
                  All Release Assets &amp; SHA256SUMS ↗
                </a>
              </div>

              <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
                <For each={activePlatform().commands}>
                  {(item) => {
                    const isCopied = () => copiedCmdId() === item.id;
                    return (
                      <div class="border border-[var(--line)] bg-[var(--bg-surface)] p-4 flex flex-col justify-between gap-2.5 min-w-0">
                        <div class="flex items-center justify-between gap-2">
                          <span class="font-mono text-[11px] text-[var(--text-muted)]">
                            {item.label}
                          </span>
                          <button
                            type="button"
                            onClick={() => copyCommand(item.id, item.cmd)}
                            class="font-mono text-xs text-[var(--accent-primary)] hover:underline underline-offset-4 cursor-pointer shrink-0 font-semibold"
                          >
                            {isCopied() ? "Copied ✓" : "Copy"}
                          </button>
                        </div>
                        <code class="font-mono text-xs text-[var(--text-ink)] break-all leading-relaxed">
                          {item.cmd}
                        </code>
                      </div>
                    );
                  }}
                </For>
              </div>
            </div>
          </div>
        </section>
      </main>

      {/* Architectural Hairline Footer */}
      <footer class="border-t border-[var(--line)] safe-bottom">
        <div class="max-w-7xl mx-auto px-5 sm:px-8 py-7 flex flex-wrap items-center justify-between gap-4 text-xs text-[var(--text-muted)]">
          <div class="flex items-center gap-2.5">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra emblem"
              class="w-5 h-5 rounded-sm bg-[#060709] p-0.5 shrink-0"
            />
            <span>
              <strong class="font-medium text-[var(--text-ink)]">AudioShare Ultra</strong> ·
              GPL-3.0 · Local LAN &amp; USB · Zero cloud, zero telemetry
            </span>
          </div>
          <div class="flex items-center gap-6 font-mono">
            <a href={REPO_URL} target="_blank" rel="noreferrer" class="hover:text-[var(--text-ink)]">
              GitHub
            </a>
            <a href={RELEASES_PAGE} target="_blank" rel="noreferrer" class="hover:text-[var(--text-ink)]">
              Releases
            </a>
            <button
              type="button"
              onClick={() => setTheme(theme() === "dark" ? "light" : "dark")}
              class="hover:text-[var(--text-ink)] cursor-pointer"
            >
              {theme() === "dark" ? "Light Mode" : "Dark Mode"}
            </button>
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
            class="fixed inset-0 z-50 lightbox-backdrop flex items-center justify-center p-4 sm:p-6"
            onClick={(e) => {
              if (e.target === e.currentTarget) setLightboxShot(null);
            }}
          >
            <div class="w-full max-w-5xl bg-[#0B0D11] border border-white/15 flex flex-col max-h-[90dvh] text-[#F2EFE9]">
              <div class="px-5 py-3.5 border-b border-white/10 flex items-center justify-between gap-3">
                <div class="min-w-0">
                  <div class="font-editorial text-2xl truncate">{shot().title}</div>
                  <div class="font-mono text-[11px] text-[#9EA5B0] truncate">{shot().badge}</div>
                </div>
                <button
                  type="button"
                  onClick={() => setLightboxShot(null)}
                  class="px-3.5 py-1.5 border border-white/20 font-mono text-xs text-[#F2EFE9] cursor-pointer shrink-0 hover:border-white"
                >
                  Close (Esc)
                </button>
              </div>
              <div class="flex-1 overflow-auto p-4 sm:p-6 flex items-center justify-center bg-[#060709]">
                <img
                  src={shot().src}
                  alt={shot().title}
                  class="max-h-[70dvh] w-auto max-w-full object-contain"
                />
              </div>
              <div class="px-5 py-3.5 border-t border-white/10 text-xs sm:text-sm text-[#9EA5B0]">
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
