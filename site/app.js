(() => {
"use strict";
// AudioShare Ultra — GitHub Pages Interactive Controller
const REPO = "esconer/audioshare-ultra";
const RELEASES_LATEST_URL = `https://github.com/${REPO}/releases/latest`;
const RELEASES_API_URL = `https://api.github.com/repos/${REPO}/releases/latest`;

// 1. Theme Toggle (Obsidian Dark <-> Braun Warm Aluminum Light)
const htmlEl = document.documentElement;
const themeToggleBtn = document.getElementById("theme-toggle");

function applyTheme(theme) {
  const next = theme === "light" ? "light" : "dark";
  htmlEl.setAttribute("data-theme", next);
  try {
    localStorage.setItem("audioshare_site_theme", next);
  } catch {
    // Ignore storage restrictions in private mode
  }
}

try {
  const saved = localStorage.getItem("audioshare_site_theme");
  if (saved === "light" || saved === "dark") applyTheme(saved);
} catch {
  // Default dark
}

themeToggleBtn?.addEventListener("click", () => {
  const cur = htmlEl.getAttribute("data-theme") === "light" ? "light" : "dark";
  applyTheme(cur === "light" ? "dark" : "light");
});

// 2. Mobile Navigation Drawer
const mobileMenuBtn = document.getElementById("mobile-menu-btn");
const mobileDrawer = document.getElementById("mobile-drawer");
const mobileDrawerClose = document.getElementById("mobile-drawer-close");
const drawerBackdrop = document.getElementById("drawer-backdrop");

function setDrawerOpen(open) {
  if (!mobileDrawer || !drawerBackdrop || !mobileMenuBtn) return;
  mobileDrawer.hidden = !open;
  drawerBackdrop.hidden = !open;
  mobileMenuBtn.setAttribute("aria-expanded", String(open));
  document.body.style.overflow = open ? "hidden" : "";
}

mobileMenuBtn?.addEventListener("click", () => setDrawerOpen(true));
mobileDrawerClose?.addEventListener("click", () => setDrawerOpen(false));
drawerBackdrop?.addEventListener("click", () => setDrawerOpen(false));
mobileDrawer?.querySelectorAll("a").forEach((link) => {
  link.addEventListener("click", () => setDrawerOpen(false));
});

// 3. 1-Click Stream Preset Interactive Console
const PRESETS = {
  balanced: {
    codecNode: "Smart Auto (LPC + Opus RLD)",
    fecNode: "Adaptive RED + LPC-RED",
    latencyNode: "20–35 ms Wi-Fi / < 17 ms USB",
    codec: "16-bit LPC + Opus RLD (2.5 / 5 / 10 ms)",
    recovery: "Loss-adaptive (1,2)→(2,6) RED + WSOLA/CELT PLC",
    best: "Everyday Wi-Fi listening, movies, calls & BT coexistence",
  },
  gaming: {
    codecNode: "Ultra-Low Latency (5 ms Lock)",
    fecNode: "Low-Latency Pacing + Dual-Tier TX",
    latencyNode: "< 17 ms USB / ~18 ms 5 GHz Wi-Fi",
    codec: "Opus RLD 2.5 ms / 1-subframe USB PCM",
    recovery: "Tight jitter cushion + zero-lookahead CELT PLC",
    best: "Competitive PC gaming over 5 GHz Wi-Fi, USB ADB, or USB Tethering",
  },
  audiophile: {
    codecNode: "Bit-Exact 16/24-bit Studio LPC",
    fecNode: "Stateless LPC-RED Lossless Recovery",
    latencyNode: "Zero-Loss Studio Pipeline",
    codec: "Reversible Mid-Side + Causal LPC (16-bit & 24-bit)",
    recovery: "Stateless LPC-RED without lossy transcoding",
    best: "Critical listening, mastering monitors & hi-res studio playback",
  },
};

const presetTabs = document.querySelectorAll(".preset-tab");
const presetCodecNode = document.getElementById("preset-codec-node");
const presetFecNode = document.getElementById("preset-fec-node");
const presetLatencyNode = document.getElementById("preset-latency-node");
const presetCodec = document.getElementById("preset-codec");
const presetRecovery = document.getElementById("preset-recovery");
const presetBest = document.getElementById("preset-best");

presetTabs.forEach((tab) => {
  tab.addEventListener("click", () => {
    const key = tab.getAttribute("data-preset");
    const spec = key && PRESETS[key];
    if (!spec) return;
    presetTabs.forEach((t) => {
      const active = t === tab;
      t.classList.toggle("is-active", active);
      t.setAttribute("aria-selected", String(active));
    });
    if (presetCodecNode) presetCodecNode.textContent = spec.codecNode;
    if (presetFecNode) presetFecNode.textContent = spec.fecNode;
    if (presetLatencyNode) presetLatencyNode.textContent = spec.latencyNode;
    if (presetCodec) presetCodec.textContent = spec.codec;
    if (presetRecovery) presetRecovery.textContent = spec.recovery;
    if (presetBest) presetBest.textContent = spec.best;
  });
});

// 4. Screenshot Showcase Tabs & Lightbox Modal
const galleryTabBtns = document.querySelectorAll("[data-gallery-tab]");
const galleryDesktop = document.getElementById("gallery-desktop");
const galleryAndroid = document.getElementById("gallery-android");

galleryTabBtns.forEach((btn) => {
  btn.addEventListener("click", () => {
    const target = btn.getAttribute("data-gallery-tab");
    galleryTabBtns.forEach((b) => {
      const active = b === btn;
      b.classList.toggle("is-active", active);
      b.setAttribute("aria-selected", String(active));
    });
    if (galleryDesktop) galleryDesktop.hidden = target !== "desktop";
    if (galleryAndroid) galleryAndroid.hidden = target !== "android";
  });
});

const desktopStageImg = document.getElementById("desktop-stage-img");
const desktopStageTitle = document.getElementById("desktop-stage-title");
const desktopStageCaption = document.getElementById("desktop-stage-caption");
const androidStageImg = document.getElementById("android-stage-img");
const androidStageTitle = document.getElementById("android-stage-title");
const androidStageCaption = document.getElementById("android-stage-caption");

document.querySelectorAll("[data-platform]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const platform = btn.getAttribute("data-platform");
    const src = btn.getAttribute("data-src") || "";
    const title = btn.getAttribute("data-title") || "";
    const caption = btn.getAttribute("data-caption") || "";

    document.querySelectorAll(`[data-platform="${platform}"]`).forEach((el) => {
      el.classList.toggle("is-active", el === btn);
    });

    if (platform === "desktop") {
      if (desktopStageImg) {
        desktopStageImg.src = src;
        desktopStageImg.alt = title;
      }
      if (desktopStageTitle) desktopStageTitle.textContent = title;
      if (desktopStageCaption) desktopStageCaption.textContent = caption;
    } else if (platform === "android") {
      if (androidStageImg) {
        androidStageImg.src = src;
        androidStageImg.alt = title;
      }
      if (androidStageTitle) androidStageTitle.textContent = title;
      if (androidStageCaption) androidStageCaption.textContent = caption;
    }
  });
});

// Lightbox Modal
const lightbox = document.getElementById("lightbox");
const lightboxImg = document.getElementById("lightbox-img");
const lightboxTitle = document.getElementById("lightbox-title");
const lightboxDesc = document.getElementById("lightbox-desc");
const lightboxClose = document.getElementById("lightbox-close");
const lightboxBackdrop = document.getElementById("lightbox-backdrop");

function openLightbox(src, title, desc) {
  if (!lightbox || !lightboxImg) return;
  lightboxImg.src = src;
  lightboxImg.alt = title || "Screenshot preview";
  if (lightboxTitle) lightboxTitle.textContent = title || "Screenshot Preview";
  if (lightboxDesc) lightboxDesc.textContent = desc || "";
  lightbox.hidden = false;
  document.body.style.overflow = "hidden";
  lightboxClose?.focus();
}

function closeLightbox() {
  if (!lightbox) return;
  lightbox.hidden = true;
  document.body.style.overflow = "";
}

document.querySelectorAll("[data-lightbox-src]").forEach((trigger) => {
  trigger.addEventListener("click", () => {
    openLightbox(
      trigger.getAttribute("data-lightbox-src") || "",
      trigger.getAttribute("data-lightbox-title") || "",
      trigger.getAttribute("data-lightbox-desc") || ""
    );
  });
});

document.getElementById("desktop-stage-trigger")?.addEventListener("click", () => {
  openLightbox(
    desktopStageImg?.getAttribute("src") || "",
    desktopStageTitle?.textContent || "",
    desktopStageCaption?.textContent || ""
  );
});
document.getElementById("desktop-zoom-btn")?.addEventListener("click", () => {
  openLightbox(
    desktopStageImg?.getAttribute("src") || "",
    desktopStageTitle?.textContent || "",
    desktopStageCaption?.textContent || ""
  );
});
document.getElementById("android-stage-trigger")?.addEventListener("click", () => {
  openLightbox(
    androidStageImg?.getAttribute("src") || "",
    androidStageTitle?.textContent || "",
    androidStageCaption?.textContent || ""
  );
});
document.getElementById("android-zoom-btn")?.addEventListener("click", () => {
  openLightbox(
    androidStageImg?.getAttribute("src") || "",
    androidStageTitle?.textContent || "",
    androidStageCaption?.textContent || ""
  );
});

lightboxClose?.addEventListener("click", closeLightbox);
lightboxBackdrop?.addEventListener("click", closeLightbox);

document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    if (lightbox && !lightbox.hidden) closeLightbox();
    if (mobileDrawer && !mobileDrawer.hidden) setDrawerOpen(false);
  }
});

// 5. OS Auto-Detection & Download Platform Tabs
function detectUserOS() {
  const ua = (navigator.userAgent || "").toLowerCase();
  if (ua.includes("android")) return "android";
  if (ua.includes("win")) return "windows";
  if (ua.includes("linux") || ua.includes("x11")) return "linux";
  return "windows";
}

const detectedOS = detectUserOS();
const osTabs = document.querySelectorAll("[data-os-tab]");
const osPanels = {
  windows: document.getElementById("os-panel-windows"),
  linux: document.getElementById("os-panel-linux"),
  android: document.getElementById("os-panel-android"),
};

function selectOSTab(os) {
  osTabs.forEach((tab) => {
    const active = tab.getAttribute("data-os-tab") === os;
    tab.classList.toggle("is-active", active);
    tab.setAttribute("aria-selected", String(active));
  });
  Object.entries(osPanels).forEach(([key, panel]) => {
    if (panel) panel.hidden = key !== os;
  });
}

osTabs.forEach((tab) => {
  tab.addEventListener("click", () => {
    const os = tab.getAttribute("data-os-tab");
    if (os) selectOSTab(os);
  });
});

// Highlight detected OS badge & hero CTA label
const badge = document.querySelector(`[data-detected-for="${detectedOS}"]`);
if (badge) badge.hidden = false;
selectOSTab(detectedOS);

const heroDownloadLabel = document.getElementById("hero-download-label");
const heroLabels = {
  windows: "Download for Windows",
  linux: "Download for Linux",
  android: "Download for Android",
};
if (heroDownloadLabel && heroLabels[detectedOS]) {
  heroDownloadLabel.textContent = heroLabels[detectedOS];
}

// 6. Live GitHub Releases Hydration (Graceful Offline Fallback)
function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const mb = bytes / (1024 * 1024);
  return mb >= 1 ? `${mb.toFixed(1)} MB` : `${Math.round(bytes / 1024)} KB`;
}

const ASSET_MATCHERS = {
  "win-gui": (n) => n === "audioshare-ultra-gui-windows-x86_64.exe",
  "win-bundle": (n) => n === "audioshare-ultra-windows-x86_64-bundle.zip",
  "win-cli": (n) => n === "audioshare-ultra-cli-windows-x86_64.exe",
  "linux-deb": (n) => /^audioshare-ultra_.*_amd64\.deb$/.test(n),
  "linux-appimage": (n) => /^audioshare-ultra-gui-.*-x86_64\.AppImage$/.test(n),
  "linux-rpm": (n) => /^audioshare-ultra-.*\.x86_64\.rpm$/.test(n),
  "linux-tar": (n) => n === "audioshare-ultra-linux-x86_64-bundle.tar.gz",
  "linux-cli": (n) => n === "audioshare-ultra-cli-linux-x86_64",
  "android-apk": (n) => n === "audioshare-ultra-android.apk",
};

async function hydrateLatestRelease() {
  const tagEl = document.getElementById("dl-release-tag");
  const metaEl = document.getElementById("dl-release-meta");
  const pillEl = document.getElementById("release-pill-text");
  const pageLink = document.getElementById("dl-release-page-link");

  // Skip remote fetch when previewed offline via file:// or local test origin
  if (location.protocol === "file:" || location.hostname.endsWith(".local")) {
    if (metaEl) metaEl.textContent = "Direct builds available on GitHub Releases · Signed with Cosign & SLSA";
    return;
  }

  try {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 4500);
    const res = await fetch(RELEASES_API_URL, {
      headers: { Accept: "application/vnd.github+json" },
      signal: controller.signal,
    });
    clearTimeout(timer);
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = await res.json();
    const tag = typeof data.tag_name === "string" ? data.tag_name : "Latest";
    const published = data.published_at
      ? new Date(data.published_at).toLocaleDateString(undefined, {
          year: "numeric",
          month: "short",
          day: "numeric",
        })
      : "";

    if (tagEl) tagEl.textContent = tag;
    if (pillEl) pillEl.textContent = `${tag} · GPL-3.0`;
    if (metaEl) {
      metaEl.textContent = published
        ? `Published ${published} · Signed with Sigstore Cosign & SLSA Provenance`
        : "Signed with Sigstore Cosign & SLSA Provenance";
    }
    if (pageLink && data.html_url) pageLink.href = data.html_url;

    const assets = Array.isArray(data.assets) ? data.assets : [];
    Object.entries(ASSET_MATCHERS).forEach(([slot, matchFn]) => {
      const asset = assets.find((a) => typeof a.name === "string" && matchFn(a.name));
      if (!asset) return;
      const linkEl = document.querySelector(`[data-asset-link="${slot}"]`);
      const nameEl = document.querySelector(`[data-asset-name="${slot}"]`);
      const sizeEl = document.querySelector(`[data-asset-size="${slot}"]`);
      if (linkEl && asset.browser_download_url) linkEl.href = asset.browser_download_url;
      if (nameEl) nameEl.textContent = asset.name;
      if (sizeEl && asset.size) sizeEl.textContent = formatBytes(asset.size);
    });
  } catch {
    if (metaEl) {
      metaEl.textContent = "Direct downloads hosted on GitHub Releases · Signed with Cosign & SLSA";
    }
    if (pageLink) pageLink.href = RELEASES_LATEST_URL;
  }
}

hydrateLatestRelease();

// 7. Copy-to-Clipboard Buttons
document.querySelectorAll("[data-copy-target]").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const id = btn.getAttribute("data-copy-target");
    const target = id && document.getElementById(id);
    if (!target) return;
    const text = target.textContent || "";
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      }
      btn.textContent = "Copied!";
      btn.classList.add("is-copied");
      setTimeout(() => {
        btn.textContent = "Copy";
        btn.classList.remove("is-copied");
      }, 1600);
    } catch {
      btn.textContent = "Copied!";
      setTimeout(() => {
        btn.textContent = "Copy";
      }, 1200);
    }
  });
});

// 8. Subtle Animated Studio VU Meter (Respects prefers-reduced-motion)
const vuCanvas = document.getElementById("vu-canvas");
const vuDbEl = document.getElementById("vu-db");

if (vuCanvas && vuCanvas.getContext) {
  const ctx = vuCanvas.getContext("2d");
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const segments = 24;
  let phase = 0;

  function drawMeter(level) {
    if (!ctx) return;
    const w = vuCanvas.width;
    const h = vuCanvas.height;
    ctx.clearRect(0, 0, w, h);
    const gap = 3;
    const segW = (w - gap * (segments - 1)) / segments;
    const lit = Math.round(level * segments);
    const isLight = htmlEl.getAttribute("data-theme") === "light";

    for (let i = 0; i < segments; i++) {
      const x = i * (segW + gap);
      if (i < lit) {
        ctx.fillStyle = i > 19 ? "#f59e0b" : i > 14 ? "#38bdf8" : "#34d399";
      } else {
        ctx.fillStyle = isLight ? "rgba(15,23,42,0.12)" : "rgba(148,163,184,0.16)";
      }
      ctx.fillRect(x, 3, segW, h - 6);
    }
    if (vuDbEl) {
      const db = (-36 + level * 28).toFixed(1);
      vuDbEl.textContent = `${db} dBFS`;
    }
  }

  if (reducedMotion) {
    drawMeter(0.64);
  } else {
    let lastTick = 0;
    function loop(ts) {
      if (ts - lastTick > 90) {
        lastTick = ts;
        phase += 0.24;
        const level = 0.56 + 0.16 * Math.sin(phase) + 0.08 * Math.sin(phase * 2.3);
        drawMeter(Math.max(0.25, Math.min(0.88, level)));
      }
      requestAnimationFrame(loop);
    }
    requestAnimationFrame(loop);
  }
}

})();
