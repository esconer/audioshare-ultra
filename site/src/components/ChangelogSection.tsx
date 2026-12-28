import { createMemo, createSignal, For, Match, Show, Switch, type Accessor } from "solid-js";
import {
  formatReleaseDate,
  RELEASES_PAGE_URL,
  type PartitionedReleases,
  type ReleaseRecord,
  type ReleasesSnapshot,
} from "../utils/githubReleases";
import {
  classifyReleaseBadges,
  parseReleaseMarkdown,
  type MarkdownInline,
  type ReleaseBadge,
} from "../utils/safeMarkdown";

export interface ChangelogSectionProps {
  partitioned: Accessor<PartitionedReleases>;
  source: Accessor<ReleasesSnapshot["source"]>;
}

type FilterMode = "all" | "stable" | "prerelease";

function badgeClass(tone: ReleaseBadge["tone"]): string {
  switch (tone) {
    case "warn":
      return "border-[var(--warn)] text-[var(--warn)]";
    case "phosphor":
      return "border-[var(--phosphor)] text-[var(--phosphor)]";
    case "usb":
      return "border-[var(--usb)] text-[var(--usb)]";
    case "signal":
      return "border-[var(--signal)] text-[var(--signal)]";
  }
}

function InlineRuns(props: { runs: MarkdownInline[] }) {
  return (
    <For each={props.runs}>
      {(node) => (
        <Switch>
          <Match when={node.kind === "text" && node}>
            {(n) => <>{n().text}</>}
          </Match>
          <Match when={node.kind === "bold" && node}>
            {(n) => <strong class="text-[var(--ink)] font-bold">{n().text}</strong>}
          </Match>
          <Match when={node.kind === "code" && node}>
            {(n) => (
              <code class="px-1 py-0.5 bg-[var(--surface-solid)] border border-[var(--line)] font-mono text-[11px] text-[var(--phosphor)]">
                {n().text}
              </code>
            )}
          </Match>
          <Match when={node.kind === "link" && node}>
            {(n) => (
              <a
                href={n().href}
                target="_blank"
                rel="noopener noreferrer"
                class="text-[var(--usb)] underline hover:opacity-80"
              >
                {n().text}
              </a>
            )}
          </Match>
        </Switch>
      )}
    </For>
  );
}

function ReleaseBody(props: { body: string }) {
  const blocks = createMemo(() => parseReleaseMarkdown(props.body));
  return (
    <div class="space-y-3 text-xs sm:text-sm text-[var(--ink-muted)] leading-relaxed">
      <Show
        when={blocks().length > 0}
        fallback={<p class="font-mono text-xs text-[var(--ink-dim)]">See full release notes on GitHub.</p>}
      >
        <For each={blocks()}>
          {(block) => (
            <Switch>
              <Match when={block.kind === "heading" && block}>
                {(b) => (
                  <h4
                    class={`font-mono uppercase tracking-[0.12em] font-bold text-[var(--ink)] ${
                      b().level === 2 ? "text-xs pt-2" : "text-[11px] pt-1 text-[var(--signal)]"
                    }`}
                  >
                    <InlineRuns runs={b().inlines} />
                  </h4>
                )}
              </Match>
              <Match when={block.kind === "list" && block}>
                {(b) => (
                  <ul class="space-y-1.5 pl-4 list-disc marker:text-[var(--ink-dim)]">
                    <For each={b().items}>
                      {(item) => (
                        <li>
                          <InlineRuns runs={item} />
                        </li>
                      )}
                    </For>
                  </ul>
                )}
              </Match>
              <Match when={block.kind === "code" && block}>
                {(b) => (
                  <pre class="p-3 border border-[var(--line)] bg-[var(--surface-solid)] overflow-x-auto thin-scroll font-mono text-[11px] text-[var(--phosphor)]">
                    <code>{b().text}</code>
                  </pre>
                )}
              </Match>
              <Match when={block.kind === "paragraph" && block}>
                {(b) => (
                  <p>
                    <InlineRuns runs={b().inlines} />
                  </p>
                )}
              </Match>
            </Switch>
          )}
        </For>
      </Show>
    </div>
  );
}

export function ChangelogSection(props: ChangelogSectionProps) {
  const [filter, setFilter] = createSignal<FilterMode>("all");
  const [expandedTags, setExpandedTags] = createSignal<Record<string, boolean>>({});

  const filteredReleases = createMemo<ReleaseRecord[]>(() => {
    const list = props.partitioned().allReleases;
    if (filter() === "stable") return list.filter((r) => !r.prerelease);
    if (filter() === "prerelease") return list.filter((r) => r.prerelease);
    return list;
  });

  const isExpanded = (rel: ReleaseRecord): boolean => {
    const manual = expandedTags()[rel.tagName];
    if (typeof manual === "boolean") return manual;
    const p = props.partitioned();
    return rel.tagName === p.latestStable?.tagName || rel.tagName === p.latestBeta?.tagName;
  };

  const toggleExpanded = (tag: string, currentlyOpen: boolean) => {
    setExpandedTags((prev) => ({ ...prev, [tag]: !currentlyOpen }));
  };

  const syncLabel = createMemo(() => {
    if (props.source() === "live") return "SYNCED LIVE · GITHUB RELEASES";
    if (props.source() === "cache") return "CACHED · REFRESHING FROM GITHUB";
    if (props.source() === "baked") return "SNAPSHOT · AUTO-UPDATED ON RELEASE";
    return "CURATED CHANGELOG · AUTO-SYNCS ONLINE";
  });

  return (
    <section id="changelog" class="bench-panel">
      <div class="max-w-[1440px] mx-auto">
        <div class="px-5 sm:px-8 py-6 border-b border-[var(--line)] flex flex-col md:flex-row md:items-end justify-between gap-4">
          <div>
            <div class="font-mono text-[11px] tracking-[0.16em] text-[var(--signal)]">
              06 // RELEASE CHANGELOG · {syncLabel()}
            </div>
            <h2 class="mt-1.5 font-display text-3xl sm:text-5xl font-extrabold uppercase tracking-[-0.035em]">
              What changed.
            </h2>
          </div>

          <div class="flex flex-wrap items-center gap-2 font-mono text-[11px]">
            <div class="flex items-center border border-[var(--line)]" role="tablist" aria-label="Filter changelog">
              <For
                each={[
                  { id: "all" as FilterMode, label: "ALL" },
                  { id: "stable" as FilterMode, label: "STABLE" },
                  { id: "prerelease" as FilterMode, label: "PRE-RELEASE" },
                ]}
              >
                {(tab) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={filter() === tab.id ? "true" : "false"}
                    onClick={() => setFilter(tab.id)}
                    class={`px-3 py-2 border-r last:border-r-0 border-[var(--line)] cursor-pointer transition ${
                      filter() === tab.id
                        ? "bg-[var(--ink)] text-[var(--bg)] font-bold"
                        : "text-[var(--ink-muted)] hover:bg-[var(--hover-bg)]"
                    }`}
                  >
                    {tab.label}
                  </button>
                )}
              </For>
            </div>
            <a
              href={RELEASES_PAGE_URL}
              target="_blank"
              rel="noopener noreferrer"
              class="px-3 py-2 border border-[var(--line-strong)] text-[var(--usb)] font-bold hover:border-[var(--usb)] transition"
            >
              ALL RELEASES ↗
            </a>
          </div>
        </div>

        <div class="divide-y divide-[var(--line)]">
          <For
            each={filteredReleases()}
            fallback={
              <div class="px-5 sm:px-8 py-8 font-mono text-xs text-[var(--ink-dim)]">
                No releases match this filter yet.
              </div>
            }
          >
            {(rel) => {
              const open = () => isExpanded(rel);
              const badges = () => classifyReleaseBadges(rel.body, rel.prerelease);
              const panelId = `changelog-panel-${rel.tagName.replace(/[^a-zA-Z0-9_-]/g, "_")}`;

              return (
                <article class="bg-transparent">
                  <button
                    type="button"
                    aria-expanded={open() ? "true" : "false"}
                    aria-controls={panelId}
                    onClick={() => toggleExpanded(rel.tagName, open())}
                    class="w-full px-5 sm:px-8 py-5 text-left hover:bg-[var(--hover-bg)] cursor-pointer transition flex flex-col sm:flex-row sm:items-center justify-between gap-3"
                  >
                    <div class="min-w-0">
                      <div class="flex flex-wrap items-center gap-2 font-mono text-[10px]">
                        <span class="px-2 py-0.5 bg-[var(--ink)] text-[var(--bg)] font-bold tracking-wider">
                          {rel.tagName}
                        </span>
                        <Show when={formatReleaseDate(rel.publishedAt)}>
                          {(dt) => <span class="text-[var(--ink-dim)]">{dt()}</span>}
                        </Show>
                        <For each={badges()}>
                          {(badge) => (
                            <span class={`px-1.5 py-0.5 border font-bold ${badgeClass(badge.tone)}`}>
                              {badge.label}
                            </span>
                          )}
                        </For>
                      </div>
                      <h3 class="mt-1.5 font-display text-lg sm:text-xl font-bold tracking-[-0.02em] text-[var(--ink)] truncate">
                        {rel.name}
                      </h3>
                    </div>

                    <span class="font-mono text-[11px] text-[var(--ink-muted)] shrink-0">
                      {open() ? "COLLAPSE ▴" : "EXPAND NOTES ▾"}
                    </span>
                  </button>

                  <Show when={open()}>
                    <div
                      id={panelId}
                      class="px-5 sm:px-8 pb-6 pt-2 border-t border-[var(--line)] bg-[var(--surface-solid)]/60"
                    >
                      <ReleaseBody body={rel.body} />
                      <div class="mt-4 pt-3 border-t border-[var(--line)] flex flex-wrap items-center gap-4 font-mono text-[11px]">
                        <a
                          href={rel.htmlUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          class="text-[var(--usb)] underline font-bold"
                        >
                          OPEN {rel.tagName} ON GITHUB ↗
                        </a>
                        <a href="#binaries" class="text-[var(--signal)] underline font-bold">
                          DOWNLOAD BINARIES ↑
                        </a>
                      </div>
                    </div>
                  </Show>
                </article>
              );
            }}
          </For>
        </div>
      </div>
    </section>
  );
}
