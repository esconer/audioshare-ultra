export type PresetId = "balanced" | "gaming" | "audiophile";
export type DirectionId = "pc-to-phone" | "phone-to-pc" | "dual-tier";
export type OSId = "windows" | "linux" | "android";

export interface PresetSpec {
  id: PresetId;
  label: string;
  tag: string;
  latency: string;
  codec: string;
  recovery: string;
  pipeline: string[];
  // 3D WebGL modulation params
  waveFreq: number;
  waveSpeed: number;
  waveAmp: number;
  primaryHex: string;
  secondaryHex: string;
}

export const PRESETS: Record<PresetId, PresetSpec> = {
  balanced: {
    id: "balanced",
    label: "Balanced",
    tag: "SMART AUTO",
    latency: "17.5–30 ms USB · 26 ms+ Wi-Fi (link-dependent)",
    codec: "16-bit LPC + Opus RLD (2.5 / 5 / 10 ms)",
    recovery: "Loss-adaptive (1,2)→(2,6) RED + WSOLA/CELT PLC",
    pipeline: ["WASAPI / PipeWire", "Smart Auto LPC + Opus", "Adaptive RED", "AAudio Low-Latency"],
    waveFreq: 2.4,
    waveSpeed: 1.6,
    waveAmp: 0.72,
    primaryHex: "#34d399",
    secondaryHex: "#38bdf8",
  },
  gaming: {
    id: "gaming",
    label: "Gaming",
    tag: "5 MS LOCK",
    latency: "17.5–30 ms USB · 26 ms+ Wi-Fi (varies by band)",
    codec: "Opus RLD 2.5 ms / 1-Subframe USB PCM",
    recovery: "Tight jitter cushion + zero-lookahead CELT PLC",
    pipeline: ["Exclusive Capture", "5 ms Lock Engine", "Low-Latency Pacing", "MMAP Direct Out"],
    waveFreq: 4.2,
    waveSpeed: 3.1,
    waveAmp: 0.56,
    primaryHex: "#38bdf8",
    secondaryHex: "#22d3ee",
  },
  audiophile: {
    id: "audiophile",
    label: "Audiophile",
    tag: "24-BIT LOSSLESS",
    latency: "Bit-Exact 48 kHz Studio Pipeline",
    codec: "Reversible Mid-Side + Causal LPC (16/24-bit)",
    recovery: "Stateless LPC-RED without lossy transcoding",
    pipeline: ["24-bit Master Tap", "Causal Studio LPC", "Stateless LPC-RED", "Bit-Perfect DAC"],
    waveFreq: 1.65,
    waveSpeed: 1.1,
    waveAmp: 0.94,
    primaryHex: "#f59e0b",
    secondaryHex: "#34d399",
  },
};

export const DIRECTIONS: Array<{ id: DirectionId; label: string; short: string; desc: string }> = [
  {
    id: "pc-to-phone",
    label: "PC → Phone",
    short: "TX → RX",
    desc: "Stream desktop audio to Android speakers, IEMs, or any browser over LAN or USB.",
  },
  {
    id: "phone-to-pc",
    label: "Phone Mic → PC",
    short: "MIC ← TX",
    desc: "Use your Android phone as a pure-Rust RNNoise wireless or USB PC microphone with < 10 ms sidetone.",
  },
  {
    id: "dual-tier",
    label: "USB + Wi-Fi Dual",
    short: "DUAL-TIER",
    desc: "Wired USB peers stay 24-bit lossless while Wi-Fi peers adapt independently to 2.4 GHz congestion.",
  },
];

export interface PatchModule {
  id: string;
  code: string;
  title: string;
  subtitle: string;
  icon: string;
  badge: string;
  summary: string;
  metrics: Array<{ label: string; value: string }>;
  chain: string[];
  accent: string;
}

export const PATCHBAY_MODULES: PatchModule[] = [
  {
    id: "codec",
    code: "MOD-01",
    title: "Bit-Exact 24-bit LPC + Opus RLD",
    subtitle: "Zero-allocation Rust audio hot-path",
    icon: "./assets/icons/icon-broadcast.svg",
    badge: "AVX2 / NEON",
    summary:
      "Reversible Mid-Side + adaptive causal LPC delivers true 16-bit and 24-bit lossless with stateless LPC-RED recovery, seamlessly paired with bundled pure-Rust Opus RLD (2.5 / 5.0 / 10.0 ms up to 510 kbps).",
    metrics: [
      { label: "RT Heap Allocs", value: "0 bytes" },
      { label: "Lossless Depth", value: "16 / 24-bit" },
      { label: "Opus Ceiling", value: "510 kbps" },
    ],
    chain: ["PCM Ring", "Mid-Side + LPC", "Dual-Tier TX", "Zero-Copy Packet"],
    accent: "#38bdf8",
  },
  {
    id: "usb",
    code: "MOD-02",
    title: "Dual Wired USB + Cord-Pull Failover",
    subtitle: "Both USB ADB & zero-ADB USB Tethering",
    icon: "./assets/icons/icon-usb-bolt.svg",
    badge: "17.5–30 MS USB",
    summary:
      "Connect over zero-ADB USB Tethering UDP or zero-touch USB ADB (127.0.0.1 loopback) for typical 17.5–30 ms lossless streaming (varies by phone & audio HAL). Unplug the cable mid-song and Warm-Standby hands off smoothly to Wi-Fi without dropping the session.",
    metrics: [
      { label: "USB ADB", value: "Auto-Bridge" },
      { label: "USB Tether", value: "Zero-ADB UDP" },
      { label: "Cable Unplug", value: "Warm-Standby" },
    ],
    chain: ["USB ADB / Tether", "1-Subframe PCM", "Transport Health", "Wi-Fi Failover"],
    accent: "#34d399",
  },
  {
    id: "mic",
    code: "MOD-03",
    title: "Bidirectional RNNoise Phone Mic",
    subtitle: "Discord, Zoom & OBS ready",
    icon: "./assets/icons/icon-mic-party.svg",
    badge: "< 10 MS SIDETONE",
    summary:
      "Flip direction to turn your phone into a crisp wireless or USB PC microphone. Built-in pure-Rust RNNoise suppression, Push-to-Talk, lock-free PC speaker-bleed sidechain ducking, and instant reconnect epochs.",
    metrics: [
      { label: "Denoise", value: "Pure-Rust RNNoise" },
      { label: "Bleed Ducking", value: "-15 dB / 5 ms" },
      { label: "Monitoring", value: "< 10 ms Sidetone" },
    ],
    chain: ["AAudio Mic", "RNNoise DSP", "Wire v3 Uplink", "Virtual Mic Sink"],
    accent: "#34d399",
  },
  {
    id: "dsp",
    code: "MOD-04",
    title: "Direct-Drag EQ & 2D Room Stage",
    subtitle: "Studio mastering tools on Android",
    icon: "./assets/icons/icon-headphones-dsp.svg",
    badge: "TRUE-PEAK LIMITER",
    summary:
      "Shape your sound with a tactile 3-band direct-drag parametric curve, Night Mode DRC, Bauer Binaural Crossfeed for headphones, zero-clipping True-Peak Limiter, and multi-phone 2D Room Stage speaker sync.",
    metrics: [
      { label: "Parametric EQ", value: "±12 dB 3-Band" },
      { label: "Multi-Phone", value: "2D Room Stage" },
      { label: "Cinema Mode", value: "Experimental" },
    ],
    chain: ["3-Band Biquad", "Night DRC", "Bauer Crossfeed", "True-Peak Limiter"],
    accent: "#f59e0b",
  },
  {
    id: "sonar",
    code: "MOD-05",
    title: "Acoustic LatencySonar & Per-App Tap",
    subtitle: "Real air-gap latency measurement",
    icon: "./assets/icons/icon-sonar-ping.svg",
    badge: "CHIRP PROBE",
    summary:
      "Measure true end-to-end speaker-to-mic acoustic delay with a calibrated chirp probe, isolate individual Windows/Linux apps without virtual audio cables, and share instant QR onboarding codes.",
    metrics: [
      { label: "Measurement", value: "Acoustic Chirp" },
      { label: "App Isolation", value: "Native Per-App" },
      { label: "Kernel Drivers", value: "Zero Required" },
    ],
    chain: ["App Tap", "Chirp Probe", "OWD Telemetry", "Auto Lip-Sync"],
    accent: "#38bdf8",
  },
  {
    id: "security",
    code: "MOD-06",
    title: "AES-128-GCM, ChaCha20 & Proofs",
    subtitle: "Verified supply chain & zero telemetry",
    icon: "./assets/icons/icon-qr-scan.svg",
    badge: "86 KANI PROOFS",
    summary:
      "Optional authenticated Wire v3 encryption (hardware AES-128-GCM with ChaCha20-Poly1305 fallback) over local LAN, 100% GPL-3.0 open source with zero cloud accounts, backed by 1,404 Rust tests, 86 Kani formal proofs, Sigstore Cosign, and SLSA.",
    metrics: [
      { label: "Test Suite", value: "1,404 Rust Tests" },
      { label: "Formal Proofs", value: "86 Kani + Miri" },
      { label: "Signing", value: "Cosign + SLSA" },
    ],
    chain: ["Local LAN Only", "AEAD Cipher", "Kani Verified", "SLSA Attested"],
    accent: "#34d399",
  },
];

export interface ScreenshotItem {
  id: string;
  src: string;
  label: string;
  short: string;
  title: string;
  caption: string;
  badge: string;
}

export const DESKTOP_SHOTS: ScreenshotItem[] = [
  {
    id: "pc-1",
    src: "./assets/screenshots/pc-1.webp",
    label: "Broadcast (TX)",
    short: "1-click presets & PPM/VU",
    title: "Studio Console v4 — Broadcast (TX)",
    caption:
      "1-click Balanced, Gaming, and Audiophile presets, live Smart Auto telemetry, and calibrated 32-segment stereo PPM/VU meters.",
    badge: "DESKTOP · BROADCAST TX",
  },
  {
    id: "pc-2",
    src: "./assets/screenshots/pc-2.webp",
    label: "Receive (RX)",
    short: "EQ, Role & Drift Scope",
    title: "Studio Console v4 — Receive, EQ & Drift Scope",
    caption:
      "Listen Receiver with 3-band parametric EQ, speaker channel role selector, WSOLA sequencer counters, and live ASRC clock-drift scope.",
    badge: "DESKTOP · LISTEN RX & DSP",
  },
  {
    id: "pc-3",
    src: "./assets/screenshots/pc-3.webp",
    label: "Phone Mic",
    short: "Calls & Phone → Speakers",
    title: "Studio Console v4 — Wireless Mic & Phone Audio",
    caption:
      "Route Android microphone audio into PC calls for Discord, Zoom, or OBS, or play phone media straight through PC speakers with Acoustic Sonar.",
    badge: "DESKTOP · PHONE MIC & SPEAKERS",
  },
  {
    id: "pc-4",
    src: "./assets/screenshots/pc-4.webp",
    label: "Network",
    short: "PIN, Firewall & Hotspot",
    title: "Studio Console v4 — Encrypted LAN & Direct Hotspot",
    caption:
      "Manage PIN encryption, network interfaces, 1-click OS firewall setup, and direct 1-hop Wi-Fi hotspot mode.",
    badge: "DESKTOP · NETWORK & SECURITY",
  },
];

export const ANDROID_SHOTS: ScreenshotItem[] = [
  {
    id: "phone-1",
    src: "./assets/screenshots/phone-1.webp",
    label: "Studio Radar",
    short: "Discovery, WoL & QR",
    title: "Studio Radar — LAN Discovery & Wake-on-LAN",
    caption:
      "Auto-discovers PC hosts over mDNS/UDP, wakes sleeping desktops via Wake-on-LAN, and supports 1-tap QR scanning.",
    badge: "ANDROID · RADAR",
  },
  {
    id: "phone-2",
    src: "./assets/screenshots/phone-2.webp",
    label: "Live Stage",
    short: "Hero Halo VU & Presets",
    title: "Live Stage — 52-Bar Hero Halo VU",
    caption:
      "Real-time end-to-end latency ring, live stereo L/R meters, synced Stream Feel presets, and 1-tap mute/gain.",
    badge: "ANDROID · LIVE STAGE",
  },
  {
    id: "phone-3",
    src: "./assets/screenshots/phone-3.webp",
    label: "Broadcast",
    short: "Wireless Mic & Party",
    title: "Broadcast — Phone Mic & Party Mode",
    caption:
      "Stream your phone microphone to PC over Wi-Fi or USB with < 10 ms sidetone, or broadcast phone apps to multiple peers.",
    badge: "ANDROID · BROADCAST",
  },
  {
    id: "phone-4",
    src: "./assets/screenshots/phone-4.webp",
    label: "Pro Engine",
    short: "Codec, Focus & Wire v3",
    title: "Pro Engine & Safeguards — Wire v3",
    caption:
      "Configure Material You Obsidian theme, lossless or Opus RLD bitrate tiers, exclusive audio focus, headset-disconnect safety, and lock-screen controls.",
    badge: "ANDROID · PRO ENGINE",
  },
  {
    id: "phone-5",
    src: "./assets/screenshots/phone-5.webp",
    label: "Direct-Drag EQ",
    short: "Parametric curve & DSP",
    title: "Direct-Drag 3-Band EQ & Studio DSP",
    caption:
      "Interactive parametric curve with tactile drag handles, Night Mode DRC, Bauer Crossfeed, and zero-clipping True-Peak Limiter.",
    badge: "ANDROID · DIRECT-DRAG EQ",
  },
  {
    id: "phone-6",
    src: "./assets/screenshots/phone-6.webp",
    label: "Telemetry",
    short: "OWD graph & Lip-Sync",
    title: "Real-Time Telemetry & Lip-Sync",
    caption:
      "Live one-way delay (OWD) graph, jitter histogram, FEC/PLC recovery counters, and experimental Cinema Mode lip-sync drift readout.",
    badge: "ANDROID · TELEMETRY",
  },
  {
    id: "phone-7",
    src: "./assets/screenshots/phone-7.webp",
    label: "2D Room Stage",
    short: "Speaker role & 1 kHz ping",
    title: "2D Spatial Room Stage — Multi-Device Sync",
    caption:
      "Assign Stereo, Left, Right, Center Vocal, or Rear Surround roles across multiple phones with 1 kHz acoustic speaker ping.",
    badge: "ANDROID · ROOM 2D",
  },
];

export interface DownloadArtifact {
  slot: string;
  tag: string;
  format: string;
  title: string;
  desc: string;
  defaultFile: string;
  cta: string;
  primary?: boolean;
  matcher: (name: string) => boolean;
}

export const PLATFORM_DOWNLOADS: Record<
  OSId,
  {
    label: string;
    subtitle: string;
    artifacts: DownloadArtifact[];
    commands: Array<{ id: string; label: string; cmd: string }>;
  }
> = {
  windows: {
    label: "Windows",
    subtitle: "Windows 10 / 11 (x86_64) · Native WASAPI Loopback · Zero Kernel Drivers",
    artifacts: [
      {
        slot: "win-gui",
        tag: "RECOMMENDED",
        format: "x86_64 .exe",
        title: "Studio Console GUI",
        desc: "Portable single-binary desktop app with system tray, QR pairing, and automatic USB ADB bridge.",
        defaultFile: "audioshare-ultra-gui-windows-x86_64.exe",
        cta: "Download Windows GUI",
        primary: true,
        matcher: (n) => n === "audioshare-ultra-gui-windows-x86_64.exe",
      },
      {
        slot: "win-bundle",
        tag: "COMPLETE ZIP",
        format: "GUI + CLI .zip",
        title: "Full Windows Bundle",
        desc: "Includes Studio Console GUI and headless as-ultra CLI.",
        defaultFile: "audioshare-ultra-windows-x86_64-bundle.zip",
        cta: "Download .zip Bundle",
        matcher: (n) => n === "audioshare-ultra-windows-x86_64-bundle.zip",
      },
      {
        slot: "win-cli",
        tag: "HEADLESS",
        format: "x86_64 CLI .exe",
        title: "CLI Binary (as-ultra)",
        desc: "Scriptable host, receiver, and LatencySonar CLI for automation and servers.",
        defaultFile: "audioshare-ultra-cli-windows-x86_64.exe",
        cta: "Download CLI .exe",
        matcher: (n) => n === "audioshare-ultra-cli-windows-x86_64.exe",
      },
    ],
    commands: [
      {
        id: "cmd-win-verify",
        label: "Verify SHA-256 (PowerShell)",
        cmd: "Get-FileHash audioshare-ultra-gui-windows-x86_64.exe -Algorithm SHA256",
      },
      {
        id: "cmd-win-slsa",
        label: "Verify GitHub SLSA Provenance",
        cmd: "gh attestation verify audioshare-ultra-gui-windows-x86_64.exe --repo esconer/audioshare-ultra",
      },
    ],
  },
  linux: {
    label: "Linux",
    subtitle: "PipeWire & PulseAudio Native · Wayland & X11 · Universal AppImage, .rpm & .deb",
    artifacts: [
      {
        slot: "linux-appimage",
        tag: "RECOMMENDED · UNIVERSAL",
        format: "x86_64 .AppImage",
        title: "Portable AppImage (Any Distro)",
        desc: "Universal single-file build for Fedora, Arch, Ubuntu, Debian, NixOS & SteamOS. No distro detection needed.",
        defaultFile: "audioshare-ultra-gui-*-x86_64.AppImage",
        cta: "Download AppImage",
        primary: true,
        matcher: (n) => /^audioshare-ultra-gui-.*-x86_64\.AppImage$/.test(n),
      },
      {
        slot: "linux-rpm",
        tag: "FEDORA / RHEL / OPENSUSE",
        format: "x86_64 .rpm",
        title: "Native RPM Package",
        desc: "System-integrated RPM with GUI + CLI binaries, desktop entry, and icon.",
        defaultFile: "audioshare-ultra-*-1.x86_64.rpm",
        cta: "Download .rpm Package",
        matcher: (n) => /^audioshare-ultra-.*\.x86_64\.rpm$/.test(n),
      },
      {
        slot: "linux-deb",
        tag: "UBUNTU / DEBIAN / MINT",
        format: "amd64 .deb",
        title: "Debian / Ubuntu Package",
        desc: "Installs Studio Console GUI, as-ultra CLI, desktop launcher, and icon cleanly via apt.",
        defaultFile: "audioshare-ultra_*_amd64.deb",
        cta: "Download .deb Package",
        matcher: (n) => /^audioshare-ultra_.*_amd64\.deb$/.test(n),
      },
    ],
    commands: [
      {
        id: "cmd-linux-appimage",
        label: "Run Portable AppImage (Any Distro)",
        cmd: "chmod +x audioshare-ultra-gui-*-x86_64.AppImage && ./audioshare-ultra-gui-*-x86_64.AppImage",
      },
      {
        id: "cmd-linux-rpm",
        label: "Install .rpm Package (Fedora / RHEL)",
        cmd: "sudo dnf install ./audioshare-ultra-*.x86_64.rpm",
      },
      {
        id: "cmd-linux-deb",
        label: "Install .deb Package (Ubuntu / Debian)",
        cmd: "sudo apt install ./audioshare-ultra_*_amd64.deb",
      },
    ],
  },
  android: {
    label: "Android",
    subtitle: "Android 8–17 (ARM64 + ARMv7) · Jetpack Compose + Native Rust AAudio MMAP",
    artifacts: [
      {
        slot: "android-apk",
        tag: "SIGNED RELEASE APK",
        format: "Android 8–17 .apk",
        title: "AudioShare Ultra for Android",
        desc: "Full native Rust audio engine with Hero Halo VU, Direct-Drag 3-Band EQ, 2D Room Stage, RNNoise PC Mic, and USB ADB/Tethering.",
        defaultFile: "audioshare-ultra-android.apk",
        cta: "Download Android APK",
        primary: true,
        matcher: (n) => n === "audioshare-ultra-android.apk",
      },
    ],
    commands: [
      {
        id: "cmd-android-adb",
        label: "Install over USB via ADB",
        cmd: "adb install -r audioshare-ultra-android.apk",
      },
      {
        id: "cmd-android-sha",
        label: "Verify Checksum & SLSA",
        cmd: "sha256sum -c --ignore-missing SHA256SUMS.txt",
      },
    ],
  },
};
