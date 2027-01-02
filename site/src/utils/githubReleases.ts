import { PLATFORM_DOWNLOADS, type OSId } from "../data/content";
import { toSafeGitHubHttpsUrl } from "./safeMarkdown";

export const REPO = "esconer/audioshare-ultra";
export const RELEASES_PAGE_URL = `https://github.com/${REPO}/releases`;
export const RELEASES_LATEST_URL = `https://github.com/${REPO}/releases/latest`;
export const RELEASES_API_URL = `https://api.github.com/repos/${REPO}/releases?per_page=20`;

const CACHE_KEY = "audioshare_releases_cache_v1";
const CACHE_TTL_MS = 15 * 60 * 1000;
const MAX_FUTURE_SKEW_MS = 5 * 60 * 1000;

export interface ReleaseAsset {
  name: string;
  url: string;
  size: number;
  sizeLabel: string;
}

export interface ReleaseRecord {
  tagName: string;
  name: string;
  publishedAt: string;
  prerelease: boolean;
  draft: boolean;
  htmlUrl: string;
  body: string;
  assets: ReleaseAsset[];
  sha256Map: Record<string, string>;
}

export interface ReleasesSnapshot {
  generatedAt: string;
  source: "fallback" | "baked" | "cache" | "live";
  releases: ReleaseRecord[];
}

export interface PartitionedReleases {
  latestStable: ReleaseRecord | null;
  latestBeta: ReleaseRecord | null;
  allReleases: ReleaseRecord[];
  archiveReleases: ReleaseRecord[];
}

export interface HydratedAsset {
  url: string;
  name: string;
  size: string;
  sha256?: string;
}

export interface MatchedReleaseAssets {
  bySlot: Record<string, HydratedAsset>;
  sha256SumsUrl: string | null;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const mb = bytes / (1024 * 1024);
  return mb >= 1 ? `${mb.toFixed(1)} MB` : `${Math.round(bytes / 1024)} KB`;
}

export function formatReleaseDate(iso: string): string {
  if (!iso) return "";
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) return "";
  return parsed.toLocaleDateString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    timeZone: "UTC",
  });
}

export function parseSha256Sums(text: string): Record<string, string> {
  const map: Record<string, string> = {};
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const match = /^([a-fA-F0-9]{64})\s+\*?(.+)$/.exec(line);
    if (!match) continue;
    const hash = match[1].toLowerCase();
    const filename = match[2].trim().replace(/^\.\//, "");
    if (filename) {
      map[filename] = hash;
    }
  }
  return map;
}

export function lookupSha256(
  sha256Map: Record<string, string>,
  fileName: string
): string | undefined {
  if (Object.prototype.hasOwnProperty.call(sha256Map, fileName)) {
    return sha256Map[fileName];
  }
  const normalizedTarget = fileName.replace(/~/g, ".");
  if (Object.prototype.hasOwnProperty.call(sha256Map, normalizedTarget)) {
    return sha256Map[normalizedTarget];
  }
  for (const [key, hash] of Object.entries(sha256Map)) {
    if (key.replace(/~/g, ".") === normalizedTarget) {
      return hash;
    }
  }
  return undefined;
}

function parseTimestamp(iso: string): number {
  const t = Date.parse(iso);
  return Number.isFinite(t) ? t : 0;
}

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: string[];
}

function parseSemver(tag: string): ParsedSemver | null {
  const cleaned = tag.trim().replace(/^v/i, "").split("+")[0];
  const match = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/.exec(cleaned);
  if (!match) return null;
  return {
    major: Number.parseInt(match[1], 10),
    minor: Number.parseInt(match[2], 10),
    patch: Number.parseInt(match[3], 10),
    prerelease: match[4] ? match[4].split(".") : [],
  };
}

function compareSemverAsc(a: ParsedSemver, b: ParsedSemver): number {
  if (a.major !== b.major) return a.major - b.major;
  if (a.minor !== b.minor) return a.minor - b.minor;
  if (a.patch !== b.patch) return a.patch - b.patch;

  const aPre = a.prerelease;
  const bPre = b.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const len = Math.min(aPre.length, bPre.length);
  for (let i = 0; i < len; i++) {
    const ai = aPre[i];
    const bi = bPre[i];
    if (ai === bi) continue;
    const aNum = /^\d+$/.test(ai);
    const bNum = /^\d+$/.test(bi);
    if (aNum && bNum) return Number.parseInt(ai, 10) - Number.parseInt(bi, 10);
    if (aNum) return -1;
    if (bNum) return 1;
    return ai < bi ? -1 : 1;
  }
  return aPre.length - bPre.length;
}

export function compareReleasesDesc(a: ReleaseRecord, b: ReleaseRecord): number {
  const sa = parseSemver(a.tagName);
  const sb = parseSemver(b.tagName);
  if (sa && sb) {
    const diff = compareSemverAsc(sb, sa);
    if (diff !== 0) return diff;
  } else if (sa && !sb) {
    return -1;
  } else if (!sa && sb) {
    return 1;
  }
  const timeDiff = parseTimestamp(b.publishedAt) - parseTimestamp(a.publishedAt);
  if (timeDiff !== 0) return timeDiff;
  return b.tagName.localeCompare(a.tagName);
}

function normalizeSha256Map(rawSha: unknown): Record<string, string> {
  const sha256Map: Record<string, string> = {};
  if (rawSha && typeof rawSha === "object" && !Array.isArray(rawSha)) {
    for (const [k, v] of Object.entries(rawSha as Record<string, unknown>)) {
      if (typeof v === "string" && /^[a-fA-F0-9]{64}$/.test(v)) {
        sha256Map[k] = v.toLowerCase();
      }
    }
  }
  return sha256Map;
}

function normalizeAssets(rawAssets: unknown, allowUrlField: boolean): ReleaseAsset[] {
  if (!Array.isArray(rawAssets)) return [];
  const assets: ReleaseAsset[] = [];
  for (const item of rawAssets) {
    if (!item || typeof item !== "object") continue;
    const a = item as Record<string, unknown>;
    const assetName = typeof a.name === "string" ? a.name.trim() : "";
    const candidateUrl = allowUrlField
      ? (a.browser_download_url ?? a.url)
      : a.browser_download_url;
    const url = toSafeGitHubHttpsUrl(candidateUrl);
    const size = typeof a.size === "number" && Number.isFinite(a.size) && a.size >= 0 ? a.size : 0;
    if (assetName && url) {
      assets.push({ name: assetName, url, size, sizeLabel: formatBytes(size) });
    }
  }
  return assets;
}

export function normalizeGitHubRelease(raw: unknown): ReleaseRecord | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r.draft === true) return null;
  const tagName = typeof r.tag_name === "string" ? r.tag_name.trim() : "";
  if (!tagName) return null;

  const htmlUrl =
    toSafeGitHubHttpsUrl(r.html_url) ?? `${RELEASES_PAGE_URL}/tag/${encodeURIComponent(tagName)}`;
  const name =
    typeof r.name === "string" && r.name.trim().length > 0 ? r.name.trim() : tagName;
  const publishedAt = typeof r.published_at === "string" ? r.published_at : "";
  const prerelease = r.prerelease === true;
  const body = typeof r.body === "string" ? r.body : "";

  return {
    tagName,
    name,
    publishedAt,
    prerelease,
    draft: false,
    htmlUrl,
    body,
    assets: normalizeAssets(r.assets, false),
    sha256Map: normalizeSha256Map(r.sha256Map),
  };
}

function normalizeStoredRelease(raw: unknown): ReleaseRecord | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r.draft === true) return null;
  const tagName =
    typeof r.tagName === "string"
      ? r.tagName.trim()
      : typeof r.tag_name === "string"
        ? r.tag_name.trim()
        : "";
  if (!tagName) return null;

  const htmlUrl =
    toSafeGitHubHttpsUrl(r.htmlUrl ?? r.html_url) ??
    `${RELEASES_PAGE_URL}/tag/${encodeURIComponent(tagName)}`;
  const name =
    typeof r.name === "string" && r.name.trim().length > 0 ? r.name.trim() : tagName;
  const publishedAt =
    typeof r.publishedAt === "string"
      ? r.publishedAt
      : typeof r.published_at === "string"
        ? r.published_at
        : "";
  const prerelease = r.prerelease === true;
  const body = typeof r.body === "string" ? r.body : "";

  return {
    tagName,
    name,
    publishedAt,
    prerelease,
    draft: false,
    htmlUrl,
    body,
    assets: normalizeAssets(r.assets, true),
    sha256Map: normalizeSha256Map(r.sha256Map),
  };
}

export function normalizeBakedSnapshot(raw: unknown): ReleaseRecord[] {
  if (!raw || typeof raw !== "object") return [];
  const snap = raw as Record<string, unknown>;
  const list = Array.isArray(snap.releases) ? snap.releases : [];
  const out: ReleaseRecord[] = [];
  for (const item of list) {
    const normalized = normalizeStoredRelease(item);
    if (normalized) out.push(normalized);
  }
  return out;
}

function enrichAuthoritativeReleases(
  authoritative: ReleaseRecord[],
  supplemental: ReleaseRecord[]
): ReleaseRecord[] {
  const byTag = new Map<string, ReleaseRecord>();
  for (const sup of supplemental) {
    if (!sup.draft) byTag.set(sup.tagName, sup);
  }
  const out: ReleaseRecord[] = [];
  for (const live of authoritative) {
    if (live.draft) continue;
    const existing = byTag.get(live.tagName);
    out.push({
      ...live,
      body: live.body.trim().length > 0 ? live.body : existing?.body ?? "",
      sha256Map:
        Object.keys(live.sha256Map).length > 0 ? live.sha256Map : existing?.sha256Map ?? {},
    });
  }
  return out.sort(compareReleasesDesc);
}

export function mergeReleases(
  primary: ReleaseRecord[],
  fallback: ReleaseRecord[]
): ReleaseRecord[] {
  const byTag = new Map<string, ReleaseRecord>();
  for (const fb of fallback) {
    if (!fb.draft) byTag.set(fb.tagName, fb);
  }
  for (const live of primary) {
    if (live.draft) continue;
    const existing = byTag.get(live.tagName);
    byTag.set(live.tagName, {
      ...live,
      body: live.body.trim().length > 0 ? live.body : existing?.body ?? "",
      sha256Map:
        Object.keys(live.sha256Map).length > 0 ? live.sha256Map : existing?.sha256Map ?? {},
    });
  }
  return Array.from(byTag.values()).sort(compareReleasesDesc);
}

export function partitionReleases(releases: ReleaseRecord[]): PartitionedReleases {
  const visible = releases.filter((r) => !r.draft).slice().sort(compareReleasesDesc);

  const latestStable = visible.find((r) => !r.prerelease) ?? null;
  const newestBeta = visible.find((r) => r.prerelease) ?? null;

  // Only surface Beta channel pill when a pre-release is strictly newer than Latest Stable
  // (or when no stable release exists yet).
  const latestBeta =
    newestBeta && (!latestStable || compareReleasesDesc(newestBeta, latestStable) < 0)
      ? newestBeta
      : null;

  const archiveReleases = visible.filter(
    (r) => r.tagName !== latestStable?.tagName && r.tagName !== latestBeta?.tagName
  );

  return {
    latestStable,
    latestBeta,
    allReleases: visible,
    archiveReleases,
  };
}

const SAFE_ASSET_FILENAME_RE = /^[A-Za-z0-9._+-]+$/;

export function isSafeAssetFilename(name: string): boolean {
  return (
    name.length > 0 &&
    name.length <= 200 &&
    name !== "." &&
    name !== ".." &&
    !name.startsWith("-") &&
    !name.includes("..") &&
    SAFE_ASSET_FILENAME_RE.test(name)
  );
}

export function posixShellQuote(value: string): string {
  return `'${value.replaceAll("'", () => "'\"'\"'")}'`;
}

export function matchPlatformAssets(release: ReleaseRecord | null): MatchedReleaseAssets {
  const bySlot: Record<string, HydratedAsset> = {};
  if (!release) {
    return { bySlot, sha256SumsUrl: null };
  }

  for (const plat of Object.values(PLATFORM_DOWNLOADS) as Array<(typeof PLATFORM_DOWNLOADS)[OSId]>) {
    for (const art of plat.artifacts) {
      const found = release.assets.find(
        (a) => isSafeAssetFilename(a.name) && art.matcher(a.name)
      );
      if (found) {
        bySlot[art.slot] = {
          url: found.url,
          name: found.name,
          size: found.sizeLabel,
          sha256: lookupSha256(release.sha256Map, found.name),
        };
      }
    }
  }

  const shaAsset = release.assets.find((a) => a.name === "SHA256SUMS.txt");
  return {
    bySlot,
    sha256SumsUrl: shaAsset?.url ?? null,
  };
}

export function resolvePlatformCommands(
  commands: Array<{ id: string; label: string; cmd: string }>,
  matched: MatchedReleaseAssets,
  hasProvenance: boolean
): Array<{ id: string; label: string; cmd: string }> {
  const bySlot = matched.bySlot;
  const shaUrl = matched.sha256SumsUrl;
  const out: Array<{ id: string; label: string; cmd: string }> = [];

  for (const c of commands) {
    if (c.id === "cmd-win-verify") {
      const winGui = bySlot["win-gui"];
      if (!winGui || !isSafeAssetFilename(winGui.name)) continue;
      out.push({
        ...c,
        cmd: c.cmd.replaceAll("audioshare-ultra-gui-windows-x86_64.exe", () => winGui.name),
      });
    } else if (c.id === "cmd-win-slsa") {
      const winGui = bySlot["win-gui"];
      if (!winGui || !hasProvenance || !isSafeAssetFilename(winGui.name)) continue;
      out.push({
        ...c,
        cmd: c.cmd.replaceAll("audioshare-ultra-gui-windows-x86_64.exe", () => winGui.name),
      });
    } else if (c.id === "cmd-linux-deb") {
      const deb = bySlot["linux-deb"];
      if (!deb || !isSafeAssetFilename(deb.name)) continue;
      const quoted = posixShellQuote(`./${deb.name}`);
      out.push({
        ...c,
        cmd: c.cmd.replaceAll("./audioshare-ultra_*_amd64.deb", () => quoted),
      });
    } else if (c.id === "cmd-linux-rpm") {
      const rpm = bySlot["linux-rpm"];
      if (!rpm || !isSafeAssetFilename(rpm.name)) continue;
      const quoted = posixShellQuote(`./${rpm.name}`);
      out.push({
        ...c,
        cmd: c.cmd.replaceAll("./audioshare-ultra-*.x86_64.rpm", () => quoted),
      });
    } else if (c.id === "cmd-linux-appimage") {
      const appImg = bySlot["linux-appimage"];
      if (!appImg || !isSafeAssetFilename(appImg.name)) continue;
      const quoted = posixShellQuote(appImg.name);
      const quotedExec = posixShellQuote(`./${appImg.name}`);
      out.push({
        ...c,
        cmd: c.cmd
          .replaceAll("./audioshare-ultra-gui-*-x86_64.AppImage", () => quotedExec)
          .replaceAll("audioshare-ultra-gui-*-x86_64.AppImage", () => quoted),
      });
    } else if (c.id === "cmd-android-adb") {
      const apk = bySlot["android-apk"];
      if (!apk || !isSafeAssetFilename(apk.name)) continue;
      out.push({
        ...c,
        cmd: c.cmd.replaceAll("audioshare-ultra-android.apk", () => apk.name),
      });
    } else if (c.id === "cmd-android-sha") {
      if (!shaUrl) continue;
      out.push(c);
    } else {
      out.push(c);
    }
  }
  return out;
}

interface CachedPayload {
  fetchedAt: number;
  etag?: string;
  releases: ReleaseRecord[];
}

function readCache(): CachedPayload | null {
  try {
    const raw = localStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const obj = parsed as Record<string, unknown>;
    if (typeof obj.fetchedAt !== "number" || !Number.isFinite(obj.fetchedAt) || obj.fetchedAt <= 0 || obj.fetchedAt > Date.now() + MAX_FUTURE_SKEW_MS) {
      return null;
    }
    if (!Array.isArray(obj.releases)) return null;

    const sanitized: ReleaseRecord[] = [];
    for (const item of obj.releases) {
      const normalized = normalizeStoredRelease(item);
      if (normalized) sanitized.push(normalized);
    }
    if (sanitized.length === 0) return null;

    return {
      fetchedAt: obj.fetchedAt,
      etag: typeof obj.etag === "string" ? obj.etag : undefined,
      releases: sanitized,
    };
  } catch {
    return null;
  }
}

function writeCache(payload: CachedPayload): void {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify(payload));
  } catch {
    // ignore quota/private-mode errors
  }
}

export function isLocalDevHost(): boolean {
  try {
    return (
      location.protocol === "file:" ||
      location.hostname === "127.0.0.1" ||
      location.hostname === "localhost" ||
      location.hostname.endsWith(".local")
    );
  } catch {
    return true;
  }
}

export async function loadReleasesHybrid(
  fallback: ReleaseRecord[],
  onUpdate: (snapshot: ReleasesSnapshot) => void,
  signal?: AbortSignal
): Promise<void> {
  if (signal?.aborted) {
    return;
  }
  let current = fallback;
  let bakedGeneratedAt = 0;

  // 1. Try build-time baked ./releases.json (0 external API calls, works offline on Pages)
  if (!isLocalDevHost() || (typeof location !== "undefined" && location.protocol.startsWith("http"))) {
    const bakedController = new AbortController();
    const bakedTimer = globalThis.setTimeout(() => bakedController.abort(), 4500);
    const forwardBakedAbort = () => bakedController.abort();
    signal?.addEventListener("abort", forwardBakedAbort, { once: true });
    try {
      const res = await fetch("./releases.json", { signal: bakedController.signal });
      if (res.ok) {
        const rawJson = (await res.json()) as unknown;
        if (rawJson && typeof rawJson === "object" && !Array.isArray(rawJson)) {
          const gen = (rawJson as Record<string, unknown>).generatedAt;
          if (typeof gen === "string") {
            bakedGeneratedAt = parseTimestamp(gen);
          }
        }
        const baked = normalizeBakedSnapshot(rawJson);
        if (baked.length > 0) {
          if (bakedGeneratedAt === 0) {
            bakedGeneratedAt = baked.reduce(
              (max, r) => Math.max(max, parseTimestamp(r.publishedAt)),
              0
            );
          }
          if (signal?.aborted) {
            return;
          }
          current = mergeReleases(baked, fallback);
          onUpdate({
            generatedAt:
              bakedGeneratedAt > 0
                ? new Date(bakedGeneratedAt).toISOString()
                : new Date().toISOString(),
            source: "baked",
            releases: current,
          });
        }
      }
    } catch {
      // baked snapshot optional in local dev
    } finally {
      globalThis.clearTimeout(bakedTimer);
      signal?.removeEventListener("abort", forwardBakedAbort);
    }
  }

  if (signal?.aborted) {
    return;
  }

  // 2. Skip live GitHub REST API on local/file hosts
  if (isLocalDevHost()) {
    return;
  }

  // 3. Check localStorage TTL cache + ETag conditional refresh
  let cached: CachedPayload | null = null;
  try {
    cached = readCache();
    const cacheIsFresher = cached !== null && (bakedGeneratedAt === 0 || cached.fetchedAt > bakedGeneratedAt);
    if (cached && cached.releases.length > 0 && cacheIsFresher) {
      if (signal?.aborted) {
        return;
      }
      current = enrichAuthoritativeReleases(cached.releases, current);
      onUpdate({
        generatedAt: new Date(cached.fetchedAt).toISOString(),
        source: "cache",
        releases: current,
      });
      const cacheAgeMs = Date.now() - cached.fetchedAt;
      if (cacheAgeMs >= -MAX_FUTURE_SKEW_MS && cacheAgeMs < CACHE_TTL_MS) {
        return;
      }
    }
  } catch {
    cached = null;
  }

  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), 4500);
  const forwardAbort = () => controller.abort();
  signal?.addEventListener("abort", forwardAbort, { once: true });

  try {
    const headers: Record<string, string> = {
      Accept: "application/vnd.github+json",
    };
    let sentIfNoneMatch = false;
    if (cached?.etag && (bakedGeneratedAt === 0 || cached.fetchedAt > bakedGeneratedAt)) {
      headers["If-None-Match"] = cached.etag;
      sentIfNoneMatch = true;
    }

    const res = await fetch(RELEASES_API_URL, {
      headers,
      signal: controller.signal,
    });

    if (res.status === 304 && sentIfNoneMatch && cached) {
      const refreshedAt = Date.now();
      writeCache({ ...cached, fetchedAt: refreshedAt });
      onUpdate({
        generatedAt: new Date(refreshedAt).toISOString(),
        source: "live",
        releases: current,
      });
      return;
    }
    if (!res.ok) return;

    const rawList = (await res.json()) as unknown;
    if (!Array.isArray(rawList)) return;

    const live: ReleaseRecord[] = [];
    for (const item of rawList) {
      const normalized = normalizeGitHubRelease(item);
      if (normalized) live.push(normalized);
    }

    if (live.length > 0) {
      // Authoritative live list: enrich missing body/sha256Map only for tags present in live
      // so deleted/yanked tags are pruned instead of resurrected from cache.
      const authoritative = enrichAuthoritativeReleases(live, current);
      writeCache({
        fetchedAt: Date.now(),
        etag: res.headers.get("etag") ?? undefined,
        releases: authoritative,
      });
      onUpdate({
        generatedAt: new Date().toISOString(),
        source: "live",
        releases: authoritative,
      });
    }
  } catch {
    // graceful offline / rate-limit fallback
  } finally {
    window.clearTimeout(timer);
    signal?.removeEventListener("abort", forwardAbort);
  }
}

export interface ResolvedArtifactRow {
  key: string;
  tag: string;
  format: string;
  sizeLabel?: string;
  title: string;
  desc: string;
  fileName: string;
  url: string;
  primary: boolean;
  sha256?: string;
}

const SIDECAR_RE = /(\.sigstore\.json|\.asc|\.sha256|^SHA256SUMS\.txt$|^latest\.json$|^RELEASE-SIGNING-KEY\.asc$)/i;

function isSidecarAsset(name: string): boolean {
  return SIDECAR_RE.test(name);
}

function classifyAssetOS(name: string): OSId | null {
  const lower = name.toLowerCase();
  if (lower.endsWith(".apk") || lower.includes("android")) return "android";
  if (lower.endsWith(".exe") || lower.endsWith(".msi") || lower.includes("windows") || lower.includes("win64")) {
    return "windows";
  }
  if (
    lower.endsWith(".deb") ||
    lower.endsWith(".rpm") ||
    lower.endsWith(".appimage") ||
    lower.endsWith(".tar.gz") ||
    lower.endsWith(".tar.xz") ||
    lower.includes("linux")
  ) {
    return "linux";
  }
  return null;
}

function describeExtraAsset(name: string): { tag: string; title: string; desc: string } {
  const lower = name.toLowerCase();
  if (lower.includes("bundle") && lower.endsWith(".tar.gz")) {
    return {
      tag: "COMPLETE TARBALL",
      title: "Full Linux Bundle (.tar.gz)",
      desc: "Portable archive with Studio Console GUI and headless as-ultra CLI.",
    };
  }
  if (lower.includes("cli")) {
    return {
      tag: "HEADLESS CLI",
      title: "CLI Binary (as-ultra)",
      desc: "Standalone command-line host, receiver, and LatencySonar binary.",
    };
  }
  return {
    tag: "RELEASE ASSET",
    title: name,
    desc: "Published release binary for this version.",
  };
}

/**
 * Resolves the downloadable rows for a given release & OS:
 * - Newer releases with full assets get the complete rich PLATFORM_DOWNLOADS matrix
 *   plus any extra OS binaries (e.g. Linux .tar.gz bundle / CLI).
 * - Older sparse releases only show assets actually published in that tag (zero ghost rows),
 *   filtering out signature/checksum sidecars.
 * - Offline/fallback releases with no assets return [] so UI renders a clean GitHub link fallback.
 */
export function resolveReleaseArtifactsForOS(
  release: ReleaseRecord | null,
  os: OSId
): ResolvedArtifactRow[] {
  if (!release || release.assets.length === 0) {
    return [];
  }

  const plat = PLATFORM_DOWNLOADS[os];
  const rows: ResolvedArtifactRow[] = [];
  const usedNames = new Set<string>();

  for (const art of plat.artifacts) {
    const found = release.assets.find((a) => art.matcher(a.name));
    if (found) {
      usedNames.add(found.name);
      rows.push({
        key: art.slot,
        tag: art.tag,
        format: art.format,
        sizeLabel: found.sizeLabel || undefined,
        title: art.title,
        desc: art.desc,
        fileName: found.name,
        url: found.url,
        primary: Boolean(art.primary),
        sha256: lookupSha256(release.sha256Map, found.name),
      });
    }
  }

  for (const asset of release.assets) {
    if (usedNames.has(asset.name) || isSidecarAsset(asset.name)) continue;
    if (classifyAssetOS(asset.name) !== os) continue;
    usedNames.add(asset.name);
    const meta = describeExtraAsset(asset.name);
    rows.push({
      key: `extra-${asset.name}`,
      tag: meta.tag,
      format: "Binary",
      sizeLabel: asset.sizeLabel || undefined,
      title: meta.title,
      desc: meta.desc,
      fileName: asset.name,
      url: asset.url,
      primary: rows.length === 0,
      sha256: lookupSha256(release.sha256Map, asset.name),
    });
  }

  return rows;
}
