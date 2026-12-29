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

const GITHUB_ALLOWED_HOSTS = new Set([
  "github.com",
  "objects.githubusercontent.com",
  "release-assets.githubusercontent.com",
  "github-releases.githubusercontent.com",
  "raw.githubusercontent.com",
  "esconer.github.io",
]);

const REPO_SCOPED_HOSTS = new Set(["github.com", "raw.githubusercontent.com"]);
const ALLOWED_REPO_PATH = "/esconer/audioshare-ultra";

export function toSafeHttpsUrl(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
      return null;
    }
    return parsed.href;
  } catch {
    return null;
  }
}

export function toSafeGitHubHttpsUrl(raw: unknown): string | null {
  const safe = toSafeHttpsUrl(raw);
  if (!safe) return null;
  try {
    const parsed = new URL(safe);
    const host = parsed.hostname.toLowerCase();
    if (!GITHUB_ALLOWED_HOSTS.has(host) || parsed.port !== "") {
      return null;
    }
    if (REPO_SCOPED_HOSTS.has(host)) {
      const lowerPath = parsed.pathname.toLowerCase();
      if (lowerPath !== ALLOWED_REPO_PATH && !lowerPath.startsWith(`${ALLOWED_REPO_PATH}/`)) {
        return null;
      }
    }
    return parsed.href;
  } catch {
    return null;
  }
}

function scanBalancedUrl(input: string, start: number): { url: string; end: number } | null {
  let depth = 0;
  let j = start;
  while (j < input.length) {
    const ch = input[j];
    if (ch === "\n" || ch === " " || ch === "\t") {
      return null;
    }
    if (ch === "(") {
      depth++;
    } else if (ch === ")") {
      if (depth === 0) {
        if (j === start) return null;
        return { url: input.slice(start, j), end: j + 1 };
      }
      depth--;
    }
    j++;
  }
  return null;
}

export function parseInlineMarkdown(input: string): MarkdownInline[] {
  const result: MarkdownInline[] = [];
  let textStart = 0;
  let i = 0;

  const flushText = (end: number) => {
    if (end > textStart) {
      result.push({ kind: "text", text: input.slice(textStart, end) });
    }
  };

  while (i < input.length) {
    const ch = input[i];

    if (ch === "`") {
      const close = input.indexOf("`", i + 1);
      if (close > i + 1 && !input.slice(i + 1, close).includes("\n")) {
        flushText(i);
        result.push({ kind: "code", text: input.slice(i + 1, close) });
        i = close + 1;
        textStart = i;
        continue;
      }
    } else if (ch === "*" && input[i + 1] === "*") {
      const close = input.indexOf("**", i + 2);
      if (close > i + 2 && !input.slice(i + 2, close).includes("\n")) {
        flushText(i);
        result.push({ kind: "bold", text: input.slice(i + 2, close) });
        i = close + 2;
        textStart = i;
        continue;
      }
    } else if (ch === "[") {
      const labelEnd = input.indexOf("]", i + 1);
      if (
        labelEnd > i + 1 &&
        input[labelEnd + 1] === "(" &&
        !input.slice(i + 1, labelEnd).includes("\n")
      ) {
        const scanned = scanBalancedUrl(input, labelEnd + 2);
        if (scanned) {
          flushText(i);
          const label = input.slice(i + 1, labelEnd);
          const safeHref = toSafeHttpsUrl(scanned.url);
          if (safeHref) {
            result.push({ kind: "link", text: label, href: safeHref });
          } else {
            result.push({ kind: "text", text: label });
          }
          i = scanned.end;
          textStart = i;
          continue;
        }
      }
    }

    i++;
  }

  flushText(input.length);
  return result.length > 0 ? result : [{ kind: "text", text: input }];
}

export function parseReleaseMarkdown(markdown: string): MarkdownBlock[] {
  const normalized = markdown.replace(/\r\n?|[\u2028\u2029]/g, "\n");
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

    // Fenced code block (variable-length backtick fences)
    const fenceOpen = /^(`{3,})/.exec(trimmed);
    if (fenceOpen) {
      const fenceLen = fenceOpen[1].length;
      const fenceCloseRe = new RegExp(`^\`{${fenceLen},}\\s*$`);
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !fenceCloseRe.test(lines[i].trim())) {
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

    // Bullet list (- or *, including nested indented bullets with non-whitespace content)
    if (/^\s*[-*]\s+\S/.test(line)) {
      const items: MarkdownInline[][] = [];
      while (i < lines.length) {
        const itemMatch = /^\s*[-*]\s+(\S.*)$/.exec(lines[i]);
        if (!itemMatch) break;
        items.push(parseInlineMarkdown(itemMatch[1].trim()));
        i++;
      }
      if (items.length > 0) {
        blocks.push({ kind: "list", items });
      } else {
        i++;
      }
      continue;
    }

    // Paragraph (join consecutive plain lines)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i].trim();
      if (
        !cur ||
        /^`{3,}/.test(cur) ||
        /^#{1,4}\s+/.test(cur) ||
        /^\s*[-*]\s+\S/.test(lines[i]) ||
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
    } else {
      i++;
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
  if (/\b(perf|performance|latency|speed|simd|throughput|benchmark|neon|avx|avx2|alloc|allocation|throttle|throttling)\b/.test(lower)) {
    badges.push({ label: "PERFORMANCE", tone: "phosphor" });
  }
  if (/\b(security|crypto|aead|chacha|chacha20|aes-128-gcm|cosign|slsa|kani|miri|token|replay)\b/.test(lower)) {
    badges.push({ label: "SECURITY", tone: "usb" });
  }
  if (/\b(fix|fixes|fixed|bug|bugs|crash|crashes|regression|race|leak|deadlock|windup|hardening)\b/.test(lower)) {
    badges.push({ label: "BUG FIXES", tone: "signal" });
  }

  return badges;
}
