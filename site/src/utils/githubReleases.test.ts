import { describe, expect, it } from "bun:test";
import {
  compareReleasesDesc,
  formatReleaseDate,
  isSafeAssetFilename,
  loadReleasesHybrid,
  lookupSha256,
  matchPlatformAssets,
  mergeReleases,
  normalizeGitHubRelease,
  parseSha256Sums,
  partitionReleases,
  posixShellQuote,
  resolvePlatformCommands,
  resolveReleaseArtifactsForOS,
  type ReleaseRecord,
  type ReleasesSnapshot,
} from "./githubReleases";
import { PLATFORM_DOWNLOADS } from "../data/content";

function mkRelease(overrides: Partial<ReleaseRecord>): ReleaseRecord {
  return {
    tagName: "v1.2.0",
    name: "v1.2.0",
    publishedAt: "2026-12-22T00:00:00Z",
    prerelease: false,
    draft: false,
    htmlUrl: "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0",
    body: "Release notes",
    assets: [],
    sha256Map: {},
    ...overrides,
  };
}

describe("partitionReleases", () => {
  it("selects latest stable, surfaces newer beta, and puts older versions in archive", () => {
    const releases = [
      mkRelease({ tagName: "v1.1.1", publishedAt: "2026-12-10T00:00:00Z" }),
      mkRelease({
        tagName: "v1.3.0-beta.1",
        publishedAt: "2026-12-27T00:00:00Z",
        prerelease: true,
      }),
      mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z" }),
      mkRelease({ tagName: "v1.4.0-draft", publishedAt: "2026-12-28T00:00:00Z", draft: true }),
    ];

    const p = partitionReleases(releases);
    expect(p.latestStable?.tagName).toBe("v1.2.0");
    expect(p.latestBeta?.tagName).toBe("v1.3.0-beta.1");
    expect(p.archiveReleases.map((r) => r.tagName)).toEqual(["v1.1.1"]);
    expect(p.allReleases.map((r) => r.tagName)).toEqual([
      "v1.3.0-beta.1",
      "v1.2.0",
      "v1.1.1",
    ]);
  });

  it("hides beta channel when latest stable is already newer than all betas", () => {
    const releases = [
      mkRelease({ tagName: "v1.3.0", publishedAt: "2026-12-30T00:00:00Z" }),
      mkRelease({
        tagName: "v1.3.0-beta.1",
        publishedAt: "2026-12-27T00:00:00Z",
        prerelease: true,
      }),
    ];

    const p = partitionReleases(releases);
    expect(p.latestStable?.tagName).toBe("v1.3.0");
    expect(p.latestBeta).toBeNull();
    expect(p.archiveReleases.map((r) => r.tagName)).toEqual(["v1.3.0-beta.1"]);
  });

  it("sorts by SemVer descending so later-published v1.2.1 never beats v1.3.0 (#14)", () => {
    const releases = [
      mkRelease({ tagName: "v1.2.1", publishedAt: "2026-12-31T00:00:00Z" }),
      mkRelease({ tagName: "v1.3.0", publishedAt: "2026-12-20T00:00:00Z" }),
      mkRelease({ tagName: "v1.3.1-beta.1", publishedAt: "2026-12-25T00:00:00Z", prerelease: true }),
      mkRelease({ tagName: "v1.3.1-beta.2", publishedAt: "2026-12-24T00:00:00Z", prerelease: true }),
      mkRelease({ tagName: "v1.3.1-beta.10", publishedAt: "2026-12-23T00:00:00Z", prerelease: true }),
    ];

    const p = partitionReleases(releases);
    expect(p.latestStable?.tagName).toBe("v1.3.0");
    expect(p.latestBeta?.tagName).toBe("v1.3.1-beta.10");
    expect(p.allReleases.map((r) => r.tagName)).toEqual([
      "v1.3.1-beta.10",
      "v1.3.1-beta.2",
      "v1.3.1-beta.1",
      "v1.3.0",
      "v1.2.1",
    ]);
  });
});

describe("parseSha256Sums & lookupSha256", () => {
  it("parses standard sha256sum lines including binary marker and leading ./", () => {
    const hashA = "a".repeat(64);
    const hashB = "B".repeat(64);
    const map = parseSha256Sums(
      `# comment\n${hashA}  audioshare-ultra-android.apk\n${hashB} *./audioshare-ultra-gui-windows-x86_64.exe\ninvalid line`
    );
    expect(map["audioshare-ultra-android.apk"]).toBe(hashA);
    expect(map["audioshare-ultra-gui-windows-x86_64.exe"]).toBe("b".repeat(64));
  });

  it("matches ~ and . normalized prerelease filenames (#17)", () => {
    const hashDeb = "d".repeat(64);
    const hashRpm = "e".repeat(64);
    const map = {
      "audioshare-ultra_1.3.0~beta.1_amd64.deb": hashDeb,
      "audioshare-ultra-1.3.0.beta.1-1.x86_64.rpm": hashRpm,
    };
    expect(lookupSha256(map, "audioshare-ultra_1.3.0.beta.1_amd64.deb")).toBe(hashDeb);
    expect(lookupSha256(map, "audioshare-ultra-1.3.0~beta.1-1.x86_64.rpm")).toBe(hashRpm);
    expect(lookupSha256(map, "missing.deb")).toBeUndefined();
  });
});

describe("formatReleaseDate", () => {
  it("formats dates in UTC regardless of host timezone", () => {
    const formatted = formatReleaseDate("2026-12-22T00:30:00Z");
    expect(formatted).toContain("22");
    expect(formatted).toContain("2026");
  });
});

describe("matchPlatformAssets & normalizeGitHubRelease", () => {
  it("matches release.yml asset names including ~beta deb/rpm naming and SHA256SUMS.txt", () => {
    const hashApk = "c".repeat(64);
    const hashDeb = "f".repeat(64);
    const normalized = normalizeGitHubRelease({
      tag_name: "v1.3.0-beta.1",
      name: "v1.3.0-beta.1",
      published_at: "2026-12-27T00:00:00Z",
      prerelease: true,
      draft: false,
      html_url: "https://github.com/esconer/audioshare-ultra/releases/tag/v1.3.0-beta.1",
      body: "Beta release",
      assets: [
        {
          name: "audioshare-ultra_1.3.0.beta.1_amd64.deb",
          browser_download_url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.3.0-beta.1/audioshare-ultra_1.3.0.beta.1_amd64.deb",
          size: 5_242_880,
        },
        {
          name: "audioshare-ultra-android.apk",
          browser_download_url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.3.0-beta.1/audioshare-ultra-android.apk",
          size: 12_582_912,
        },
        {
          name: "SHA256SUMS.txt",
          browser_download_url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.3.0-beta.1/SHA256SUMS.txt",
          size: 1024,
        },
      ],
      sha256Map: {
        "audioshare-ultra-android.apk": hashApk,
        "audioshare-ultra_1.3.0~beta.1_amd64.deb": hashDeb,
      },
    });

    expect(normalized).not.toBeNull();
    const matched = matchPlatformAssets(normalized);
    expect(matched.bySlot["linux-deb"]?.name).toBe("audioshare-ultra_1.3.0.beta.1_amd64.deb");
    expect(matched.bySlot["linux-deb"]?.sha256).toBe(hashDeb);
    expect(matched.bySlot["android-apk"]?.sha256).toBe(hashApk);
    expect(matched.sha256SumsUrl).toContain("SHA256SUMS.txt");
  });

  it("never falls back to REST metadata a.url when browser_download_url is absent (#15)", () => {
    const normalized = normalizeGitHubRelease({
      tag_name: "v1.2.0",
      html_url: "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0",
      assets: [
        {
          name: "audioshare-ultra-android.apk",
          url: "https://api.github.com/repos/esconer/audioshare-ultra/releases/assets/12345",
          size: 10_000,
        },
      ],
    });
    expect(normalized?.assets).toEqual([]);
  });

  it("merges live releases with fallback body when live body is empty", () => {
    const merged = mergeReleases(
      [mkRelease({ tagName: "v1.2.0", body: "" })],
      [mkRelease({ tagName: "v1.2.0", body: "Curated notes" })]
    );
    expect(merged[0].body).toBe("Curated notes");
  });
});

describe("resolveReleaseArtifactsForOS", () => {
  it("renders full rich matrix + extra Linux bundle/CLI and keeps format separate from sizeLabel", () => {
    const rel = mkRelease({
      tagName: "v1.2.0",
      assets: [
        { name: "audioshare-ultra_1.2.0_amd64.deb", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/a.deb", size: 4_000_000, sizeLabel: "3.8 MB" },
        { name: "audioshare-ultra-gui-1.2.0-x86_64.AppImage", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/a.AppImage", size: 8_000_000, sizeLabel: "7.6 MB" },
        { name: "audioshare-ultra-1.2.0-1.x86_64.rpm", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/a.rpm", size: 4_100_000, sizeLabel: "3.9 MB" },
        { name: "audioshare-ultra-linux-x86_64-bundle.tar.gz", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/a.tar.gz", size: 5_000_000, sizeLabel: "4.8 MB" },
        { name: "audioshare-ultra-cli-linux-x86_64", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/cli", size: 2_000_000, sizeLabel: "1.9 MB" },
        { name: "audioshare-ultra_1.2.0_amd64.deb.sigstore.json", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/sig", size: 1000, sizeLabel: "1 KB" },
        { name: "SHA256SUMS.txt", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/sha", size: 500, sizeLabel: "1 KB" },
      ],
    });
    const rows = resolveReleaseArtifactsForOS(rel, "linux");
    expect(rows.map((r) => r.key)).toEqual([
      "linux-appimage",
      "linux-rpm",
      "linux-deb",
      "extra-audioshare-ultra-linux-x86_64-bundle.tar.gz",
      "extra-audioshare-ultra-cli-linux-x86_64",
    ]);
    expect(rows[0].format).toBe("x86_64 .AppImage");
    expect(rows[0].sizeLabel).toBe("7.6 MB");
    expect(rows[2].format).toBe("amd64 .deb");
    expect(rows[2].sizeLabel).toBe("3.8 MB");
  });

  it("returns empty rows when release has no assets instead of fabricating ghost matrix (#16)", () => {
    const fallbackRel = mkRelease({ tagName: "v1.1.1", assets: [] });
    expect(resolveReleaseArtifactsForOS(fallbackRel, "windows")).toEqual([]);
    expect(resolveReleaseArtifactsForOS(fallbackRel, "linux")).toEqual([]);
    expect(resolveReleaseArtifactsForOS(fallbackRel, "android")).toEqual([]);
    expect(resolveReleaseArtifactsForOS(null, "windows")).toEqual([]);
  });

  it("renders only actually published assets for sparse older releases with zero ghost rows", () => {
    const oldRel = mkRelease({
      tagName: "v1.1.1",
      assets: [
        { name: "audioshare-ultra-android.apk", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.1.1/app.apk", size: 10_000_000, sizeLabel: "9.5 MB" },
        { name: "SHA256SUMS.txt", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.1.1/sha", size: 200, sizeLabel: "1 KB" },
      ],
    });
    expect(resolveReleaseArtifactsForOS(oldRel, "android").map((r) => r.key)).toEqual(["android-apk"]);
    expect(resolveReleaseArtifactsForOS(oldRel, "linux")).toEqual([]);
    expect(resolveReleaseArtifactsForOS(oldRel, "windows")).toEqual([]);
  });
});

describe("loadReleasesHybrid cache security & freshness (#4, #13)", () => {
  function withMockEnv(
    cacheValue: string | null,
    handler: (url: string) => Response | Promise<Response>
  ) {
    const prevLocation = (globalThis as { location?: unknown }).location;
    const prevWindow = (globalThis as { window?: unknown }).window;
    const prevStorage = (globalThis as { localStorage?: unknown }).localStorage;
    const prevFetch = globalThis.fetch;

    const store = new Map<string, string>();
    if (cacheValue !== null) {
      store.set("audioshare_releases_cache_v1", cacheValue);
    }

    (globalThis as { location?: unknown }).location = {
      protocol: "https:",
      hostname: "esconer.github.io",
    };
    (globalThis as { window?: unknown }).window = {
      setTimeout: globalThis.setTimeout.bind(globalThis),
      clearTimeout: globalThis.clearTimeout.bind(globalThis),
    };
    (globalThis as { localStorage?: unknown }).localStorage = {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => {
        store.set(k, v);
      },
      removeItem: (k: string) => {
        store.delete(k);
      },
    };
    globalThis.fetch = (async (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      return handler(url);
    }) as typeof fetch;

    return {
      store,
      restore: () => {
        (globalThis as { location?: unknown }).location = prevLocation;
        (globalThis as { window?: unknown }).window = prevWindow;
        (globalThis as { localStorage?: unknown }).localStorage = prevStorage;
        globalThis.fetch = prevFetch;
      },
    };
  }

  it("sanitizes poisoned localStorage URLs and body without throwing or aborting live refresh (#4)", async () => {
    const poisoned = JSON.stringify({
      fetchedAt: Date.now() - 60 * 60 * 1000,
      releases: [
        {
          tagName: "v1.2.0",
          htmlUrl: "javascript:alert(1)",
          body: 12345,
          assets: [
            { name: "evil.apk", url: "https://evil.example.com/evil.apk", size: 10 },
            { name: "ok.apk", url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/ok.apk", size: 1024 },
          ],
          sha256Map: { "ok.apk": "not-a-hash" },
        },
      ],
    });

    const updates: ReleasesSnapshot[] = [];
    const env = withMockEnv(poisoned, (url) => {
      if (url === "./releases.json") {
        return new Response("not found", { status: 404 });
      }
      return new Response(
        JSON.stringify([
          {
            tag_name: "v1.2.0",
            published_at: "2026-12-22T00:00:00Z",
            html_url: "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0",
            body: "Clean live release",
            assets: [],
          },
        ]),
        { status: 200, headers: { "content-type": "application/json" } }
      );
    });

    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(updates.length).toBe(2);
      expect(updates[0].source).toBe("cache");
      expect(updates[0].releases[0].htmlUrl).toBe(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0"
      );
      expect(updates[0].releases[0].body).toBe("");
      expect(updates[0].releases[0].assets.map((a) => a.name)).toEqual(["ok.apk"]);
      expect(updates[0].releases[0].sha256Map).toEqual({});
      expect(updates[1].source).toBe("live");
      expect(updates[1].releases[0].body).toBe("Clean live release");
    } finally {
      env.restore();
    }
  });

  it("does not let stale cache override fresher baked snapshot and prunes yanked tags on live success (#13)", async () => {
    const staleCache = JSON.stringify({
      fetchedAt: Date.parse("2026-12-20T00:00:00Z"),
      releases: [
        mkRelease({ tagName: "v9.9.9-yanked", publishedAt: "2026-12-20T00:00:00Z" }),
      ],
    });
    const updates: ReleasesSnapshot[] = [];
    const env = withMockEnv(staleCache, (url) => {
      if (url === "./releases.json") {
        return new Response(
          JSON.stringify({
            generatedAt: "2026-12-25T00:00:00Z",
            releases: [mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z" })],
          }),
          { status: 200, headers: { "content-type": "application/json" } }
        );
      }
      return new Response(
        JSON.stringify([
          {
            tag_name: "v1.2.0",
            published_at: "2026-12-22T00:00:00Z",
            html_url: "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0",
            body: "Authoritative live",
            assets: [],
          },
        ]),
        { status: 200, headers: { "content-type": "application/json" } }
      );
    });

    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(updates.map((u) => u.source)).toEqual(["baked", "live"]);
      expect(updates[0].releases.map((r) => r.tagName)).toEqual(["v1.2.0"]);
      expect(updates[1].releases.map((r) => r.tagName)).toEqual(["v1.2.0"]);
    } finally {
      env.restore();
    }
  });

  it("promotes source to live on 304 Not Modified and protects baked snapshots missing generatedAt", async () => {
    const expiredCache = JSON.stringify({
      fetchedAt: Date.now() - 60 * 60 * 1000,
      etag: '"etag-123"',
      releases: [mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z" })],
    });
    const updates: ReleasesSnapshot[] = [];
    const env = withMockEnv(expiredCache, (url) => {
      if (url === "./releases.json") {
        return new Response("not found", { status: 404 });
      }
      return new Response(null, { status: 304 });
    });
    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(updates.map((u) => u.source)).toEqual(["cache", "live"]);
    } finally {
      env.restore();
    }

    const oldCache = JSON.stringify({
      fetchedAt: Date.parse("2026-12-20T00:00:00Z"),
      releases: [mkRelease({ tagName: "v9.9.9-stale", publishedAt: "2026-12-20T00:00:00Z" })],
    });
    const updates2: ReleasesSnapshot[] = [];
    const env2 = withMockEnv(oldCache, (url) => {
      if (url === "./releases.json") {
        return new Response(
          JSON.stringify({
            releases: [mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-25T00:00:00Z" })],
          }),
          { status: 200, headers: { "content-type": "application/json" } }
        );
      }
      return new Response("rate limited", { status: 403 });
    });
    try {
      await loadReleasesHybrid([], (s) => updates2.push(s));
      expect(updates2.map((u) => u.source)).toEqual(["baked"]);
      expect(updates2[0].releases.map((r) => r.tagName)).toEqual(["v1.2.0"]);
    } finally {
      env2.restore();
    }
  });

  it("maintains strict weak ordering across mixed SemVer and non-SemVer tags", () => {
    const a = mkRelease({ tagName: "v2.0.0", publishedAt: "2026-01-01T00:00:00Z" });
    const b = mkRelease({ tagName: "nightly", publishedAt: "2026-06-01T00:00:00Z" });
    const c = mkRelease({ tagName: "v1.0.0", publishedAt: "2026-12-01T00:00:00Z" });
    expect(compareReleasesDesc(a, c)).toBeLessThan(0);
    expect(compareReleasesDesc(c, b)).toBeLessThan(0);
    expect(compareReleasesDesc(a, b)).toBeLessThan(0);
    expect([b, c, a].sort(compareReleasesDesc).map((r) => r.tagName)).toEqual([
      "v2.0.0",
      "v1.0.0",
      "nightly",
    ]);
  });

  it("does not resurrect yanked tags from baked snapshot during cache TTL or 304 (#7)", async () => {
    const freshCache = JSON.stringify({
      fetchedAt: Date.now() - 60_000,
      etag: '"etag-fresh"',
      releases: [mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z", body: "" })],
    });
    const updates: ReleasesSnapshot[] = [];
    const env = withMockEnv(freshCache, (url) => {
      if (url === "./releases.json") {
        return new Response(
          JSON.stringify({
            generatedAt: "2026-12-20T00:00:00Z",
            releases: [
              mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z", body: "Baked body" }),
              mkRelease({ tagName: "v1.2.1-yanked", publishedAt: "2026-12-21T00:00:00Z" }),
            ],
          }),
          { status: 200, headers: { "content-type": "application/json" } }
        );
      }
      return new Response(null, { status: 304 });
    });
    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(updates.map((u) => u.source)).toEqual(["baked", "cache"]);
      expect(updates[1].releases.map((r) => r.tagName)).toEqual(["v1.2.0"]);
      expect(updates[1].releases[0].body).toBe("Baked body");
    } finally {
      env.restore();
    }
  });

  it("ignores unexpected 304 when If-None-Match was not sent (#8) and rejects future-dated cache (#9)", async () => {
    const futureCache = JSON.stringify({
      fetchedAt: Date.now() + 60 * 60 * 1000,
      etag: '"etag-future"',
      releases: [mkRelease({ tagName: "v9.9.9-future", publishedAt: "2026-12-22T00:00:00Z" })],
    });
    const updates: ReleasesSnapshot[] = [];
    let liveCalled = false;
    const env = withMockEnv(futureCache, (url) => {
      if (url === "./releases.json") {
        return new Response("not found", { status: 404 });
      }
      liveCalled = true;
      return new Response(null, { status: 304 });
    });
    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(liveCalled).toBe(true);
      expect(updates).toEqual([]);
    } finally {
      env.restore();
    }
  });

  it("does not resurrect yanked tags from baked snapshot on 304 Not Modified (#7 304 path)", async () => {
    const expiredCache = JSON.stringify({
      fetchedAt: Date.now() - 60 * 60 * 1000,
      etag: '"etag-expired"',
      releases: [mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z", body: "" })],
    });
    const updates: ReleasesSnapshot[] = [];
    const env = withMockEnv(expiredCache, (url) => {
      if (url === "./releases.json") {
        return new Response(
          JSON.stringify({
            generatedAt: "2026-12-20T00:00:00Z",
            releases: [
              mkRelease({ tagName: "v1.2.0", publishedAt: "2026-12-22T00:00:00Z", body: "Baked body" }),
              mkRelease({ tagName: "v1.2.1-yanked", publishedAt: "2026-12-21T00:00:00Z" }),
            ],
          }),
          { status: 200, headers: { "content-type": "application/json" } }
        );
      }
      return new Response(null, { status: 304 });
    });
    try {
      await loadReleasesHybrid([], (s) => updates.push(s));
      expect(updates.map((u) => u.source)).toEqual(["baked", "cache", "live"]);
      expect(updates[2].releases.map((r) => r.tagName)).toEqual(["v1.2.0"]);
      expect(updates[2].releases[0].body).toBe("Baked body");
    } finally {
      env.restore();
    }
  });
});

describe("asset filename validation and safe shell command resolution", () => {
  it("accepts only safe release asset filenames", () => {
    expect(isSafeAssetFilename("audioshare-ultra_1.2.3+build1_amd64.deb")).toBe(true);
    expect(isSafeAssetFilename("audioshare-ultra-gui-v1.2.3-x86_64.AppImage")).toBe(true);
    expect(isSafeAssetFilename("audioshare-ultra-gui-windows-x86_64.exe")).toBe(true);
    expect(isSafeAssetFilename("")).toBe(false);
    expect(isSafeAssetFilename("../evil.deb")).toBe(false);
    expect(isSafeAssetFilename("foo..bar.deb")).toBe(false);
    expect(isSafeAssetFilename("audioshare-ultra_1.2$(id)_amd64.deb")).toBe(false);
    expect(isSafeAssetFilename("audioshare-ultra_1.2;rm -rf /_amd64.deb")).toBe(false);
    expect(isSafeAssetFilename("audioshare-ultra_1.2$&foo_amd64.deb")).toBe(false);
    expect(isSafeAssetFilename("audioshare-ultra_1.2\nfoo_amd64.deb")).toBe(false);
    expect(isSafeAssetFilename("dir/audioshare-ultra_1.2_amd64.deb")).toBe(false);
  });

  it("quotes POSIX shell strings safely", () => {
    expect(posixShellQuote("./audioshare-ultra_1.2.3_amd64.deb")).toBe(
      "'./audioshare-ultra_1.2.3_amd64.deb'"
    );
    expect(posixShellQuote("a'b")).toBe("'a'\"'\"'b'");
  });

  it("rejects unsafe asset names in matchPlatformAssets and resolvePlatformCommands", () => {
    const release = mkRelease({
      assets: [
        {
          name: "audioshare-ultra_1.2$(id)_amd64.deb",
          url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/evil.deb",
          size: 100,
          sizeLabel: "100 B",
        },
        {
          name: "audioshare-ultra-gui-1.2.0;id-x86_64.AppImage",
          url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.0/evil.AppImage",
          size: 100,
          sizeLabel: "100 B",
        },
      ],
    });
    const matched = matchPlatformAssets(release);
    expect(matched.bySlot["linux-deb"]).toBeUndefined();
    expect(matched.bySlot["linux-appimage"]).toBeUndefined();
    const cmds = resolvePlatformCommands(PLATFORM_DOWNLOADS.linux.commands, matched, false);
    expect(cmds).toEqual([]);
  });

  it("quotes safe Linux shell commands and skips unsafe names passed directly", () => {
    const release = mkRelease({
      assets: [
        {
          name: "audioshare-ultra_1.2.3_amd64.deb",
          url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.3/audioshare-ultra_1.2.3_amd64.deb",
          size: 100,
          sizeLabel: "100 B",
        },
        {
          name: "audioshare-ultra-gui-1.2.3-x86_64.AppImage",
          url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.3/audioshare-ultra-gui-1.2.3-x86_64.AppImage",
          size: 100,
          sizeLabel: "100 B",
        },
        {
          name: "audioshare-ultra-1.2.3-1.x86_64.rpm",
          url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.3/audioshare-ultra-1.2.3-1.x86_64.rpm",
          size: 100,
          sizeLabel: "100 B",
        },
      ],
    });
    const matched = matchPlatformAssets(release);
    const cmds = resolvePlatformCommands(PLATFORM_DOWNLOADS.linux.commands, matched, false);
    expect(cmds).toEqual([
      {
        id: "cmd-linux-appimage",
        label: "Run Portable AppImage (Any Distro)",
        cmd: "chmod +x 'audioshare-ultra-gui-1.2.3-x86_64.AppImage' && './audioshare-ultra-gui-1.2.3-x86_64.AppImage'",
      },
      {
        id: "cmd-linux-rpm",
        label: "Install .rpm Package (Fedora / RHEL)",
        cmd: "sudo dnf install './audioshare-ultra-1.2.3-1.x86_64.rpm'",
      },
      {
        id: "cmd-linux-deb",
        label: "Install .deb Package (Ubuntu / Debian)",
        cmd: "sudo apt install './audioshare-ultra_1.2.3_amd64.deb'",
      },
    ]);

    const injected = resolvePlatformCommands(
      PLATFORM_DOWNLOADS.linux.commands,
      {
        bySlot: {
          "linux-deb": {
            name: "audioshare-ultra_1.2$&id_amd64.deb",
            url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.2.3/x.deb",
            size: "1 KB",
          },
        },
        sha256SumsUrl: null,
      },
      false
    );
    expect(injected).toEqual([]);
    expect(isSafeAssetFilename("-rf-x86_64.AppImage")).toBe(false);
    expect(isSafeAssetFilename("--flag.apk")).toBe(false);
  });

  it("exits early without calling fetch or onUpdate on pre-aborted and mid-flight AbortSignal", async () => {
    const prevLocation = (globalThis as { location?: unknown }).location;
    const prevWindow = (globalThis as { window?: unknown }).window;
    const prevStorage = (globalThis as { localStorage?: unknown }).localStorage;
    const origFetch = globalThis.fetch;
    let fetchCalls = 0;
    let updateCalls = 0;
    (globalThis as { location?: unknown }).location = {
      protocol: "https:",
      hostname: "esconer.github.io",
    };
    (globalThis as { window?: unknown }).window = {
      setTimeout: globalThis.setTimeout.bind(globalThis),
      clearTimeout: globalThis.clearTimeout.bind(globalThis),
    };
    (globalThis as { localStorage?: unknown }).localStorage = {
      getItem: () => null,
      setItem: () => {},
      removeItem: () => {},
    };
    try {
      // Case 1: pre-aborted signal skips both baked and live fetch.
      globalThis.fetch = (async () => {
        fetchCalls += 1;
        throw new Error("should not fetch when already aborted");
      }) as typeof fetch;
      const preAborted = new AbortController();
      preAborted.abort();
      await loadReleasesHybrid(
        [mkRelease({ tagName: "v1.2.0" })],
        () => {
          updateCalls += 1;
        },
        preAborted.signal
      );
      expect(fetchCalls).toBe(0);
      expect(updateCalls).toBe(0);

      // Case 2: mid-flight abort during ./releases.json stops before onUpdate and live API fetch.
      const midFlight = new AbortController();
      globalThis.fetch = (async () => {
        fetchCalls += 1;
        midFlight.abort();
        return new Response(
          JSON.stringify({
            generatedAt: "2026-12-22T00:00:00Z",
            releases: [mkRelease({ tagName: "v1.2.0" })],
          }),
          { status: 200, headers: { "Content-Type": "application/json" } }
        );
      }) as typeof fetch;
      await loadReleasesHybrid(
        [mkRelease({ tagName: "v1.1.0" })],
        () => {
          updateCalls += 1;
        },
        midFlight.signal
      );
      expect(fetchCalls).toBe(1);
      expect(updateCalls).toBe(0);
    } finally {
      (globalThis as { location?: unknown }).location = prevLocation;
      (globalThis as { window?: unknown }).window = prevWindow;
      (globalThis as { localStorage?: unknown }).localStorage = prevStorage;
      globalThis.fetch = origFetch;
    }
  });
});

