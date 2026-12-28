import { describe, expect, it } from "bun:test";
import {
  classifyReleaseBadges,
  parseInlineMarkdown,
  parseReleaseMarkdown,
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
});
