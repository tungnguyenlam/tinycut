import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { resolveToastAction } from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const overlaysSrc = readFileSync(
  new URL("../src/components/Overlays.tsx", import.meta.url),
  "utf8"
);
const studioCss = readFileSync(
  new URL("../src/styles/studio.css", import.meta.url),
  "utf8"
);

// ---------------------------------------------------------------------------
// Pure: which one-click action a toast carries
// ---------------------------------------------------------------------------

test("resolveToastAction offers Undo for a message promising Ctrl/⌘+Z", () => {
  const offer = resolveToastAction(
    "Deleted segment — Ctrl/⌘+Z to undo",
    1,
    0
  );
  assert.ok(offer);
  assert.equal(offer.direction, "undo");
  assert.equal(offer.label, "Undo");
  assert.equal(offer.shortcut, "Ctrl/⌘+Z");
});

test("resolveToastAction offers Redo for a message promising Ctrl/⌘+Shift+Z", () => {
  // The undo toast's copy quotes the redo gesture, so it earns the redo button.
  const offer = resolveToastAction(
    "Undid “Blur every privacy track” — Ctrl/⌘+Shift+Z to redo",
    0,
    2
  );
  assert.ok(offer);
  assert.equal(offer.direction, "redo");
  assert.equal(offer.label, "Redo");
  assert.equal(offer.shortcut, "Ctrl/⌘+Shift+Z");
});

test("resolveToastAction never offers a dead control on an empty stack", () => {
  // A promise the stacks cannot honour (already at the top of a stack) must
  // not render a button that silently does nothing; the shortcut text stands.
  assert.equal(
    resolveToastAction("Deleted segment — Ctrl/⌘+Z to undo", 0, 0),
    null
  );
  assert.equal(
    resolveToastAction("Undid last edit — Ctrl/⌘+Shift+Z to redo", 0, 0),
    null
  );
});

test("resolveToastAction ignores toasts that promise no reversal", () => {
  assert.equal(resolveToastAction("Beep all armed 3 lines", 5, 5), null);
  assert.equal(resolveToastAction("Saved workspace", 5, 5), null);
  // The shortcut quoted *without* the "to undo / to redo" promise is not a
  // reversal offer (e.g. a tooltip echo), so no button appears.
  assert.equal(resolveToastAction("Ctrl/⌘+Z", 5, 5), null);
});

test("resolveToastAction prefers the undo promise when both would match", () => {
  // Defensive: a hypothetical message quoting both gestures resolves to the
  // undo offer deterministically instead of flickering between the two.
  const offer = resolveToastAction(
    "Ctrl/⌘+Z to undo … Ctrl/⌘+Shift+Z to redo",
    1,
    1
  );
  assert.ok(offer);
  assert.equal(offer.direction, "undo");
});

// ---------------------------------------------------------------------------
// Wiring: the store attaches the offer; the stack renders and runs it
// ---------------------------------------------------------------------------

test("notify resolves a toast action from the message and stack depths", () => {
  assert.ok(
    stateSrc.includes("resolveToastAction(message, undoStack().length, redoStack().length)"),
    "state.ts must resolve the toast action at notify time"
  );
  assert.match(
    stateSrc,
    /action\?: ToastActionOffer;/,
    "ToastItem must carry the optional one-click action"
  );
  assert.ok(
    stateSrc.includes("...(action ? { action } : {})"),
    "queued toasts must store the resolved action (and only when there is one)"
  );
});

test("the toast stack renders the action button and runs it before dismissing", () => {
  assert.ok(
    overlaysSrc.includes("tc-toast__action"),
    "the toast stack must render a .tc-toast__action button"
  );
  assert.ok(
    overlaysSrc.includes("state.dismissToast(t.id);"),
    "clicking the action dismisses its own toast"
  );
  assert.ok(
    overlaysSrc.includes("state.undo();") && overlaysSrc.includes("state.redo();"),
    "the action button must dispatch the matching history direction"
  );
  // The tooltip and accessible name quote the shortcut the message promises;
  // custom actions without a shortcut (e.g. Restore) name themselves plainly.
  assert.match(
    overlaysSrc,
    /aria-label=\{\s*action\(\)\.shortcut\s*\?\s*`\$\{action\(\)\.label\} \(\$\{action\(\)\.shortcut\}\)`\s*:\s*action\(\)\.label\s*\}/,
    "the action button must name its shortcut for assistive tech"
  );
});

test("the action button is styled as the toast's primary escape hatch", () => {
  assert.ok(studioCss.includes(".tc-toast__action"));
  assert.match(studioCss, /\.tc-toast__action\s*\{[^}]*background:\s*var\(--accent\)/);
});