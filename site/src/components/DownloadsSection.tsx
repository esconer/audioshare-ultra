import { createMemo, createSignal, For, Show, type Accessor } from "solid-js";
import { PLATFORM_DOWNLOADS, type OSId } from "../data/content";
import {
  formatReleaseDate,
  matchPlatformAssets,
  RELEASES_LATEST_URL,
  RELEASES_PAGE_URL,
  resolveReleaseArtifactsForOS,
  type PartitionedReleases,
  type ReleaseRecord,
} from "../utils/githubReleases";

export interface DownloadsSectionProps {
  detectedOS: OSId;
  selectedOS: Accessor<OSId>;
  setSelectedOS: (os: OSId) => void;
  partitioned: Accessor<PartitionedReleases>;
  copiedId: Accessor<string | null>;
  onCopyCmd: (id: string, cmd: string) => void;
}

type ChannelId = "stable" | "beta";

export function DownloadsSection(props: DownloadsSectionProps) {
  const [channel, setChannel] = createSignal<ChannelId>("stable");
  const [selectedArchiveTag, setSelectedArchiveTag] = createSignal<string | null>(null);
  const [archiveOpen, setArchiveOpen] = createSignal(false);
  const [showSha, setShowSha] = createSignal(false);

  const selectedArchiveRelease = createMemo<ReleaseRecord | null>(() => {
    const tag = selectedArchiveTag();
    if (!tag) return null;
    return props.partitioned().allReleases.find((r) => r.tagName === tag) ?? null;
  });

  const activeChannel = createMemo<ChannelId>(() => {
    const p = props.partitioned();
    if (channel() === "beta" && !p.latestBeta) {
      return "stable";
    }
    if (channel() === "stable" && !p.latestStable && p.latestBeta) {
      return "beta";
    }
    return channel();
  });

  const activeRelease = createMemo<ReleaseRecord | null>(() => {
    const archived = selectedArchiveRelease();
    if (archived) return archived;
    const p = props.partitioned();
    return activeChannel() === "beta"
      ? (p.latestBeta ?? p.latestStable)
      : (p.latestStable ?? p.latestBeta);
  });

  const isViewingArchive = createMemo(() => {
    const archived = selectedArchiveRelease();
    if (!archived) return false;
    const p = props.partitioned();
    return (
      archived.tagName !== p.latestStable?.tagName && archived.tagName !== p.latestBeta?.tagName
    );
  });

  const matchedAssets = createMemo(() => matchPlatformAssets(activeRelease()));
  const activePlatform = createMemo(() => PLATFORM_DOWNLOADS[props.selectedOS()]);
  const resolvedRows = createMemo(() =>
    resolveReleaseArtifactsForOS(activeRelease(), props.selectedOS())
  );
  const hasProvenance = createMemo(() =>
    Boolean(activeRelease()?.assets.some((a) => a.name.toLowerCase().endsWith(".sigstore.json")))
  );
  const hasEmptyAssets = createMemo(() => {
    const rel = activeRelease();
    return rel !== null && rel.assets.length === 0;
  });

  const resolvedCommands = createMemo(() => {
    const bySlot = matchedAssets().bySlot;
    const shaUrl = matchedAssets().sha256SumsUrl;
    const prov = hasProvenance();
    const out: Array<{ id: string; label: string; cmd: string }> = [];

    for (const c of activePlatform().commands) {
      if (c.id === "cmd-win-verify") {
        const winGui = bySlot["win-gui"];
        if (!winGui) continue;
        out.push({
          ...c,
          cmd: c.cmd.replaceAll("audioshare-ultra-gui-windows-x86_64.exe", winGui.name),
        });
      } else if (c.id === "cmd-win-slsa") {
        const winGui = bySlot["win-gui"];
        if (!winGui || !prov) continue;
        out.push({
          ...c,
          cmd: c.cmd.replaceAll("audioshare-ultra-gui-windows-x86_64.exe", winGui.name),
        });
      } else if (c.id === "cmd-linux-deb") {
        const deb = bySlot["linux-deb"];
        if (!deb) continue;
        out.push({
          ...c,
          cmd: c.cmd.replaceAll("audioshare-ultra_*_amd64.deb", deb.name),
        });
      } else if (c.id === "cmd-linux-appimage") {
        const appImg = bySlot["linux-appimage"];
        if (!appImg) continue;
        out.push({
          ...c,
          cmd: c.cmd.replaceAll("audioshare-ultra-gui-*-x86_64.AppImage", appImg.name),
        });
      } else if (c.id === "cmd-android-adb") {
        const apk = bySlot["android-apk"];
        if (!apk) continue;
        out.push({
          ...c,
          cmd: c.cmd.replaceAll("audioshare-ultra-android.apk", apk.name),
        });
      } else if (c.id === "cmd-android-sha") {
        if (!shaUrl) continue;
        out.push(c);
      } else {
        out.push(c);
      }
    }
    return out;
  });

  const releaseTag = createMemo(() => activeRelease()?.tagName ?? "LATEST");
  const releasePageUrl = createMemo(() => activeRelease()?.htmlUrl ?? RELEASES_LATEST_URL);
  const releaseMeta = createMemo(() => {
    const rel = activeRelease();
    if (!rel) return "SIGNED RELEASES";
    const dt = formatReleaseDate(rel.publishedAt);
    const channelTag = rel.prerelease ? "PRE-RELEASE" : "STABLE";
    const parts: string[] = [];
    if (dt) parts.push(dt.toUpperCase());
    parts.push(channelTag);
    if (hasProvenance()) parts.push("COSIGN + SLSA");
    return parts.join(" · ");
  });

  const hasAnySha = createMemo(() => resolvedRows().some((r) => Boolean(r.sha256)));
  const archiveCount = createMemo(() => props.partitioned().allReleases.length);

  const selectChannel = (next: ChannelId) => {
    setSelectedArchiveTag(null);
    setChannel(next);
  };

  const selectArchiveVersion = (rel: ReleaseRecord) => {
    const p = props.partitioned();
    if (rel.tagName === p.latestStable?.tagName) {
      setSelectedArchiveTag(null);
      setChannel("stable");
    } else if (rel.tagName === p.latestBeta?.tagName) {
      setSelectedArchiveTag(null);
      setChannel("beta");
    } else {
      setSelectedArchiveTag(rel.tagName);
    }
    setArchiveOpen(false);
  };

  return (
    <section id="binaries" class="bench-panel border-b border-[var(--line)]">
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

        {/* 30-Second Quick-Start Strip (v1.2.0 stable baseline preserved) */}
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

        {/* Release Channel Switcher (Stable / Beta / Previous Versions Archive) */}
        <div class="px-5 sm:px-8 py-3 border-b border-[var(--line)] flex flex-wrap items-center justify-between gap-3 font-mono text-[11px]">
          <div class="flex flex-wrap items-center gap-2" role="tablist" aria-label="Release channel">
            <button
              type="button"
              role="tab"
              aria-selected={!isViewingArchive() && activeChannel() === "stable" ? "true" : "false"}
              onClick={() => selectChannel("stable")}
              class={`px-3 py-2 border cursor-pointer transition flex items-center gap-2 ${
                !isViewingArchive() && activeChannel() === "stable"
                  ? "border-[var(--phosphor)] bg-[var(--phosphor)]/15 text-[var(--ink)] font-bold"
                  : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--line-strong)]"
              }`}
            >
              <span class="w-1.5 h-1.5 bg-[var(--phosphor)]" />
              <span>STABLE · {props.partitioned().latestStable?.tagName ?? "LATEST"}</span>
            </button>

            <Show when={props.partitioned().latestBeta}>
              {(beta) => (
                <button
                  type="button"
                  role="tab"
                  aria-selected={!isViewingArchive() && activeChannel() === "beta" ? "true" : "false"}
                  onClick={() => selectChannel("beta")}
                  class={`px-3 py-2 border cursor-pointer transition flex items-center gap-2 ${
                    !isViewingArchive() && activeChannel() === "beta"
                      ? "border-[var(--warn)] bg-[var(--warn)]/15 text-[var(--ink)] font-bold"
                      : "border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--warn)]"
                  }`}
                >
                  <span class="w-1.5 h-1.5 bg-[var(--warn)]" />
                  <span>BETA · {beta().tagName}</span>
                </button>
              )}
            </Show>
          </div>

          <div class="flex flex-wrap items-center gap-2">
            <Show when={matchedAssets().sha256SumsUrl}>
              {(url) => (
                <a
                  href={url()}
                  target="_blank"
                  rel="noopener noreferrer"
                  class="px-3 py-2 border border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--usb)] hover:text-[var(--ink)] transition"
                >
                  SHA256SUMS.TXT ↗
                </a>
              )}
            </Show>

            <Show when={hasAnySha()}>
              <button
                type="button"
                aria-expanded={showSha() ? "true" : "false"}
                onClick={() => setShowSha((s) => !s)}
                class="px-3 py-2 border border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--line-strong)] hover:text-[var(--ink)] cursor-pointer transition"
              >
                {showSha() ? "HIDE SHA-256" : "SHOW SHA-256"}
              </button>
            </Show>

            <Show when={archiveCount() > 1}>
              <button
                type="button"
                aria-expanded={archiveOpen() ? "true" : "false"}
                aria-controls="release-archive-drawer"
                onClick={() => setArchiveOpen((o) => !o)}
                class={`px-3 py-2 border cursor-pointer transition ${
                  archiveOpen() || isViewingArchive()
                    ? "border-[var(--ink)] bg-[var(--ink)] text-[var(--bg)] font-bold"
                    : "border-[var(--line-strong)] text-[var(--ink)] hover:border-[var(--signal)]"
                }`}
              >
                {archiveOpen() ? "CLOSE ARCHIVE ▴" : `ALL VERSIONS (${archiveCount()}) ▾`}
              </button>
            </Show>
          </div>
        </div>

        {/* Archived Version Banner */}
        <Show when={isViewingArchive() && activeRelease()}>
          {(rel) => (
            <div class="px-5 sm:px-8 py-2.5 border-b border-[var(--line)] bg-[var(--usb)]/12 font-mono text-[11px] flex flex-wrap items-center justify-between gap-2">
              <span class="text-[var(--ink)]">
                <strong class="text-[var(--usb)]">ARCHIVED VERSION ({rel().tagName}):</strong>{" "}
                Showing only the binaries actually published in this release.
              </span>
              <button
                type="button"
                onClick={() => selectChannel("stable")}
                class="px-2.5 py-1 border border-[var(--phosphor)] text-[var(--phosphor)] font-bold hover:bg-[var(--phosphor)]/15 cursor-pointer transition"
              >
                RETURN TO LATEST STABLE ({props.partitioned().latestStable?.tagName ?? "LATEST"})
              </button>
            </div>
          )}
        </Show>

        {/* Pre-release caution bar when Beta channel is active */}
        <Show when={!isViewingArchive() && activeChannel() === "beta" && props.partitioned().latestBeta}>
          {(beta) => (
            <div class="px-5 sm:px-8 py-2.5 border-b border-[var(--line)] bg-[var(--warn)]/10 font-mono text-[11px] flex flex-wrap items-center justify-between gap-2">
              <span class="text-[var(--ink)]">
                <strong class="text-[var(--warn)]">PRE-RELEASE CHANNEL ({beta().tagName}):</strong>{" "}
                Preview build for testing upcoming changes — behavior and performance may shift before stable.
              </span>
              <a href="#changelog" class="text-[var(--usb)] underline font-bold">
                READ NOTES ↓
              </a>
            </div>
          )}
        </Show>

        {/* OS Selector Bar */}
        <div
          class="grid grid-cols-3 border-b border-[var(--line)] font-mono text-xs"
          role="tablist"
          aria-label="Operating system"
        >
          <For each={["windows", "linux", "android"] as OSId[]}>
            {(os) => (
              <button
                type="button"
                role="tab"
                aria-selected={props.selectedOS() === os ? "true" : "false"}
                data-os-tab={os}
                onClick={() => props.setSelectedOS(os)}
                class={`py-4 px-3 sm:px-6 text-left border-r last:border-r-0 border-[var(--line)] cursor-pointer transition flex flex-wrap items-center justify-between gap-2 ${
                  props.selectedOS() === os
                    ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                    : "hover:bg-[var(--hover-bg)] text-[var(--ink-muted)]"
                }`}
              >
                <span class="tracking-widest">
                  {PLATFORM_DOWNLOADS[os].label.toUpperCase()}
                </span>
                <Show when={os === props.detectedOS}>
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

        {/* Raw Architectural Firmware Rows (Asset-Driven: Full Matrix for Newer Releases, Exact Files for Older Tags) */}
        <div class="divide-y divide-[var(--line)]">
          <For
            each={resolvedRows()}
            fallback={
              <div class="px-5 sm:px-8 py-7 font-mono text-xs text-[var(--ink-muted)] flex flex-wrap items-center justify-between gap-3">
                <span>
                  {hasEmptyAssets() ? (
                    <>
                      Release asset metadata for <strong class="text-[var(--ink)]">{releaseTag()}</strong> is
                      unavailable offline. View release assets on GitHub.
                    </>
                  ) : (
                    <>
                      No {activePlatform().label} binaries were published for{" "}
                      <strong class="text-[var(--ink)]">{releaseTag()}</strong>. Switch OS tabs or view all files on GitHub.
                    </>
                  )}
                </span>
                <a
                  href={releasePageUrl()}
                  target="_blank"
                  rel="noopener noreferrer"
                  class="px-3 py-2 border border-[var(--line-strong)] text-[var(--usb)] font-bold hover:border-[var(--usb)] transition"
                >
                  VIEW {releaseTag()} ON GITHUB ↗
                </a>
              </div>
            }
          >
            {(row) => (
              <div class="px-5 sm:px-8 py-5 grid grid-cols-1 md:grid-cols-12 gap-4 items-center hover:bg-[var(--hover-bg)] transition">
                <div class="md:col-span-5 min-w-0">
                  <div class="flex items-center gap-2 font-mono text-[10px]">
                    <span class="px-1.5 py-0.5 border border-[var(--line-strong)] text-[var(--phosphor)] font-bold">
                      {row.tag}
                    </span>
                    <span class="text-[var(--ink-dim)]">{row.format}</span>
                    <Show when={row.sizeLabel}>
                      {(size) => <span class="text-[var(--ink-dim)]">· {size()}</span>}
                    </Show>
                  </div>
                  <h3 class="mt-1.5 text-lg font-bold">{row.title}</h3>
                  <p class="mt-1 text-xs text-[var(--ink-muted)]">{row.desc}</p>
                </div>

                <div class="md:col-span-4 min-w-0 space-y-1.5">
                  <div class="px-3 py-2 border border-[var(--line)] bg-[var(--surface-solid)] font-mono text-[11px] text-[var(--ink-muted)] truncate">
                    {row.fileName}
                  </div>
                  <Show when={showSha() && row.sha256}>
                    {(hash) => (
                      <div class="px-3 py-1.5 border border-[var(--line)] bg-[var(--surface-solid)] font-mono text-[10px] text-[var(--ink-dim)] overflow-x-auto thin-scroll">
                        SHA256: <span class="text-[var(--phosphor)]">{hash()}</span>
                      </div>
                    )}
                  </Show>
                </div>

                <div class="md:col-span-3 flex md:justify-end">
                  <a
                    href={row.url}
                    target="_blank"
                    rel="noopener noreferrer"
                    class={`w-full md:w-auto px-5 py-3 font-mono text-xs font-bold tracking-wider text-center transition ${
                      row.primary
                        ? "bg-[var(--signal)] text-white hover:opacity-90"
                        : "border border-[var(--line-strong)] hover:border-[var(--ink)]"
                    }`}
                  >
                    DOWNLOAD ↓
                  </a>
                </div>
              </div>
            )}
          </For>
        </div>

        {/* Expandable Previous Versions & Pre-Release Archive */}
        <Show when={archiveOpen()}>
          <div
            id="release-archive-drawer"
            class="border-t border-[var(--line-strong)] bg-[var(--surface-solid)]"
          >
            <div class="px-5 sm:px-8 py-3.5 border-b border-[var(--line)] flex flex-wrap items-center justify-between gap-2 font-mono text-[11px]">
              <span class="font-bold tracking-[0.12em] text-[var(--ink)]">
                RELEASE ARCHIVE — SELECT ANY VERSION TO LOAD ITS PUBLISHED BINARIES
              </span>
              <a
                href={RELEASES_PAGE_URL}
                target="_blank"
                rel="noopener noreferrer"
                class="text-[var(--usb)] underline font-bold"
              >
                FULL GITHUB ARCHIVE ↗
              </a>
            </div>
            <div class="divide-y divide-[var(--line)]">
              <For each={props.partitioned().allReleases}>
                {(rel) => {
                  const matched = matchPlatformAssets(rel);
                  const win = matched.bySlot["win-gui"];
                  const deb = matched.bySlot["linux-deb"];
                  const appImg = matched.bySlot["linux-appimage"];
                  const apk = matched.bySlot["android-apk"];
                  const isActive = () => activeRelease()?.tagName === rel.tagName;
                  return (
                    <div class="px-5 sm:px-8 py-4 grid grid-cols-1 lg:grid-cols-12 gap-3 items-center font-mono text-xs">
                      <div class="lg:col-span-4 flex flex-wrap items-center gap-2 min-w-0">
                        <a
                          href={rel.htmlUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          class="font-bold text-[var(--ink)] hover:text-[var(--signal)] underline"
                        >
                          {rel.tagName}
                        </a>
                        <span
                          class={`px-1.5 py-0.5 border text-[10px] font-bold ${
                            rel.prerelease
                              ? "border-[var(--warn)] text-[var(--warn)]"
                              : "border-[var(--phosphor)] text-[var(--phosphor)]"
                          }`}
                        >
                          {rel.prerelease ? "PRE-RELEASE" : "STABLE"}
                        </span>
                        <Show when={formatReleaseDate(rel.publishedAt)}>
                          {(dt) => <span class="text-[10px] text-[var(--ink-dim)]">{dt()}</span>}
                        </Show>
                      </div>

                      <div class="lg:col-span-8 flex flex-wrap items-center gap-2 lg:justify-end text-[11px]">
                        <button
                          type="button"
                          onClick={() => selectArchiveVersion(rel)}
                          class={`px-2.5 py-1.5 border font-bold cursor-pointer transition ${
                            isActive()
                              ? "border-[var(--phosphor)] bg-[var(--phosphor)]/15 text-[var(--phosphor)]"
                              : "border-[var(--signal)] text-[var(--signal)] hover:bg-[var(--signal)] hover:text-white"
                          }`}
                        >
                          {isActive() ? "SELECTED ✓" : "SELECT"}
                        </button>
                        <Show when={win}>
                          {(a) => (
                            <a
                              href={a().url}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="px-2.5 py-1.5 border border-[var(--line-strong)] hover:border-[var(--signal)] transition"
                            >
                              WIN .EXE ↓
                            </a>
                          )}
                        </Show>
                        <Show when={deb}>
                          {(a) => (
                            <a
                              href={a().url}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="px-2.5 py-1.5 border border-[var(--line-strong)] hover:border-[var(--signal)] transition"
                            >
                              LINUX .DEB ↓
                            </a>
                          )}
                        </Show>
                        <Show when={appImg}>
                          {(a) => (
                            <a
                              href={a().url}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="px-2.5 py-1.5 border border-[var(--line-strong)] hover:border-[var(--signal)] transition"
                            >
                              APPIMAGE ↓
                            </a>
                          )}
                        </Show>
                        <Show when={apk}>
                          {(a) => (
                            <a
                              href={a().url}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="px-2.5 py-1.5 border border-[var(--line-strong)] hover:border-[var(--signal)] transition"
                            >
                              ANDROID .APK ↓
                            </a>
                          )}
                        </Show>
                        <Show when={matched.sha256SumsUrl}>
                          {(url) => (
                            <a
                              href={url()}
                              target="_blank"
                              rel="noopener noreferrer"
                              class="px-2.5 py-1.5 border border-[var(--line)] text-[var(--ink-muted)] hover:border-[var(--usb)] transition"
                            >
                              SHA256 ↗
                            </a>
                          )}
                        </Show>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>
          </div>
        </Show>

        {/* Copyable Install & Supply-Chain Verification Strip */}
        <Show when={resolvedCommands().length > 0}>
          <div class="grid grid-cols-1 md:grid-cols-2 divide-y md:divide-y-0 md:divide-x divide-[var(--line)] border-t border-[var(--line)] bg-[var(--surface-solid)]">
            <For each={resolvedCommands()}>
              {(c) => (
                <div class="p-5 sm:px-8 min-w-0">
                  <div class="flex items-center justify-between gap-2 mb-2 font-mono text-[10px]">
                    <span class="text-[var(--ink-dim)] tracking-widest uppercase">
                      {c.label}
                    </span>
                    <button
                      type="button"
                      data-copy-btn={c.id}
                      onClick={() => props.onCopyCmd(c.id, c.cmd)}
                      class="px-2.5 py-1 border border-[var(--line-strong)] hover:border-[var(--signal)] cursor-pointer text-[10px] font-bold"
                    >
                      {props.copiedId() === c.id ? "COPIED!" : "COPY"}
                    </button>
                  </div>
                  <pre class="overflow-x-auto thin-scroll font-mono text-xs text-[var(--phosphor)] m-0 pb-1">
                    <code>{c.cmd}</code>
                  </pre>
                </div>
              )}
            </For>
          </div>
        </Show>
      </div>
    </section>
  );
}
