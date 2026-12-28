import { describe, expect, it } from "bun:test";
import {
  matchPlatformAssets,
  mergeReleases,
  normalizeGitHubRelease,
  parseSha256Sums,
  partitionReleases,
  resolveReleaseArtifactsForOS,
  type ReleaseRecord,
} from "./githubReleases";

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
});

describe("parseSha256Sums", () => {
  it("parses standard sha256sum lines including binary marker and leading ./", () => {
    const hashA = "a".repeat(64);
    const hashB = "B".repeat(64);
    const map = parseSha256Sums(
      `# comment\n${hashA}  audioshare-ultra-android.apk\n${hashB} *./audioshare-ultra-gui-windows-x86_64.exe\ninvalid line`
    );
    expect(map["audioshare-ultra-android.apk"]).toBe(hashA);
    expect(map["audioshare-ultra-gui-windows-x86_64.exe"]).toBe("b".repeat(64));
  });
});

describe("matchPlatformAssets & normalizeGitHubRelease", () => {
  it("matches release.yml asset names including ~beta deb/rpm naming and SHA256SUMS.txt", () => {
    const hashApk = "c".repeat(64);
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
          name: "audioshare-ultra_1.3.0~beta.1_amd64.deb",
          browser_download_url: "https://github.com/esconer/audioshare-ultra/releases/download/v1.3.0-beta.1/audioshare-ultra_1.3.0~beta.1_amd64.deb",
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
      sha256Map: { "audioshare-ultra-android.apk": hashApk },
    });

    expect(normalized).not.toBeNull();
    const matched = matchPlatformAssets(normalized);
    expect(matched.bySlot["linux-deb"]?.name).toBe("audioshare-ultra_1.3.0~beta.1_amd64.deb");
    expect(matched.bySlot["android-apk"]?.sha256).toBe(hashApk);
    expect(matched.sha256SumsUrl).toContain("SHA256SUMS.txt");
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
  it("renders full rich matrix + extra Linux bundle/CLI for newer releases and filters sidecars", () => {
    const rel = mkRelease({
      tagName: "v1.2.0",
      assets: [
        { name: "audioshare-ultra_1.2.0_amd64.deb", url: "https://example.com/a.deb", size: 4_000_000, sizeLabel: "3.8 MB" },
        { name: "audioshare-ultra-gui-1.2.0-x86_64.AppImage", url: "https://example.com/a.AppImage", size: 8_000_000, sizeLabel: "7.6 MB" },
        { name: "audioshare-ultra-1.2.0-1.x86_64.rpm", url: "https://example.com/a.rpm", size: 4_100_000, sizeLabel: "3.9 MB" },
        { name: "audioshare-ultra-linux-x86_64-bundle.tar.gz", url: "https://example.com/a.tar.gz", size: 5_000_000, sizeLabel: "4.8 MB" },
        { name: "audioshare-ultra-cli-linux-x86_64", url: "https://example.com/cli", size: 2_000_000, sizeLabel: "1.9 MB" },
        { name: "audioshare-ultra_1.2.0_amd64.deb.sigstore.json", url: "https://example.com/sig", size: 1000, sizeLabel: "1 KB" },
        { name: "SHA256SUMS.txt", url: "https://example.com/sha", size: 500, sizeLabel: "1 KB" },
      ],
    });
    const rows = resolveReleaseArtifactsForOS(rel, "linux");
    expect(rows.map((r) => r.key)).toEqual([
      "linux-deb",
      "linux-appimage",
      "linux-rpm",
      "extra-audioshare-ultra-linux-x86_64-bundle.tar.gz",
      "extra-audioshare-ultra-cli-linux-x86_64",
    ]);
  });

  it("renders only actually published assets for sparse older releases with zero ghost rows", () => {
    const oldRel = mkRelease({
      tagName: "v1.1.1",
      assets: [
        { name: "audioshare-ultra-android.apk", url: "https://example.com/app.apk", size: 10_000_000, sizeLabel: "9.5 MB" },
        { name: "SHA256SUMS.txt", url: "https://example.com/sha", size: 200, sizeLabel: "1 KB" },
      ],
    });
    expect(resolveReleaseArtifactsForOS(oldRel, "android").map((r) => r.key)).toEqual(["android-apk"]);
    expect(resolveReleaseArtifactsForOS(oldRel, "linux")).toEqual([]);
    expect(resolveReleaseArtifactsForOS(oldRel, "windows")).toEqual([]);
  });
});
