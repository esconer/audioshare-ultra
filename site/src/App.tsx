import { createEffect, createMemo, createSignal, For, onCleanup, Show, type Component } from "solid-js";
import type { AcousticField3DProps } from "./components/AcousticField3D";
import { dspEngine } from "./audio/dspEngine";
import { DirectDragEQ } from "./components/DirectDragEQ";
import { LatencyTapPad } from "./components/LatencyTapPad";
import { RoomStage2D } from "./components/RoomStage2D";
import { StereoPPMMeter } from "./components/StereoPPMMeter";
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

function readInitialTheme(): "dark" | "light" {
  try {
    const attr = document.documentElement.getAttribute("data-theme");
    if (attr === "light" || attr === "dark") return attr;
  } catch {
    // ignore
  }
  return "dark";
}

const LATENCY_BENCHMARKS = [
  {
    id: "usb",
    label: "AUDIOSHARE ULTRA — USB ADB / TETHER",
    ms: "16.4 ms",
    note: "24-BIT LOSSLESS · ZERO LIP-SYNC DRIFT",
    widthPct: 9,
    color: "var(--usb)",
    solid: true,
  },
  {
    id: "wifi",
    label: "AUDIOSHARE ULTRA — 5 GHZ WI-FI OPUS RLD",
    ms: "18.6 ms",
    note: "ADAPTIVE RED(2,6) · GAME-READY",
    widthPct: 12,
    color: "var(--phosphor)",
    solid: true,
  },
  {
    id: "bt",
    label: "BLUETOOTH AAC / SBC HEADPHONES",
    ms: "~180 ms",
    note: "NOTICEABLE LIP-SYNC & FPS AUDIO LAG",
    widthPct: 50,
    color: "var(--ink-dim)",
    solid: false,
  },
  {
    id: "cast",
    label: "STANDARD WI-FI CAST / AIRPLAY BUFFER",
    ms: "~1,900 ms",
    note: "2-SECOND BUFFER · UNUSABLE FOR VIDEO",
    widthPct: 66,
    color: "var(--ink-dim)",
    solid: false,
  },
];

export function App() {
  const detectedOS = detectOS();

  const [theme, setTheme] = createSignal<"dark" | "light">(readInitialTheme());
  const [preset, setPreset] = createSignal<PresetId>("gaming");
  const [direction, setDirection] = createSignal<DirectionId>("pc-to-phone");
  const [usbPlugged, setUsbPlugged] = createSignal(true);
  const [yankTick, setYankTick] = createSignal(0);
  const [handoffCount, setHandoffCount] = createSignal(0);

  // Live DSP state (wired to both Three.js & Web Audio API)
  const [audioActive, setAudioActive] = createSignal(false);
  const [dspTab, setDspTab] = createSignal<"eq" | "stage">("eq");
  const [bass, setBass] = createSignal(3);
  const [mid, setMid] = createSignal(0);
  const [air, setAir] = createSignal(4);
  const [stageX, setStageX] = createSignal(0.32);
  const [stageY, setStageY] = createSignal(-0.48);
  const [crossfeed, setCrossfeed] = createSignal(true);

  const [activeModId, setActiveModId] = createSignal(PATCHBAY_MODULES[0].id);
  const [galleryTab, setGalleryTab] = createSignal<"desktop" | "android">("desktop");
  const [selectedShotId, setSelectedShotId] = createSignal(DESKTOP_SHOTS[0].id);
  const [lightboxShot, setLightboxShot] = createSignal<ScreenshotItem | null>(null);
  const [mobileMenuOpen, setMobileMenuOpen] = createSignal(false);

  const [selectedOS, setSelectedOS] = createSignal<OSId>(detectedOS);
  const [releaseTag, setReleaseTag] = createSignal("LATEST");
  const [releaseMeta, setReleaseMeta] = createSignal("COSIGN KEYLESS OIDC · GITHUB SLSA");
  const [releasePageUrl, setReleasePageUrl] = createSignal(RELEASES_LATEST_URL);
  const [hydratedAssets, setHydratedAssets] = createSignal<
    Record<string, { url: string; name: string; size: string }>
  >({});
  const [copiedId, setCopiedId] = createSignal<string | null>(null);
  const [Field3D, setField3D] = createSignal<Component<AcousticField3DProps> | null>(null);

  // Lazy-load Three.js 3D Acoustic Field after initial hero paint
  createEffect(
    () => undefined,
    () => {
      import("./components/AcousticField3D")
        .then((m) => setField3D(() => m.AcousticField3D))
        .catch(() => {});
    }
  );

  let audioToggleGen = 0;
  let audioStarting = false;
  dspEngine.setOnRunningChange((running) => {
    setAudioActive(running);
  });

  const toggleLiveAudio = async () => {
    const gen = ++audioToggleGen;
    if (audioActive() || audioStarting) {
      audioStarting = false;
      dspEngine.stop();
      setAudioActive(false);
    } else {
      audioStarting = true;
      const dist = Math.min(1, Math.hypot(stageX(), stageY()));
      const ok = await dspEngine.start(bass(), mid(), air(), stageX(), dist, crossfeed());
      if (gen === audioToggleGen) {
        audioStarting = false;
        setAudioActive(ok);
      }
    }
  };

  onCleanup(() => {
    audioToggleGen++;
    audioStarting = false;
    dspEngine.setOnRunningChange(null);
    dspEngine.stop();
  });

  // Push EQ changes to Web Audio API in real time
  createEffect(
    () => [bass(), mid(), air()] as const,
    ([b, m, a]) => {
      dspEngine.setEQ(b, m, a);
    }
  );

  // Push 2D Room Stage & Bauer Crossfeed changes to Web Audio API in real time
  createEffect(
    () => [stageX(), stageY(), crossfeed()] as const,
    ([x, y, cf]) => {
      dspEngine.setStage(x, Math.min(1, Math.hypot(x, y)), cf);
    }
  );

  const toggleUsbCord = () => {
    setUsbPlugged((prev) => !prev);
    setYankTick((n) => n + 1);
    setHandoffCount((c) => c + 1);
    dspEngine.triggerRelayClick();
  };

  // Sync theme to <html data-theme="..."> and theme-color meta
  createEffect(
    () => theme(),
    (t) => {
      document.documentElement.setAttribute("data-theme", t);
      const meta = document.querySelector('meta[name="theme-color"]');
      if (meta) meta.setAttribute("content", t === "dark" ? "#040507" : "#f3f0e8");
      try {
        localStorage.setItem("audioshare_site_theme", t);
      } catch {
        // ignore
      }
    }
  );

  const activePreset = createMemo(() => PRESETS[preset()]);
  const activeMod = createMemo(
    () => PATCHBAY_MODULES.find((m) => m.id === activeModId()) || PATCHBAY_MODULES[0]
  );
  const activeShots = createMemo(() =>
    galleryTab() === "desktop" ? DESKTOP_SHOTS : ANDROID_SHOTS
  );
  const activeShot = createMemo(
    () => activeShots().find((s) => s.id === selectedShotId()) || activeShots()[0]
  );
  const activePlatform = createMemo(() => PLATFORM_DOWNLOADS[selectedOS()]);

  // 1-Click Direct Hero Download: binds directly to hydrated GitHub Release asset for detectedOS
  const heroPrimaryArtifact = createMemo(() => {
    const plat = PLATFORM_DOWNLOADS[detectedOS];
    const primary = plat.artifacts.find((a) => a.primary) || plat.artifacts[0];
    const live = hydratedAssets()[primary.slot];
    return {
      href: live?.url || "#binaries",
      external: Boolean(live?.url),
      label: `DOWNLOAD FOR ${plat.label.toUpperCase()}`,
      sub: live?.size ? `${primary.format} · ${live.size}` : primary.format,
    };
  });

  const stepShot = (delta: number) => {
    const list = activeShots();
    const idx = list.findIndex((s) => s.id === activeShot().id);
    const next = list[(idx + delta + list.length) % list.length];
    setSelectedShotId(next.id);
    if (lightboxShot()) setLightboxShot(next);
  };

  // Keyboard navigation for Lightbox & Drawer
  createEffect(
    () => undefined,
    () => {
      const onKey = (e: KeyboardEvent) => {
        if (e.key === "Escape") {
          if (lightboxShot()) setLightboxShot(null);
          if (mobileMenuOpen()) setMobileMenuOpen(false);
        } else if (lightboxShot() && e.key === "ArrowRight") {
          stepShot(1);
        } else if (lightboxShot() && e.key === "ArrowLeft") {
          stepShot(-1);
        }
      };
      window.addEventListener("keydown", onKey);
      onCleanup(() => window.removeEventListener("keydown", onKey));
    }
  );

  // Live GitHub Releases Hydration (silent fallback offline/local)
  createEffect(
    () => undefined,
    () => {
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
          const toSafeHttpsUrl = (raw: unknown): string | null => {
            if (typeof raw !== "string") return null;
            try {
              const u = new URL(raw);
              return u.protocol === "https:" ? u.href : null;
            } catch {
              return null;
            }
          };
          if (typeof data.tag_name === "string") setReleaseTag(data.tag_name);
          const safeReleaseUrl = toSafeHttpsUrl(data.html_url);
          if (safeReleaseUrl) setReleasePageUrl(safeReleaseUrl);
          if (data.published_at) {
            const dt = new Date(data.published_at).toLocaleDateString(undefined, {
              year: "numeric",
              month: "short",
              day: "numeric",
            });
            setReleaseMeta(`${dt.toUpperCase()} · COSIGN + SLSA`);
          }
          const assets = Array.isArray(data.assets) ? data.assets : [];
          const map: Record<string, { url: string; name: string; size: string }> = {};
          (Object.values(PLATFORM_DOWNLOADS) as Array<(typeof PLATFORM_DOWNLOADS)[OSId]>).forEach(
            (plat) => {
              plat.artifacts.forEach((art) => {
                const found = assets.find(
                  (a: { name?: string }) => typeof a.name === "string" && art.matcher(a.name)
                );
                const safeDownloadUrl = toSafeHttpsUrl(found?.browser_download_url);
                if (safeDownloadUrl && typeof found?.name === "string") {
                  map[art.slot] = {
                    url: safeDownloadUrl,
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
          // graceful offline fallback
        })
        .finally(() => window.clearTimeout(timer));

      onCleanup(() => {
        window.clearTimeout(timer);
        controller.abort();
      });
    }
  );

  const liveLatencyMs = createMemo(() => {
    if (usbPlugged()) {
      return preset() === "gaming" ? "16.4 ms" : preset() === "audiophile" ? "16.9 ms" : "16.8 ms";
    }
    return preset() === "gaming" ? "18.6 ms" : preset() === "audiophile" ? "26.4 ms" : "24.2 ms";
  });

  const liveTransportLabel = createMemo(() =>
    usbPlugged()
      ? "USB ADB / TETHER · 24-BIT LOSSLESS"
      : "WARM-STANDBY WI-FI · OPUS RLD + RED(2,6)"
  );

  const liveWireHex = createMemo(() => {
    const magic =
      direction() === "phone-to-pc" ? "41 53 55 4C 4D 49 43 33" : "41 53 55 4C 48 53 54 33";
    const flags = usbPlugged() ? "01 18 BB 80 00 02" : "02 10 BB 80 02 06";
    const eqHex = [bass(), mid(), air()]
      .map((v) => ((v + 12) & 0xff).toString(16).padStart(2, "0").toUpperCase())
      .join(" ");
    return `${magic}  ${flags}  ${eqHex}  FF`;
  });

  const attachDialogFocusTrap = (dialogId: string) => {
    const prevFocused = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const focusableSel =
      'a[href], button:not([disabled]), [tabindex]:not([tabindex="-1"]), input:not([disabled]), select:not([disabled]), textarea:not([disabled])';
    const focusFirst = () => {
      const root = document.getElementById(dialogId);
      const first = root?.querySelector<HTMLElement>(focusableSel);
      first?.focus();
    };
    const rafId = window.requestAnimationFrame(focusFirst);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Tab") return;
      const root = document.getElementById(dialogId);
      if (!root) return;
      const nodes = Array.from(root.querySelectorAll<HTMLElement>(focusableSel)).filter(
        (el) => el.offsetParent !== null
      );
      if (nodes.length === 0) return;
      const first = nodes[0];
      const last = nodes[nodes.length - 1];
      if (e.shiftKey) {
        if (document.activeElement === first || !root.contains(document.activeElement)) {
          e.preventDefault();
          last.focus();
        }
      } else if (document.activeElement === last || !root.contains(document.activeElement)) {
        e.preventDefault();
        first.focus();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.cancelAnimationFrame(rafId);
      window.removeEventListener("keydown", onKeyDown);
      prevFocused?.focus();
    };
  };

  createEffect(
    () => mobileMenuOpen(),
    (open) => {
      if (!open) return;
      const cleanup = attachDialogFocusTrap("mobile-drawer");
      onCleanup(cleanup);
    }
  );

  createEffect(
    () => lightboxShot() !== null,
    (open) => {
      if (!open) return;
      const cleanup = attachDialogFocusTrap("lightbox");
      onCleanup(cleanup);
    }
  );

  const switchGalleryTab = (tab: "desktop" | "android") => {
    setGalleryTab(tab);
    setSelectedShotId(tab === "desktop" ? DESKTOP_SHOTS[0].id : ANDROID_SHOTS[1].id);
  };

  const copyCmd = async (id: string, text: string) => {
    let copied = false;
    if (navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(text);
        copied = true;
      } catch {
        copied = false;
      }
    }
    if (!copied && typeof document !== "undefined") {
      try {
        const ta = document.createElement("textarea");
        ta.value = text;
        ta.setAttribute("readonly", "");
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        copied = document.execCommand("copy");
        document.body.removeChild(ta);
      } catch {
        copied = false;
      }
    }
    if (!copied) return;
    setCopiedId(id);
    window.setTimeout(() => {
      if (copiedId() === id) setCopiedId(null);
    }, 1500);
  };

  return (
    <div class="relative min-h-screen">
      {/* Lazy-Loaded Sculptural Three.js 3D Acoustic Terrain & Dual-Conduit Physics */}
      <Show when={Field3D()}>
        {(Comp) => {
          const Field = Comp();
          return (
            <Field
              preset={preset}
              direction={direction}
              usbPlugged={usbPlugged}
              theme={theme}
              bass={bass}
              mid={mid}
              air={air}
              yankTick={yankTick}
            />
          );
        }}
      </Show>

      {/* Subtle Anechoic / Drafting Paper Contrast Veil */}
      <div
        aria-hidden="true"
        class="fixed inset-0 z-[1] pointer-events-none scanline-overlay"
        style={{
          background:
            theme() === "dark"
              ? "linear-gradient(180deg, rgba(4,5,7,0.72) 0%, rgba(4,5,7,0.14) 44%, rgba(4,5,7,0.82) 100%)"
              : "linear-gradient(180deg, rgba(243,240,232,0.82) 0%, rgba(243,240,232,0.2) 44%, rgba(243,240,232,0.86) 100%)",
        }}
      />

      {/* TOP 1PX TEKTRONIX TELEMETRY BEZEL */}
      <header class="fixed top-0 inset-x-0 z-40 h-12 border-b border-[var(--line)] bench-panel">
        <div class="h-full max-w-[1440px] mx-auto px-3 sm:px-6 flex items-center justify-between gap-2">
          <a href="#top" class="flex items-center gap-2 min-w-0">
            <img src={BRAND_ICON} alt="" width="24" height="24" class="w-6 h-6 shrink-0" />
            <span class="font-mono text-xs font-bold tracking-[0.14em] truncate">
              AUDIOSHARE ULTRA
            </span>
            <span class="hidden xl:inline font-mono text-[10px] text-[var(--ink-dim)]">
              // WIRE v3
            </span>
          </a>

          <nav class="hidden lg:flex items-center h-full font-mono text-[11px] tracking-[0.12em]">
            <a
              href="#top"
              class="h-full px-3 flex items-center border-l border-[var(--line)] hover:bg-[var(--hover-bg)] transition"
            >
              01_FIELD
            </a>
            <a
              href="#latency"
              class="h-full px-3 flex items-center border-l border-[var(--line)] hover:bg-[var(--hover-bg)] transition"
            >
              02_LATENCY
            </a>
            <a
              href="#bench"
              class="h-full px-3 flex items-center border-l border-[var(--line)] hover:bg-[var(--hover-bg)] transition"
            >
              03_EQ+STAGE
            </a>
            <a
              href="#contact-sheet"
              class="h-full px-3 flex items-center border-l border-[var(--line)] hover:bg-[var(--hover-bg)] transition"
            >
              04_CAPTURES
            </a>
            <a
              href="#binaries"
              class="h-full px-3 flex items-center border-x border-[var(--line)] hover:bg-[var(--hover-bg)] transition"
            >
              05_BINARIES
            </a>
          </nav>

          <div class="flex items-center gap-1.5 sm:gap-2">
            {/* Opt-In Real Web Audio API Live DSP Toggle */}
            <button
              id="header-audio-btn"
              type="button"
              onClick={toggleLiveAudio}
              class={`h-8 px-2 sm:px-2.5 border font-mono text-[10px] font-bold tracking-[0.1em] whitespace-nowrap shrink-0 cursor-pointer transition flex items-center gap-1.5 ${
                audioActive()
                  ? "border-[var(--phosphor)] text-[var(--phosphor)] bg-[var(--phosphor)]/15"
                  : "border-[var(--line-strong)] text-[var(--ink-muted)] hover:border-[var(--phosphor)] hover:text-[var(--ink)]"
              }`}
              title="Audition real-time Web Audio API 3-band EQ & 2D Room Stage DSP"
            >
              <span
                class={`w-1.5 h-1.5 ${
                  audioActive() ? "bg-[var(--phosphor)] animate-led" : "bg-[var(--ink-dim)]"
                }`}
              />
              <span class="hidden sm:inline">{audioActive() ? "DSP: LIVE" : "AUDITION DSP"}</span>
              <span class="sm:hidden">{audioActive() ? "DSP" : "AUDIO"}</span>
            </button>

            <button
              id="theme-toggle"
              type="button"
              onClick={() => setTheme((t) => (t === "dark" ? "light" : "dark"))}
              class="h-8 px-2 sm:px-2.5 border border-[var(--line-strong)] font-mono text-[10px] font-bold tracking-[0.12em] whitespace-nowrap shrink-0 hover:border-[var(--signal)] cursor-pointer transition"
              title="Toggle Anechoic Dark / Braun Paper Light"
            >
              {theme() === "dark" ? "☀ PAPER" : "☾ ANECHOIC"}
            </button>

            <a
              href="#binaries"
              class="hidden sm:inline-flex h-8 px-3 items-center font-mono text-[11px] font-bold tracking-[0.1em] bg-[var(--signal)] text-white hover:opacity-90 transition"
            >
              GET BINARY ↓
            </a>

            <button
              id="mobile-menu-btn"
              type="button"
              onClick={() => setMobileMenuOpen(true)}
              aria-label="Open menu"
              aria-expanded={mobileMenuOpen() ? "true" : "false"}
              aria-controls="mobile-drawer"
              class="lg:hidden h-8 w-8 border border-[var(--line-strong)] font-mono text-xs flex items-center justify-center cursor-pointer"
            >
              ≡
            </button>
          </div>
        </div>
      </header>

      {/* Mobile Drawer */}
      <Show when={mobileMenuOpen()}>
        <div
          aria-hidden="true"
          class="fixed inset-0 z-50 bg-black/70"
          onClick={() => setMobileMenuOpen(false)}
        />
        <aside
          id="mobile-drawer"
          role="dialog"
          aria-modal="true"
          aria-label="Navigation menu"
          class="fixed top-0 right-0 z-50 h-dvh w-72 max-w-[85vw] bg-[var(--bg)] border-l border-[var(--line-strong)] p-5 flex flex-col justify-between"
        >
          <div>
            <div class="flex items-center justify-between pb-3 border-b border-[var(--line)] font-mono text-xs">
              <span class="text-[var(--signal)] font-bold">STUDIO BENCH</span>
              <button
                type="button"
                aria-label="Close navigation menu"
                onClick={() => setMobileMenuOpen(false)}
                class="h-8 w-8 border border-[var(--line-strong)] cursor-pointer"
              >
                ✕
              </button>
            </div>
            <nav class="mt-4 flex flex-col font-mono text-xs tracking-wider">
              <a href="#top" onClick={() => setMobileMenuOpen(false)} class="py-3 border-b border-[var(--line)]">
                01_3D ACOUSTIC FIELD
              </a>
              <a href="#latency" onClick={() => setMobileMenuOpen(false)} class="py-3 border-b border-[var(--line)]">
                02_LATENCY + TAP TEST
              </a>
              <a href="#bench" onClick={() => setMobileMenuOpen(false)} class="py-3 border-b border-[var(--line)]">
                03_EQ + 2D ROOM STAGE
              </a>
              <a href="#contact-sheet" onClick={() => setMobileMenuOpen(false)} class="py-3 border-b border-[var(--line)]">
                04_HARDWARE CONTACT SHEET
              </a>
              <a href="#binaries" onClick={() => setMobileMenuOpen(false)} class="py-3 border-b border-[var(--line)]">
                05_ALL-SYSTEMS BINARIES
              </a>
            </nav>
          </div>
          <a
            href="#binaries"
            onClick={() => setMobileMenuOpen(false)}
            class="w-full py-3 text-center font-mono text-xs font-bold bg-[var(--signal)] text-white"
          >
            DOWNLOAD FOR {PLATFORM_DOWNLOADS[detectedOS].label.toUpperCase()} ↓
          </a>
        </aside>
      </Show>

      <main class="relative z-10 pt-12">
        {/* ACT I: FULL-BLEED 3D ACOUSTIC FIELD & PHYSICAL CORD-PULL BENCH */}
        <section id="top" class="min-h-[calc(100svh-3rem)] flex flex-col justify-between border-b border-[var(--line)]">
          {/* Top Editorial Poster Band */}
          <div class="max-w-[1440px] w-full mx-auto px-4 sm:px-6 pt-5 sm:pt-9">
            <div class="flex flex-wrap items-center justify-between gap-2 font-mono text-[10px] sm:text-[11px] tracking-[0.14em] text-[var(--ink-muted)] pb-3 border-b border-[var(--line)]">
              <span>SPEC // 001 — PURE RUST REAL-TIME AUDIO BRIDGE</span>
              <span
                id="live-transport-badge"
                class={usbPlugged() ? "text-[var(--usb)] font-bold" : "text-[var(--warn)] font-bold"}
              >
                ● {liveTransportLabel()}
              </span>
            </div>

            <div class="mt-4 sm:mt-5 grid grid-cols-1 lg:grid-cols-12 gap-5 sm:gap-6 items-start">
              <div class="lg:col-span-8 min-w-0">
                <h1 class="font-display font-extrabold tracking-[-0.04em] leading-[0.89] text-[clamp(2.55rem,8vw,6.4rem)] uppercase">
                  <Show
                    when={usbPlugged()}
                    fallback={
                      <>
                        CORD YANKED.
                        <br />
                        <span class="text-[var(--phosphor)]">ZERO DROPS.</span>
                      </>
                    }
                  >
                    17ms BRIDGE.
                    <br />
                    <span class="text-[var(--signal)]">ZERO HEAP.</span>
                  </Show>
                </h1>

                {/* Compact 2x2 micro-grid on mobile, crisp inline strip on desktop */}
                <div class="mt-3.5 grid grid-cols-2 sm:flex sm:flex-wrap items-center gap-1.5 sm:gap-2 font-mono text-[9.5px] sm:text-[10px] tracking-[0.1em]">
                  <span class="px-2 py-1 border border-[var(--line-strong)] bench-panel text-[var(--ink)] truncate">
                    WIN · LINUX · ANDROID
                  </span>
                  <span class="px-2 py-1 border border-[var(--line)] bench-panel text-[var(--phosphor)] truncate">
                    24-BIT / 48 KHZ LOSSLESS
                  </span>
                  <span class="px-2 py-1 border border-[var(--line)] bench-panel text-[var(--usb)] truncate">
                    RNNOISE PHONE MIC
                  </span>
                  <span class="px-2 py-1 border border-[var(--line)] bench-panel text-[var(--ink-muted)] truncate">
                    GPL-3.0 · ZERO TELEMETRY
                  </span>
                </div>
              </div>

              <div class="lg:col-span-4 bench-panel border border-[var(--line-strong)] p-3.5 sm:p-4 space-y-3">
                <p class="text-xs sm:text-sm text-[var(--ink-muted)] leading-relaxed">
                  Turn your Android phone into a{" "}
                  <strong class="text-[var(--ink)]">bit-exact 16/24-bit PC speaker</strong> or a{" "}
                  <strong class="text-[var(--ink)]">pure-Rust RNNoise PC microphone</strong> over
                  Wi-Fi, USB ADB, or zero-ADB USB Tethering.
                </p>

                <div class="grid grid-cols-2 gap-2 font-mono text-[11px]">
                  <div class="p-2 border border-[var(--line)] bg-[var(--surface-solid)]">
                    <div class="text-[var(--ink-dim)] text-[9.5px]">LIVE LATENCY</div>
                    <div id="hero-latency-num" class="text-sm sm:text-base font-bold text-[var(--ink)] mt-0.5">
                      {liveLatencyMs()}
                    </div>
                  </div>
                  <div class="p-2 border border-[var(--line)] bg-[var(--surface-solid)]">
                    <div class="text-[var(--ink-dim)] text-[9.5px]">VERIFIED</div>
                    <div class="text-sm sm:text-base font-bold text-[var(--phosphor)] mt-0.5">
                      11 KANI
                    </div>
                  </div>
                </div>

                {/* Live Compact Stereo PPM/VU Meter */}
                <div class="p-2 border border-[var(--line)] bg-[var(--surface-solid)]">
                  <StereoPPMMeter
                    preset={preset}
                    usbPlugged={usbPlugged}
                    bass={bass}
                    mid={mid}
                    air={air}
                    audioActive={audioActive}
                    compact
                  />
                </div>

                <div class="space-y-1.5">
                  <a
                    id="hero-primary-download"
                    href={heroPrimaryArtifact().href}
                    target={heroPrimaryArtifact().external ? "_blank" : undefined}
                    rel={heroPrimaryArtifact().external ? "noopener noreferrer" : undefined}
                    class="w-full py-2.5 px-4 bg-[var(--signal)] text-white font-mono text-xs font-bold tracking-[0.1em] text-center hover:opacity-90 transition flex items-center justify-between"
                  >
                    <span id="hero-download-label">{heroPrimaryArtifact().label} ↓</span>
                    <span class="text-[10px] opacity-85">{heroPrimaryArtifact().sub}</span>
                  </a>
                  <div class="flex items-center justify-between font-mono text-[10px] pt-0.5">
                    <a href="#binaries" class="text-[var(--usb)] hover:underline">
                      All 3 platforms &amp; checksums ↓
                    </a>
                    <a
                      href={`https://github.com/${REPO}`}
                      target="_blank"
                      rel="noopener noreferrer"
                      class="text-[var(--ink-muted)] hover:text-[var(--ink)]"
                    >
                      GITHUB ↗
                    </a>
                  </div>
                </div>
              </div>
            </div>
          </div>

          {/* Bottom Physical Hardware Control Strip (YANK USB CORD + PRESET + DIRECTION) */}
          <div class="mt-auto border-t border-[var(--line)] bench-panel">
            <div class="max-w-[1440px] mx-auto grid grid-cols-1 lg:grid-cols-12 divide-y lg:divide-y-0 lg:divide-x divide-[var(--line)]">
              {/* SIGNATURE AUDIOSHARE ULTRA INTERACTION: PHYSICAL CORD-PULL FAILOVER SWITCH */}
              <div class="lg:col-span-4 p-3.5 sm:p-4 hazard-stripe flex flex-col justify-between gap-2 min-w-0">
                <div class="flex items-center justify-between font-mono text-[10px] tracking-[0.14em]">
                  <span class="text-[var(--signal)] font-bold">CORD-PULL FAILOVER TEST</span>
                  <span class="text-[var(--ink-muted)]">
                    HANDOFFS: {handoffCount()} · DROPS: 0
                  </span>
                </div>
                <button
                  id="yank-usb-btn"
                  type="button"
                  onClick={toggleUsbCord}
                  class={`w-full py-2.5 sm:py-3 px-3 font-mono text-xs font-bold tracking-[0.08em] border cursor-pointer transition ${
                    usbPlugged()
                      ? "bg-[var(--signal)] text-white border-[var(--signal)] hover:opacity-90"
                      : "bg-[var(--phosphor)] text-[#040507] border-[var(--phosphor)] hover:opacity-90"
                  }`}
                >
                  {usbPlugged()
                    ? "✂ YANK USB CABLE (TEST FAILOVER)"
                    : "⚡ RE-PLUG USB (SNAP TO < 17ms)"}
                </button>
              </div>

              {/* 1-CLICK STREAM PRESETS */}
              <div class="lg:col-span-4 p-3.5 sm:p-4 flex flex-col justify-between gap-2 min-w-0">
                <div class="flex items-center justify-between font-mono text-[10px] tracking-[0.14em] text-[var(--ink-dim)]">
                  <span>STREAM PRESET // ASULHST3</span>
                  <span class="text-[var(--phosphor)]">{activePreset().tag}</span>
                </div>
                <div class="grid grid-cols-3 gap-1.5">
                  <For each={["balanced", "gaming", "audiophile"] as PresetId[]}>
                    {(id) => (
                      <button
                        type="button"
                        data-preset={id}
                        onClick={() => setPreset(id)}
                        class={`py-2.5 px-2 border font-mono text-[11px] font-bold tracking-wider cursor-pointer transition ${
                          preset() === id
                            ? "border-[var(--phosphor)] text-[var(--phosphor)] bg-[var(--phosphor)]/12"
                            : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--line-strong)]"
                        }`}
                      >
                        {PRESETS[id].label.toUpperCase()}
                      </button>
                    )}
                  </For>
                </div>
              </div>

              {/* SIGNAL VECTOR REVERSAL */}
              <div class="lg:col-span-4 p-3.5 sm:p-4 flex flex-col justify-between gap-2 min-w-0">
                <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--ink-dim)]">
                  SIGNAL DIRECTION // REVERSES 3D TERRAIN
                </div>
                <div class="grid grid-cols-3 gap-1.5">
                  <For each={DIRECTIONS}>
                    {(d) => (
                      <button
                        type="button"
                        data-direction={d.id}
                        onClick={() => setDirection(d.id)}
                        class={`py-2.5 px-2 border font-mono text-[10px] font-bold tracking-wider cursor-pointer transition truncate ${
                          direction() === d.id
                            ? "border-[var(--usb)] text-[var(--usb)] bg-[var(--usb)]/12"
                            : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--line-strong)]"
                        }`}
                      >
                        {d.short}
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* ACT II: TEKTRONIX LATENCY RULER + INTERACTIVE TAP PAD */}
        <section id="latency" class="border-b border-[var(--line)] bench-panel bench-grid-bg">
          <div class="max-w-[1440px] mx-auto">
            <div class="px-5 sm:px-8 py-6 border-b border-[var(--line)] flex flex-col lg:flex-row lg:items-end justify-between gap-4">
              <div>
                <div class="font-mono text-[11px] tracking-[0.16em] text-[var(--phosphor)]">
                  02 // MEASURED END-TO-END LATENCY BENCHMARK
                </div>
                <h2 class="mt-1.5 font-display text-3xl sm:text-5xl font-extrabold uppercase tracking-[-0.035em] leading-[0.95]">
                  10× faster than Bluetooth.
                </h2>
              </div>
              <p class="text-sm text-[var(--ink-muted)] max-w-md">
                Zero kernel drivers, zero heap allocations on the audio thread, and sub-frame USB
                loopback keep audio locked to every frame of video and gameplay.
              </p>
            </div>

            <div class="grid grid-cols-1 lg:grid-cols-12 divide-y lg:divide-y-0 lg:divide-x divide-[var(--line)]">
              {/* Proportional Latency Bars */}
              <div class="lg:col-span-8 p-5 sm:p-8 space-y-5">
                <For each={LATENCY_BENCHMARKS}>
                  {(row) => (
                    <div class="space-y-1.5">
                      <div class="flex flex-wrap items-baseline justify-between gap-2 font-mono text-[11px]">
                        <span class={row.solid ? "font-bold text-[var(--ink)]" : "text-[var(--ink-muted)]"}>
                          {row.label}
                        </span>
                        <span
                          class="font-bold text-sm"
                          style={{ color: row.solid ? row.color : "var(--ink-muted)" }}
                        >
                          {row.ms}
                        </span>
                      </div>
                      <div class="h-6 w-full border border-[var(--line)] bg-[var(--surface-solid)] p-0.5 flex items-center">
                        <div
                          class={`h-full transition-all duration-500 ${row.solid ? "" : "hatch-muted border-r border-[var(--line-strong)]"}`}
                          style={{
                            width: `${row.widthPct}%`,
                            "background-color": row.solid ? row.color : "transparent",
                          }}
                        />
                        <span class="hidden sm:inline font-mono text-[10px] text-[var(--ink-dim)] pl-3 truncate">
                          {row.note}
                        </span>
                      </div>
                    </div>
                  )}
                </For>
              </div>

              {/* 4 Key Hardware Pillars */}
              <div class="lg:col-span-4 grid grid-cols-2 divide-x divide-y divide-[var(--line)] bg-[var(--surface-solid)]">
                <div class="p-5 flex flex-col justify-between">
                  <span class="font-mono text-[10px] text-[var(--ink-dim)]">AUDIO HOT-PATH</span>
                  <div class="mt-3">
                    <div class="font-display text-2xl sm:text-3xl font-extrabold text-[var(--phosphor)]">
                      0 BYTES
                    </div>
                    <div class="mt-1 font-mono text-[11px] text-[var(--ink-muted)]">
                      RT heap allocations
                    </div>
                  </div>
                </div>
                <div class="p-5 flex flex-col justify-between">
                  <span class="font-mono text-[10px] text-[var(--ink-dim)]">LOSSLESS PIPELINE</span>
                  <div class="mt-3">
                    <div class="font-display text-2xl sm:text-3xl font-extrabold text-[var(--usb)]">
                      24-BIT
                    </div>
                    <div class="mt-1 font-mono text-[11px] text-[var(--ink-muted)]">
                      48 kHz causal LPC
                    </div>
                  </div>
                </div>
                <div class="p-5 flex flex-col justify-between">
                  <span class="font-mono text-[10px] text-[var(--ink-dim)]">PHONE MIC UPLINK</span>
                  <div class="mt-3">
                    <div class="font-display text-2xl sm:text-3xl font-extrabold text-[var(--signal)]">
                      &lt; 10ms
                    </div>
                    <div class="mt-1 font-mono text-[11px] text-[var(--ink-muted)]">
                      Pure-Rust RNNoise
                    </div>
                  </div>
                </div>
                <div class="p-5 flex flex-col justify-between">
                  <span class="font-mono text-[10px] text-[var(--ink-dim)]">CRYPTO + PROOFS</span>
                  <div class="mt-3">
                    <div class="font-display text-2xl sm:text-3xl font-extrabold text-[var(--ink)]">
                      11 KANI
                    </div>
                    <div class="mt-1 font-mono text-[11px] text-[var(--ink-muted)]">
                      ChaCha20-Poly1305
                    </div>
                  </div>
                </div>
              </div>
            </div>

            {/* Interactive 16.4 ms vs 180 ms Latency Tap Pad */}
            <LatencyTapPad />
          </div>
        </section>

        {/* ACT III: LIVE DIRECT-DRAG 3-BAND EQ + 2D ROOM STAGE + STEREO PPM + 6-MODULE RUST ENGINE */}
        <section id="bench" class="border-b border-[var(--line)] bench-panel">
          <div class="max-w-[1440px] mx-auto grid grid-cols-1 lg:grid-cols-12 divide-y lg:divide-y-0 lg:divide-x divide-[var(--line)]">
            {/* Left: Interactive Direct-Drag Parametric EQ / 2D Room Stage + Stereo PPM + Wire v3 Hex */}
            <div class="lg:col-span-6 p-5 sm:p-8 flex flex-col justify-between gap-5 min-w-0">
              <div>
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="font-mono text-[11px] tracking-[0.16em] text-[var(--signal)]">
                    03 // STUDIO DSP &amp; 2D ROOM STAGE
                  </div>
                  <button
                    id="bench-audio-btn"
                    type="button"
                    onClick={toggleLiveAudio}
                    class={`px-3 py-1 border font-mono text-[10px] font-bold tracking-[0.1em] cursor-pointer transition ${
                      audioActive()
                        ? "border-[var(--phosphor)] bg-[var(--phosphor)] text-[#040507]"
                        : "border-[var(--line-strong)] text-[var(--ink)] hover:border-[var(--phosphor)]"
                    }`}
                  >
                    {audioActive() ? "■ STOP LIVE DSP AUDIO" : "▶ AUDITION LIVE DSP"}
                  </button>
                </div>

                <h2 class="mt-2 font-display text-3xl sm:text-5xl font-extrabold tracking-[-0.035em] uppercase leading-[0.95]">
                  Grab the curve.
                  <br />
                  Bend the field.
                </h2>
                <p class="mt-3 text-sm text-[var(--ink-muted)] max-w-lg">
                  Drag the 3-band EQ handles or position the Android speaker in the 2D Room Stage.
                  Enable <strong class="text-[var(--ink)]">Audition Live DSP</strong> to hear real
                  Web Audio Biquad EQ &amp; stereo panning drive the 3D terrain and PPM meters.
                </p>

                {/* Hardware DSP Mode Switch: 3-Band EQ vs 2D Room Stage */}
                <div class="mt-4 inline-flex border border-[var(--line-strong)] font-mono text-[11px]">
                  <button
                    id="dsp-tab-eq"
                    type="button"
                    onClick={() => setDspTab("eq")}
                    class={`px-3.5 py-1.5 cursor-pointer transition ${
                      dspTab() === "eq"
                        ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                        : "text-[var(--ink-muted)] hover:text-[var(--ink)]"
                    }`}
                  >
                    3-BAND EQ
                  </button>
                  <button
                    id="dsp-tab-stage"
                    type="button"
                    onClick={() => setDspTab("stage")}
                    class={`px-3.5 py-1.5 border-l border-[var(--line-strong)] cursor-pointer transition ${
                      dspTab() === "stage"
                        ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                        : "text-[var(--ink-muted)] hover:text-[var(--ink)]"
                    }`}
                  >
                    2D ROOM STAGE
                  </button>
                </div>
              </div>

              <Show
                when={dspTab() === "eq"}
                fallback={
                  <RoomStage2D
                    stageX={stageX}
                    stageY={stageY}
                    crossfeed={crossfeed}
                    onChange={(x, y) => {
                      setStageX(x);
                      setStageY(y);
                    }}
                    onToggleCrossfeed={() => setCrossfeed((c) => !c)}
                  />
                }
              >
                <DirectDragEQ
                  bass={bass}
                  mid={mid}
                  air={air}
                  onChange={(band, val) => {
                    if (band === "bass") setBass(val);
                    else if (band === "mid") setMid(val);
                    else setAir(val);
                  }}
                />
              </Show>

              <StereoPPMMeter
                preset={preset}
                usbPlugged={usbPlugged}
                bass={bass}
                mid={mid}
                air={air}
                audioActive={audioActive}
              />

              {/* Live Wire v3 Packet Frame Hex Readout */}
              <div class="border border-[var(--line)] bg-[var(--surface-solid)] p-4 font-mono text-xs">
                <div class="flex flex-wrap items-center justify-between gap-2 text-[10px] text-[var(--ink-dim)] pb-2 mb-2 border-b border-[var(--line)]">
                  <span>LIVE WIRE v3 FRAME // UDP 65530</span>
                  <span class="text-[var(--phosphor)]">{activePreset().codec}</span>
                </div>
                <div class="overflow-x-auto thin-scroll text-[var(--usb)] tracking-widest text-[11px] sm:text-xs">
                  {liveWireHex()}
                </div>
              </div>
            </div>

            {/* Right: 6-Module Architectural Engine Spec Index with 4-Stage Signal Chain */}
            <div class="lg:col-span-6 flex flex-col min-w-0">
              <div class="p-5 sm:p-8 border-b border-[var(--line)]">
                <div class="flex items-center justify-between gap-2 font-mono text-[11px]">
                  <span class="text-[var(--phosphor)] font-bold">
                    {activeMod().code} // ACTIVE SUBSYSTEM
                  </span>
                  <span class="px-2 py-0.5 border border-[var(--line-strong)] text-[10px]">
                    {activeMod().badge}
                  </span>
                </div>
                <h3
                  id="patchbay-active-title"
                  class="mt-2.5 text-2xl sm:text-3xl font-bold tracking-tight"
                >
                  {activeMod().title}
                </h3>
                <p class="mt-2.5 text-sm text-[var(--ink-muted)] leading-relaxed">
                  {activeMod().summary}
                </p>

                {/* 4-Stage Signal Chain Pipeline */}
                <div class="mt-4 pt-3.5 border-t border-[var(--line)]">
                  <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--ink-dim)] mb-2">
                    SIGNAL CHAIN
                  </div>
                  <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px]">
                    <For each={activeMod().chain}>
                      {(stage, idx) => (
                        <>
                          <span class="px-2 py-1 border border-[var(--line-strong)] bg-[var(--surface-solid)] text-[var(--ink)]">
                            {stage}
                          </span>
                          <Show when={idx() < activeMod().chain.length - 1}>
                            <span class="text-[var(--signal)] font-bold">→</span>
                          </Show>
                        </>
                      )}
                    </For>
                  </div>
                </div>

                <div class="mt-4 grid grid-cols-3 gap-2 font-mono">
                  <For each={activeMod().metrics}>
                    {(m) => (
                      <div class="p-2.5 border border-[var(--line)] bg-[var(--surface-solid)] min-w-0">
                        <div class="text-[10px] text-[var(--ink-dim)] truncate">{m.label}</div>
                        <div class="text-xs sm:text-sm font-bold mt-0.5 truncate">{m.value}</div>
                      </div>
                    )}
                  </For>
                </div>
              </div>

              {/* Raw 1px Technical Index Rows */}
              <div class="divide-y divide-[var(--line)] flex-1">
                <For each={PATCHBAY_MODULES}>
                  {(mod) => {
                    const selected = () => activeModId() === mod.id;
                    return (
                      <button
                        type="button"
                        data-module={mod.id}
                        onClick={() => setActiveModId(mod.id)}
                        class={`w-full px-5 sm:px-8 py-3.5 text-left flex items-center justify-between gap-3 cursor-pointer transition ${
                          selected()
                            ? "bg-[var(--signal)]/12 border-l-4 border-l-[var(--signal)]"
                            : "hover:bg-[var(--hover-bg)]"
                        }`}
                      >
                        <div class="flex items-center gap-3 min-w-0">
                          <img src={mod.icon} alt="" width="20" height="20" class="w-5 h-5 shrink-0" />
                          <span class="font-mono text-[11px] text-[var(--ink-dim)] shrink-0">
                            {mod.code}
                          </span>
                          <span class="font-semibold text-sm truncate">{mod.title}</span>
                        </div>
                        <span class="font-mono text-[10px] text-[var(--ink-muted)] shrink-0">
                          {selected() ? "● ACTIVE" : mod.badge}
                        </span>
                      </button>
                    );
                  }}
                </For>
              </div>
            </div>
          </div>
        </section>

        {/* ACT IV: RAW DARKROOM HARDWARE CONTACT SHEET (ALL 11 REAL SCREENSHOTS) */}
        <section id="contact-sheet" class="border-b border-[var(--line)] bench-panel">
          <div class="max-w-[1440px] mx-auto">
            <div class="px-5 sm:px-8 py-6 border-b border-[var(--line)] flex flex-col sm:flex-row sm:items-end justify-between gap-4">
              <div>
                <div class="font-mono text-[11px] tracking-[0.16em] text-[var(--usb)]">
                  04 // HARDWARE CONTACT SHEET · 11 REAL CAPTURES
                </div>
                <h2 class="mt-1.5 font-display text-3xl sm:text-5xl font-extrabold uppercase tracking-[-0.035em]">
                  Zero mockups.
                </h2>
              </div>

              <div class="inline-flex border border-[var(--line-strong)] self-start font-mono text-xs">
                <button
                  type="button"
                  data-gallery-tab="desktop"
                  onClick={() => switchGalleryTab("desktop")}
                  class={`px-4 py-2 cursor-pointer transition ${
                    galleryTab() === "desktop"
                      ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                      : "text-[var(--ink-muted)] hover:text-[var(--ink)]"
                  }`}
                >
                  DESKTOP (04)
                </button>
                <button
                  type="button"
                  data-gallery-tab="android"
                  onClick={() => switchGalleryTab("android")}
                  class={`px-4 py-2 border-l border-[var(--line-strong)] cursor-pointer transition ${
                    galleryTab() === "android"
                      ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                      : "text-[var(--ink-muted)] hover:text-[var(--ink)]"
                  }`}
                >
                  ANDROID (07)
                </button>
              </div>
            </div>

            <div class="grid grid-cols-1 lg:grid-cols-12 divide-y lg:divide-y-0 lg:divide-x divide-[var(--line)]">
              {/* Large Un-Rounded Darkroom Preview Monitor */}
              <div class="lg:col-span-8 p-4 sm:p-6 bg-[#07090d] text-slate-200 flex flex-col justify-between min-w-0">
                <div class="flex flex-wrap items-center justify-between gap-2 font-mono text-[10px] text-slate-400 pb-3 mb-3 border-b border-white/10">
                  <span>
                    FRAME // {activeShot().id.toUpperCase()} — {activeShot().badge}
                  </span>
                  <div class="flex items-center gap-3">
                    <button
                      type="button"
                      onClick={() => stepShot(-1)}
                      class="hover:text-white cursor-pointer"
                      aria-label="Previous screenshot"
                    >
                      [ ← PREV ]
                    </button>
                    <button
                      type="button"
                      onClick={() => stepShot(1)}
                      class="hover:text-white cursor-pointer"
                      aria-label="Next screenshot"
                    >
                      [ NEXT → ]
                    </button>
                    <button
                      id="inspect-fullscreen-btn"
                      type="button"
                      onClick={() => setLightboxShot(activeShot())}
                      class="text-[#00e599] hover:underline cursor-pointer"
                    >
                      [ FULLSCREEN ⤢ ]
                    </button>
                  </div>
                </div>

                <button
                  type="button"
                  onClick={() => setLightboxShot(activeShot())}
                  class="w-full flex items-center justify-center min-h-[280px] sm:min-h-[450px] cursor-zoom-in"
                >
                  <img
                    id="showcase-stage-img"
                    src={activeShot().src}
                    alt={activeShot().title}
                    class={
                      galleryTab() === "desktop"
                        ? "w-full max-h-[460px] object-contain"
                        : "max-h-[460px] w-auto object-contain border border-white/15"
                    }
                  />
                </button>
              </div>

              {/* Right: Technical Annotation & Numbered Filmstrip Contact Sheet */}
              <div class="lg:col-span-4 flex flex-col justify-between min-w-0">
                <div class="p-5 sm:p-6 border-b border-[var(--line)]">
                  <div class="font-mono text-[10px] tracking-[0.14em] text-[var(--signal)] font-bold">
                    {activeShot().badge}
                  </div>
                  <h3
                    id="showcase-stage-title"
                    class="mt-2 text-xl sm:text-2xl font-bold tracking-tight"
                  >
                    {activeShot().title}
                  </h3>
                  <p class="mt-2 text-sm text-[var(--ink-muted)] leading-relaxed">
                    {activeShot().caption}
                  </p>
                </div>

                <div class="divide-y divide-[var(--line)] max-h-[360px] overflow-y-auto thin-scroll">
                  <For each={activeShots()}>
                    {(shot, idx) => {
                      const isActive = () => activeShot().id === shot.id;
                      return (
                        <button
                          type="button"
                          data-shot-id={shot.id}
                          onClick={() => setSelectedShotId(shot.id)}
                          class={`w-full px-4 py-3 text-left flex items-center gap-3 cursor-pointer transition ${
                            isActive()
                              ? "bg-[var(--phosphor)]/12 border-l-4 border-l-[var(--phosphor)]"
                              : "hover:bg-[var(--hover-bg)]"
                          }`}
                        >
                          <span class="font-mono text-[10px] text-[var(--ink-dim)] w-6 shrink-0">
                            {String(idx() + 1).padStart(2, "0")}
                          </span>
                          <img
                            src={shot.src}
                            alt=""
                            class="w-11 h-8 object-cover border border-[var(--line)] shrink-0 bg-black"
                          />
                          <div class="min-w-0 flex-1">
                            <div class="text-xs font-bold truncate">{shot.label}</div>
                            <div class="font-mono text-[10px] text-[var(--ink-muted)] truncate">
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
        </section>

        {/* ACT V: ALL-SYSTEMS BINARY SPEC SHEET (Braun Firmware Matrix) */}
        <section id="binaries" class="bench-panel">
          <div class="max-w-[1440px] mx-auto">
            <div class="px-5 sm:px-8 py-6 border-b border-[var(--line)] flex flex-col md:flex-row md:items-end justify-between gap-4">
              <div>
                <div class="font-mono text-[11px] tracking-[0.16em] text-[var(--signal)]">
                  05 // ALL-SYSTEMS RELEASE MATRIX · {releaseTag()}
                </div>
                <h2 class="mt-1.5 font-display text-3xl sm:text-5xl font-extrabold uppercase tracking-[-0.035em]">
                  Get the binary.
                </h2>
              </div>
              <div class="font-mono text-[11px] text-[var(--ink-muted)] flex flex-wrap items-center gap-3">
                <span>{releaseMeta()}</span>
                <a
                  href={releasePageUrl()}
                  target="_blank"
                  rel="noopener noreferrer"
                  class="text-[var(--usb)] underline font-bold"
                >
                  GITHUB RELEASES ↗
                </a>
              </div>
            </div>

            {/* 30-Second Quick-Start Strip */}
            <div class="grid grid-cols-1 md:grid-cols-3 divide-y md:divide-y-0 md:divide-x divide-[var(--line)] border-b border-[var(--line)] bg-[var(--surface-solid)] font-mono text-xs">
              <div class="px-5 sm:px-8 py-3.5 flex items-center gap-3">
                <span class="text-[var(--signal)] font-bold">01</span>
                <span class="text-[var(--ink-muted)]">
                  Install <strong class="text-[var(--ink)]">PC Host</strong> +{" "}
                  <strong class="text-[var(--ink)]">Android APK</strong>
                </span>
              </div>
              <div class="px-5 sm:px-8 py-3.5 flex items-center gap-3">
                <span class="text-[var(--usb)] font-bold">02</span>
                <span class="text-[var(--ink-muted)]">
                  Plug <strong class="text-[var(--ink)]">USB</strong> or scan{" "}
                  <strong class="text-[var(--ink)]">Pairing QR</strong>
                </span>
              </div>
              <div class="px-5 sm:px-8 py-3.5 flex items-center gap-3">
                <span class="text-[var(--phosphor)] font-bold">03</span>
                <span class="text-[var(--ink-muted)]">
                  Stream <strong class="text-[var(--ink)]">&lt;17 ms</strong> or flip{" "}
                  <strong class="text-[var(--ink)]">RNNoise Mic</strong>
                </span>
              </div>
            </div>

            {/* OS Selector Bar */}
            <div class="grid grid-cols-3 border-b border-[var(--line)] font-mono text-xs">
              <For each={["windows", "linux", "android"] as OSId[]}>
                {(os) => (
                  <button
                    type="button"
                    data-os-tab={os}
                    onClick={() => setSelectedOS(os)}
                    class={`py-4 px-3 sm:px-6 text-left border-r last:border-r-0 border-[var(--line)] cursor-pointer transition flex flex-wrap items-center justify-between gap-2 ${
                      selectedOS() === os
                        ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                        : "hover:bg-[var(--hover-bg)] text-[var(--ink-muted)]"
                    }`}
                  >
                    <span class="tracking-widest">
                      {PLATFORM_DOWNLOADS[os].label.toUpperCase()}
                    </span>
                    <Show when={os === detectedOS}>
                      <span class="text-[10px] px-1.5 py-0.5 bg-[var(--signal)] text-white font-bold">
                        YOUR OS
                      </span>
                    </Show>
                  </button>
                )}
              </For>
            </div>

            {/* Spec Subtitle */}
            <div class="px-5 sm:px-8 py-3 border-b border-[var(--line)] font-mono text-[11px] text-[var(--ink-muted)]">
              {activePlatform().subtitle}
            </div>

            {/* Raw Architectural Firmware Rows */}
            <div class="divide-y divide-[var(--line)]">
              <For each={activePlatform().artifacts}>
                {(art) => {
                  const live = () => hydratedAssets()[art.slot];
                  return (
                    <div class="px-5 sm:px-8 py-5 grid grid-cols-1 md:grid-cols-12 gap-4 items-center hover:bg-[var(--hover-bg)] transition">
                      <div class="md:col-span-5 min-w-0">
                        <div class="flex items-center gap-2 font-mono text-[10px]">
                          <span class="px-1.5 py-0.5 border border-[var(--line-strong)] text-[var(--phosphor)] font-bold">
                            {art.tag}
                          </span>
                          <span class="text-[var(--ink-dim)]">{live()?.size || art.format}</span>
                        </div>
                        <h3 class="mt-1.5 text-lg font-bold">{art.title}</h3>
                        <p class="mt-1 text-xs text-[var(--ink-muted)]">{art.desc}</p>
                      </div>

                      <div class="md:col-span-4 min-w-0">
                        <div class="px-3 py-2 border border-[var(--line)] bg-[var(--surface-solid)] font-mono text-[11px] text-[var(--ink-muted)] truncate">
                          {live()?.name || art.defaultFile}
                        </div>
                      </div>

                      <div class="md:col-span-3 flex md:justify-end">
                        <a
                          href={live()?.url || RELEASES_LATEST_URL}
                          target="_blank"
                          rel="noopener noreferrer"
                          class={`w-full md:w-auto px-5 py-3 font-mono text-xs font-bold tracking-wider text-center transition ${
                            art.primary
                              ? "bg-[var(--signal)] text-white hover:opacity-90"
                              : "border border-[var(--line-strong)] hover:border-[var(--ink)]"
                          }`}
                        >
                          {art.cta.toUpperCase()} ↓
                        </a>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>

            {/* Copyable Install & Supply-Chain Verification Strip */}
            <div class="grid grid-cols-1 md:grid-cols-2 divide-y md:divide-y-0 md:divide-x divide-[var(--line)] border-t border-[var(--line)] bg-[var(--surface-solid)]">
              <For each={activePlatform().commands}>
                {(c) => (
                  <div class="p-5 sm:px-8 min-w-0">
                    <div class="flex items-center justify-between gap-2 mb-2 font-mono text-[10px]">
                      <span class="text-[var(--ink-dim)] tracking-widest uppercase">
                        {c.label}
                      </span>
                      <button
                        type="button"
                        data-copy-btn={c.id}
                        onClick={() => copyCmd(c.id, c.cmd)}
                        class="px-2.5 py-1 border border-[var(--line-strong)] hover:border-[var(--signal)] cursor-pointer text-[10px] font-bold"
                      >
                        {copiedId() === c.id ? "COPIED!" : "COPY"}
                      </button>
                    </div>
                    <pre class="overflow-x-auto thin-scroll font-mono text-xs text-[var(--phosphor)] m-0 pb-1">
                      <code>{c.cmd}</code>
                    </pre>
                  </div>
                )}
              </For>
            </div>
          </div>
        </section>
      </main>

      {/* Raw Technical Footer */}
      <footer class="relative z-10 border-t border-[var(--line)] bench-panel font-mono text-[11px] text-[var(--ink-muted)]">
        <div class="max-w-[1440px] mx-auto px-5 sm:px-8 py-5 flex flex-col sm:flex-row items-center justify-between gap-3">
          <span>AUDIOSHARE ULTRA // PURE RUST · GPL-3.0-ONLY · ZERO TELEMETRY</span>
          <div class="flex flex-wrap gap-5">
            <a
              href={`https://github.com/${REPO}`}
              target="_blank"
              rel="noopener noreferrer"
              class="hover:text-[var(--ink)]"
            >
              GITHUB
            </a>
            <a
              href={RELEASES_LATEST_URL}
              target="_blank"
              rel="noopener noreferrer"
              class="hover:text-[var(--ink)]"
            >
              RELEASES
            </a>
            <a
              href={`https://github.com/${REPO}/blob/main/docs/quick-start.md`}
              target="_blank"
              rel="noopener noreferrer"
              class="hover:text-[var(--ink)]"
            >
              QUICK_START
            </a>
            <a
              href={`https://github.com/${REPO}/blob/main/docs/architecture.md`}
              target="_blank"
              rel="noopener noreferrer"
              class="hover:text-[var(--ink)]"
            >
              ARCHITECTURE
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
            aria-label={shot().title}
            class="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/85"
            onClick={(e) => {
              if (e.target === e.currentTarget) setLightboxShot(null);
            }}
          >
            <div class="bg-[var(--bg)] border border-[var(--line-strong)] max-w-5xl w-full max-h-[92vh] flex flex-col">
              <div class="px-5 py-3.5 border-b border-[var(--line)] flex items-center justify-between gap-4 font-mono">
                <div class="min-w-0">
                  <div class="text-xs font-bold truncate">{shot().title}</div>
                  <div class="text-[11px] text-[var(--ink-muted)] truncate">{shot().caption}</div>
                </div>
                <div class="flex items-center gap-2 shrink-0">
                  <button
                    type="button"
                    aria-label="Previous screenshot"
                    onClick={() => stepShot(-1)}
                    class="h-8 px-2.5 border border-[var(--line-strong)] hover:border-[var(--signal)] cursor-pointer text-xs"
                  >
                    ←
                  </button>
                  <button
                    type="button"
                    aria-label="Next screenshot"
                    onClick={() => stepShot(1)}
                    class="h-8 px-2.5 border border-[var(--line-strong)] hover:border-[var(--signal)] cursor-pointer text-xs"
                  >
                    →
                  </button>
                  <button
                    id="lightbox-close"
                    type="button"
                    aria-label="Close screenshot lightbox"
                    onClick={() => setLightboxShot(null)}
                    class="h-8 w-8 border border-[var(--line-strong)] hover:border-[var(--signal)] cursor-pointer"
                  >
                    ✕
                  </button>
                </div>
              </div>
              <div class="p-4 overflow-auto flex items-center justify-center bg-[#040507]">
                <img
                  src={shot().src}
                  alt={shot().title}
                  class="max-h-[76vh] w-auto object-contain"
                />
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
