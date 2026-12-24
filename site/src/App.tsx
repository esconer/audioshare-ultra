import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { AcousticBridge3D } from "./components/AcousticBridge3D";
import { OscilloscopeCanvas } from "./components/OscilloscopeCanvas";
import {
  ANDROID_SHOTS,
  DESKTOP_SHOTS,
  DIRECTIONS,
  PATCHBAY_MODULES,
  PLATFORM_DOWNLOADS,
  PRESETS,
  type DirectionId,
  type OSId,
  type PresetId,
  type ScreenshotItem,
} from "./data/content";

const REPO = "esconer/audioshare-ultra";
const BRAND_ICON = "./assets/icons/app-icon-studio-bridge.svg";
const RELEASES_LATEST_URL = `https://github.com/${REPO}/releases/latest`;
const RELEASES_API_URL = `https://api.github.com/repos/${REPO}/releases/latest`;

function detectOS(): OSId {
  const ua = (navigator.userAgent || "").toLowerCase();
  if (ua.includes("android")) return "android";
  if (ua.includes("win")) return "windows";
  if (ua.includes("linux") || ua.includes("x11")) return "linux";
  return "windows";
}

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const mb = bytes / (1024 * 1024);
  return mb >= 1 ? `${mb.toFixed(1)} MB` : `${Math.round(bytes / 1024)} KB`;
}

export function App() {
  const detectedOS = detectOS();

  const [theme, setTheme] = createSignal<"dark" | "light">("dark");
  const [preset, setPreset] = createSignal<PresetId>("balanced");
  const [direction, setDirection] = createSignal<DirectionId>("pc-to-phone");
  const [bass, setBass] = createSignal(2);
  const [mid, setMid] = createSignal(0);
  const [air, setAir] = createSignal(3);
  const [pulseTick, setPulseTick] = createSignal(0);

  const [activeModuleId, setActiveModuleId] = createSignal(PATCHBAY_MODULES[0].id);
  const [galleryTab, setGalleryTab] = createSignal<"desktop" | "android">("desktop");
  const [desktopIdx, setDesktopIdx] = createSignal(0);
  const [androidIdx, setAndroidIdx] = createSignal(1); // Live Stage Hero Halo default
  const [lightboxShot, setLightboxShot] = createSignal<ScreenshotItem | null>(null);
  const [mobileMenuOpen, setMobileMenuOpen] = createSignal(false);

  const [selectedOS, setSelectedOS] = createSignal<OSId>(detectedOS);
  const [releaseTag, setReleaseTag] = createSignal("Latest Release");
  const [releaseMeta, setReleaseMeta] = createSignal(
    "Signed with Sigstore Cosign & GitHub SLSA Provenance"
  );
  const [releasePageUrl, setReleasePageUrl] = createSignal(RELEASES_LATEST_URL);
  const [hydratedAssets, setHydratedAssets] = createSignal<
    Record<string, { url: string; name: string; size: string }>
  >({});
  const [copiedId, setCopiedId] = createSignal<string | null>(null);

  const triggerPulse = () => setPulseTick((n) => n + 1);

  // Sync theme to <html data-theme="...">
  createEffect(
    () => theme(),
    (t) => {
    document.documentElement.setAttribute("data-theme", t);
    try {
      localStorage.setItem("audioshare_site_theme", t);
    } catch {
      // Ignore storage errors
    }
  });

  // Keyboard Escape handler for Lightbox & Mobile Drawer
  createEffect(() => undefined, () => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (lightboxShot()) setLightboxShot(null);
        if (mobileMenuOpen()) setMobileMenuOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    onCleanup(() => window.removeEventListener("keydown", onKeyDown));
  });

  // Live GitHub Releases Hydration (silent fallback on offline/file://)
  createEffect(() => undefined, () => {
    if (
      location.protocol === "file:" ||
      location.hostname === "127.0.0.1" ||
      location.hostname === "localhost" ||
      location.hostname.endsWith(".local")
    ) {
      return;
    }
    const controller = new AbortController();
    const timer = window.setTimeout(() => controller.abort(), 4500);
    fetch(RELEASES_API_URL, {
      headers: { Accept: "application/vnd.github+json" },
      signal: controller.signal,
    })
      .then((res) => (res.ok ? res.json() : Promise.reject(new Error(`HTTP ${res.status}`))))
      .then((data) => {
        if (typeof data.tag_name === "string") setReleaseTag(data.tag_name);
        if (typeof data.html_url === "string") setReleasePageUrl(data.html_url);
        if (data.published_at) {
          const dt = new Date(data.published_at).toLocaleDateString(undefined, {
            year: "numeric",
            month: "short",
            day: "numeric",
          });
          setReleaseMeta(`Published ${dt} · Signed with Sigstore Cosign & SLSA`);
        }
        const assets = Array.isArray(data.assets) ? data.assets : [];
        const map: Record<string, { url: string; name: string; size: string }> = {};
        (Object.values(PLATFORM_DOWNLOADS) as Array<(typeof PLATFORM_DOWNLOADS)[OSId]>).forEach(
          (plat) => {
            plat.artifacts.forEach((art) => {
              const found = assets.find(
                (a: { name?: string }) => typeof a.name === "string" && art.matcher(a.name)
              );
              if (found && found.browser_download_url) {
                map[art.slot] = {
                  url: found.browser_download_url,
                  name: found.name,
                  size: formatBytes(found.size || 0),
                };
              }
            });
          }
        );
        setHydratedAssets(map);
      })
      .catch(() => {
        // Keep clean static fallback URLs
      })
      .finally(() => window.clearTimeout(timer));

    onCleanup(() => {
      window.clearTimeout(timer);
      controller.abort();
    });
  });

  const activePreset = createMemo(() => PRESETS[preset()]);
  const activeDirection = createMemo(
    () => DIRECTIONS.find((d) => d.id === direction()) || DIRECTIONS[0]
  );
  const activeModule = createMemo(
    () => PATCHBAY_MODULES.find((m) => m.id === activeModuleId()) || PATCHBAY_MODULES[0]
  );
  const activeShots = createMemo(() =>
    galleryTab() === "desktop" ? DESKTOP_SHOTS : ANDROID_SHOTS
  );
  const activeShot = createMemo(() =>
    galleryTab() === "desktop"
      ? DESKTOP_SHOTS[desktopIdx()] || DESKTOP_SHOTS[0]
      : ANDROID_SHOTS[androidIdx()] || ANDROID_SHOTS[0]
  );
  const activePlatform = createMemo(() => PLATFORM_DOWNLOADS[selectedOS()]);

  const copyCommand = async (id: string, text: string) => {
    try {
      await navigator.clipboard?.writeText(text);
    } catch {
      // Fallback visual confirmation even if clipboard restricted
    }
    setCopiedId(id);
    window.setTimeout(() => {
      if (copiedId() === id) setCopiedId(null);
    }, 1600);
  };

  return (
    <div class="relative min-h-screen studio-grid-overlay">
      {/* Persistent Interactive Three.js 3D Spatial Audio Stage */}
      <AcousticBridge3D
        preset={preset}
        direction={direction}
        theme={theme}
        bass={bass}
        mid={mid}
        air={air}
        pulseTick={pulseTick}
      />

      {/* Subtle Vignette Readability Veil (lets 3D shine through clearly) */}
      <div
        aria-hidden="true"
        class="fixed inset-0 z-[1] pointer-events-none"
        style={{
          background:
            theme() === "dark"
              ? "radial-gradient(ellipse 70% 55% at 50% 42%, transparent 0%, rgba(5,8,15,0.48) 65%, rgba(5,8,15,0.88) 100%)"
              : "radial-gradient(ellipse 70% 55% at 50% 42%, transparent 0%, rgba(236,236,230,0.42) 65%, rgba(236,236,230,0.86) 100%)",
        }}
      />

      {/* Floating Anodized Hardware Transport HUD */}
      <header class="fixed top-3 inset-x-0 z-40 px-3 sm:px-6">
        <div class="mx-auto max-w-6xl hardware-glass rounded-2xl px-3.5 sm:px-5 h-14 flex items-center justify-between gap-3">
          <a href="#top" class="flex items-center gap-2.5 min-w-0">
            <img
              src={BRAND_ICON}
              alt=""
              width="30"
              height="30"
              class="w-7 h-7 shrink-0"
            />
            <div class="leading-tight truncate">
              <div class="text-sm font-bold tracking-tight truncate">AudioShare Ultra</div>
              <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--emerald)]">
                PURE RUST · WIRE v3
              </div>
            </div>
          </a>

          <nav class="hidden md:flex items-center gap-1 font-mono text-xs tracking-wide text-[var(--text-muted)]">
            <a href="#top" class="px-3 py-1.5 rounded-lg hover:text-[var(--text)] hover:bg-white/5 transition">
              01·3D DECK
            </a>
            <a href="#patchbay" class="px-3 py-1.5 rounded-lg hover:text-[var(--text)] hover:bg-white/5 transition">
              02·PATCHBAY
            </a>
            <a href="#showcase" class="px-3 py-1.5 rounded-lg hover:text-[var(--text)] hover:bg-white/5 transition">
              03·HARDWARE
            </a>
            <a href="#download" class="px-3 py-1.5 rounded-lg hover:text-[var(--text)] hover:bg-white/5 transition">
              04·RELEASES
            </a>
          </nav>

          <div class="flex items-center gap-2">
            <span class="hidden lg:inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-[var(--emerald)]/30 bg-[var(--emerald)]/10 font-mono text-[11px] text-[var(--emerald)]">
              <span class="w-1.5 h-1.5 rounded-full bg-[var(--emerald)] animate-pulse" />
              {releaseTag()}
            </span>

            <button
              id="theme-toggle"
              type="button"
              onClick={() => {
                setTheme((t) => (t === "dark" ? "light" : "dark"));
                triggerPulse();
              }}
              aria-label="Toggle Obsidian Dark and Braun Light theme"
              title="Toggle Obsidian Dark / Braun Aluminum Light"
              class="h-9 px-2.5 rounded-xl border border-[var(--border)] bg-white/5 hover:border-[var(--border-strong)] font-mono text-[11px] tracking-wider flex items-center gap-1.5 cursor-pointer transition"
            >
              <span>{theme() === "dark" ? "☀" : "☾"}</span>
              <span class="hidden sm:inline">{theme() === "dark" ? "BRAUN" : "OBSIDIAN"}</span>
            </button>

            <a
              href="#download"
              class="hidden sm:inline-flex items-center justify-center h-9 px-3.5 rounded-xl font-semibold text-xs tracking-wide cursor-pointer transition"
              style={{
                background:
                  theme() === "dark"
                    ? "linear-gradient(135deg, #34d399 0%, #38bdf8 100%)"
                    : "linear-gradient(135deg, #059669 0%, #0284c7 100%)",
                color: theme() === "dark" ? "#041218" : "#ffffff",
              }}
            >
              Get Binary
            </a>

            <button
              id="mobile-menu-btn"
              type="button"
              onClick={() => setMobileMenuOpen(true)}
              aria-label="Open menu"
              class="md:hidden h-9 w-9 rounded-xl border border-[var(--border)] flex items-center justify-center cursor-pointer"
            >
              ☰
            </button>
          </div>
        </div>
      </header>

      {/* Mobile Drawer */}
      <Show when={mobileMenuOpen()}>
        <div
          class="fixed inset-0 z-50 bg-black/60 backdrop-blur-sm"
          onClick={() => setMobileMenuOpen(false)}
        />
        <aside
          id="mobile-drawer"
          class="fixed top-0 right-0 z-50 h-dvh w-72 max-w-[85vw] hardware-panel border-l border-[var(--border-strong)] p-5 flex flex-col justify-between"
        >
          <div>
            <div class="flex items-center justify-between pb-4 border-b border-[var(--border)]">
              <span class="font-mono text-xs tracking-[0.16em] text-[var(--emerald)]">STUDIO CONSOLE</span>
              <button
                type="button"
                onClick={() => setMobileMenuOpen(false)}
                aria-label="Close menu"
                class="h-8 w-8 rounded-lg border border-[var(--border)] flex items-center justify-center cursor-pointer"
              >
                ✕
              </button>
            </div>
            <nav class="mt-5 flex flex-col gap-2 font-mono text-sm">
              <a href="#top" onClick={() => setMobileMenuOpen(false)} class="py-2.5 px-3 rounded-xl hover:bg-white/5">
                01 · 3D Spatial Deck
              </a>
              <a href="#patchbay" onClick={() => setMobileMenuOpen(false)} class="py-2.5 px-3 rounded-xl hover:bg-white/5">
                02 · Studio Patchbay
              </a>
              <a href="#showcase" onClick={() => setMobileMenuOpen(false)} class="py-2.5 px-3 rounded-xl hover:bg-white/5">
                03 · Real Hardware UI
              </a>
              <a href="#download" onClick={() => setMobileMenuOpen(false)} class="py-2.5 px-3 rounded-xl hover:bg-white/5">
                04 · All-Systems Releases
              </a>
              <a
                href={`https://github.com/${REPO}`}
                target="_blank"
                rel="noopener noreferrer"
                class="py-2.5 px-3 rounded-xl text-[var(--cyan)] hover:bg-white/5"
              >
                GitHub Source ↗
              </a>
            </nav>
          </div>
          <a
            href="#download"
            onClick={() => setMobileMenuOpen(false)}
            class="w-full py-3 rounded-xl text-center font-semibold text-sm"
            style={{
              background: "linear-gradient(135deg, #34d399 0%, #38bdf8 100%)",
              color: "#041218",
            }}
          >
            Download for {PLATFORM_DOWNLOADS[detectedOS].label}
          </a>
        </aside>
      </Show>

      {/* Main Content Layered Over Live Three.js 3D Stage */}
      <main class="relative z-10">
        {/* STAGE 1: FULL-VIEWPORT 3D INTERACTIVE ACOUSTIC MONOLITH HERO */}
        <section id="top" class="min-h-screen flex flex-col justify-between pt-24 pb-8 px-4 sm:px-6">
          <div class="mx-auto w-full max-w-6xl">
            <div class="inline-flex flex-wrap items-center gap-2 px-3 py-1 rounded-full hardware-glass font-mono text-[11px] tracking-[0.14em] text-[var(--cyan)]">
              <span class="w-2 h-2 rounded-full bg-[var(--emerald)]" />
              <span>INTERACTIVE 3D ENGINE · WINDOWS · LINUX · ANDROID 8–17</span>
            </div>

            <div class="mt-5 grid grid-cols-1 lg:grid-cols-12 gap-6 items-end">
              <div class="lg:col-span-8 min-w-0">
                <h1 class="text-4xl sm:text-6xl lg:text-[4.5rem] font-bold tracking-[-0.045em] leading-[0.98]">
                  Acoustic bridge,
                  <br />
                  <span class="text-signal-gradient">sculpted in Rust.</span>
                </h1>
                <p class="mt-4 max-w-xl text-base sm:text-lg text-[var(--text-muted)] leading-relaxed px-4 py-2.5 rounded-2xl hardware-glass">
                  Turn your Android phone into a <strong class="text-[var(--text)]">&lt; 17 ms</strong> lossless PC speaker or a crisp pure-Rust RNNoise PC microphone. Zero accounts, zero ads, zero kernel drivers.
                </p>
              </div>

              <div class="lg:col-span-4 flex flex-col sm:flex-row lg:flex-col gap-3 items-stretch lg:items-end">
                <a
                  id="hero-primary-download"
                  href="#download"
                  class="px-6 py-3.5 rounded-2xl font-bold text-sm sm:text-base flex items-center justify-center gap-2.5 shadow-xl transition hover:scale-[1.01]"
                  style={{
                    background:
                      theme() === "dark"
                        ? "linear-gradient(135deg, #34d399 0%, #38bdf8 100%)"
                        : "linear-gradient(135deg, #059669 0%, #0284c7 100%)",
                    color: theme() === "dark" ? "#041218" : "#ffffff",
                  }}
                >
                  <span>↓</span>
                  <span id="hero-download-label">
                    Download for {PLATFORM_DOWNLOADS[detectedOS].label}
                  </span>
                </a>
                <a
                  href={`https://github.com/${REPO}`}
                  target="_blank"
                  rel="noopener noreferrer"
                  class="px-5 py-3 rounded-2xl hardware-glass font-mono text-xs tracking-wider text-center hover:border-[var(--border-strong)] transition"
                >
                  GITHUB · GPL-3.0 SOURCE ↗
                </a>
              </div>
            </div>
          </div>

          {/* Floating Interactive 3D Signal Console Deck (Controls Three.js Live!) */}
          <div class="mx-auto w-full max-w-6xl mt-10 lg:mt-auto pt-8">
            <div class="hardware-panel rounded-3xl p-4 sm:p-5">
              <div class="flex flex-wrap items-center justify-between gap-2 pb-3.5 mb-4 border-b border-[var(--border)]">
                <div class="flex items-center gap-2 font-mono text-[11px] tracking-[0.14em] text-[var(--emerald)]">
                  <span class="w-2 h-2 rounded-full bg-[var(--emerald)] animate-pulse" />
                  <span>LIVE 3D ACOUSTIC BRIDGE CONTROLLER</span>
                </div>
                <div id="live-preset-latency" class="font-mono text-xs text-[var(--cyan)]">
                  {activePreset().latency}
                </div>
              </div>

              <div class="grid grid-cols-1 lg:grid-cols-12 gap-4 items-center">
                {/* 1-Click Stream Presets */}
                <div class="lg:col-span-5 min-w-0">
                  <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--text-dim)] mb-2">
                    01 · STREAM PRESET (MODULATES 3D WAVE)
                  </div>
                  <div class="grid grid-cols-3 gap-2">
                    <For each={["balanced", "gaming", "audiophile"] as PresetId[]}>
                      {(id) => {
                        const spec = PRESETS[id];
                        return (
                          <button
                            type="button"
                            data-preset={id}
                            onClick={() => {
                              setPreset(id);
                              triggerPulse();
                            }}
                            class={`px-2.5 py-2.5 rounded-xl border text-left cursor-pointer transition ${
                              preset() === id
                                ? "border-[var(--emerald)] bg-[var(--emerald)]/15"
                                : "border-[var(--border)] bg-white/[0.02] hover:border-[var(--border-strong)]"
                            }`}
                          >
                            <div class="text-xs sm:text-sm font-bold truncate">{spec.label}</div>
                            <div class="font-mono text-[9px] tracking-wider text-[var(--text-muted)] truncate">
                              {spec.tag}
                            </div>
                          </button>
                        );
                      }}
                    </For>
                  </div>
                </div>

                {/* Signal Direction Switch */}
                <div class="lg:col-span-4 min-w-0">
                  <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--text-dim)] mb-2">
                    02 · SIGNAL VECTOR (REVERSES 3D FLOW)
                  </div>
                  <div class="grid grid-cols-3 gap-1.5">
                    <For each={DIRECTIONS}>
                      {(d) => (
                        <button
                          type="button"
                          data-direction={d.id}
                          onClick={() => {
                            setDirection(d.id);
                            triggerPulse();
                          }}
                          class={`px-2 py-2.5 rounded-xl border text-center cursor-pointer transition ${
                            direction() === d.id
                              ? "border-[var(--cyan)] bg-[var(--cyan)]/15"
                              : "border-[var(--border)] bg-white/[0.02] hover:border-[var(--border-strong)]"
                          }`}
                        >
                          <div class="font-mono text-[10px] font-bold truncate">{d.short}</div>
                          <div class="text-[10px] text-[var(--text-muted)] truncate">{d.label}</div>
                        </button>
                      )}
                    </For>
                  </div>
                </div>

                {/* Live 3-Band EQ Faders */}
                <div class="lg:col-span-3 min-w-0">
                  <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--text-dim)] mb-2">
                    03 · 3-BAND EQ (BENDS 3D HARMONICS)
                  </div>
                  <div class="grid grid-cols-3 gap-2.5">
                    <label class="block">
                      <div class="flex justify-between font-mono text-[10px] text-[var(--text-muted)] mb-1">
                        <span>90Hz</span>
                        <span>{bass() > 0 ? `+${bass()}` : bass()}</span>
                      </div>
                      <input
                        type="range"
                        min="-12"
                        max="12"
                        value={bass()}
                        onInput={(e) => setBass(Number(e.currentTarget.value))}
                        class="eq-fader"
                        aria-label="90 Hz Bass EQ"
                      />
                    </label>
                    <label class="block">
                      <div class="flex justify-between font-mono text-[10px] text-[var(--text-muted)] mb-1">
                        <span>2.5k</span>
                        <span>{mid() > 0 ? `+${mid()}` : mid()}</span>
                      </div>
                      <input
                        type="range"
                        min="-12"
                        max="12"
                        value={mid()}
                        onInput={(e) => setMid(Number(e.currentTarget.value))}
                        class="eq-fader"
                        aria-label="2.5 kHz Mid EQ"
                      />
                    </label>
                    <label class="block">
                      <div class="flex justify-between font-mono text-[10px] text-[var(--text-muted)] mb-1">
                        <span>10k</span>
                        <span>{air() > 0 ? `+${air()}` : air()}</span>
                      </div>
                      <input
                        type="range"
                        min="-12"
                        max="12"
                        value={air()}
                        onInput={(e) => setAir(Number(e.currentTarget.value))}
                        class="eq-fader"
                        aria-label="10 kHz Air EQ"
                      />
                    </label>
                  </div>
                </div>
              </div>

              {/* Active Pipeline Readout Bar */}
              <div class="mt-4 pt-3 border-t border-[var(--border)] flex flex-wrap items-center justify-between gap-3 text-xs">
                <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                  <For each={activePreset().pipeline}>
                    {(node, idx) => (
                      <>
                        <span class="px-2.5 py-1 rounded-lg border border-[var(--border)] bg-white/[0.03]">
                          {node}
                        </span>
                        <Show when={idx() < activePreset().pipeline.length - 1}>
                          <span class="text-[var(--text-dim)]">→</span>
                        </Show>
                      </>
                    )}
                  </For>
                </div>
                <span class="text-[var(--text-muted)] text-xs">{activeDirection().desc}</span>
              </div>
            </div>
          </div>
        </section>

        {/* STAGE 2: INTERACTIVE STUDIO PATCHBAY RACK (Replaces Generic Feature Cards) */}
        <section id="patchbay" class="py-20 px-4 sm:px-6">
          <div class="mx-auto max-w-6xl">
            <div class="flex flex-col md:flex-row md:items-end justify-between gap-4 mb-8">
              <div>
                <div class="font-mono text-xs tracking-[0.16em] text-[var(--emerald)]">
                  02 · STUDIO PATCHBAY ARCHITECTURE
                </div>
                <h2 class="mt-2 text-3xl sm:text-5xl font-bold tracking-[-0.035em]">
                  Inspect every hardware module.
                </h2>
              </div>
              <p class="max-w-md text-sm text-[var(--text-muted)]">
                Select any rack blade to pulse the 3D signal core and inspect its real-time Rust audio pipeline, SIMD kernels, and formal proofs.
              </p>
            </div>

            <div class="grid grid-cols-1 lg:grid-cols-12 gap-5 items-stretch">
              {/* Left: 6 Tactile Hardware Rack Blades */}
              <div class="lg:col-span-6 flex flex-col gap-2.5 min-w-0">
                <For each={PATCHBAY_MODULES}>
                  {(mod) => {
                    const isSelected = () => activeModuleId() === mod.id;
                    return (
                      <button
                        type="button"
                        data-module={mod.id}
                        onClick={() => {
                          setActiveModuleId(mod.id);
                          triggerPulse();
                        }}
                        class={`w-full text-left p-3.5 sm:p-4 rounded-2xl border transition cursor-pointer flex items-center gap-3.5 ${
                          isSelected()
                            ? "hardware-panel border-[var(--emerald)]"
                            : "hardware-glass border-[var(--border)] hover:border-[var(--border-strong)]"
                        }`}
                      >
                        <div class="w-11 h-11 rounded-xl border border-[var(--border)] bg-black/25 flex items-center justify-center shrink-0">
                          <img src={mod.icon} alt="" width="24" height="24" class="w-6 h-6" />
                        </div>
                        <div class="min-w-0 flex-1">
                          <div class="flex items-center gap-2">
                            <span class="font-mono text-[10px] tracking-widest text-[var(--cyan)]">
                              {mod.code}
                            </span>
                            <span class="font-mono text-[10px] px-1.5 py-0.5 rounded bg-white/5 text-[var(--text-muted)] truncate">
                              {mod.badge}
                            </span>
                          </div>
                          <div class="font-bold text-sm sm:text-base truncate mt-0.5">{mod.title}</div>
                          <div class="text-xs text-[var(--text-muted)] truncate">{mod.subtitle}</div>
                        </div>
                        <span
                          class={`font-mono text-xs shrink-0 ${
                            isSelected() ? "text-[var(--emerald)]" : "text-[var(--text-dim)]"
                          }`}
                        >
                          {isSelected() ? "● LIVE" : "→"}
                        </span>
                      </button>
                    );
                  }}
                </For>
              </div>

              {/* Right: Live Oscilloscope & Signal Chain Inspector */}
              <div class="lg:col-span-6 min-w-0">
                <div class="hardware-panel rounded-3xl p-5 sm:p-7 h-full flex flex-col justify-between gap-5">
                  <div>
                    <div class="flex items-center justify-between gap-3">
                      <span class="font-mono text-xs tracking-[0.14em] text-[var(--emerald)]">
                        {activeModule().code} · ACTIVE INSPECTOR
                      </span>
                      <span class="font-mono text-[11px] px-2.5 py-1 rounded-full border border-[var(--cyan)]/30 bg-[var(--cyan)]/10 text-[var(--cyan)]">
                        {activeModule().badge}
                      </span>
                    </div>

                    <h3 id="patchbay-active-title" class="mt-3 text-2xl sm:text-3xl font-bold tracking-tight">
                      {activeModule().title}
                    </h3>
                    <p class="mt-3 text-sm sm:text-base text-[var(--text-muted)] leading-relaxed">
                      {activeModule().summary}
                    </p>

                    {/* Live Oscilloscope Synced to EQ */}
                    <div class="mt-5">
                      <div class="flex justify-between font-mono text-[10px] tracking-widest text-[var(--text-dim)] mb-1.5">
                        <span>REAL-TIME SIGNAL MONITOR</span>
                        <span>48 kHz · LOCK-FREE RING</span>
                      </div>
                      <OscilloscopeCanvas
                        accent={() => activeModule().accent}
                        bass={bass}
                        mid={mid}
                        air={air}
                        theme={theme}
                      />
                    </div>
                  </div>

                  {/* Signal Chain & Verified Metrics */}
                  <div class="space-y-4">
                    <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                      <For each={activeModule().chain}>
                        {(step, i) => (
                          <>
                            <span class="px-2.5 py-1 rounded-lg border border-[var(--border)] bg-white/[0.03]">
                              {step}
                            </span>
                            <Show when={i() < activeModule().chain.length - 1}>
                              <span class="text-[var(--text-dim)]">→</span>
                            </Show>
                          </>
                        )}
                      </For>
                    </div>

                    <div class="grid grid-cols-3 gap-2.5 pt-3 border-t border-[var(--border)]">
                      <For each={activeModule().metrics}>
                        {(m) => (
                          <div class="p-3 rounded-xl border border-[var(--border)] bg-white/[0.02] min-w-0">
                            <div class="font-mono text-[10px] text-[var(--text-dim)] truncate">
                              {m.label}
                            </div>
                            <div class="font-mono text-xs sm:text-sm font-bold text-[var(--text)] mt-0.5 truncate">
                              {m.value}
                            </div>
                          </div>
                        )}
                      </For>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* STAGE 3: 3D-TILTED REAL HARDWARE SCREENSHOT SHOWCASE (ALL 11 REAL ASSETS) */}
        <section id="showcase" class="py-20 px-4 sm:px-6">
          <div class="mx-auto max-w-6xl">
            <div class="flex flex-col sm:flex-row sm:items-end justify-between gap-4 mb-8">
              <div>
                <div class="font-mono text-xs tracking-[0.16em] text-[var(--cyan)]">
                  03 · REAL INTERFACE · ZERO MOCKUPS
                </div>
                <h2 class="mt-2 text-3xl sm:text-5xl font-bold tracking-[-0.035em]">
                  Studio hardware on every screen.
                </h2>
              </div>

              <div class="inline-flex p-1 rounded-2xl hardware-glass self-start">
                <button
                  type="button"
                  data-gallery-tab="desktop"
                  onClick={() => setGalleryTab("desktop")}
                  class={`px-4 py-2 rounded-xl font-mono text-xs font-bold cursor-pointer transition ${
                    galleryTab() === "desktop"
                      ? "bg-gradient-to-r from-[#34d399] to-[#38bdf8] text-[#041218]"
                      : "text-[var(--text-muted)] hover:text-[var(--text)]"
                  }`}
                >
                  Desktop (4)
                </button>
                <button
                  type="button"
                  data-gallery-tab="android"
                  onClick={() => setGalleryTab("android")}
                  class={`px-4 py-2 rounded-xl font-mono text-xs font-bold cursor-pointer transition ${
                    galleryTab() === "android"
                      ? "bg-gradient-to-r from-[#34d399] to-[#38bdf8] text-[#041218]"
                      : "text-[var(--text-muted)] hover:text-[var(--text)]"
                  }`}
                >
                  Android (7)
                </button>
              </div>
            </div>

            <div class="hardware-panel rounded-3xl p-4 sm:p-6">
              <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 items-center">
                {/* 3D Perspective Viewport */}
                <div class="lg:col-span-8 stage-perspective min-w-0">
                  <button
                    id="stage-zoom-trigger"
                    type="button"
                    onClick={() => setLightboxShot(activeShot())}
                    class="stage-tilt w-full block rounded-2xl overflow-hidden border border-[var(--border-strong)] bg-[#060a13] cursor-zoom-in text-left"
                  >
                    <div class="px-4 py-2.5 border-b border-white/10 flex items-center justify-between text-[11px] font-mono text-slate-400">
                      <div class="flex items-center gap-1.5">
                        <span class="w-2.5 h-2.5 rounded-full bg-slate-600" />
                        <span class="w-2.5 h-2.5 rounded-full bg-slate-600" />
                        <span class="w-2.5 h-2.5 rounded-full bg-slate-600" />
                      </div>
                      <span class="truncate">{activeShot().badge}</span>
                      <span class="text-emerald-400">CLICK TO ZOOM ⤢</span>
                    </div>
                    <div class="p-3 sm:p-4 flex items-center justify-center bg-[#050810] min-h-[280px] sm:min-h-[420px]">
                      <img
                        id="showcase-stage-img"
                        src={activeShot().src}
                        alt={activeShot().title}
                        class={
                          galleryTab() === "desktop"
                            ? "w-full max-h-[440px] object-contain rounded-lg"
                            : "max-h-[440px] w-auto object-contain rounded-[24px] border-4 border-slate-800 shadow-2xl"
                        }
                      />
                    </div>
                  </button>
                </div>

                {/* Metadata + Scrubber Deck */}
                <div class="lg:col-span-4 flex flex-col justify-between gap-5 min-w-0">
                  <div>
                    <span class="font-mono text-[11px] tracking-[0.14em] text-[var(--emerald)]">
                      {activeShot().badge}
                    </span>
                    <h3 id="showcase-stage-title" class="mt-2 text-2xl font-bold tracking-tight">
                      {activeShot().title}
                    </h3>
                    <p class="mt-2.5 text-sm text-[var(--text-muted)] leading-relaxed">
                      {activeShot().caption}
                    </p>
                    <button
                      id="inspect-fullscreen-btn"
                      type="button"
                      onClick={() => setLightboxShot(activeShot())}
                      class="mt-4 px-4 py-2 rounded-xl border border-[var(--border-strong)] hover:border-[var(--emerald)] font-mono text-xs cursor-pointer transition"
                    >
                      Inspect Fullscreen ⤢
                    </button>
                  </div>

                  {/* Tactile Filmstrip Selector */}
                  <div class="grid grid-cols-2 gap-2 max-h-64 overflow-y-auto thin-scroll pr-1">
                    <For each={activeShots()}>
                      {(shot, idx) => {
                        const isActive = () => activeShot().id === shot.id;
                        return (
                          <button
                            type="button"
                            data-shot-id={shot.id}
                            onClick={() =>
                              galleryTab() === "desktop"
                                ? setDesktopIdx(idx())
                                : setAndroidIdx(idx())
                            }
                            class={`p-2 rounded-xl border text-left flex items-center gap-2 cursor-pointer transition min-w-0 ${
                              isActive()
                                ? "border-[var(--emerald)] bg-[var(--emerald)]/15"
                                : "border-[var(--border)] bg-white/[0.02] hover:border-[var(--border-strong)]"
                            }`}
                          >
                            <img
                              src={shot.src}
                              alt=""
                              class="w-10 h-10 object-cover rounded-lg shrink-0 bg-black/40"
                            />
                            <div class="min-w-0">
                              <div class="text-xs font-bold truncate">{shot.label}</div>
                              <div class="text-[10px] text-[var(--text-muted)] truncate">
                                {shot.short}
                              </div>
                            </div>
                          </button>
                        );
                      }}
                    </For>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* STAGE 4: ALL-SYSTEMS RELEASE CARTRIDGE DOCK */}
        <section id="download" class="py-20 px-4 sm:px-6">
          <div class="mx-auto max-w-6xl">
            <div class="flex flex-col md:flex-row md:items-end justify-between gap-4 mb-8">
              <div>
                <div class="font-mono text-xs tracking-[0.16em] text-[var(--emerald)]">
                  04 · ALL-SYSTEMS DIRECT DOWNLOADS
                </div>
                <h2 class="mt-2 text-3xl sm:text-5xl font-bold tracking-[-0.035em]">
                  Download AudioShare Ultra.
                </h2>
              </div>
              <a
                href={releasePageUrl()}
                target="_blank"
                rel="noopener noreferrer"
                class="font-mono text-xs text-[var(--cyan)] hover:underline"
              >
                {releaseTag()} · View Full Release Notes ↗
              </a>
            </div>

            <div class="hardware-panel rounded-3xl p-5 sm:p-7">
              {/* OS Cartridge Tabs */}
              <div class="flex flex-wrap items-center justify-between gap-4 pb-5 border-b border-[var(--border)]">
                <div class="flex flex-wrap gap-2">
                  <For each={["windows", "linux", "android"] as OSId[]}>
                    {(os) => (
                      <button
                        type="button"
                        data-os-tab={os}
                        onClick={() => setSelectedOS(os)}
                        class={`px-4 py-2.5 rounded-xl border font-semibold text-sm flex items-center gap-2 cursor-pointer transition ${
                          selectedOS() === os
                            ? "border-[var(--emerald)] bg-[var(--emerald)]/15 text-[var(--text)]"
                            : "border-[var(--border)] text-[var(--text-muted)] hover:border-[var(--border-strong)]"
                        }`}
                      >
                        <span>{PLATFORM_DOWNLOADS[os].label}</span>
                        <Show when={os === detectedOS}>
                          <span class="font-mono text-[10px] px-2 py-0.5 rounded-full bg-[var(--emerald)] text-[#041218] font-bold">
                            Detected
                          </span>
                        </Show>
                      </button>
                    )}
                  </For>
                </div>
                <div class="font-mono text-xs text-[var(--text-muted)]">{releaseMeta()}</div>
              </div>

              <p class="mt-4 text-sm text-[var(--text-muted)]">{activePlatform().subtitle}</p>

              {/* Release Artifact Cartridges */}
              <div class="mt-5 grid grid-cols-1 md:grid-cols-3 gap-4">
                <For each={activePlatform().artifacts}>
                  {(art) => {
                    const live = () => hydratedAssets()[art.slot];
                    return (
                      <div
                        class={`p-5 rounded-2xl border flex flex-col justify-between gap-4 min-w-0 ${
                          art.primary
                            ? "border-[var(--emerald)]/60 bg-[var(--emerald)]/[0.06]"
                            : "border-[var(--border)] bg-white/[0.02]"
                        }`}
                      >
                        <div>
                          <div class="flex items-center justify-between gap-2 font-mono text-[10px]">
                            <span class="px-2 py-0.5 rounded bg-[var(--cyan)]/15 text-[var(--cyan)] truncate">
                              {art.tag}
                            </span>
                            <span class="text-[var(--text-dim)] shrink-0">
                              {live()?.size || art.format}
                            </span>
                          </div>
                          <h3 class="mt-3 text-lg font-bold">{art.title}</h3>
                          <p class="mt-1.5 text-xs text-[var(--text-muted)] leading-relaxed">
                            {art.desc}
                          </p>
                          <div class="mt-3 px-2.5 py-1.5 rounded-lg bg-black/25 border border-[var(--border)] font-mono text-[11px] text-[var(--text-muted)] truncate">
                            {live()?.name || art.defaultFile}
                          </div>
                        </div>

                        <a
                          href={live()?.url || RELEASES_LATEST_URL}
                          target="_blank"
                          rel="noopener noreferrer"
                          class={`w-full py-2.5 px-4 rounded-xl font-bold text-xs text-center transition ${
                            art.primary
                              ? ""
                              : "border border-[var(--border-strong)] hover:border-[var(--emerald)]"
                          }`}
                          style={
                            art.primary
                              ? {
                                  background:
                                    theme() === "dark"
                                      ? "linear-gradient(135deg, #34d399 0%, #38bdf8 100%)"
                                      : "linear-gradient(135deg, #059669 0%, #0284c7 100%)",
                                  color: theme() === "dark" ? "#041218" : "#ffffff",
                                }
                              : undefined
                          }
                        >
                          {art.cta}
                        </a>
                      </div>
                    );
                  }}
                </For>
              </div>

              {/* Copyable Install & Verification Commands */}
              <div class="mt-6 grid grid-cols-1 md:grid-cols-2 gap-3">
                <For each={activePlatform().commands}>
                  {(c) => (
                    <div class="p-3.5 rounded-2xl border border-[var(--border)] bg-black/25 min-w-0">
                      <div class="flex items-center justify-between gap-2 mb-1.5">
                        <span class="font-mono text-[10px] tracking-wider text-[var(--text-dim)]">
                          {c.label}
                        </span>
                        <button
                          type="button"
                          data-copy-btn={c.id}
                          onClick={() => copyCommand(c.id, c.cmd)}
                          class="px-2.5 py-1 rounded-lg border border-[var(--border)] hover:border-[var(--emerald)] font-mono text-[11px] cursor-pointer transition"
                        >
                          {copiedId() === c.id ? "Copied!" : "Copy"}
                        </button>
                      </div>
                      <pre class="overflow-x-auto thin-scroll font-mono text-xs text-[var(--emerald)] m-0 pb-1">
                        <code>{c.cmd}</code>
                      </pre>
                    </div>
                  )}
                </For>
              </div>
            </div>
          </div>
        </section>
      </main>

      {/* Architectural Footer */}
      <footer class="relative z-10 border-t border-[var(--border)] py-8 px-4 sm:px-6 hardware-glass">
        <div class="mx-auto max-w-6xl flex flex-col sm:flex-row items-center justify-between gap-4 text-xs text-[var(--text-muted)]">
          <div class="flex items-center gap-2.5">
            <img src={BRAND_ICON} alt="" width="24" height="24" />
            <span>
              <strong class="text-[var(--text)]">AudioShare Ultra</strong> · Pure-Rust Real-Time Audio Bridge · GPL-3.0-only
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-4 font-mono">
            <a href={`https://github.com/${REPO}`} target="_blank" rel="noopener noreferrer" class="hover:text-[var(--text)]">
              GitHub
            </a>
            <a href={RELEASES_LATEST_URL} target="_blank" rel="noopener noreferrer" class="hover:text-[var(--text)]">
              Releases
            </a>
            <a href={`https://github.com/${REPO}/blob/main/docs/quick-start.md`} target="_blank" rel="noopener noreferrer" class="hover:text-[var(--text)]">
              Quick Start
            </a>
            <a href={`https://github.com/${REPO}/blob/main/docs/architecture.md`} target="_blank" rel="noopener noreferrer" class="hover:text-[var(--text)]">
              Architecture
            </a>
          </div>
        </div>
      </footer>

      {/* Fullscreen Lightbox Modal */}
      <Show when={lightboxShot()}>
        {(shot) => (
          <div
            id="lightbox"
            role="dialog"
            aria-modal="true"
            class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/80 backdrop-blur-md"
            onClick={(e) => {
              if (e.target === e.currentTarget) setLightboxShot(null);
            }}
          >
            <div class="hardware-panel rounded-3xl max-w-5xl w-full max-h-[90vh] flex flex-col overflow-hidden">
              <div class="px-5 py-4 border-b border-[var(--border)] flex items-center justify-between gap-4">
                <div class="min-w-0">
                  <h3 class="font-bold text-base sm:text-lg truncate">{shot().title}</h3>
                  <p class="text-xs text-[var(--text-muted)] truncate">{shot().caption}</p>
                </div>
                <button
                  id="lightbox-close"
                  type="button"
                  onClick={() => setLightboxShot(null)}
                  aria-label="Close fullscreen preview"
                  class="h-9 w-9 rounded-xl border border-[var(--border)] hover:border-[var(--emerald)] flex items-center justify-center cursor-pointer shrink-0"
                >
                  ✕
                </button>
              </div>
              <div class="p-4 overflow-auto flex items-center justify-center bg-[#04070e]">
                <img
                  src={shot().src}
                  alt={shot().title}
                  class="max-h-[74vh] w-auto object-contain rounded-xl"
                />
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
