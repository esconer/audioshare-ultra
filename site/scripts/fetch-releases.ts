import { mkdirSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  formatBytes,
  parseSha256Sums,
  RELEASES_API_URL,
  type ReleaseAsset,
  type ReleaseRecord,
} from "../src/utils/githubReleases";
import { toSafeGitHubHttpsUrl } from "../src/utils/safeMarkdown";

const OUTPUT_PATH = resolve(import.meta.dir, "../public/releases.json");
const MAX_SHA_FETCHES = 10;

async function fetchJsonWithTimeout(url: string, headers: Record<string, string>, ms = 8000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), ms);
  try {
    const res = await fetch(url, { headers, signal: controller.signal });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return await res.json();
  } finally {
    clearTimeout(timer);
  }
}

async function fetchTextWithTimeout(url: string, headers: Record<string, string>, ms = 6000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), ms);
  try {
    const res = await fetch(url, { headers, signal: controller.signal });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return await res.text();
  } finally {
    clearTimeout(timer);
  }
}

async function main() {
  const strict = process.env.CI === "true" || process.env.CI === "1" || process.argv.includes("--strict");
  const token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN || "";
  const headers: Record<string, string> = {
    Accept: "application/vnd.github+json",
    "User-Agent": "audioshare-ultra-pages-builder",
  };
  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }

  let rawReleases: unknown[];
  try {
    const data = await fetchJsonWithTimeout(RELEASES_API_URL, headers);
    if (!Array.isArray(data)) {
      const msg = "[fetch-releases] Unexpected response shape; skipping snapshot.";
      if (strict) {
        console.error(msg);
        process.exit(1);
      }
      console.warn(msg);
      return;
    }
    rawReleases = data;
  } catch (err) {
    const msg = `[fetch-releases] Snapshot fetch failed (offline/API unavailable): ${String(err)}`;
    if (strict) {
      console.error(msg);
      process.exit(1);
    }
    console.warn(msg);
    return;
  }

  const releases: ReleaseRecord[] = [];
  let shaFetches = 0;

  for (const item of rawReleases) {
    if (!item || typeof item !== "object") continue;
    const r = item as Record<string, unknown>;
    if (r.draft === true) continue;
    const tagName = typeof r.tag_name === "string" ? r.tag_name.trim() : "";
    if (!tagName) continue;

    const htmlUrl = toSafeGitHubHttpsUrl(r.html_url);
    if (!htmlUrl) continue;

    const rawAssets = Array.isArray(r.assets) ? r.assets : [];
    const assets: ReleaseAsset[] = [];
    for (const aItem of rawAssets) {
      if (!aItem || typeof aItem !== "object") continue;
      const a = aItem as Record<string, unknown>;
      const name = typeof a.name === "string" ? a.name : "";
      const url = toSafeGitHubHttpsUrl(a.browser_download_url);
      const size = typeof a.size === "number" && Number.isFinite(a.size) && a.size >= 0 ? a.size : 0;
      if (name && url) {
        assets.push({ name, url, size, sizeLabel: formatBytes(size) });
      }
    }

    let sha256Map: Record<string, string> = {};
    const shaAsset = assets.find((a) => a.name === "SHA256SUMS.txt");
    if (shaAsset && shaFetches < MAX_SHA_FETCHES) {
      shaFetches++;
      try {
        const text = await fetchTextWithTimeout(shaAsset.url, {
          "User-Agent": "audioshare-ultra-pages-builder",
        });
        sha256Map = parseSha256Sums(text);
      } catch {
        // non-fatal: SHA256SUMS.txt link still works directly
      }
    }

    releases.push({
      tagName,
      name: typeof r.name === "string" && r.name.trim() ? r.name.trim() : tagName,
      publishedAt: typeof r.published_at === "string" ? r.published_at : "",
      prerelease: r.prerelease === true,
      draft: false,
      htmlUrl,
      body: typeof r.body === "string" ? r.body : "",
      assets,
      sha256Map,
    });
  }

  if (releases.length === 0) {
    const msg = "[fetch-releases] No valid published releases found; skipping snapshot.";
    if (strict) {
      console.error(msg);
      process.exit(1);
    }
    console.warn(msg);
    return;
  }

  mkdirSync(resolve(import.meta.dir, "../public"), { recursive: true });
  writeFileSync(
    OUTPUT_PATH,
    JSON.stringify(
      {
        generatedAt: new Date().toISOString(),
        releases,
      },
      null,
      2
    ) + "\n",
    "utf-8"
  );
  console.log(`[fetch-releases] Wrote ${releases.length} releases to ${OUTPUT_PATH}`);
}

await main();
