import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { createRoot } from "solid-js";
import {
  TOAST_TTL_MS,
  stepToastCountdown,
  toastTtlMs,
} from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const overlaysSrc = readFileSync(
  new URL("../src/components/Overlays.tsx", import.meta.url),
  "utf8"
);
const studioCss = readFileSync(
  new URL("../src/styles/studio.css", import.meta.url),
  "utf8"
);

/** Real timer wait that does not depend on the headless `window` shim. */
const sleep = (ms: number): Promise<void> =>
  new Promise((resolve) => globalThis.setTimeout(resolve, ms));

// ---------------------------------------------------------------------------
// Pure: per-severity auto-dismiss lifetimes
// ---------------------------------------------------------------------------

test("toastTtlMs lingers longest for errors, then warnings, then info/success", () => {
  // A failure the user must act on gets the most reading time; a plain info or
  // success confirmation clears soonest.
  assert.equal(TOAST_TTL_MS.error, 8_000);
  assert.equal(TOAST_TTL_MS.warning, 6_000);
  assert.equal(TOAST_TTL_MS.info, 4_000);
  assert.equal(TOAST_TTL_MS.success, 4_000);

  assert.equal(toastTtlMs("error"), TOAST_TTL_MS.error);
  assert.equal(toastTtlMs("warning"), TOAST_TTL_MS.warning);
  assert.equal(toastTtlMs("info"), TOAST_TTL_MS.info);
  assert.equal(toastTtlMs("success"), TOAST_TTL_MS.success);

  assert.ok(toastTtlMs("error") > toastTtlMs("warning"));
  assert.ok(toastTtlMs("warning") > toastTtlMs("info"));
  assert.equal(toastTtlMs("info"), toastTtlMs("success"));
});

// ---------------------------------------------------------------------------
// Pure: the countdown reducer
// ---------------------------------------------------------------------------

test("stepToastCountdown drains remaining time and drops elapsed toasts", () => {
  const toasts = [
    { id: 1, remainingMs: 4_000 },
    { id: 2, remainingMs: 100 },
  ];
  const next = stepToastCountdown(toasts, 150, false);
  // id2 (100 ms) has elapsed; id1 only lost the 150 ms that passed.
  assert.equal(next.length, 1);
  assert.equal(next[0].id, 1);
  assert.equal(next[0].remainingMs, 3_850);
});

test("stepToastCountdown freezes the countdown while paused", () => {
  // Hovering / focusing a toast must not let it disappear mid-read, even when a
  // huge dt arrives (the ticker still fires while paused to keep its clock fresh).
  const toasts = [{ id: 1, remainingMs: 4_000 }];
  const next = stepToastCountdown(toasts, 30_000, true);
  assert.equal(next.length, 1);
  assert.equal(next[0].remainingMs, 4_000);
});

test("stepToastCountdown clamps a non-positive dt so time is never added", () => {
  // A backwards clock or a re-entrant tick must not grow the countdown.
  const toasts = [{ id: 1, remainingMs: 4_000 }];
  assert.equal(stepToastCountdown(toasts, -250, false)[0].remainingMs, 4_000);
  assert.equal(stepToastCountdown(toasts, 0, false)[0].remainingMs, 4_000);
});

test("stepToastCountdown drops a toast that lands exactly on zero", () => {
  const toasts = [{ id: 1, remainingMs: 250 }];
  // remainingMs would be 0, which is "gone", not "still showing for 0 ms".
  assert.deepEqual(stepToastCountdown(toasts, 250, false), []);
});

test("stepToastCountdown preserves the other fields on each item", () => {
  // The reducer only owns id + remainingMs; severity and message ride along.
  const toasts = [
    { id: 7, severity: "error", message: "disk full", remainingMs: 8_000 },
  ];
  const next = stepToastCountdown(toasts, 1_000, false);
  assert.deepEqual(next[0], {
    id: 7,
    severity: "error",
    message: "disk full",
    remainingMs: 7_000,
  });
});

test("stepToastCountdown empties cleanly without inventing toasts", () => {
  assert.deepEqual(stepToastCountdown([], 1_000, false), []);
  assert.deepEqual(stepToastCountdown([], 1_000, true), []);
});

// ---------------------------------------------------------------------------
// Behaviour: the store pauses, resumes, and dismisses
// ---------------------------------------------------------------------------

// `src/state.ts` imports its siblings extensionlessly (Vite resolves them, plain
// Node does not), so the store is loaded behind a resolve hook that appends
// `.ts`. Runtimes old enough to lack `module.registerHooks` skip these checks
// rather than fail the suite for an unrelated reason.
const nodeModule = await import("node:module");
const HOOKS_AVAILABLE = typeof nodeModule.registerHooks === "function";

interface ToastShape {
  id: number;
  severity: string;
  message: string;
}
interface StudioStoreLike {
  toasts: () => ToastShape[];
  toastPaused: () => boolean;
  toastRemainingMs: (id: number) => number;
  notify: (severity: string, message: string) => void;
  holdToast: (id: number) => void;
  releaseToast: (id: number) => void;
  dismissToast: (id: number) => void;
}

let studioModule: { createStudioState: () => StudioStoreLike } | null = null;
// Every toast ticker the store registers lands here; the reactive tests drive
// the most recent one by hand so they never wait on a real 250 ms cadence.
const intervalCbs: Array<() => void> = [];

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
  const globals = globalThis as Record<string, unknown>;
  if (!globals.window) {
    const memory = new Map<string, string>();
    globals.window = {
      setTimeout: () => 0,
      clearTimeout: () => {},
      // Capture the toast ticker's callback instead of really scheduling it.
      setInterval: (cb: () => void) => {
        intervalCbs.push(cb);
        return intervalCbs.length;
      },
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

function freshStore(): StudioStoreLike {
  assert.ok(studioModule, "state.ts could not be imported");
  const mod = studioModule;
  return createRoot(() => mod.createStudioState());
}

/** A fresh store with one toast on screen, plus the ticker callback that drains it. */
function storeWithToast(severity = "info"): {
  store: StudioStoreLike;
  id: number;
  tick: () => void;
} {
  intervalCbs.length = 0;
  const store = freshStore();
  store.notify(severity, "Saved to SQLite");
  const toast = store.toasts().at(-1);
  assert.ok(toast, "notify() should have queued a toast");
  const tick = intervalCbs.at(-1);
  assert.ok(tick, "notify() should have started the auto-dismiss ticker");
  return { store, id: toast.id, tick };
}

const storeSkip = HOOKS_AVAILABLE ? false : "needs module.registerHooks (Node >= 22.15)";

test("a queued toast carries its severity's full auto-dismiss budget", { skip: storeSkip }, () => {
  const { store, id } = storeWithToast("error");
  assert.ok(store.toasts().some((t) => t.id === id));
  assert.equal(store.toastRemainingMs(id), toastTtlMs("error"));
  assert.equal(store.toastPaused(), false);
});

test("holding a toast pauses its countdown; releasing resumes it", { skip: storeSkip }, async () => {
  const { store, id, tick } = storeWithToast("info");

  // Let real time pass, then drain: the toast loses that much budget.
  await sleep(60);
  tick();
  const afterFirstDrain = store.toastRemainingMs(id);
  assert.ok(
    afterFirstDrain < toastTtlMs("info") && afterFirstDrain >= toastTtlMs("info") - 500,
    `expected the countdown to have drained a little, got ${afterFirstDrain}`
  );

  // Pause: a long gap then a tick must not move the countdown at all.
  store.holdToast(id);
  assert.equal(store.toastPaused(), true);
  await sleep(60);
  tick();
  assert.equal(
    store.toastRemainingMs(id),
    afterFirstDrain,
    "a held toast must not lose any auto-dismiss time"
  );

  // Resume: the next tick drains again from where it paused.
  store.releaseToast(id);
  assert.equal(store.toastPaused(), false);
  await sleep(60);
  tick();
  assert.ok(
    store.toastRemainingMs(id) < afterFirstDrain,
    "a released toast should drain again"
  );
});

test("two held toasts stay paused until the last one is released", { skip: storeSkip }, () => {
  intervalCbs.length = 0;
  const store = freshStore();
  store.notify("info", "first");
  store.notify("warning", "second");
  const [a, b] = store.toasts();
  assert.ok(a && b);

  store.holdToast(a.id);
  store.holdToast(b.id);
  assert.equal(store.toastPaused(), true);

  // Moving the pointer from one toast to the next must not flicker it back on.
  store.releaseToast(a.id);
  assert.equal(store.toastPaused(), true, "still paused while the second toast is held");

  store.releaseToast(b.id);
  assert.equal(store.toastPaused(), false);
});

test("dismissing the last held toast releases the pause", { skip: storeSkip }, () => {
  const { store, id } = storeWithToast("info");
  store.holdToast(id);
  assert.equal(store.toastPaused(), true);

  store.dismissToast(id);
  assert.equal(store.toasts().length, 0);
  assert.equal(store.toastPaused(), false, "no toast left to hold, so nothing is paused");
});

// ---------------------------------------------------------------------------
// Wiring: the component and the stylesheet actually use the pause model
// ---------------------------------------------------------------------------

test("the store drives auto-dismiss through the shared reducer and TTL table", () => {
  assert.match(stateSrc, /import\s*\{[^}]*stepToastCountdown[^}]*\}\s*from\s*"\.\/domainExt"/s);
  assert.match(stateSrc, /import\s*\{[^}]*toastTtlMs[^}]*\}\s*from\s*"\.\/domainExt"/s);
  assert.match(stateSrc, /stepToastCountdown\(entries, dt, false\)/);
  // The countdown lives off the reactive list, so draining a toast never
  // rebuilds the stack (which would restart its entrance animation).
  assert.match(stateSrc, /const toastRemaining = new Map<number, number>\(\)/);
  assert.match(stateSrc, /const heldToastIds = new Set<number>\(\)/);
  // The ticker stays frozen while a toast is held.
  assert.match(stateSrc, /if \(toastPaused\(\)\) return;/);
});

test("the toast stack holds on hover and on keyboard focus", () => {
  // Pointer and keyboard both freeze the countdown (WCAG 2.2.1 Timing Adjustable).
  assert.match(overlaysSrc, /onMouseEnter=\{\(\) => state\.holdToast\(t\.id\)\}/);
  assert.match(overlaysSrc, /onMouseLeave=\{\(\) => state\.releaseToast\(t\.id\)\}/);
  assert.match(overlaysSrc, /onFocusIn=\{\(\) => state\.holdToast\(t\.id\)\}/);
  assert.match(overlaysSrc, /onFocusOut=\{\(\) => state\.releaseToast\(t\.id\)\}/);
  // A quiet cue that the pause is intentional, not a stuck notification.
  assert.match(overlaysSrc, /state\.toastPaused\(\)/);
  assert.match(overlaysSrc, /tc-toasts__paused/);
});

test("the paused cue is styled and never intercepts pointer events", () => {
  assert.match(studioCss, /\.tc-toasts__paused\s*\{/);
  const block = studioCss.slice(studioCss.indexOf(".tc-toasts__paused"));
  assert.match(block.slice(0, block.indexOf("}")), /pointer-events:\s*none/);
});