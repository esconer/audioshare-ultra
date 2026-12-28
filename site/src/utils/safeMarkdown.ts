export type MarkdownInline =
  | { kind: "text"; text: string }
  | { kind: "bold"; text: string }
  | { kind: "code"; text: string }
  | { kind: "link"; text: string; href: string };

export type MarkdownBlock =
  | { kind: "heading"; level: 2 | 3; inlines: MarkdownInline[] }
  | { kind: "list"; items: MarkdownInline[][] }
  | { kind: "code"; text: string }
  | { kind: "paragraph"; inlines: MarkdownInline[] };

export interface ReleaseBadge {
  label: "PRE-RELEASE" | "PERFORMANCE" | "SECURITY" | "BUG FIXES";
  tone: "warn" | "phosphor" | "usb" | "signal";
}

export function toSafeHttpsUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "https:" ? parsed.href : null;
  } catch {
    return null;
  }
}

export function parseInlineMarkdown(input: string): MarkdownInline[] {
  const result: MarkdownInline[] = [];
  const tokenRe = /(`[^`\n]+`|\*\*[^*\n]+\*\*|\[([^\]\n]+)\]\(((?:\([^)\s]*\)|[^)\s])+)\))/g;
  let lastIndex = 0;

  for (const match of input.matchAll(tokenRe)) {
    const index = match.index ?? 0;
    if (index > lastIndex) {
      result.push({ kind: "text", text: input.slice(lastIndex, index) });
    }

    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      result.push({ kind: "code", text: token.slice(1, -1) });
    } else if (token.startsWith("**") && token.endsWith("**")) {
      result.push({ kind: "bold", text: token.slice(2, -2) });
    } else if (token.startsWith("[")) {
      const label = match[2] ?? "";
      const rawHref = match[3] ?? "";
      const safeHref = toSafeHttpsUrl(rawHref);
      if (safeHref) {
        result.push({ kind: "link", text: label, href: safeHref });
      } else {
        result.push({ kind: "text", text: label });
      }
    }

    lastIndex = index + token.length;
  }

  if (lastIndex < input.length) {
    result.push({ kind: "text", text: input.slice(lastIndex) });
  }

  return result.length > 0 ? result : [{ kind: "text", text: input }];
}

export function parseReleaseMarkdown(markdown: string): MarkdownBlock[] {
  const normalized = markdown.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  const blocks: MarkdownBlock[] = [];

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed || /^---+$/.test(trimmed)) {
      i++;
      continue;
    }

    // Fenced code block
    if (trimmed.startsWith("```")) {
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith("```")) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      blocks.push({ kind: "code", text: codeLines.join("\n") });
      continue;
    }

    // Heading (# / ## / ### / ####)
    const headingMatch = /^(#{1,4})\s+(.+)$/.exec(trimmed);
    if (headingMatch) {
      const level: 2 | 3 = headingMatch[1].length <= 2 ? 2 : 3;
      blocks.push({
        kind: "heading",
        level,
        inlines: parseInlineMarkdown(headingMatch[2].trim()),
      });
      i++;
      continue;
    }

    // Bullet list (- or *)
    if (/^[-*]\s+/.test(trimmed)) {
      const items: MarkdownInline[][] = [];
      while (i < lines.length) {
        const cur = lines[i].trim();
        const itemMatch = /^[-*]\s+(.+)$/.exec(cur);
        if (!itemMatch) break;
        items.push(parseInlineMarkdown(itemMatch[1].trim()));
        i++;
      }
      if (items.length > 0) {
        blocks.push({ kind: "list", items });
      }
      continue;
    }

    // Paragraph (join consecutive plain lines)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i].trim();
      if (
        !cur ||
        cur.startsWith("```") ||
        /^#{1,4}\s+/.test(cur) ||
        /^[-*]\s+/.test(cur) ||
        /^---+$/.test(cur)
      ) {
        break;
      }
      paraLines.push(cur);
      i++;
    }
    if (paraLines.length > 0) {
      blocks.push({
        kind: "paragraph",
        inlines: parseInlineMarkdown(paraLines.join(" ")),
      });
    }
  }

  return blocks;
}

export function classifyReleaseBadges(body: string, prerelease: boolean): ReleaseBadge[] {
  const badges: ReleaseBadge[] = [];
  const lower = body.toLowerCase();

  if (prerelease) {
    badges.push({ label: "PRE-RELEASE", tone: "warn" });
  }
  if (/(perf|latency|speed|simd|throughput|benchmark|neon|avx|alloc|throttle)/.test(lower)) {
    badges.push({ label: "PERFORMANCE", tone: "phosphor" });
  }
  if (/(security|crypto|aead|chacha|aes-128-gcm|cosign|slsa|kani|miri|token|replay)/.test(lower)) {
    badges.push({ label: "SECURITY", tone: "usb" });
  }
  if (/(fix|bug|crash|regression|race|leak|deadlock|windup|hardening)/.test(lower)) {
    badges.push({ label: "BUG FIXES", tone: "signal" });
  }

  return badges;
}
