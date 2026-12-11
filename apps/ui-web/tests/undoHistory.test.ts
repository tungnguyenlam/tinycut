import assert from "node:assert/strict";
import { readFileSync, readdirSync, statSync } from "node:fs";
import test from "node:test";
import { createRoot } from "solid-js";
import {
  UNDO_LABEL_FALLBACK,
  UNDO_LABEL_MAX_CHARS,
  formatHistoryToast,
  normalizeUndoLabel,
  resolveHistoryAffordance,
} from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const studioBarSrc = readFileSync(
  new URL("../src/components/StudioBar.tsx", import.meta.url),
  "utf8",
);
const paletteSrc = readFileSync(
  new URL("../src/components/CommandPalette.tsx", import.meta.url),
  "utf8",
);

// ---------------------------------------------------------------------------
// Label normalisation
// ---------------------------------------------------------------------------

test("normalizeUndoLabel collapses whitespace onto one line", () => {
  // A label that leaked a line break would wrap the toolbar tooltip mid-word.
  assert.equal(
    normalizeUndoLabel("  Split   subtitle\n\tat the playhead "),
    "Split subtitle at the playhead",
  );
});

test("normalizeUndoLabel maps missing and blank names to an empty string", () => {
  // Empty means "unnamed step"; callers decide how to phrase that.
  assert.equal(normalizeUndoLabel(undefined), "");
  assert.equal(normalizeUndoLabel(null), "");
  assert.equal(normalizeUndoLabel(""), "");
  assert.equal(normalizeUndoLabel("   \n\t "), "");
});

test("normalizeUndoLabel ellipsises a name too long for a tooltip", () => {
  const long = "x".repeat(UNDO_LABEL_MAX_CHARS + 40);
  const out = normalizeUndoLabel(long);
  assert.ok(out.length <= UNDO_LABEL_MAX_CHARS, `got ${out.length} chars`);
  assert.ok(out.endsWith("…"));
  assert.ok(long.startsWith(out.slice(0, -1)));
});

test("normalizeUndoLabel keeps a name at the limit intact", () => {
  const exact = "y".repeat(UNDO_LABEL_MAX_CHARS);
  assert.equal(normalizeUndoLabel(exact), exact);
});

// ---------------------------------------------------------------------------
// Toast copy
// ---------------------------------------------------------------------------

test("formatHistoryToast names the action it just reverted", () => {
  // "Undid last edit" after ten unrelated edits says nothing about what came
  // back; the name is the whole point.
  assert.equal(
    formatHistoryToast("undo", "Blur every privacy track"),
    "Undid “Blur every privacy track” — Ctrl/⌘+Shift+Z to redo",
  );
  assert.equal(
    formatHistoryToast("redo", "Blur every privacy track"),
    "Redid “Blur every privacy track” — Ctrl/⌘+Z to undo",
  );
});

test("formatHistoryToast still quotes the reversal shortcut for an unnamed step", () => {
  assert.equal(
    formatHistoryToast("undo", null),
    `Undid ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Shift+Z to redo`,
  );
  assert.equal(
    formatHistoryToast("redo", "   "),
    `Redid ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Z to undo`,
  );
});

test("formatHistoryToast never leaks a raw label into two lines", () => {
  const msg = formatHistoryToast("undo", "Move\n  redaction   box");
  assert.equal(msg.includes("\n"), false);
  assert.match(msg, /Undid “Move redaction box”/);
});

// ---------------------------------------------------------------------------
// Toolbar / palette affordance
// ---------------------------------------------------------------------------

test("resolveHistoryAffordance names the step and the shortcut", () => {
  const undo = resolveHistoryAffordance({
    direction: "undo",
    label: "Delete subtitle line",
    depth: 4,
  });
  assert.equal(undo.name, "Undo “Delete subtitle line”");
  assert.equal(undo.ariaLabel, "Undo “Delete subtitle line” (Ctrl/⌘+Z)");
  assert.equal(undo.title, "Undo “Delete subtitle line” (Ctrl/⌘+Z) — 4 more steps back");

  const redo = resolveHistoryAffordance({
    direction: "redo",
    label: "Delete subtitle line",
    depth: 1,
  });
  assert.equal(redo.name, "Redo “Delete subtitle line”");
  assert.equal(redo.ariaLabel, "Redo “Delete subtitle line” (Ctrl/⌘+Shift+Z)");
  assert.equal(redo.title, "Redo “Delete subtitle line” (Ctrl/⌘+Shift+Z) — 1 more step forward");
});

test("resolveHistoryAffordance falls back to a named-less phrasing", () => {
  const affordance = resolveHistoryAffordance({ direction: "undo", depth: 0 });
  assert.equal(affordance.name, `Undo ${UNDO_LABEL_FALLBACK}`);
  assert.equal(affordance.ariaLabel, `Undo ${UNDO_LABEL_FALLBACK} (Ctrl/⌘+Z)`);
  // Nothing left to step through, so the tooltip stops short of a count.
  assert.equal(affordance.title, affordance.ariaLabel);
});

test("resolveHistoryAffordance clamps a nonsensical depth instead of lying", () => {
  for (const depth of [-3, Number.NaN, undefined]) {
    const affordance = resolveHistoryAffordance({
      direction: "undo",
      label: "Add cut span",
      depth,
    });
    assert.equal(affordance.title, affordance.ariaLabel);
  }
  // A fractional depth is a step count, not a duration.
  assert.match(
    resolveHistoryAffordance({ direction: "undo", depth: 2.9 }).title,
    /2 more steps back$/,
  );
});

test("resolveHistoryAffordance keeps the accessible name and title in sync", () => {
  // The icon-only button's accessible name and its tooltip must describe the
  // same action, or a screen reader announces something the sighted user cannot
  // see and cannot verify.
  for (const direction of ["undo", "redo"] as const) {
    for (const label of ["Retime cut span", "", null]) {
      const affordance = resolveHistoryAffordance({ direction, label, depth: 7 });
      assert.ok(affordance.title.startsWith(affordance.ariaLabel));
      assert.ok(affordance.ariaLabel.startsWith(affordance.name));
    }
  }
});

// ---------------------------------------------------------------------------
// Behaviour: the store itself carries the name through undo and redo
// ---------------------------------------------------------------------------

// `src/state.ts` imports its siblings extensionlessly (Vite resolves them, plain
// Node does not), so the store is loaded behind a resolve hook that appends
// `.ts`. Runtimes old enough to lack `module.registerHooks` skip these checks
// rather than fail the suite for an unrelated reason.
const nodeModule = await import("node:module");
const HOOKS_AVAILABLE = typeof nodeModule.registerHooks === "function";

let studioModule: {
  createStudioState: () => StudioStoreLike;
} | null = null;

if (HOOKS_AVAILABLE) {
  nodeModule.registerHooks({
    resolve(specifier, context, nextResolve) {
      try {
        return nextResolve(specifier, context);
      } catch (err) {
        if (specifier.startsWith(".") && !/\.[a-z]+$/i.test(specifier)) {
          return nextResolve(`${specifier}.ts`, context);
        }
        throw err;
      }
    },
  });
  // Headless shim for the handful of browser APIs the store touches while it
  // builds: the theme is written to the document, settings live in localStorage,
  // and toasts auto-dismiss on a timer. The no-op timer keeps these assertions
  // free of wall-clock waits.
  const globals = globalThis as Record<string, unknown>;
  if (!globals.window) {
    const memory = new Map<string, string>();
    globals.window = {
      setTimeout: () => 0,
      clearTimeout: () => {},
      // Toast auto-dismiss is driven by a single interval ticker; a no-op keeps
      // these history assertions free of wall-clock waits and stray timers.
      setInterval: () => 0,
      clearInterval: () => {},
      localStorage: {
        getItem: (key: string) => memory.get(key) ?? null,
        setItem: (key: string, value: string) => {
          memory.set(key, value);
        },
        removeItem: (key: string) => {
          memory.delete(key);
        },
      },
      matchMedia: () => ({ matches: false }),
    };
  }
  if (!globals.document) {
    globals.document = {
      documentElement: { setAttribute: () => {}, style: { setProperty: () => {} } },
    };
  }
  studioModule = (await import("../src/state.ts")) as unknown as typeof studioModule;
}

interface StudioStoreLike {
  pushUndo: (label?: string) => void;
  undo: () => void;
  redo: () => void;
  jumpHistory: (target: number) => boolean;
  undoStack: () => { label: string }[];
  redoStack: () => { label: string }[];
  /** Observable stand-in for "which workspace is live": a set per recorded step. */
  beepedSegments: () => Set<string>;
  setBeepedSegments: (next: Set<string>) => void;
  statusMsg: () => [string, string];
  toasts: () => { message: string }[];
}

function freshStore(): StudioStoreLike {
  assert.ok(studioModule, "state.ts could not be imported");
  const mod = studioModule;
  return createRoot(() => mod.createStudioState());
}

const storeSkip = HOOKS_AVAILABLE ? false : "needs module.registerHooks (Node >= 22.15)";

test("undo names the edit it reverts and redo re-announces the same name", { skip: storeSkip }, () => {
  const s = freshStore();
  s.pushUndo("Blur every privacy track");
  assert.equal(s.undoStack().at(-1)?.label, "Blur every privacy track");

  s.undo();
  const undoMsg = "Undid “Blur every privacy track” — Ctrl/⌘+Shift+Z to redo";
  assert.equal(s.statusMsg()[1], undoMsg);
  assert.equal(s.toasts().at(-1)?.message, undoMsg);

  // Redoing re-applies that very action, so both directions say the same thing.
  assert.equal(s.redoStack().at(-1)?.label, "Blur every privacy track");
  s.redo();
  const redoMsg = "Redid “Blur every privacy track” — Ctrl/⌘+Z to undo";
  assert.equal(s.statusMsg()[1], redoMsg);
  assert.equal(s.undoStack().at(-1)?.label, "Blur every privacy track");
});

test("an unnamed step still produces copy that names the reversal", { skip: storeSkip }, () => {
  const s = freshStore();
  // The label argument is optional on purpose: a step with nothing to name must
  // not crash the store, and its toast must still say how to get back.
  s.pushUndo();
  s.undo();
  assert.equal(
    s.statusMsg()[1],
    `Undid ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Shift+Z to redo`
  );
  s.redo();
  assert.equal(
    s.statusMsg()[1],
    `Redid ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Z to undo`
  );
});

test("a two-step history keeps each step's own name", { skip: storeSkip }, () => {
  const s = freshStore();
  s.pushUndo("Add subtitle line");
  s.pushUndo("Retime subtitle cue");
  s.undo();
  assert.match(s.statusMsg()[1], /Undid “Retime subtitle cue”/);
  s.undo();
  assert.match(s.statusMsg()[1], /Undid “Add subtitle line”/);
  // Walking forward again unwinds the names in the other order.
  s.redo();
  assert.match(s.statusMsg()[1], /Redid “Add subtitle line”/);
  s.redo();
  assert.match(s.statusMsg()[1], /Redid “Retime subtitle cue”/);
  assert.equal(s.redoStack().length, 0);
});

// ---------------------------------------------------------------------------
// Behaviour: a panel click moves the workspace to a recorded step
// ---------------------------------------------------------------------------

/** Marks the current workspace so a restored step is visible from outside. */
function mark(s: StudioStoreLike, count: number): void {
  s.setBeepedSegments(new Set(Array.from({ length: count }, (_, i) => `seg${i}`)));
}

const markedCount = (s: StudioStoreLike): number => s.beepedSegments().size;

test("a jump restores the workspace the clicked step stood in front of", { skip: storeSkip }, () => {
  const s = freshStore();
  mark(s, 0);
  s.pushUndo("Cut");
  mark(s, 1);
  s.pushUndo("Retime");
  mark(s, 2);
  s.pushUndo("Blur faces");
  mark(s, 3);
  assert.equal(markedCount(s), 3);

  // One step back is the workspace "Blur faces" was recorded against.
  assert.equal(s.jumpHistory(1), true);
  assert.equal(markedCount(s), 2);
  assert.equal(s.undoStack().length, 2);
  assert.equal(s.redoStack().length, 1);
  assert.equal(
    s.statusMsg()[1],
    "Undid “Blur faces” — Ctrl/⌘+Shift+Z to redo"
  );
});

test("a multi-step jump keeps every step it walked over", { skip: storeSkip }, () => {
  const s = freshStore();
  for (const [i, name] of ["Cut", "Retime", "Blur faces"].entries()) {
    s.pushUndo(name);
    mark(s, i + 1);
  }

  assert.equal(s.jumpHistory(3), true);
  assert.equal(markedCount(s), 0);
  assert.equal(s.undoStack().length, 0);
  // Nothing was discarded: all three edits are still recoverable forward, with
  // the step closest to here on top.
  assert.equal(s.redoStack().length, 3);
  assert.deepEqual(
    s.redoStack().map((rec) => rec.label),
    ["Blur faces", "Retime", "Cut"]
  );
  assert.equal(
    s.statusMsg()[1],
    "Stepped back 3 steps — now before “Cut” — Ctrl/⌘+Shift+Z to redo"
  );

  // Back to the newest workspace: the undo stack is whole again, in order.
  assert.equal(s.jumpHistory(0), true);
  assert.equal(markedCount(s), 3);
  assert.equal(s.redoStack().length, 0);
  assert.deepEqual(
    s.undoStack().map((rec) => rec.label),
    ["Cut", "Retime", "Blur faces"]
  );
  assert.equal(
    s.statusMsg()[1],
    "Stepped forward 3 steps — now after “Blur faces” — Ctrl/⌘+Z to undo"
  );
});

test("a jump that goes nowhere reports nothing and changes nothing", { skip: storeSkip }, () => {
  const s = freshStore();
  s.pushUndo("Cut");
  mark(s, 1);
  const before = s.toasts().length;

  // The pointer the workspace already sits on.
  assert.equal(s.jumpHistory(0), false);
  // An empty history has no steps at all.
  const empty = freshStore();
  assert.equal(empty.jumpHistory(4), false);
  assert.equal(empty.toasts().length, before);
  assert.equal(markedCount(s), 1);
});

// ---------------------------------------------------------------------------
// Wiring guards: a new undoable edit must name itself
// ---------------------------------------------------------------------------

function srcFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = `${dir}/${entry}`;
    if (statSync(full).isDirectory()) {
      out.push(...srcFiles(full));
    } else if (entry.endsWith(".ts") || entry.endsWith(".tsx")) {
      out.push(full);
    }
  }
  return out;
}

test("every pushUndo call site names the edit it snapshots", () => {
  // An unlabelled snapshot degrades the toast and the toolbar back to "last
  // edit", so a new call site that forgets its label is a regression, not a
  // detail. The signature keeps the argument optional so a genuinely
  // unnameable step still compiles — this guard is what stops it spreading.
  const offenders: string[] = [];
  const root = new URL("../src", import.meta.url).pathname;
  for (const file of srcFiles(root)) {
    const source = readFileSync(file, "utf8");
    const lines = source.split("\n");
    lines.forEach((line, i) => {
      if (/pushUndo\(\s*\)/.test(line)) {
        offenders.push(`${file.slice(root.length + 1)}:${i + 1}`);
      }
    });
  }
  assert.deepEqual(offenders, [], `unlabelled pushUndo() at ${offenders.join(", ")}`);
});

test("the store quotes the action name back on undo and redo", () => {
  assert.match(stateSrc, /function pushUndo\(label = ""\): void/);
  assert.match(stateSrc, /label: normalizeUndoLabel\(label\)/);
  assert.match(stateSrc, /setRedoStack\(\(r\) => \[\.\.\.r, snapshot\(prev\.label\)\]\)/);
  assert.match(stateSrc, /setUndoStack\(\(u\) => \[\.\.\.u, snapshot\(next\.label\)\]\)/);
  assert.match(stateSrc, /notify\("info", formatHistoryToast\("undo", prev\.label\)\)/);
  assert.match(stateSrc, /notify\("info", formatHistoryToast\("redo", next\.label\)\)/);
  // The old anonymous copy must be gone, not left beside the new one.
  assert.equal(stateSrc.includes('"Undid last edit"'), false);
  assert.equal(stateSrc.includes('"Redid edit"'), false);
});

test("a panel jump loads the workspace the same way undo does", () => {
  // One loader for all three moves: a jump that restored the transcript but
  // forgot the shield tracks (or the other way round) would be worse than no
  // panel at all.
  assert.match(stateSrc, /function applySnapshot\(snap: UndoSnapshot\): void/);
  assert.equal(
    (stateSrc.match(/applySnapshot\((prev|next|plan\.restore)\)/g) ?? []).length,
    3,
    "undo, redo and the panel jump must all route through applySnapshot"
  );
  // The plan re-labels the snapshots it moves, or the toolbar would keep
  // quoting the name the snapshot was recorded under.
  assert.match(
    stateSrc,
    /setUndoStack\(plan\.undoStack\.map\(\(rec\) => \(\{ \.\.\.rec\.state, label: rec\.label \}\)\)\)/
  );
  assert.match(
    stateSrc,
    /setRedoStack\(plan\.redoStack\.map\(\(rec\) => \(\{ \.\.\.rec\.state, label: rec\.label \}\)\)\)/
  );
  // …and the jump announces itself with the same single-step wording.
  assert.match(
    stateSrc,
    /notify\("info", formatHistoryJumpToast\(plan\.stepsMoved, plan\.landedLabel\)\)/
  );
});

test("the toolbar Undo / Redo buttons resolve their names from the stack", () => {
  // Hardcoded labels are what made the button claim "Undo" whatever the top of
  // the stack actually was.
  assert.equal(studioBarSrc.includes('aria-label="Undo (Ctrl/⌘+Z)"'), false);
  assert.equal(studioBarSrc.includes('title="Redo (Ctrl/⌘+Shift+Z)"'), false);
  assert.match(studioBarSrc, /aria-label=\{undoAffordance\(\)\.ariaLabel\}/);
  assert.match(studioBarSrc, /title=\{undoAffordance\(\)\.title\}/);
  assert.match(studioBarSrc, /aria-label=\{redoAffordance\(\)\.ariaLabel\}/);
  assert.match(studioBarSrc, /title=\{redoAffordance\(\)\.title\}/);
  // Depth comes from the same stack that enables the button.
  assert.match(studioBarSrc, /depth: state\.undoStack\(\)\.length/);
  assert.match(studioBarSrc, /depth: state\.redoStack\(\)\.length/);
});

test("the command palette titles Undo / Redo from the same resolver", () => {
  assert.equal(paletteSrc.includes('"Undo last edit"'), false);
  assert.equal(paletteSrc.includes('"Redo last edit"'), false);
  assert.match(paletteSrc, /title: undoStep\(\)/);
  assert.match(paletteSrc, /title: redoStep\(\)/);
  assert.match(paletteSrc, /resolveHistoryAffordance\(\{[\s\S]{0,120}direction: "undo"/);
  assert.match(paletteSrc, /resolveHistoryAffordance\(\{[\s\S]{0,120}direction: "redo"/);
});