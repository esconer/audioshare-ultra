import { describe, expect, it } from "bun:test";
import {
  classifyReleaseBadges,
  parseInlineMarkdown,
  parseReleaseMarkdown,
  toSafeGitHubHttpsUrl,
  toSafeHttpsUrl,
} from "./safeMarkdown";

describe("toSafeHttpsUrl", () => {
  it("accepts valid https URLs", () => {
    expect(toSafeHttpsUrl("https://github.com/esconer/audioshare-ultra")).toBe(
      "https://github.com/esconer/audioshare-ultra"
    );
  });

  it("rejects javascript:, data:, and http: URLs", () => {
    expect(toSafeHttpsUrl("javascript:alert(1)")).toBeNull();
    expect(toSafeHttpsUrl("data:text/html,<script>alert(1)</script>")).toBeNull();
    expect(toSafeHttpsUrl("http://example.com/file")).toBeNull();
    expect(toSafeHttpsUrl("")).toBeNull();
    expect(toSafeHttpsUrl(null)).toBeNull();
  });
});

describe("toSafeGitHubHttpsUrl", () => {
  it("allows official GitHub HTTPS hosts", () => {
    expect(toSafeGitHubHttpsUrl("https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0")).toBe(
      "https://github.com/esconer/audioshare-ultra/releases/tag/v1.2.0"
    );
    expect(toSafeGitHubHttpsUrl("https://objects.githubusercontent.com/some/asset")).toBe(
      "https://objects.githubusercontent.com/some/asset"
    );
    expect(toSafeGitHubHttpsUrl("https://release-assets.githubusercontent.com/a")).toBe(
      "https://release-assets.githubusercontent.com/a"
    );
    expect(toSafeGitHubHttpsUrl("https://github-releases.githubusercontent.com/a")).toBe(
      "https://github-releases.githubusercontent.com/a"
    );
    expect(toSafeGitHubHttpsUrl("https://raw.githubusercontent.com/esconer/audioshare-ultra/main/README.md")).toBe(
      "https://raw.githubusercontent.com/esconer/audioshare-ultra/main/README.md"
    );
    expect(toSafeGitHubHttpsUrl("https://esconer.github.io/audioshare-ultra/")).toBe(
      "https://esconer.github.io/audioshare-ultra/"
    );
  });

  it("rejects non-allowlisted hosts, spoofed suffixes, userinfo, foreign repos, and non-https schemes", () => {
    expect(toSafeGitHubHttpsUrl("https://evil.example.com/app.apk")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://evilgithub.com/app.apk")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://api.github.com/repos/esconer/audioshare-ultra/releases/assets/1")).toBeNull();
    expect(toSafeGitHubHttpsUrl("javascript:alert(1)")).toBeNull();
    expect(toSafeGitHubHttpsUrl("http://github.com/esconer/audioshare-ultra")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://user:pass@github.com/esconer/audioshare-ultra/releases/tag/v1.2.0")).toBeNull();
    expect(toSafeHttpsUrl("https://user@github.com/esconer/audioshare-ultra")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://github.com/attacker/evil/releases/download/v1.0.0/payload.exe")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://github.com/esconer/audioshare-ultra-fake/releases/tag/v1.0.0")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://raw.githubusercontent.com/attacker/evil/main/payload.sh")).toBeNull();
    expect(toSafeGitHubHttpsUrl("https://github.com:8443/esconer/audioshare-ultra")).toBeNull();
  });
});

describe("parseInlineMarkdown", () => {
  it("parses bold, code, and safe https links", () => {
    const nodes = parseInlineMarkdown(
      "Added **AES-128-GCM** via `ASULCAP1` ([docs](https://github.com/esconer/audioshare-ultra))."
    );
    expect(nodes).toEqual([
      { kind: "text", text: "Added " },
      { kind: "bold", text: "AES-128-GCM" },
      { kind: "text", text: " via " },
      { kind: "code", text: "ASULCAP1" },
      { kind: "text", text: " (" },
      { kind: "link", text: "docs", href: "https://github.com/esconer/audioshare-ultra" },
      { kind: "text", text: ")." },
    ]);
  });

  it("handles balanced parentheses inside link URLs and stays linear on pathological input", () => {
    const nodes = parseInlineMarkdown("See [wiki](https://en.wikipedia.org/wiki/Audio_(sound))");
    expect(nodes).toEqual([
      { kind: "text", text: "See " },
      { kind: "link", text: "wiki", href: "https://en.wikipedia.org/wiki/Audio_(sound)" },
    ]);

    const t0 = performance.now();
    const evil = `[a](${"(".repeat(2000)}x`;
    const parsed = parseInlineMarkdown(evil);
    const elapsedMs = performance.now() - t0;
    expect(elapsedMs).toBeLessThan(100);
    expect(parsed[0].kind).toBe("text");
  });

  it("downgrades unsafe link protocols to plain text", () => {
    const nodes = parseInlineMarkdown("Click [here](javascript:alert(1)) now");
    expect(nodes).toEqual([
      { kind: "text", text: "Click " },
      { kind: "text", text: "here" },
      { kind: "text", text: " now" },
    ]);
  });

  it("leaves raw HTML tags as plain text tokens (escaped by JSX)", () => {
    const nodes = parseInlineMarkdown('<script>alert("xss")</script>');
    expect(nodes).toEqual([{ kind: "text", text: '<script>alert("xss")</script>' }]);
  });
});

describe("parseReleaseMarkdown", () => {
  it("parses headings, bullet lists, fenced code blocks, and paragraphs", () => {
    const md = [
      "### Performance & Security",
      "- **Fast path:** Added `recvmmsg` batching.",
      "- Fixed race condition.",
      "",
      "```bash",
      "sha256sum -c SHA256SUMS.txt",
      "```",
      "",
      "Verified on Linux and Windows.",
    ].join("\n");

    const blocks = parseReleaseMarkdown(md);
    expect(blocks.length).toBe(4);
    expect(blocks[0].kind).toBe("heading");
    expect(blocks[1].kind).toBe("list");
    if (blocks[1].kind === "list") {
      expect(blocks[1].items.length).toBe(2);
    }
    expect(blocks[2]).toEqual({ kind: "code", text: "sha256sum -c SHA256SUMS.txt" });
    expect(blocks[3].kind).toBe("paragraph");
  });

  it("supports variable-length code fences and nested bullet items", () => {
    const md = [
      "- Outer item",
      "  - Nested detail",
      "- Second outer",
      "",
      "````markdown",
      "```",
      "inside fence",
      "```",
      "````",
    ].join("\n");

    const blocks = parseReleaseMarkdown(md);
    expect(blocks.length).toBe(2);
    expect(blocks[0].kind).toBe("list");
    if (blocks[0].kind === "list") {
      expect(blocks[0].items.length).toBe(3);
    }
    expect(blocks[1]).toEqual({
      kind: "code",
      text: "```\ninside fence\n```",
    });
  });

  it("terminates without hanging on empty bullets and unicode line separators", () => {
    const inputs = ["- ", "* ", "  - ", "- a\n- ", "- \u2028", "- \u2029", "- first\u2028- second"];
    for (const md of inputs) {
      const blocks = parseReleaseMarkdown(md);
      expect(Array.isArray(blocks)).toBe(true);
    }
    const sepBlocks = parseReleaseMarkdown("- first\u2028- second");
    expect(sepBlocks.length).toBe(1);
    expect(sepBlocks[0].kind).toBe("list");
    if (sepBlocks[0].kind === "list") {
      expect(sepBlocks[0].items.length).toBe(2);
    }
  });
});

describe("classifyReleaseBadges", () => {
  it("detects pre-release, performance, security, and bug fixes", () => {
    const badges = classifyReleaseBadges(
      "Added AES-128-GCM, improved latency with SIMD, and fixed a regression.",
      true
    );
    expect(badges.map((b) => b.label)).toEqual([
      "PRE-RELEASE",
      "PERFORMANCE",
      "SECURITY",
      "BUG FIXES",
    ]);
  });

  it("avoids substring false positives via word boundaries", () => {
    const badges = classifyReleaseBadges(
      "Updated prefix handling, bleak color palette, and perfume notes.",
      false
    );
    expect(badges).toEqual([]);
  });
});
