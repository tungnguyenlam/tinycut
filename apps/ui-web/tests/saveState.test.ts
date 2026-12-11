import assert from "node:assert/strict";
import { readFileSync, readdirSync, statSync } from "node:fs";
import test from "node:test";
import {
  AUTOSAVE_RETRY_DELAYS_MS,
  formatSaveAgoLabel,
  formatSaveErrorReason,
  resolveAutosaveNotice,
  resolveAutosaveRetry,
  resolveSaveIndicator,
  resolveSaveSettle,
} from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const studioBarSrc = readFileSync(
  new URL("../src/components/StudioBar.tsx", import.meta.url),
  "utf8"
);
const studioCss = readFileSync(
  new URL("../src/styles/studio.css", import.meta.url),
  "utf8"
);

const NOW = 1_700_000_000_000;

// ---------------------------------------------------------------------------
// Retry ladder
// ---------------------------------------------------------------------------

test("resolveAutosaveRetry backs off, then gives up", () => {
  // First failure retries soonest; each later one waits longer.
  assert.equal(resolveAutosaveRetry(1), AUTOSAVE_RETRY_DELAYS_MS[0]);
  assert.equal(resolveAutosaveRetry(2), AUTOSAVE_RETRY_DELAYS_MS[1]);
  assert.equal(
    resolveAutosaveRetry(AUTOSAVE_RETRY_DELAYS_MS.length),
    AUTOSAVE_RETRY_DELAYS_MS[AUTOSAVE_RETRY_DELAYS_MS.length - 1]
  );
  // Past the ladder there is no automatic retry left: only a manual save can
  // recover, so the indicator has to say so.
  assert.equal(resolveAutosaveRetry(AUTOSAVE_RETRY_DELAYS_MS.length + 1), null);
  assert.equal(resolveAutosaveRetry(0), null);
  assert.equal(resolveAutosaveRetry(-3), null);

  // The ladder must actually escalate, or a wedged store gets hammered.
  for (let i = 1; i < AUTOSAVE_RETRY_DELAYS_MS.length; i += 1) {
    assert.ok(
      AUTOSAVE_RETRY_DELAYS_MS[i] > AUTOSAVE_RETRY_DELAYS_MS[i - 1],
      "retry delays must increase"
    );
  }
});

// ---------------------------------------------------------------------------
// Settling a save attempt
// ---------------------------------------------------------------------------

test("resolveSaveSettle clears the unsaved flag when nothing changed mid-write", () => {
  const settle = resolveSaveSettle({
    startedAtGeneration: 7,
    currentGeneration: 7,
    ok: true,
    consecutiveFailures: 2,
  });
  assert.equal(settle.state, "saved");
  assert.equal(settle.clearDirty, true);
  // A clean write resets the failure count, so the next failure warns again
  // instead of starting from a stale "already failed twice".
  assert.equal(settle.consecutiveFailures, 0);
  assert.equal(settle.retryInMs, null);
});

test("resolveSaveSettle refuses to call an edit that landed mid-write saved", () => {
  // The regression this exists for: persistWorkspace snapshots the transcript,
  // awaits SQLite, then cleared `dirty`. An edit made during that await was
  // reported as stored while only existing in memory.
  const settle = resolveSaveSettle({
    startedAtGeneration: 7,
    currentGeneration: 8,
    ok: true,
  });
  assert.equal(settle.state, "unsaved");
  assert.equal(settle.clearDirty, false);
  assert.equal(settle.consecutiveFailures, 0);
  assert.equal(settle.retryInMs, null);
});

test("resolveSaveSettle keeps the unsaved flag and escalates on failure", () => {
  const first = resolveSaveSettle({
    startedAtGeneration: 1,
    currentGeneration: 1,
    ok: false,
    consecutiveFailures: 0,
  });
  assert.equal(first.state, "retrying");
  assert.equal(first.clearDirty, false);
  assert.equal(first.consecutiveFailures, 1);
  assert.equal(first.retryInMs, resolveAutosaveRetry(1));

  const last = resolveSaveSettle({
    startedAtGeneration: 1,
    currentGeneration: 1,
    ok: false,
    consecutiveFailures: AUTOSAVE_RETRY_DELAYS_MS.length,
  });
  assert.equal(last.state, "failed");
  assert.equal(last.clearDirty, false);
  assert.equal(last.retryInMs, null);
});

// ---------------------------------------------------------------------------
// "…ago" label
// ---------------------------------------------------------------------------

test("formatSaveAgoLabel rounds to what a human reads", () => {
  assert.equal(formatSaveAgoLabel(0), "just now");
  assert.equal(formatSaveAgoLabel(-5_000), "just now");
  assert.equal(formatSaveAgoLabel(59_000), "just now");
  // The whole minute is "just now": flooring from 45 s used to render "0 min ago".
  assert.equal(formatSaveAgoLabel(60_000), "1 min ago");
  assert.equal(formatSaveAgoLabel(90_000), "1 min ago");
  assert.equal(formatSaveAgoLabel(5 * 60_000), "5 min ago");
  assert.equal(formatSaveAgoLabel(59 * 60_000), "59 min ago");
  assert.equal(formatSaveAgoLabel(60 * 60_000), "1 hr ago");
  assert.equal(formatSaveAgoLabel(23 * 60 * 60_000), "23 hr ago");
  assert.equal(formatSaveAgoLabel(24 * 60 * 60_000), "1 day ago");
  assert.equal(formatSaveAgoLabel(3 * 24 * 60 * 60_000), "3 days ago");
  assert.equal(formatSaveAgoLabel(Number.NaN), "just now");
});

// ---------------------------------------------------------------------------
// Save indicator copy
// ---------------------------------------------------------------------------

function indicator(
  overrides: Partial<Parameters<typeof resolveSaveIndicator>[0]> = {}
): ReturnType<typeof resolveSaveIndicator> {
  return resolveSaveIndicator({
    state: "saved",
    autoSaveEnabled: true,
    desktop: true,
    lastSavedAt: NOW - 90_000,
    nowMs: NOW,
    ...overrides,
  });
}

test("resolveSaveIndicator ages a real save against the injected clock", () => {
  const saved = indicator();
  assert.equal(saved.label, "Saved 1 min ago");
  assert.equal(saved.tone, "success");
  assert.equal(saved.interactive, true);
  assert.match(saved.title, /saved locally/i);
  assert.match(saved.title, /Ctrl\/⌘\+S/);
  assert.match(saved.ariaLabel, /saved/i);

  const never = indicator({ lastSavedAt: null });
  assert.equal(never.label, "Saved");
  assert.match(never.ariaLabel, /Workspace saved to the local store/);
});

test("resolveSaveIndicator distinguishes autosave-on from autosave-off", () => {
  const on = indicator({ state: "unsaved" });
  assert.equal(on.label, "Unsaved");
  assert.equal(on.tone, "warning");
  assert.match(on.title, /autosaving shortly/i);
  assert.match(on.title, /Ctrl\/⌘\+S/);

  const off = indicator({ state: "unsaved", autoSaveEnabled: false });
  assert.equal(off.label, "Unsaved");
  // With autosave off nothing will ever be written on its own, and the copy has
  // to stop implying that it will.
  assert.match(off.title, /autosave is off/i);
  assert.match(off.title, /Ctrl\/⌘\+S/);
  assert.doesNotMatch(off.title, /autosaving shortly/i);
});

test("resolveSaveIndicator counts the retry down instead of hiding it", () => {
  const retrying = indicator({
    state: "retrying",
    consecutiveFailures: 1,
    retryInMs: 1_500,
  });
  assert.equal(retrying.label, "Autosave failed");
  assert.equal(retrying.tone, "warning");
  assert.equal(retrying.interactive, true);
  assert.match(retrying.title, /retrying in 2s/i);
  assert.match(retrying.title, /edits are still here/i);
  assert.match(retrying.ariaLabel, /retrying in 2s/i);

  const gaveUp = indicator({
    state: "failed",
    consecutiveFailures: AUTOSAVE_RETRY_DELAYS_MS.length + 1,
    retryInMs: null,
  });
  assert.equal(gaveUp.tone, "danger");
  assert.equal(gaveUp.label, "Autosave stopped");
  // Once the ladder is exhausted the user owns the save, so the copy says what
  // is at stake and how to force it.
  assert.match(gaveUp.title, /nothing is being written/i);
  assert.match(gaveUp.title, /Ctrl\/⌘\+S/);
});

test("resolveSaveIndicator never claims a save in a storeless build", () => {
  for (const state of ["saved", "unsaved", "saving", "retrying", "failed"] as const) {
    const demo = indicator({ state, desktop: false, lastSavedAt: NOW });
    assert.equal(demo.tone, "muted", `${state} must not look saved`);
    assert.equal(demo.interactive, false, `${state} must offer nothing to click`);
    assert.match(demo.label, /not saved/i);
    assert.doesNotMatch(demo.title, /saved locally/i);
  }
});

test("resolveSaveIndicator shows progress while a write is in flight", () => {
  const saving = indicator({ state: "saving" });
  assert.equal(saving.label, "Saving…");
  // Clicking twice must not start a second write over the first.
  assert.equal(saving.interactive, false);
});

test("resolveSaveIndicator quotes the store's reason instead of guessing", () => {
  // Once the ladder is spent only the user can recover, so the reason is the
  // difference between "try free space" and knowing the volume is read-only.
  const gaveUp = indicator({
    state: "failed",
    consecutiveFailures: AUTOSAVE_RETRY_DELAYS_MS.length + 1,
    retryInMs: null,
    lastError: "Error: read-only file system",
  });
  assert.equal(gaveUp.tone, "danger");
  assert.match(gaveUp.title, /read-only file system/);
  // The guess is replaced, not appended to, so the copy stays short.
  assert.doesNotMatch(gaveUp.title, /free disk space/);

  // A retrying save keeps its countdown *and* gains the reason.
  const retrying = indicator({
    state: "retrying",
    consecutiveFailures: 1,
    retryInMs: 1_500,
    lastError: "database is locked",
  });
  assert.match(retrying.title, /retrying in 2s/i);
  assert.match(retrying.title, /database is locked/);

  // With no reason recorded the generic advice must survive.
  const blind = indicator({
    state: "failed",
    consecutiveFailures: 4,
    retryInMs: null,
    lastError: null,
  });
  assert.match(blind.title, /free disk space/);
  assert.doesNotMatch(blind.title, /Reason:/);

  // A healthy save never leaks a stale failure reason into its tooltip.
  const saved = indicator({ state: "saved", lastError: "disk full" });
  assert.doesNotMatch(saved.title, /disk full/);
  assert.equal(saved.tone, "success");
});

// ---------------------------------------------------------------------------
// Failure reasons
// ---------------------------------------------------------------------------

test("formatSaveErrorReason keeps the part a user can act on", () => {
  // The bridge stringifies Errors as "Error: <message>"; the prefix is noise.
  assert.equal(
    formatSaveErrorReason("Error: disk full while writing workspace"),
    "disk full while writing workspace"
  );
  assert.equal(formatSaveErrorReason("panic: database is locked"), "database is locked");
  // A multi-line SQLite trace must not blow the tooltip open.
  assert.equal(
    formatSaveErrorReason("  write failed\n  at step 2\n"),
    "write failed at step 2"
  );
  // Nothing worth saying stays nothing, so callers keep their generic copy
  // instead of printing "null".
  assert.equal(formatSaveErrorReason(null), null);
  assert.equal(formatSaveErrorReason(undefined), null);
  assert.equal(formatSaveErrorReason(""), null);
  assert.equal(formatSaveErrorReason("   \n\t "), null);
  assert.equal(formatSaveErrorReason("Error:"), null);
});

test("formatSaveErrorReason clips on a word boundary, not mid-word", () => {
  const long = formatSaveErrorReason(
    `failed to persist workspace to ${"a".repeat(60)} because the volume is read-only`
  );
  assert.ok(long);
  assert.ok(long.endsWith("…"), "a clipped reason must say it was clipped");
  // The ellipsis plus the kept text stays within the cap.
  assert.ok(long.length <= 121, `clipped reason too long: ${long.length}`);
  // A single unsplittable blob still gets clipped rather than escaping whole.
  const blob = formatSaveErrorReason("x".repeat(400));
  assert.ok(blob);
  assert.ok(blob.length <= 121);
  assert.ok(blob.endsWith("…"));
  // A short-enough reason is returned untouched.
  assert.equal(formatSaveErrorReason("database is locked"), "database is locked");
});

// ---------------------------------------------------------------------------
// Autosave health notices
// ---------------------------------------------------------------------------

test("resolveAutosaveNotice speaks twice, not every retry", () => {
  const first = resolveAutosaveNotice({
    failures: 1,
    retryInMs: resolveAutosaveRetry(1),
    recovered: false,
  });
  assert.ok(first);
  assert.equal(first.tone, "warning");
  assert.match(first.message, /Autosave failed/i);
  assert.match(first.message, /Ctrl\/⌘\+S/);

  // Silent retries: a toast every 1.5s is worse than no feedback at all.
  assert.equal(
    resolveAutosaveNotice({ failures: 2, retryInMs: 4_000, recovered: false }),
    null
  );
  assert.equal(
    resolveAutosaveNotice({
      failures: AUTOSAVE_RETRY_DELAYS_MS.length,
      retryInMs: AUTOSAVE_RETRY_DELAYS_MS.at(-1) ?? null,
      recovered: false,
    }),
    null
  );

  const gaveUp = resolveAutosaveNotice({
    failures: AUTOSAVE_RETRY_DELAYS_MS.length + 1,
    retryInMs: null,
    recovered: false,
  });
  assert.ok(gaveUp);
  assert.match(gaveUp.message, /Autosave stopped/i);
  assert.match(gaveUp.message, /Save now/i);

  const recovered = resolveAutosaveNotice({
    failures: 0,
    retryInMs: null,
    recovered: true,
  });
  assert.ok(recovered);
  assert.equal(recovered.tone, "success");
  assert.match(recovered.message, /Autosave recovered/i);
});

test("resolveAutosaveNotice names the cause when it gives up", () => {
  // The give-up toast is the last thing most users see, so it carries the reason
  // rather than only the fact that autosave quit.
  const gaveUp = resolveAutosaveNotice({
    failures: AUTOSAVE_RETRY_DELAYS_MS.length + 1,
    retryInMs: null,
    recovered: false,
    lastError: "Error: no space left on device",
  });
  assert.ok(gaveUp);
  assert.equal(gaveUp.tone, "warning");
  assert.match(gaveUp.message, /Autosave stopped/i);
  assert.match(gaveUp.message, /no space left on device/);
  assert.match(gaveUp.message, /Save now/);
  // The prefix is stripped so the sentence does not read "Error: Error: …".
  assert.doesNotMatch(gaveUp.message, /Error:/);

  // Quiet retries still say nothing, reason or not.
  assert.equal(
    resolveAutosaveNotice({
      failures: 2,
      retryInMs: 4_000,
      recovered: false,
      lastError: "database is locked",
    }),
    null
  );
});

test("resolveAutosaveNotice stays quiet for a first-attempt success", () => {
  assert.equal(
    resolveAutosaveNotice({ failures: 0, retryInMs: null, recovered: false }),
    null
  );
});

// ---------------------------------------------------------------------------
// Wiring guards — the resolvers are only useful if the store and the UI call them
// ---------------------------------------------------------------------------

function srcFiles(root: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(root)) {
    const file = `${root}/${entry}`;
    if (statSync(file).isDirectory()) out.push(...srcFiles(file));
    else if (/\.(ts|tsx)$/.test(entry)) out.push(file);
  }
  return out;
}

test("the store snapshots the save generation before awaiting the write", () => {
  // `resolveSaveSettle` can only tell a mid-write edit from a clean save if the
  // generation is captured *before* the await, so this order is the whole fix.
  const capture = stateSrc.indexOf("const startedAtGeneration = saveGeneration();");
  const settle = stateSrc.indexOf("resolveSaveSettle({");
  const write = stateSrc.indexOf("await commands.saveWorkspaceState(workspace);");
  assert.ok(capture >= 0, "persistWorkspaceNow must capture the generation");
  assert.ok(write > capture, "the generation must be captured before the write");
  assert.ok(settle > write, "the outcome must be settled after the write");
  // The unsaved flag may only be cleared through the settle decision.
  assert.match(stateSrc, /if \(settle\.clearDirty\) \{\s*setDirtyRaw\(false\);/);
});

test("autosave is no longer scheduled from an effect keyed on the dirty flag", () => {
  // The original bug: `dirty` stays true across a failed write, so an effect
  // tracking it never re-ran and autosave stayed dead for the whole session.
  assert.doesNotMatch(
    appSrc,
    /createEffect\(\(\) => \{[\s\S]*?state\.dirty\(\)[\s\S]*?persistWorkspaceNow/,
    "App.tsx must not debounce autosave off state.dirty()"
  );
  // …and the store owns the debounce, latched per burst.
  assert.match(stateSrc, /function scheduleAutosave\(\): void/);
  assert.match(stateSrc, /if \(autosaveTimer !== null\) return;/);
  assert.match(stateSrc, /scheduleAutosave\(\);\s*\n?\s*\}/);
});

test("every edit reaches the store through the generation-bumping setter", () => {
  // `setDirtyRaw` is the bare signal setter. Touching it anywhere other than the
  // three sanctioned places would let an edit (or a stale save) move the dirty
  // flag without the generation accounting, which is exactly how an unsaved edit
  // gets reported as saved.
  const lines = stateSrc.split("\n");
  const setTrue = lines
    .map((line, i) => ({ line, n: i + 1 }))
    .filter((e) => /setDirtyRaw\(true\)/.test(e.line));
  const setFalse = lines
    .map((line, i) => ({ line, n: i + 1 }))
    .filter((e) => /setDirtyRaw\(false\)/.test(e.line));

  // Exactly one setter marks work dirty, and it is the generation bump.
  assert.equal(setTrue.length, 1, "only markDirty() may set dirty");
  assert.match(
    stateSrc,
    /function markDirty\(\): void \{[\s\S]*?setSaveGeneration\(\(g\) => g \+ 1\);[\s\S]*?setDirtyRaw\(true\);/
  );

  // Clearing it belongs to a settled save or a reset — never to an edit path.
  assert.equal(setFalse.length, 2, "dirty is cleared only by a save or a reset");
  assert.match(stateSrc, /function resetSaveState\(\): void \{[\s\S]*?setDirtyRaw\(false\);/);
  assert.match(
    stateSrc,
    /if \(settle\.clearDirty\) \{\s*setDirtyRaw\(false\);[\s\S]*?setSaveState\("saved"\);/
  );

  // And the public setter that components call must route through markDirty.
  assert.match(stateSrc, /function setDirty\(next: boolean\): void \{\s*if \(next\) markDirty\(\);/);
});

test("the store keeps the failure reason for the indicator to quote", () => {
  // A reason that is recorded but never passed on is dead data: the pill would
  // keep falling back to generic copy.
  assert.match(stateSrc, /setSaveError\(failureText\);/);
  // The reason has to reach the *failure* notice call, not just sit in state.
  const noticeCall = stateSrc.indexOf("lastError: failureText,");
  const noticeArg = stateSrc.lastIndexOf("resolveAutosaveNotice({", noticeCall);
  assert.ok(noticeCall >= 0, "the notice must be handed the reason");
  assert.ok(
    noticeArg >= 0 && noticeArg < noticeCall,
    "lastError must be an argument of a resolveAutosaveNotice call"
  );
  assert.match(
    stateSrc.slice(noticeArg, noticeCall + "lastError: failureText,".length),
    /resolveAutosaveNotice\(\{/,
    "the reason belongs to the autosave notice resolver"
  );
  // And a successful write clears it, so the next failure is not blamed on a
  // reason that has already recovered.
  assert.match(stateSrc, /setSaveFailures\(0\);\s*\n\s*setSaveError\(null\);/);
  assert.match(stateSrc, /function resetSaveState\(\): void \{[\s\S]*?setSaveError\(null\);/);
});

test("the toolbar renders the save indicator instead of a bare dot", () => {
  assert.match(studioBarSrc, /resolveSaveIndicator\(\{/);
  assert.match(studioBarSrc, /tc-save-pill--\$\{saveIndicator\(\)\.tone\}/);
  assert.match(
    studioBarSrc,
    /lastError: state\.saveError\(\),/,
    "the pill must be handed the store's failure reason"
  );
  // The pill is the manual escape hatch when autosave gives up.
  assert.match(studioBarSrc, /state\.persistWorkspaceNow\(false\)/);
  assert.doesNotMatch(studioBarSrc, /tc-saved-dot/);
  assert.doesNotMatch(studioCss, /\.tc-saved-dot/);
  for (const tone of ["success", "warning", "danger", "muted"]) {
    assert.ok(
      studioCss.includes(`.tc-save-pill--${tone}`),
      `missing .tc-save-pill--${tone}`
    );
  }
});