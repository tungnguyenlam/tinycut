/**
 * Edit-history panel: jumping to a recorded step.
 *
 * `Ctrl/⌘+Z` already walks the undo stack one row at a time, and that is the
 * wrong gesture after a long stretch — ten edits back is ten presses and ten
 * toasts. The panel lists every recorded step and moves the workspace to a
 * clicked row in one action.
 *
 * The risky part is that a jump moves two stacks at once, so the tests here
 * compare the planner against a literal "press undo k times" reference and
 * assert the two agree state for state. Nothing may be dropped: a jump is a
 * different route to the same place, never a discard.
 */
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  buildHistoryRows,
  formatHistoryJumpToast,
  formatHistoryToast,
  HISTORY_PANEL_SHORTCUT,
  planHistoryJump,
  UNDO_LABEL_FALLBACK,
  type HistoryStepRecord,
} from "../src/domainExt.ts";

const srcDir = fileURLToPath(new URL("../src/", import.meta.url));
const readSrc = (f: string): string => readFileSync(srcDir + f, "utf8");
const readStyles = (): string =>
  readFileSync(new URL("../src/styles/studio.css", import.meta.url), "utf8");

/**
 * A session, spelled the way the store spells it: `actions` in order, `states`
 * `s0…sN` as the workspace after each of them, and `undos` saying how far back
 * the live workspace sits. `s0` is the oldest recorded workspace and `sN` the
 * newest, so a state's "pointer" is `N − index`.
 */
function session(actions: string[], undos = 0) {
  const states = Array.from({ length: actions.length + 1 }, (_, i) => `s${i}`);
  const undoStack: HistoryStepRecord<string>[] = [];
  const redoStack: HistoryStepRecord<string>[] = [];
  for (let i = 0; i < actions.length - undos; i++) {
    undoStack.push({ label: actions[i], state: states[i] });
  }
  for (let i = 0; i < undos; i++) {
    redoStack.push({
      label: actions[actions.length - 1 - i],
      state: states[actions.length - i],
    });
  }
  return {
    undoStack,
    redoStack,
    // The live workspace is the state itself, not a record around it.
    currentState: states[actions.length - undos],
  };
}

/** Plans a jump the way the panel does: one request object, target inside. */
function jump(target: number, req = session([])) {
  return planHistoryJump<string>({ ...req, target });
}

/** Reference: what `k` presses of Ctrl/⌘+Z leave behind, one press at a time. */
function pressUndo(req: ReturnType<typeof session>, count: number) {
  const undo = req.undoStack.map((rec) => ({ ...rec }));
  // Both stacks already hold whatever earlier presses left behind; a press only
  // moves the top entry across.
  const redo = req.redoStack.map((rec) => ({ ...rec }));
  let live = req.currentState;
  for (let i = 0; i < count; i++) {
    const prev = undo.pop();
    if (!prev) break;
    // Undo parks the workspace it is leaving behind, under the action's name.
    redo.push({ label: prev.label, state: live });
    live = prev.state;
  }
  return { undo, redo, live };
}

/** Reference: what `k` presses of Ctrl/⌘+Shift+Z leave behind. */
function pressRedo(req: ReturnType<typeof session>, count: number) {
  const redo = req.redoStack.map((rec) => ({ ...rec }));
  const undo = req.undoStack.map((rec) => ({ ...rec }));
  let live = req.currentState;
  for (let i = 0; i < count; i++) {
    const next = redo.pop();
    if (!next) break;
    undo.push({ label: next.label, state: live });
    live = next.state;
  }
  return { undo, redo, live };
}

test("a one-step jump leaves exactly what one undo press would", () => {
  const req = session(["Cut", "Retime"]);
  const plan = jump(1, req);
  const ref = pressUndo(req, 1);
  assert.ok(plan);
  assert.equal(plan.restore, ref.live);
  assert.deepEqual(plan.undoStack, ref.undo);
  assert.deepEqual(plan.redoStack, ref.redo);
  assert.equal(plan.stepsMoved, 1);
  // The name quoted is the edit taken back, exactly like the Undo toast.
  assert.equal(plan.landedLabel, "Retime");
});

test("a multi-step jump matches k undo presses state for state", () => {
  const actions = ["Cut", "Retime", "Blur faces", "Trim intro", "Auto-Beep"];
  const req = session(actions);
  const ref = pressUndo(req, 4);
  const plan = jump(4, req);
  assert.ok(plan);
  assert.equal(plan.restore, ref.live);
  assert.deepEqual(plan.undoStack, ref.undo);
  assert.deepEqual(plan.redoStack, ref.redo);
  // The skipped edits are parked on the redo stack, nearest step on top, each
  // under the name of the edit that will re-apply it.
  assert.deepEqual(
    plan.redoStack.map((r) => [r.state, r.label]),
    [
      ["s5", "Auto-Beep"],
      ["s4", "Trim intro"],
      ["s3", "Blur faces"],
      ["s2", "Retime"],
    ]
  );
});

test("every depth agrees with pressing undo that many times", () => {
  const actions = ["Cut", "Retime", "Blur faces", "Trim intro"];
  for (let undos = 0; undos <= actions.length; undos++) {
    for (let target = 0; target <= actions.length; target++) {
      const req = session(actions, undos);
      const plan = jump(target, req);
      if (target === undos) {
        assert.equal(plan, null, `target ${target} is where the session is`);
        continue;
      }
      assert.ok(plan, `target ${target} must resolve`);
      // Walking the stacks one press at a time reaches the same workspace.
      const steps = target - undos;
      const ref =
        steps > 0 ? pressUndo(req, steps) : pressRedo(req, -steps);
      assert.equal(plan.restore, ref.live, `depth ${undos} → ${target}`);
      assert.deepEqual(plan.undoStack, ref.undo);
      assert.deepEqual(plan.redoStack, ref.redo);
    }
  }
});

test("jumping to the current state is refused, not a no-op round trip", () => {
  assert.equal(jump(0, session(["Cut"])), null);
  assert.equal(jump(2, session(["Cut", "Retime"], 2)), null);
});

test("an empty history has nothing to jump to", () => {
  assert.equal(
    jump(-3, {
      undoStack: [],
      redoStack: [],
      currentState: "s0",
    }),
    null
  );
});

test("an out-of-range target clamps to the oldest step instead of throwing", () => {
  const req = session(["Cut", "Retime", "Blur faces"]);
  const plan = jump(99, req);
  assert.ok(plan);
  assert.equal(plan.restore, "s0");
  assert.equal(plan.stepsMoved, 3);
  // Everything it walked over comes back on the redo stack, nearest on top.
  assert.deepEqual(
    plan.redoStack.map((r) => r.state),
    ["s3", "s2", "s1"]
  );
  assert.deepEqual(plan.undoStack, []);
});

test("a target past the far end lands on the newest workspace", () => {
  const req = session(["Cut", "Retime", "Blur faces"], 2);
  const plan = jump(-7, req);
  assert.ok(plan);
  assert.equal(plan.restore, "s3");
  assert.equal(plan.landedLabel, "Blur faces");
  // Every edit is undoable again, oldest first, each under its own name.
  assert.deepEqual(plan.undoStack, [
    { label: "Cut", state: "s0" },
    { label: "Retime", state: "s1" },
    { label: "Blur faces", state: "s2" },
  ]);
  assert.deepEqual(plan.redoStack, []);
});

test("a jump forward re-applies the undone edits in order", () => {
  const req = session(["Cut", "Retime", "Blur faces"], 2);
  const plan = jump(1, req);
  assert.ok(plan);
  // One step forward re-applies "Retime", the edit undone last.
  assert.equal(plan.restore, "s2");
  assert.equal(plan.landedLabel, "Retime");
  assert.deepEqual(plan.undoStack, [
    { label: "Cut", state: "s0" },
    { label: "Retime", state: "s1" },
  ]);
  // "Blur faces" is still ahead of the new position, so it stays on the stack.
  assert.deepEqual(plan.redoStack, [{ label: "Blur faces", state: "s3" }]);
});

test("an unnamed step keeps its name out of the landed label", () => {
  const req = {
    undoStack: [{ label: "", state: "s0" } as HistoryStepRecord<string>],
    redoStack: [] as HistoryStepRecord<string>[],
    currentState: "s1",
  };
  assert.equal(jump(1, req)?.landedLabel, "");
});

test("rows read oldest → newest with the live workspace in the middle", () => {
  const rows = buildHistoryRows(session(["Cut", "Retime", "Blur faces"], 1));
  assert.deepEqual(
    rows.map((r) => [r.zone, r.key, r.offset]),
    [
      ["past", "past:0", 2],
      ["past", "past:1", 1],
      ["current", "current:2", 0],
      ["future", "future:3", -1],
    ]
  );
});

test("each row's target is the pointer the panel hands to the store", () => {
  const req = session(["Cut", "Retime", "Blur faces", "Trim intro"], 2);
  const rows = buildHistoryRows(req);
  assert.equal(rows.length, 5);
  for (const row of rows) {
    if (row.isCurrent) continue;
    const plan = planHistoryJump<string>({ ...req, target: row.target });
    assert.ok(plan, `target ${row.target} must resolve`);
    // The row's own state is the workspace the jump lands on.
    assert.equal(
      plan.restore,
      stateOf(req, row),
      `row ${row.key} (target ${row.target}) must land on its own state`
    );
  }
});

/** The state a row stands for, recomputed straight from the session. */
function stateOf(
  req: ReturnType<typeof session>,
  row: { key: string }
): string {
  const j = Number(row.key.split(":")[1]);
  const n = req.undoStack.length;
  const m = req.redoStack.length;
  if (j < n) return req.undoStack[j].state;
  if (j === n) return req.currentState;
  return req.redoStack[n + m - j].state;
}

test("a row names the edit the jump takes back or restores", () => {
  const rows = buildHistoryRows(session(["Cut", "Retime", "Blur faces"]));
  assert.deepEqual(
    rows.map((r) => [r.zone, r.label, r.actionLabel]),
    [
      ["past", "Cut", "Jump back 3 steps"],
      ["past", "Retime", "Jump back 2 steps"],
      ["past", "Blur faces", "Jump back 1 step"],
      ["current", "Blur faces", "You are here"],
    ]
  );
  assert.match(rows[0].detail, /Ctrl\/⌘\+Z 3×, or one click/);
  assert.match(rows[3].detail, /The workspace as it is right now/);
});

test("a step still ahead reads as a step forward, not a step back", () => {
  const rows = buildHistoryRows(session(["Cut", "Retime", "Blur faces"], 2));
  assert.deepEqual(
    rows.map((r) => [r.zone, r.label, r.actionLabel]),
    [
      ["past", "Cut", "Jump back 1 step"],
      ["current", "Cut", "You are here"],
      ["future", "Retime", "Jump ahead 1 step"],
      ["future", "Blur faces", "Jump ahead 2 steps"],
    ]
  );
  // The nearest step forward sits directly under "You are here".
  assert.equal(rows[2].offset, -1);
  assert.match(rows[2].detail, /Ctrl\/⌘\+Shift\+Z 1×, or one click/);
});

test("a step with no name never leaves a blank row", () => {
  const req = {
    undoStack: [{ label: "", state: "s0" } as HistoryStepRecord<string>],
    redoStack: [] as HistoryStepRecord<string>[],
    currentState: "s1",
  };
  const rows = buildHistoryRows(req);
  assert.equal(rows[0].label, "");
  assert.match(rows[0].detail, new RegExp(UNDO_LABEL_FALLBACK));
});

test("the jump toast quotes a single step the same way Undo does", () => {
  assert.equal(jumpToast(1, "Cut"), formatHistoryToast("undo", "Cut"));
  assert.equal(jumpToast(-1, "Cut"), formatHistoryToast("redo", "Cut"));
  assert.equal(
    jumpToast(1, ""),
    `Undid ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Shift+Z to redo`
  );
});

function jumpToast(steps: number, label: string): string {
  return formatHistoryJumpToast(steps, label);
}

test("a multi-step jump says how far it moved and how to come back", () => {
  assert.equal(
    jumpToast(4, "Cut"),
    "Stepped back 4 steps — now before “Cut” — Ctrl/⌘+Shift+Z to redo"
  );
  assert.equal(
    jumpToast(-3, "Cut"),
    "Stepped forward 3 steps — now after “Cut” — Ctrl/⌘+Z to undo"
  );
  assert.equal(
    jumpToast(7, ""),
    `Stepped back 7 steps — now before ${UNDO_LABEL_FALLBACK} — Ctrl/⌘+Shift+Z to redo`
  );
});

test("a single step never reads as a multi-step jump", () => {
  assert.equal(jumpToast(1, "Cut").includes("Stepped"), false);
  assert.equal(jumpToast(0, "Cut"), "");
});

// ---------------------------------------------------------------------------
// Wiring guards: the planner is only useful if the panel, the button and the
// shortcut all reach it.
// ---------------------------------------------------------------------------

test("the toolbar offers the history panel next to Undo / Redo", () => {
  const studioBar = readSrc("components/StudioBar.tsx");
  const app = readSrc("App.tsx");

  assert.match(studioBar, /IconHistory/);
  assert.match(studioBar, /state\.showHistorySheet/);
  // The button says which gesture opens it and how deep the history runs.
  assert.match(studioBar, /Edit history \(\$\{HISTORY_PANEL_SHORTCUT\}\)/);
  // It stays inert on an empty history rather than opening onto nothing.
  assert.match(studioBar, /disabled=\{historyDepth\(\) === 0\}/);
  // The panel routes every click through the planner in the store.
  assert.match(
    readSrc("components/HistorySheet.tsx"),
    /if \(!row\.isCurrent\) jumpTo\(row\.target\);/
  );
  assert.match(app, /<HistorySheet \/>/);
});

test("the panel is reachable from the palette and the help sheet", () => {
  const palette = readSrc("components/CommandPalette.tsx");
  const overlays = readSrc("components/Overlays.tsx");
  const app = readSrc("App.tsx");

  assert.match(palette, /id: "edit-history"/);
  assert.match(palette, /state\.setShowHistorySheet\(true\)/);
  // One constant, quoted by the toolbar, the palette and the help sheet.
  assert.match(palette, /HISTORY_PANEL_SHORTCUT/);
  assert.match(overlays, /Jump to any edit in history", HISTORY_PANEL_SHORTCUT/);
  assert.match(
    readSrc("domainExt.ts"),
    /export const HISTORY_PANEL_SHORTCUT = "Ctrl\/⌘\+Shift\+H"/
  );
  // ⌘⇧H toggles the panel, closing the rest of the overlay stack first.
  assert.match(app, /if \(lower === "h" && evt\.shiftKey\)/);
});

test("the panel behaves like every other overlay", () => {
  const sheet = readSrc("components/HistorySheet.tsx");
  const state = readSrc("state.ts");

  // Escape / ⌘K and friends dismiss it with the rest of the modal surfaces.
  assert.match(
    state,
    /showRetimeSheet\(\) \|\|\s*\n\s*showHistorySheet\(\) \|\|\s*\n\s*showSubtitleReplace\(\);/
  );
  assert.match(
    state,
    /setShowHistorySheet\(false\);\s*\n\s*setShowSubtitleReplace\(false\);\s*\n\s*return wasOpen;/
  );
  // Clicking a row dismisses the panel before the workspace changes under it.
  assert.match(
    sheet,
    /function jumpTo\(target: number\): void \{\s*\n\s*state\.closeOverlays\(\);/
  );
  // The live row is marked for assistive tech and cannot be clicked.
  assert.match(sheet, /aria-current=\{row\.isCurrent \? "step" : undefined\}/);
  assert.match(sheet, /disabled=\{row\.isCurrent\}/);
  // Keyboard focus lands on the nearest row that can actually move.
  assert.match(sheet, /data-autofocus=\{autoFocusKey\(\) === row\.key \? true : undefined\}/);
  // The arrows walk the rows, so a long history is navigable without a mouse.
  assert.match(sheet, /evt\.key !== "ArrowDown" && evt\.key !== "ArrowUp"/);
  assert.match(sheet, /button\.tc-history-row:not\(\[disabled\]\)/);
  // Each row states its own distance, so "Cut" alone never has to be guessed at.
  assert.match(sheet, /row\.offset > 0 \? `back \$\{row\.offset\}` : `ahead \$\{-row\.offset\}`/);
});

test("the panel is styled, not a bare list", () => {
  const css = readStyles();
  assert.match(css, /\.tc-history-list \{/);
  assert.match(css, /\.tc-history-row \{/);
  // The live row is the only inert one, and reads as selected rather than broken.
  assert.match(css, /\.tc-history-row--current/);
  assert.match(css, /cursor: default;/);
  // Steps still ahead are offered, steps already taken back are history.
  assert.match(css, /\.tc-history-row--future \.tc-history-row__mark/);
});

test("the planner never assumes a snapshot shape", () => {
  const src = readSrc("domainExt.ts");
  // The state type stays a parameter, so a future snapshot type reuses it.
  assert.match(src, /export function planHistoryJump<T>\(/);
  assert.match(src, /export function buildHistoryRows<T>\(/);
  // …and nothing in the planner reaches for a domain field.
  const body = src.slice(
    src.indexOf("export function planHistoryJump<T>("),
    src.indexOf("export type HistoryZone")
  );
  assert.equal(/transcript|tracks|cutSpans|beeped/.test(body), false);
});