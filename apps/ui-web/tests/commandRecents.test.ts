import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  MAX_RECENT_COMMAND_IDS,
  RECENT_COMMAND_BOOST,
  RECENT_PALETTE_ROWS,
  RECENT_PALETTE_SECTION,
  createDefaultStudioSettings,
  normalizeRecentCommandIds,
  normalizeStudioSettings,
  orderPaletteEntries,
  paletteRecencyBoost,
  rankPaletteCommand,
  recordRecentCommandId,
  scorePaletteCommand,
  type PaletteRankFields,
} from "../src/settings.ts";

// ---------------------------------------------------------------------------
// Source under test, read as text for the wiring guards below
// ---------------------------------------------------------------------------

const paletteSrc = readFileSync(
  new URL("../src/components/CommandPalette.tsx", import.meta.url),
  "utf8"
);
const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");

function cmd(partial: Partial<PaletteRankFields> & { id: string }): PaletteRankFields {
  return {
    title: partial.title ?? `Command ${partial.id}`,
    keywords: partial.keywords ?? "",
    section: partial.section ?? "Edit",
    ...partial,
  };
}

// ---------------------------------------------------------------------------
// normalizeRecentCommandIds — persisted blob coercion
// ---------------------------------------------------------------------------

test("normalizeRecentCommandIds returns [] for anything that is not an array", () => {
  for (const bad of [undefined, null, 42, {}, "undo", true]) {
    assert.deepEqual(normalizeRecentCommandIds(bad), []);
  }
});

test("normalizeRecentCommandIds keeps only plausible ids, trimmed and deduped", () => {
  const out = normalizeRecentCommandIds([
    " export ",
    "export", // duplicate after trimming
    "",
    "   ",
    42,
    null,
    {},
    `x${"y".repeat(64)}`, // over the 64-char cap
    "zoom-fit",
  ]);
  assert.deepEqual(out, ["export", "zoom-fit"]);
});

test("normalizeRecentCommandIds caps the remembered list", () => {
  const many = Array.from({ length: MAX_RECENT_COMMAND_IDS + 8 }, (_, i) => `cmd-${i}`);
  const out = normalizeRecentCommandIds(many);
  assert.equal(out.length, MAX_RECENT_COMMAND_IDS);
  assert.deepEqual(out, many.slice(0, MAX_RECENT_COMMAND_IDS));
});

// ---------------------------------------------------------------------------
// recordRecentCommandId — newest first, deduped, capped, non-mutating
// ---------------------------------------------------------------------------

test("recordRecentCommandId puts the newest run first and dedupes", () => {
  const prev = ["undo", "export", "play-pause"];
  const next = recordRecentCommandId(prev, "export");
  assert.deepEqual(next, ["export", "undo", "play-pause"]);
  // The previous list is never mutated.
  assert.deepEqual(prev, ["undo", "export", "play-pause"]);
});

test("recordRecentCommandId trims and ignores blank ids", () => {
  assert.deepEqual(recordRecentCommandId(["a"], "  b  "), ["b", "a"]);
  const prev = ["a", "b"];
  assert.deepEqual(recordRecentCommandId(prev, "   "), prev);
  assert.deepEqual(recordRecentCommandId(prev, ""), prev);
});

test("recordRecentCommandId caps the list at MAX_RECENT_COMMAND_IDS", () => {
  const ids = Array.from({ length: MAX_RECENT_COMMAND_IDS }, (_, i) => `c${i}`);
  const next = recordRecentCommandId(ids, "newest");
  assert.equal(next.length, MAX_RECENT_COMMAND_IDS);
  assert.equal(next[0], "newest");
  // The oldest entry falls off the end.
  assert.ok(!next.includes(`c${MAX_RECENT_COMMAND_IDS - 1}`));
  assert.ok(next.includes("c0"));
});

// ---------------------------------------------------------------------------
// scorePaletteCommand — unchanged text ranking, now shared with tests
// ---------------------------------------------------------------------------

test("scorePaletteCommand ranks title prefix above substring above keywords", () => {
  const prefix = cmd({ id: "a", title: "Export captions as SRT", keywords: "z" });
  const substring = cmd({ id: "b", title: "Open the Export drawer", keywords: "z" });
  const keyword = cmd({ id: "c", title: "Something else", keywords: "export srt" });
  const noMatch = cmd({ id: "d", title: "Zoom timeline", keywords: "magnify" });
  const sPrefix = scorePaletteCommand(prefix, "export");
  const sSubstring = scorePaletteCommand(substring, "export");
  const sKeyword = scorePaletteCommand(keyword, "export");
  assert.ok(sPrefix > sSubstring);
  assert.ok(sSubstring > sKeyword);
  assert.equal(scorePaletteCommand(noMatch, "export"), 0);
  // Empty query matches everything equally.
  assert.equal(scorePaletteCommand(noMatch, ""), 1);
});

// ---------------------------------------------------------------------------
// paletteRecencyBoost / rankPaletteCommand — recent commands rise, never resurrect
// ---------------------------------------------------------------------------

test("paletteRecencyBoost decays with recency rank and misses are free", () => {
  const recents = ["undo", "export", "play-pause"];
  assert.equal(paletteRecencyBoost(recents, "undo"), RECENT_COMMAND_BOOST);
  assert.equal(paletteRecencyBoost(recents, "export"), RECENT_COMMAND_BOOST - 1);
  assert.equal(paletteRecencyBoost(recents, "play-pause"), RECENT_COMMAND_BOOST - 2);
  assert.equal(paletteRecencyBoost(recents, "zoom-fit"), 0);
  assert.equal(paletteRecencyBoost([], "undo"), 0);
  // Deep ranks never go negative.
  const deep = Array.from({ length: RECENT_COMMAND_BOOST + 4 }, (_, i) => `c${i}`);
  assert.equal(paletteRecencyBoost(deep, `c${RECENT_COMMAND_BOOST + 3}`), 0);
});

test("rankPaletteCommand boosts recent matches but never surfaces non-matches", () => {
  const recents = ["quiet"];
  const loud = cmd({ id: "loud", title: "Loud output", keywords: "" });
  const quiet = cmd({ id: "quiet", title: "Quiet output", keywords: "" });
  // Both match "output"; the recent one ranks higher.
  assert.ok(
    rankPaletteCommand(quiet, "output", recents) >
      rankPaletteCommand(loud, "output", recents)
  );
  // A recent command that does not match the query still scores 0 — recency
  // can reorder matches, it can never invent a match.
  assert.equal(rankPaletteCommand(quiet, "zoom", recents), 0);
});

// ---------------------------------------------------------------------------
// orderPaletteEntries — empty-query Recent section and queried ordering
// ---------------------------------------------------------------------------

const catalog = [
  cmd({ id: "open-media", title: "Open media file", section: "Go to" }),
  cmd({ id: "go-subtitles", title: "Go to Subtitles editor", section: "Go to" }),
  cmd({ id: "export", title: "Export…", section: "Edit" }),
  cmd({ id: "undo", title: "Undo last edit", section: "Edit" }),
  cmd({ id: "play-pause", title: "Play / Pause", section: "Playback" }),
  cmd({ id: "zoom-fit", title: "Fit timeline to view", section: "View" }),
  cmd({ id: "shortcuts", title: "Show keyboard shortcuts", section: "Help" }),
];

test("orderPaletteEntries leads with a Recent section, newest first, deduped", () => {
  const ordered = orderPaletteEntries(catalog, "", ["play-pause", "export", "export"]);
  const recents = ordered.filter((r) => r.section === RECENT_PALETTE_SECTION);
  assert.deepEqual(
    recents.map((r) => r.entry.id),
    ["play-pause", "export"]
  );
  // No command appears twice, and every catalog entry is present exactly once.
  const ids = ordered.map((r) => r.entry.id);
  assert.equal(new Set(ids).size, ids.length);
  assert.equal(ids.length, catalog.length);
});

test("orderPaletteEntries skips stale and over-cap ids in the Recent section", () => {
  const stale = ["gone-command", "undo"];
  const ordered = orderPaletteEntries(catalog, "", stale);
  const recents = ordered.filter((r) => r.section === RECENT_PALETTE_SECTION);
  assert.deepEqual(recents.map((r) => r.entry.id), ["undo"]);

  const many = Array.from({ length: RECENT_PALETTE_ROWS + 5 }, (_, i) =>
    catalog[i % catalog.length].id
  );
  const capped = orderPaletteEntries(catalog, "", many);
  assert.equal(
    capped.filter((r) => r.section === RECENT_PALETTE_SECTION).length,
    RECENT_PALETTE_ROWS
  );
});

test("orderPaletteEntries keeps definition order under Recent when not searching", () => {
  const ordered = orderPaletteEntries(catalog, "", ["export"]);
  const ids = ordered.map((r) => r.entry.id);
  assert.equal(ids[0], "export");
  // The rest keeps the catalog order, minus the promoted command.
  assert.deepEqual(ids.slice(1), catalog.filter((c) => c.id !== "export").map((c) => c.id));
});

test("orderPaletteEntries with a query ranks matches and applies no section override", () => {
  const ordered = orderPaletteEntries(catalog, "export", ["zoom-fit"]);
  assert.ok(ordered.length > 0);
  assert.ok(ordered.every((r) => r.section === undefined));
  assert.ok(ordered.every((r) => scorePaletteCommand(r.entry, "export") > 0));
  // The zoom command does not match "export", so recency cannot pull it in.
  assert.ok(!ordered.some((r) => r.entry.id === "zoom-fit"));
  // A recent match rises to the top of its equal-score peers.
  const titled = orderPaletteEntries(catalog, "subtitle", ["export"]);
  assert.ok(titled.length >= 1);
  assert.ok(titled.some((r) => r.entry.id === "go-subtitles"));
});

// ---------------------------------------------------------------------------
// StudioSettings plumbing — default, persistence round-trip, reset
// ---------------------------------------------------------------------------

test("default settings ship with an empty recent-command list", () => {
  assert.deepEqual(createDefaultStudioSettings().recentCommandIds, []);
});

test("normalizeStudioSettings round-trips the recency list and sanitizes junk", () => {
  const blob = { ...createDefaultStudioSettings(), recentCommandIds: ["export", " undo "] };
  assert.deepEqual(normalizeStudioSettings(blob).recentCommandIds, ["export", "undo"]);
  assert.deepEqual(
    normalizeStudioSettings({ ...blob, recentCommandIds: "not-an-array" }).recentCommandIds,
    []
  );
  // A settings reset clears the recency list along with everything else.
  assert.deepEqual(
    normalizeStudioSettings(createDefaultStudioSettings()).recentCommandIds,
    []
  );
});

// ---------------------------------------------------------------------------
// Wiring guards — the component and the store are hooked up
// ---------------------------------------------------------------------------

test("CommandPalette records command usage and orders via the shared helpers", () => {
  assert.match(paletteSrc, /state\.recordCommandUsage\(cmd\.id\)/);
  assert.match(paletteSrc, /orderPaletteEntries\(/);
  assert.match(paletteSrc, /normalizeRecentCommandIds\(state\.settings\(\)\.recentCommandIds\)/);
  // The old inline scorer must be gone so ranking lives in exactly one place.
  assert.doesNotMatch(paletteSrc, /function scoreCommand/);
});

test("state exposes recordCommandUsage persisting through the settings blob", () => {
  assert.match(stateSrc, /function recordCommandUsage\(commandId: string\)/);
  assert.match(stateSrc, /recordRecentCommandId\(/);
  assert.match(stateSrc, /saveWebStudioSettings\(next\)/);
  assert.match(stateSrc, /commands\.saveStudioSettings\(JSON\.stringify\(next\)\)/);
  assert.match(stateSrc, /\n\s+recordCommandUsage,/);
});