import { PLATFORM_DOWNLOADS, type OSId } from "../data/content";
import { toSafeHttpsUrl } from "./safeMarkdown";

export const REPO = "esconer/audioshare-ultra";
export const RELEASES_PAGE_URL = `https://github.com/${REPO}/releases`;
export const RELEASES_LATEST_URL = `https://github.com/${REPO}/releases/latest`;
export const RELEASES_API_URL = `https://api.github.com/repos/${REPO}/releases?per_page=20`;

const CACHE_KEY = "audioshare_releases_cache_v1";
const CACHE_TTL_MS = 15 * 60 * 1000;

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
  source: "fallback" | "baked" | "live";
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

function parseTimestamp(iso: string): number {
  const t = Date.parse(iso);
  return Number.isFinite(t) ? t : 0;
}

export function normalizeGitHubRelease(raw: unknown): ReleaseRecord | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  if (r.draft === true) return null;
  const tagName = typeof r.tag_name === "string" ? r.tag_name.trim() : "";
  if (!tagName) return null;

  const htmlUrl =
    toSafeHttpsUrl(r.html_url) ?? `${RELEASES_PAGE_URL}/tag/${encodeURIComponent(tagName)}`;
  const name =
    typeof r.name === "string" && r.name.trim().length > 0 ? r.name.trim() : tagName;
  const publishedAt = typeof r.published_at === "string" ? r.published_at : "";
  const prerelease = r.prerelease === true;
  const body = typeof r.body === "string" ? r.body : "";

  const rawAssets = Array.isArray(r.assets) ? r.assets : [];
  const assets: ReleaseAsset[] = [];
  for (const item of rawAssets) {
    if (!item || typeof item !== "object") continue;
    const a = item as Record<string, unknown>;
    const assetName = typeof a.name === "string" ? a.name : "";
    const url = toSafeHttpsUrl(a.browser_download_url ?? a.url);
    const size = typeof a.size === "number" ? a.size : 0;
    if (assetName && url) {
      assets.push({ name: assetName, url, size, sizeLabel: formatBytes(size) });
    }
  }

  const rawSha = r.sha256Map;
  const sha256Map: Record<string, string> = {};
  if (rawSha && typeof rawSha === "object" && !Array.isArray(rawSha)) {
    for (const [k, v] of Object.entries(rawSha as Record<string, unknown>)) {
      if (typeof v === "string" && /^[a-fA-F0-9]{64}$/.test(v)) {
        sha256Map[k] = v.toLowerCase();
      }
    }
  }

  return {
    tagName,
    name,
    publishedAt,
    prerelease,
    draft: false,
    htmlUrl,
    body,
    assets,
    sha256Map,
  };
}

export function normalizeBakedSnapshot(raw: unknown): ReleaseRecord[] {
  if (!raw || typeof raw !== "object") return [];
  const snap = raw as Record<string, unknown>;
  const list = Array.isArray(snap.releases) ? snap.releases : [];
  const out: ReleaseRecord[] = [];
  for (const item of list) {
    if (!item || typeof item !== "object") continue;
    const r = item as Record<string, unknown>;
    if (r.draft === true) continue;
    const tagName =
      typeof r.tagName === "string"
        ? r.tagName.trim()
        : typeof r.tag_name === "string"
          ? r.tag_name.trim()
          : "";
    if (!tagName) continue;
    const normalized = normalizeGitHubRelease({
      tag_name: tagName,
      name: r.name,
      published_at: r.publishedAt ?? r.published_at,
      prerelease: r.prerelease,
      draft: r.draft,
      html_url: r.htmlUrl ?? r.html_url,
      body: r.body,
      assets: r.assets,
      sha256Map: r.sha256Map,
    });
    if (normalized) out.push(normalized);
  }
  return out;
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
  return Array.from(byTag.values()).sort(
    (a, b) => parseTimestamp(b.publishedAt) - parseTimestamp(a.publishedAt)
  );
}

export function partitionReleases(releases: ReleaseRecord[]): PartitionedReleases {
  const visible = releases
    .filter((r) => !r.draft)
    .slice()
    .sort((a, b) => parseTimestamp(b.publishedAt) - parseTimestamp(a.publishedAt));

  const latestStable = visible.find((r) => !r.prerelease) ?? null;
  const newestBeta = visible.find((r) => r.prerelease) ?? null;

  // Only surface Beta channel pill when a pre-release is strictly newer than Latest Stable
  // (or when no stable release exists yet).
  const latestBeta =
    newestBeta &&
    (!latestStable || parseTimestamp(newestBeta.publishedAt) > parseTimestamp(latestStable.publishedAt))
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

export function matchPlatformAssets(release: ReleaseRecord | null): MatchedReleaseAssets {
  const bySlot: Record<string, HydratedAsset> = {};
  if (!release) {
    return { bySlot, sha256SumsUrl: null };
  }

  for (const plat of Object.values(PLATFORM_DOWNLOADS) as Array<(typeof PLATFORM_DOWNLOADS)[OSId]>) {
    for (const art of plat.artifacts) {
      const found = release.assets.find((a) => art.matcher(a.name));
      if (found) {
        bySlot[art.slot] = {
          url: found.url,
          name: found.name,
          size: found.sizeLabel,
          sha256: release.sha256Map[found.name],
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

interface CachedPayload {
  fetchedAt: number;
  etag?: string;
  releases: ReleaseRecord[];
}

function readCache(): CachedPayload | null {
  try {
    const raw = localStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as CachedPayload;
    if (!parsed || !Array.isArray(parsed.releases)) return null;
    return parsed;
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
  let current = fallback;

  // 1. Try build-time baked ./releases.json (0 external API calls, works offline on Pages)
  if (!isLocalDevHost() || location.protocol.startsWith("http")) {
    try {
      const res = await fetch("./releases.json", { signal });
      if (res.ok) {
        const baked = normalizeBakedSnapshot(await res.json());
        if (baked.length > 0) {
          current = mergeReleases(baked, fallback);
          onUpdate({
            generatedAt: new Date().toISOString(),
            source: "baked",
            releases: current,
          });
        }
      }
    } catch {
      // baked snapshot optional in local dev
    }
  }

  // 2. Skip live GitHub REST API on local/file hosts
  if (isLocalDevHost()) {
    return;
  }

  // 3. Check localStorage TTL cache + ETag conditional refresh
  const cached = readCache();
  if (cached && cached.releases.length > 0) {
    current = mergeReleases(cached.releases, current);
    onUpdate({
      generatedAt: new Date(cached.fetchedAt).toISOString(),
      source: "live",
      releases: current,
    });
    if (Date.now() - cached.fetchedAt < CACHE_TTL_MS) {
      return;
    }
  }

  const controller = new AbortController();
  const timer = window.setTimeout(() => controller.abort(), 4500);
  const forwardAbort = () => controller.abort();
  signal?.addEventListener("abort", forwardAbort, { once: true });

  try {
    const headers: Record<string, string> = {
      Accept: "application/vnd.github+json",
    };
    if (cached?.etag) {
      headers["If-None-Match"] = cached.etag;
    }

    const res = await fetch(RELEASES_API_URL, {
      headers,
      signal: controller.signal,
    });

    if (res.status === 304 && cached) {
      writeCache({ ...cached, fetchedAt: Date.now() });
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
      const merged = mergeReleases(live, current);
      writeCache({
        fetchedAt: Date.now(),
        etag: res.headers.get("etag") ?? undefined,
        releases: merged,
      });
      onUpdate({
        generatedAt: new Date().toISOString(),
        source: "live",
        releases: merged,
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
 * - Offline fallback (release.assets.length === 0) shows the standard matrix linking to GitHub.
 */
export function resolveReleaseArtifactsForOS(
  release: ReleaseRecord | null,
  os: OSId
): ResolvedArtifactRow[] {
  const plat = PLATFORM_DOWNLOADS[os];
  const fallbackUrl = release?.htmlUrl ?? RELEASES_LATEST_URL;

  if (!release || release.assets.length === 0) {
    return plat.artifacts.map((art) => ({
      key: art.slot,
      tag: art.tag,
      format: art.format,
      title: art.title,
      desc: art.desc,
      fileName: art.defaultFile,
      url: fallbackUrl,
      primary: Boolean(art.primary),
    }));
  }

  const rows: ResolvedArtifactRow[] = [];
  const usedNames = new Set<string>();

  for (const art of plat.artifacts) {
    const found = release.assets.find((a) => art.matcher(a.name));
    if (found) {
      usedNames.add(found.name);
      rows.push({
        key: art.slot,
        tag: art.tag,
        format: found.sizeLabel || art.format,
        title: art.title,
        desc: art.desc,
        fileName: found.name,
        url: found.url,
        primary: Boolean(art.primary),
        sha256: release.sha256Map[found.name],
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
      format: asset.sizeLabel || "Binary",
      title: meta.title,
      desc: meta.desc,
      fileName: asset.name,
      url: asset.url,
      primary: rows.length === 0,
      sha256: release.sha256Map[asset.name],
    });
  }

  return rows;
}
