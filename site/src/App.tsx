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
      <circle cx="10" cy="10" r="3.5" stroke="currentColor" stroke-width="1.7" />
      <path
        d="M10 2.5v2M10 15.5v2M2.5 10h2M15.5 10h2M4.7 4.7l1.4 1.4M13.9 13.9l1.4 1.4M15.3 4.7l-1.4 1.4M6.1 13.9l-1.4 1.4"
        stroke="currentColor"
        stroke-width="1.6"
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
        stroke-width="1.7"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  );
}

function DownloadGlyph() {
  return (
    <svg viewBox="0 0 20 20" fill="none" aria-hidden="true" class="w-4 h-4 shrink-0">
      <path
        d="M10 3.5v9m0 0l-3.5-3.5M10 12.5l3.5-3.5M4 15.5h12"
        stroke="currentColor"
        stroke-width="1.85"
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

  // Sync theme to document root, meta theme-color, and localStorage (SolidJS v2 2-arg createEffect)
  createEffect(
    () => theme(),
    (t) => {
      document.documentElement.setAttribute("data-theme", t);
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta) meta.setAttribute("content", t === "dark" ? "#07090C" : "#F6F4EF");
      try {
        window.localStorage.setItem("audioshare-theme", t);
      } catch {
        // ignore storage restrictions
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
        .catch(() => {
          // Silent fallback to RELEASES_PAGE
        });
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

  const liveCodec = createMemo(() => {
    if (preset() === "audiophile") return "24-bit LPC Lossless";
    if (preset() === "gaming") return "Opus RLD 2.5 ms";
    return usbPlugged() ? "16-bit LPC + Opus" : "Smart Auto Adaptive";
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
        ? "USB ADB / Tethering locked — back to sub-17 ms wired path"
        : "Cord pulled — Warm-Standby handed off seamlessly to 5 GHz Wi-Fi (0 drops)"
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

  const modCodec = PATCHBAY_MODULES[0];
  const modUsb = PATCHBAY_MODULES[1];
  const modMic = PATCHBAY_MODULES[2];
  const modDsp = PATCHBAY_MODULES[3];
  const modSonar = PATCHBAY_MODULES[4];
  const modSec = PATCHBAY_MODULES[5];

  return (
    <div class="min-h-[100svh] flex flex-col hero-atmosphere">
      {/* Floating Acoustic Pill Navigation */}
      <header class="sticky top-0 z-30 px-3 sm:px-6 pt-3 pb-2 safe-top">
        <div class="max-w-6xl mx-auto atelier-nav rounded-full px-3.5 sm:px-5 py-2 flex items-center justify-between gap-2">
          <a href="#top" class="flex items-center gap-2.5 min-w-0">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra logo"
              class="w-8 h-8 rounded-full shrink-0 bg-[#0A0D12] p-1 border border-[var(--border-line)]"
            />
            <span class="font-display font-bold text-sm sm:text-base text-[var(--text-ink)] truncate">
              AudioShare Ultra
            </span>
          </a>

          <nav aria-label="Primary navigation" class="hidden md:flex items-center gap-6 text-sm font-medium text-[var(--text-muted)]">
            <a href="#features" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Features
            </a>
            <a href="#screenshots" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Interfaces
            </a>
            <a href="#download" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              Download
            </a>
            <a href={REPO_URL} target="_blank" rel="noreferrer" class="hover:text-[var(--text-ink)] transition-colors duration-150">
              GitHub
            </a>
          </nav>

          <div class="flex items-center gap-2 shrink-0">
            <button
              type="button"
              onClick={() => setTheme(theme() === "dark" ? "light" : "dark")}
              aria-label={theme() === "dark" ? "Switch to light mode" : "Switch to dark mode"}
              class="pill-toggle inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-[var(--bg-surface-elevated)] text-[var(--text-ink)] border border-[var(--border-line)] cursor-pointer"
            >
              <Show when={theme() === "dark"} fallback={<MoonGlyph />}>
                <SunGlyph />
              </Show>
              <span class="hidden sm:inline">{theme() === "dark" ? "Light" : "Dark"}</span>
            </button>

            <a
              href="#download"
              class="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold cta-primary"
            >
              <DownloadGlyph />
              <span>Download</span>
            </a>
          </div>
        </div>
      </header>

      <main id="top" class="flex-1">
        {/* HERO: EDITORIAL KINETIC ACOUSTIC STAGE */}
        <section class="max-w-6xl mx-auto px-4 sm:px-6 pt-5 sm:pt-8 pb-10 sm:pb-14">
          <div class="grid grid-cols-1 lg:grid-cols-12 gap-6 lg:gap-8 items-center">
            {/* Left: Crisp Marketing Headline & Zero-Friction OS Download Bar */}
            <div class="lg:col-span-5 space-y-5 min-w-0">
              <div class="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-[var(--bg-surface)] border border-[var(--border-line)] text-xs font-mono text-[var(--text-muted)]">
                <span class="w-2 h-2 rounded-full bg-[var(--accent-primary)] shrink-0" aria-hidden="true" />
                <span>Pure Rust · GPL-3.0 · {releaseTag()}</span>
              </div>

              <h1 class="text-4xl sm:text-5xl lg:text-[3.35rem] font-extrabold leading-[1.03] text-[var(--text-ink)]">
                Studio sound, untethered.
              </h1>

              <p class="text-base sm:text-[17px] leading-relaxed text-[var(--text-muted)]">
                Turn your Android phone into a{" "}
                <strong class="font-semibold text-[var(--text-ink)]">sub-17 ms wired monitor</strong>{" "}
                over USB ADB or zero-ADB USB Tethering—with automatic Wi-Fi failover, 24-bit
                lossless audio, and a pure-Rust RNNoise PC microphone.
              </p>

              {/* Effortless 1-Click OS Download Block */}
              <div class="space-y-3 pt-1">
                <div class="flex flex-wrap items-center gap-2.5">
                  <a
                    href={heroDownload().resolved.url}
                    target="_blank"
                    rel="noreferrer"
                    class="inline-flex items-center justify-center gap-2 px-5 py-3 rounded-full text-sm font-bold cta-primary"
                  >
                    <DownloadGlyph />
                    <span>{heroDownload().artifact.cta}</span>
                  </a>
                  <a
                    href="#download"
                    class="inline-flex items-center justify-center px-4 py-3 rounded-full text-sm font-semibold cta-ghost"
                  >
                    All Packages
                  </a>
                </div>

                {/* Quick OS Switcher Pills right under CTA */}
                <div class="flex flex-wrap items-center gap-1.5 text-xs">
                  <span class="text-[var(--text-muted)] mr-1">System:</span>
                  <For each={(["windows", "linux", "android"] as OSId[])}>
                    {(os) => {
                      const active = () => selectedOS() === os;
                      return (
                        <button
                          type="button"
                          onClick={() => setSelectedOS(os)}
                          class={`pill-toggle px-2.5 py-1 rounded-full font-medium cursor-pointer border ${
                            active()
                              ? "bg-[var(--text-ink)] text-[var(--bg-canvas)] border-transparent"
                              : "bg-[var(--bg-surface)] text-[var(--text-muted)] border-[var(--border-line)] hover:text-[var(--text-ink)]"
                          }`}
                        >
                          {PLATFORM_DOWNLOADS[os].label}
                        </button>
                      );
                    }}
                  </For>
                  <span class="font-mono text-[11px] text-[var(--text-subtle)] ml-1">
                    Zero accounts · Zero kernel drivers
                  </span>
                </div>
              </div>

              {/* 3 High-Impact Proof Numbers */}
              <div class="grid grid-cols-3 gap-3 pt-2 border-t border-[var(--border-line)]">
                <div>
                  <div class="font-mono text-lg sm:text-xl font-bold text-[var(--text-ink)] tabular-nums">
                    &lt; 17 ms
                  </div>
                  <div class="text-xs text-[var(--text-muted)]">USB ADB &amp; Tether</div>
                </div>
                <div>
                  <div class="font-mono text-lg sm:text-xl font-bold text-[var(--text-ink)] tabular-nums">
                    24-bit
                  </div>
                  <div class="text-xs text-[var(--text-muted)]">Lossless LPC + Opus</div>
                </div>
                <div>
                  <div class="font-mono text-lg sm:text-xl font-bold text-[var(--text-ink)] tabular-nums">
                    11 Proofs
                  </div>
                  <div class="text-xs text-[var(--text-muted)]">Kani + 1,100+ Tests</div>
                </div>
              </div>
            </div>

            {/* Right: Interactive 3D GLSL Acoustic Sculpture Stage */}
            <div class="lg:col-span-7 min-w-0">
              <div class="atelier-card rounded-3xl overflow-hidden flex flex-col">
                {/* Live Acoustic Telemetry Header */}
                <div class="px-4 sm:px-5 py-3 border-b border-[var(--border-line)] flex flex-wrap items-center justify-between gap-2 text-xs font-mono">
                  <div class="flex items-center gap-2 min-w-0">
                    <span
                      class="w-2.5 h-2.5 rounded-full shrink-0"
                      style={{
                        "background-color": usbPlugged()
                          ? "var(--accent-secondary)"
                          : "var(--accent-primary)",
                      }}
                      aria-hidden="true"
                    />
                    <span class="font-semibold text-[var(--text-ink)] truncate">
                      {usbPlugged() ? "USB ADB / Tethering Active" : "5 GHz Wi-Fi Warm-Standby"}
                    </span>
                  </div>
                  <div class="flex items-center gap-3 tabular-nums">
                    <span class="text-[var(--text-muted)] hidden sm:inline">{liveCodec()}</span>
                    <span class="font-bold text-[var(--accent-primary)]">{liveLatency()}</span>
                  </div>
                </div>

                {/* Live Three.js Custom GLSL Ribbon Stage */}
                <div class="relative h-[270px] sm:h-[330px] w-full overflow-hidden">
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
                  <div class="pointer-events-none absolute top-3 left-4 right-4 flex items-center justify-between gap-2 font-mono text-[10px] text-[var(--text-muted)]">
                    <span class="truncate">PC · WASAPI / PIPEWIRE</span>
                    <span class="truncate text-right">ANDROID · AAUDIO MMAP</span>
                  </div>
                  <div class="pointer-events-none absolute bottom-3 left-4 right-4 flex items-center justify-between gap-2 font-mono text-[10px] text-[var(--text-muted)]">
                    <span class="truncate">{activeDirection().label}</span>
                    <span class="truncate text-right">{activePreset().label} · {activePreset().tag}</span>
                  </div>
                </div>

                {/* Failover Status Notice */}
                <Show when={failoverNote()}>
                  {(msg) => (
                    <div
                      role="status"
                      aria-live="polite"
                      class="px-4 py-2 border-t border-[var(--border-line)] bg-[var(--bg-surface-elevated)] font-mono text-[11px] flex items-center justify-between gap-2"
                    >
                      <span class="text-[var(--accent-signal)] font-semibold">{msg()}</span>
                      <button
                        type="button"
                        onClick={() => setFailoverNote(null)}
                        class="text-[var(--text-muted)] hover:text-[var(--text-ink)] cursor-pointer shrink-0"
                      >
                        Dismiss
                      </button>
                    </div>
                  )}
                </Show>

                {/* Interactive Acoustic Control Dock */}
                <div class="p-3.5 sm:p-4 border-t border-[var(--border-line)] bg-[var(--bg-surface-elevated)]/60 flex flex-col gap-3">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    {/* Stream Feel Segmented Control */}
                    <div class="inline-flex flex-wrap gap-1.5" role="group" aria-label="Stream Feel presets">
                      <For each={(["balanced", "gaming", "audiophile"] as PresetId[])}>
                        {(id) => {
                          const isActive = () => preset() === id;
                          return (
                            <button
                              type="button"
                              aria-pressed={isActive() ? "true" : "false"}
                              onClick={() => setPreset(id)}
                              class={`pill-toggle px-3 py-1.5 rounded-full text-xs font-semibold cursor-pointer border ${
                                isActive()
                                  ? "bg-[var(--text-ink)] text-[var(--bg-canvas)] border-transparent"
                                  : "bg-[var(--bg-surface)] text-[var(--text-muted)] border-[var(--border-line)] hover:text-[var(--text-ink)]"
                              }`}
                            >
                              {PRESETS[id].label}
                            </button>
                          );
                        }}
                      </For>
                    </div>

                    {/* Interactive USB Cord-Pull & Direction Triggers */}
                    <div class="flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        onClick={toggleUsb}
                        class="pill-toggle px-3 py-1.5 rounded-full text-xs font-semibold cursor-pointer border border-[var(--accent-signal)] bg-[var(--bg-surface)] text-[var(--text-ink)]"
                      >
                        {usbPlugged() ? "Simulate USB Unplug" : "Replug USB Cable"}
                      </button>
                      <button
                        type="button"
                        onClick={cycleDirection}
                        class="pill-toggle px-3 py-1.5 rounded-full text-xs font-semibold cursor-pointer border border-[var(--border-strong)] bg-[var(--bg-surface)] text-[var(--text-ink)]"
                      >
                        {activeDirection().label}
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* FEATURES: EDITORIAL ASYMMETRIC BENTO SHOWCASE */}
        <section id="features" class="max-w-6xl mx-auto px-4 sm:px-6 py-10 sm:py-14 scroll-mt-20">
          <div class="max-w-2xl space-y-2.5 mb-8">
            <h2 class="text-3xl sm:text-4xl font-extrabold text-[var(--text-ink)]">
              Engineered for zero-compromise studio audio
            </h2>
            <p class="text-base text-[var(--text-muted)] leading-relaxed">
              Every pipeline stage is written in lock-free, zero-allocation Rust—giving you wired
              monitor speed, automatic wireless failover, and crystal-clear phone mic capture.
            </p>
          </div>

          <div class="grid grid-cols-1 lg:grid-cols-12 gap-5">
            {/* BENTO 1 (Wide 7 cols): Dual Wired USB (ADB & Zero-ADB Tethering) + Cord-Pull Failover */}
            <article class="lg:col-span-7 atelier-card atelier-card-interactive rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-5">
              <div class="space-y-3">
                <div class="flex items-center justify-between gap-3">
                  <div class="w-11 h-11 rounded-2xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-2 shrink-0">
                    <img src={modUsb.icon} alt="Dual Wired USB icon" class="w-full h-full object-contain" />
                  </div>
                  <span class="font-mono text-xs font-semibold px-3 py-1 rounded-full bg-[var(--bg-surface-elevated)] text-[var(--accent-primary)] border border-[var(--border-line)]">
                    &lt; 17 ms Wired
                  </span>
                </div>
                <h3 class="text-xl sm:text-2xl font-bold text-[var(--text-ink)]">
                  Dual Wired USB + Warm-Standby Failover
                </h3>
                <p class="text-sm sm:text-[15px] leading-relaxed text-[var(--text-muted)]">
                  Plug in via <strong class="text-[var(--text-ink)] font-semibold">zero-ADB USB Tethering UDP</strong>{" "}
                  or <strong class="text-[var(--text-ink)] font-semibold">automatic USB ADB loopback</strong>.
                  Yank the cable mid-song and Warm-Standby hands off to 5 GHz Wi-Fi without dropping
                  your stream.
                </p>
              </div>

              <div class="grid grid-cols-3 gap-2.5 pt-2">
                <For each={modUsb.metrics}>
                  {(m) => (
                    <div class="rounded-2xl bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] px-3 py-2.5 min-w-0">
                      <div class="font-mono text-xs sm:text-sm font-bold text-[var(--text-ink)] truncate tabular-nums">
                        {m.value}
                      </div>
                      <div class="text-[11px] text-[var(--text-muted)] truncate">{m.label}</div>
                    </div>
                  )}
                </For>
              </div>
            </article>

            {/* BENTO 2 (5 cols): 24-bit Lossless LPC + Opus RLD */}
            <article class="lg:col-span-5 atelier-card atelier-card-interactive rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-5">
              <div class="space-y-3">
                <div class="flex items-center justify-between gap-3">
                  <div class="w-11 h-11 rounded-2xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-2 shrink-0">
                    <img src={modCodec.icon} alt="24-bit lossless codec icon" class="w-full h-full object-contain" />
                  </div>
                  <span class="font-mono text-xs font-semibold px-3 py-1 rounded-full bg-[var(--bg-surface-elevated)] text-[var(--accent-secondary)] border border-[var(--border-line)]">
                    0 Heap RT Path
                  </span>
                </div>
                <h3 class="text-xl sm:text-2xl font-bold text-[var(--text-ink)]">
                  24-bit Lossless LPC + Opus RLD
                </h3>
                <p class="text-sm sm:text-[15px] leading-relaxed text-[var(--text-muted)]">
                  {modCodec.summary}
                </p>
              </div>

              <div class="flex flex-wrap gap-2 font-mono text-[11px]">
                <For each={modCodec.metrics}>
                  {(m) => (
                    <span class="px-2.5 py-1 rounded-full bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] text-[var(--text-ink)]">
                      {m.label}: <strong>{m.value}</strong>
                    </span>
                  )}
                </For>
              </div>
            </article>

            {/* BENTO 3 (Wide 7 cols): Interactive Direct-Drag 3-Band EQ & 2D Room Stage */}
            <article class="lg:col-span-7 atelier-card rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-5">
              <div class="flex flex-wrap items-start justify-between gap-3">
                <div class="space-y-1.5 max-w-xl">
                  <div class="flex items-center gap-2.5">
                    <div class="w-9 h-9 rounded-xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-1.5 shrink-0">
                      <img src={modDsp.icon} alt="Studio DSP icon" class="w-full h-full object-contain" />
                    </div>
                    <h3 class="text-xl sm:text-2xl font-bold text-[var(--text-ink)]">
                      Direct-Drag 3-Band EQ &amp; 2D Room Stage
                    </h3>
                  </div>
                  <p class="text-sm text-[var(--text-muted)] leading-relaxed">
                    Sculpt sound live on Android with tactile EQ nodes, Night Mode DRC, Bauer
                    Binaural Crossfeed, True-Peak Limiter, and multi-phone 2D spatial speaker sync.
                  </p>
                </div>
              </div>

              <DirectDragEQ bass={bass} mid={mid} air={air} onChange={handleEqChange} />
            </article>

            {/* BENTO 4 (5 cols): Bidirectional Pure-Rust RNNoise Phone Mic */}
            <article class="lg:col-span-5 atelier-card atelier-card-interactive rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-5">
              <div class="space-y-3">
                <div class="flex items-center justify-between gap-3">
                  <div class="w-11 h-11 rounded-2xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-2 shrink-0">
                    <img src={modMic.icon} alt="RNNoise Phone Mic icon" class="w-full h-full object-contain" />
                  </div>
                  <span class="font-mono text-xs font-semibold px-3 py-1 rounded-full bg-[var(--bg-surface-elevated)] text-[var(--accent-primary)] border border-[var(--border-line)]">
                    &lt; 10 ms Sidetone
                  </span>
                </div>
                <h3 class="text-xl sm:text-2xl font-bold text-[var(--text-ink)]">
                  Bidirectional RNNoise Phone Mic
                </h3>
                <p class="text-sm sm:text-[15px] leading-relaxed text-[var(--text-muted)]">
                  {modMic.summary}
                </p>
              </div>

              <div class="space-y-2">
                <For each={modMic.metrics}>
                  {(m) => (
                    <div class="flex items-center justify-between px-3.5 py-2 rounded-xl bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] text-xs">
                      <span class="text-[var(--text-muted)]">{m.label}</span>
                      <span class="font-mono font-bold text-[var(--text-ink)]">{m.value}</span>
                    </div>
                  )}
                </For>
              </div>
            </article>

            {/* BENTO 5 (6 cols): Acoustic LatencySonar & Per-App Tap */}
            <article class="lg:col-span-6 atelier-card atelier-card-interactive rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-4">
              <div class="flex items-start gap-3.5">
                <div class="w-11 h-11 rounded-2xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-2 shrink-0">
                  <img src={modSonar.icon} alt="Acoustic LatencySonar icon" class="w-full h-full object-contain" />
                </div>
                <div class="space-y-1.5 min-w-0">
                  <h3 class="text-lg sm:text-xl font-bold text-[var(--text-ink)]">
                    {modSonar.title}
                  </h3>
                  <p class="text-sm text-[var(--text-muted)] leading-relaxed">{modSonar.summary}</p>
                </div>
              </div>
              <div class="flex flex-wrap gap-2 font-mono text-[11px]">
                <For each={modSonar.metrics}>
                  {(m) => (
                    <span class="px-2.5 py-1 rounded-full bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] text-[var(--text-ink)]">
                      {m.label}: <strong>{m.value}</strong>
                    </span>
                  )}
                </For>
              </div>
            </article>

            {/* BENTO 6 (6 cols): ChaCha20-Poly1305 & 11 Kani Formal Proofs */}
            <article class="lg:col-span-6 atelier-card atelier-card-interactive rounded-3xl p-5 sm:p-7 flex flex-col justify-between gap-4">
              <div class="flex items-start gap-3.5">
                <div class="w-11 h-11 rounded-2xl bg-[#0A0D12] border border-[var(--border-line)] flex items-center justify-center p-2 shrink-0">
                  <img src={modSec.icon} alt="ChaCha20 encryption and QR icon" class="w-full h-full object-contain" />
                </div>
                <div class="space-y-1.5 min-w-0">
                  <h3 class="text-lg sm:text-xl font-bold text-[var(--text-ink)]">
                    {modSec.title}
                  </h3>
                  <p class="text-sm text-[var(--text-muted)] leading-relaxed">{modSec.summary}</p>
                </div>
              </div>
              <div class="flex flex-wrap gap-2 font-mono text-[11px]">
                <For each={modSec.metrics}>
                  {(m) => (
                    <span class="px-2.5 py-1 rounded-full bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] text-[var(--text-ink)]">
                      {m.label}: <strong>{m.value}</strong>
                    </span>
                  )}
                </For>
              </div>
            </article>
          </div>
        </section>

        {/* INTERFACES: ALL 11 REAL SCREENSHOTS */}
        <section id="screenshots" class="max-w-6xl mx-auto px-4 sm:px-6 py-10 sm:py-14 scroll-mt-20">
          <div class="flex flex-wrap items-end justify-between gap-4 mb-7">
            <div class="space-y-2 max-w-xl">
              <h2 class="text-3xl sm:text-4xl font-extrabold text-[var(--text-ink)]">
                Built for desktop &amp; Android
              </h2>
              <p class="text-base text-[var(--text-muted)]">
                Real, unretouched screenshots from Studio Console v4 and the Jetpack Compose
                Android app. Click any screen to inspect full-size.
              </p>
            </div>

            <div
              class="inline-flex p-1 rounded-full bg-[var(--bg-surface)] border border-[var(--border-line)] gap-1"
              role="tablist"
              aria-label="App interface screenshots"
            >
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "desktop" ? "true" : "false"}
                onClick={() => {
                  setGalleryTab("desktop");
                  setSelectedShotIdx(0);
                }}
                class={`pill-toggle px-4 py-2 rounded-full text-xs sm:text-sm font-semibold cursor-pointer ${
                  galleryTab() === "desktop"
                    ? "bg-[var(--text-ink)] text-[var(--bg-canvas)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                }`}
              >
                Desktop Console (4)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={galleryTab() === "android" ? "true" : "false"}
                onClick={() => {
                  setGalleryTab("android");
                  setSelectedShotIdx(0);
                }}
                class={`pill-toggle px-4 py-2 rounded-full text-xs sm:text-sm font-semibold cursor-pointer ${
                  galleryTab() === "android"
                    ? "bg-[var(--text-ink)] text-[var(--bg-canvas)]"
                    : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                }`}
              >
                Android App (7)
              </button>
            </div>
          </div>

          <div class="grid grid-cols-1 lg:grid-cols-12 gap-5 items-start">
            {/* Main Stage */}
            <div class="lg:col-span-8 atelier-card rounded-3xl overflow-hidden">
              <div class="px-5 py-3.5 border-b border-[var(--border-line)] flex items-center justify-between gap-2">
                <div class="font-display font-bold text-sm sm:text-base text-[var(--text-ink)] truncate">
                  {currentShot().title}
                </div>
                <button
                  type="button"
                  onClick={() => setLightboxShot(currentShot())}
                  class="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-mono bg-[var(--bg-surface-elevated)] text-[var(--text-ink)] border border-[var(--border-line)] cursor-pointer shrink-0 hover:border-[var(--border-strong)]"
                >
                  <ExpandGlyph />
                  <span>Full View</span>
                </button>
              </div>

              <button
                type="button"
                onClick={() => setLightboxShot(currentShot())}
                aria-label={`Inspect ${currentShot().title} full screen`}
                class="w-full bg-[#0A0D12] p-4 sm:p-6 flex items-center justify-center cursor-zoom-in"
              >
                <img
                  src={currentShot().src}
                  alt={currentShot().title}
                  class={
                    galleryTab() === "desktop"
                      ? "w-full max-h-[430px] object-contain rounded-xl border border-white/10"
                      : "max-h-[450px] w-auto object-contain rounded-2xl border border-white/10"
                  }
                />
              </button>

              <div class="px-5 py-3.5 border-t border-[var(--border-line)] text-sm text-[var(--text-muted)] leading-relaxed">
                {currentShot().caption}
              </div>
            </div>

            {/* Filmstrip Selector */}
            <div class="lg:col-span-4 grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-1 gap-2.5">
              <For each={activeShots()}>
                {(shot, index) => {
                  const isSelected = () => selectedShotIdx() === index();
                  return (
                    <button
                      type="button"
                      aria-pressed={isSelected() ? "true" : "false"}
                      onClick={() => setSelectedShotIdx(index())}
                      class={`pill-toggle p-2.5 rounded-2xl border text-left cursor-pointer flex items-center gap-3 ${
                        isSelected()
                          ? "bg-[var(--text-ink)] text-[var(--bg-canvas)] border-transparent"
                          : "bg-[var(--bg-surface)] text-[var(--text-ink)] border-[var(--border-line)] hover:border-[var(--border-strong)]"
                      }`}
                    >
                      <img
                        src={shot.src}
                        alt={`${shot.label} preview`}
                        class="w-12 h-10 rounded-lg object-cover shrink-0 bg-[#0A0D12] border border-white/10"
                      />
                      <div class="min-w-0">
                        <div class="font-display font-bold text-xs sm:text-sm truncate">
                          {shot.label}
                        </div>
                        <div
                          class={`text-[11px] truncate ${
                            isSelected() ? "opacity-80" : "text-[var(--text-muted)]"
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

        {/* EFFORTLESS 3-OS DOWNLOAD HUB */}
        <section id="download" class="max-w-6xl mx-auto px-4 sm:px-6 py-10 sm:py-16 scroll-mt-20">
          <div class="atelier-card rounded-3xl p-5 sm:p-8 lg:p-10 space-y-7">
            <div class="flex flex-wrap items-end justify-between gap-4">
              <div class="space-y-2 max-w-2xl">
                <h2 class="text-3xl sm:text-4xl font-extrabold text-[var(--text-ink)]">
                  Download AudioShare Ultra
                </h2>
                <p class="text-sm sm:text-base text-[var(--text-muted)]">
                  {activePlatform().subtitle}
                </p>
              </div>

              <div
                class="inline-flex p-1 rounded-full bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] gap-1"
                role="tablist"
                aria-label="Download platform tabs"
              >
                <For each={(["windows", "linux", "android"] as OSId[])}>
                  {(os) => {
                    const isActive = () => selectedOS() === os;
                    return (
                      <button
                        type="button"
                        role="tab"
                        aria-selected={isActive() ? "true" : "false"}
                        onClick={() => setSelectedOS(os)}
                        class={`pill-toggle px-4 py-2 rounded-full text-xs sm:text-sm font-semibold cursor-pointer ${
                          isActive()
                            ? "bg-[var(--text-ink)] text-[var(--bg-canvas)]"
                            : "text-[var(--text-muted)] hover:text-[var(--text-ink)]"
                        }`}
                      >
                        {PLATFORM_DOWNLOADS[os].label}
                        <Show when={os === detectedOS}>
                          <span class="ml-1.5 text-[10px] opacity-80">●</span>
                        </Show>
                      </button>
                    );
                  }}
                </For>
              </div>
            </div>

            {/* Direct Download Cards */}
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
                    <div class="rounded-2xl bg-[var(--bg-surface-elevated)] border border-[var(--border-line)] p-5 flex flex-col justify-between gap-5 min-w-0">
                      <div class="space-y-2.5 min-w-0">
                        <div class="flex items-center justify-between gap-2">
                          <span class="font-mono text-[11px] font-semibold px-2.5 py-0.5 rounded-full bg-[var(--bg-surface)] border border-[var(--border-line)] text-[var(--text-ink)]">
                            {artifact.format}
                          </span>
                          <Show when={resolved().sizeLabel}>
                            <span class="font-mono text-[11px] text-[var(--text-muted)] tabular-nums">
                              {resolved().sizeLabel}
                            </span>
                          </Show>
                        </div>
                        <h3 class="text-lg font-bold text-[var(--text-ink)]">{artifact.title}</h3>
                        <p class="text-sm text-[var(--text-muted)] leading-relaxed">
                          {artifact.desc}
                        </p>
                        <div class="font-mono text-[11px] text-[var(--text-subtle)] break-all">
                          {resolved().fileName}
                        </div>
                      </div>

                      <a
                        href={resolved().url}
                        target="_blank"
                        rel="noreferrer"
                        class={`inline-flex items-center justify-center gap-2 px-4 py-2.5 rounded-full text-sm font-bold ${
                          artifact.primary ? "cta-primary" : "cta-secondary"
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

            {/* Supply-Chain Verification & Install Terminal */}
            <div class="atelier-terminal rounded-2xl p-4 sm:p-5 space-y-3 text-[#F3F2EE]">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="font-display font-bold text-sm">
                  Install &amp; Supply-Chain Verification (SHA-256 · GitHub SLSA · Sigstore Cosign)
                </div>
                <a
                  href={RELEASES_PAGE}
                  target="_blank"
                  rel="noreferrer"
                  class="font-mono text-xs text-[#3CC8FF] hover:underline"
                >
                  All Releases &amp; Checksums →
                </a>
              </div>

              <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
                <For each={activePlatform().commands}>
                  {(item) => {
                    const isCopied = () => copiedCmdId() === item.id;
                    return (
                      <div class="rounded-xl bg-white/[0.04] border border-white/10 p-3.5 flex flex-col justify-between gap-2 min-w-0">
                        <div class="flex items-center justify-between gap-2">
                          <span class="font-mono text-[11px] text-[#A3AEBE]">{item.label}</span>
                          <button
                            type="button"
                            onClick={() => copyCommand(item.id, item.cmd)}
                            class="inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-[11px] font-mono bg-white/10 text-[#F3F2EE] cursor-pointer shrink-0 hover:bg-white/20"
                          >
                            <Show when={isCopied()} fallback={<CopyGlyph />}>
                              <CheckGlyph />
                            </Show>
                            <span>{isCopied() ? "Copied" : "Copy"}</span>
                          </button>
                        </div>
                        <code class="font-mono text-xs text-[#28E6A0] break-all leading-relaxed">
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

      {/* Minimal Marketing Footer */}
      <footer class="border-t border-[var(--border-line)] mt-6 safe-bottom">
        <div class="max-w-6xl mx-auto px-4 sm:px-6 py-7 flex flex-wrap items-center justify-between gap-4 text-xs text-[var(--text-muted)]">
          <div class="flex items-center gap-2.5">
            <img
              src={APP_ICON_SRC}
              alt="AudioShare Ultra icon"
              class="w-6 h-6 rounded-full bg-[#0A0D12] p-0.5 shrink-0"
            />
            <span>
              <strong class="font-semibold text-[var(--text-ink)]">AudioShare Ultra</strong> ·
              GPL-3.0 Open Source · Local LAN &amp; USB only · Zero telemetry
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-5 font-mono">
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
            <div class="w-full max-w-5xl rounded-3xl bg-[#0E1218] border border-white/15 overflow-hidden flex flex-col max-h-[90dvh] text-[#F3F2EE]">
              <div class="px-5 py-3.5 border-b border-white/10 flex items-center justify-between gap-3">
                <div class="min-w-0">
                  <div class="font-display font-bold text-sm sm:text-base truncate">
                    {shot().title}
                  </div>
                  <div class="font-mono text-[11px] text-[#A3AEBE] truncate">{shot().badge}</div>
                </div>
                <button
                  type="button"
                  onClick={() => setLightboxShot(null)}
                  class="px-3.5 py-1.5 rounded-full font-mono text-xs bg-white/10 text-[#F3F2EE] cursor-pointer shrink-0 hover:bg-white/20"
                >
                  Close (Esc)
                </button>
              </div>
              <div class="flex-1 overflow-auto p-4 sm:p-6 flex items-center justify-center bg-[#07090C]">
                <img
                  src={shot().src}
                  alt={shot().title}
                  class="max-h-[70dvh] w-auto max-w-full object-contain rounded-xl"
                />
              </div>
              <div class="px-5 py-3.5 border-t border-white/10 text-xs sm:text-sm text-[#A3AEBE]">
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
