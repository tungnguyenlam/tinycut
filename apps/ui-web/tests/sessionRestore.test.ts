import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { resolveSessionRestore, type SessionRestoreInput } from "../src/domainExt.ts";
import {
  createDefaultStudioSettings,
  normalizeStudioSettings,
} from "../src/settings.ts";

const DEMO = "/tinycut_demo.mp4";
const PROJECT_ID = "3f1c9a56-1b6f-4c2d-9a11-77c1f0d2ab45";

function candidate(
  id: string,
  title: string,
  mediaPath = `/media/${title}.mp4`
): SessionRestoreInput["knownProjects"][number] {
  return { id, title, mediaPath };
}

function input(
  overrides: Partial<SessionRestoreInput> = {}
): SessionRestoreInput {
  return {
    restoreEnabled: true,
    lastProjectId: PROJECT_ID,
    knownProjects: [
      candidate(PROJECT_ID, "street_vlog_4k"),
      candidate("other-project", "interview_raw"),
    ],
    demoMediaPath: DEMO,
    desktop: true,
    libraryReady: true,
    ...overrides,
  };
}

test("resolveSessionRestore reopens the remembered project and names it", () => {
  const decision = resolveSessionRestore(input());
  assert.equal(decision.reason, "restored");
  assert.equal(decision.projectId, PROJECT_ID);
  assert.equal(decision.projectTitle, "street_vlog_4k");
  // The base copy must not over-promise: only the caller knows whether a saved
  // workspace actually came back, so it stays neutral here.
  assert.match(decision.message ?? "", /^Resumed “street_vlog_4k”/);
  assert.match(decision.message ?? "", /picking up where you left off/);
});

test("resolveSessionRestore stays silent when resume is off or unavailable", () => {
  const disabled = resolveSessionRestore(input({ restoreEnabled: false }));
  assert.equal(disabled.reason, "disabled");
  assert.equal(disabled.projectId, null);
  assert.equal(disabled.message, null);

  const browser = resolveSessionRestore(input({ desktop: false }));
  assert.equal(browser.reason, "no-desktop");
  assert.equal(browser.message, null);

  const neverOpened = resolveSessionRestore(input({ lastProjectId: null }));
  assert.equal(neverOpened.reason, "no-session");
  assert.equal(neverOpened.message, null);

  const blankPointer = resolveSessionRestore(input({ lastProjectId: "   " }));
  assert.equal(blankPointer.reason, "no-session");
});

test("resolveSessionRestore never resurrects a deleted project", () => {
  const gone = resolveSessionRestore(
    input({ lastProjectId: "deleted-project" })
  );
  assert.equal(gone.reason, "session-gone");
  assert.equal(gone.projectId, null);
  // The launch landed on the demo, so the user has to be told why.
  assert.match(gone.message ?? "", /no longer in the library/);
});

test("resolveSessionRestore keeps the pointer when the library did not load", () => {
  // A transient store read must not be mistaken for a deleted project: the
  // pointer survives so the next launch can still resume.
  const decision = resolveSessionRestore(
    input({ libraryReady: false, lastProjectId: "deleted-project" })
  );
  assert.equal(decision.reason, "library-unavailable");
  assert.equal(decision.message, null);
  assert.equal(decision.projectId, null);
});

test("resolveSessionRestore does not claim to resume the bundled demo", () => {
  const decision = resolveSessionRestore(
    input({
      lastProjectId: "demo-project",
      knownProjects: [candidate("demo-project", "TinyCut Demo", DEMO)],
    })
  );
  assert.equal(decision.reason, "demo-session");
  assert.equal(decision.message, null);
});

test("resolveSessionRestore tolerates a padded persisted pointer", () => {
  const decision = resolveSessionRestore(
    input({ lastProjectId: `  ${PROJECT_ID}\n` })
  );
  assert.equal(decision.reason, "restored");
  assert.equal(decision.projectId, PROJECT_ID);
});

test("studio settings default to resuming with no remembered project", () => {
  const d = createDefaultStudioSettings();
  assert.equal(d.restoreLastSession, true);
  assert.equal(d.lastProjectId, null);
});

test("normalizeStudioSettings round-trips the resume-session pointer", () => {
  const restored = normalizeStudioSettings({
    restoreLastSession: false,
    lastProjectId: PROJECT_ID,
  });
  assert.equal(restored.restoreLastSession, false);
  assert.equal(restored.lastProjectId, PROJECT_ID);

  // Every other preference has to survive a pointer write, or saving the
  // session pointer would silently reset the user's Studio.
  const defaults = createDefaultStudioSettings();
  const withPointer = normalizeStudioSettings({ ...defaults, lastProjectId: PROJECT_ID });
  assert.deepEqual(withPointer, { ...defaults, lastProjectId: PROJECT_ID });
});

test("normalizeStudioSettings rejects unusable pointers instead of resuming garbage", () => {
  for (const bad of [123, {}, [], "", "   ", "x".repeat(129), null, undefined]) {
    const normalized = normalizeStudioSettings({ lastProjectId: bad });
    assert.equal(
      normalized.lastProjectId,
      null,
      `expected ${JSON.stringify(bad)} to normalise to null`
    );
  }
  assert.equal(
    normalizeStudioSettings({ lastProjectId: ` ${PROJECT_ID} ` }).lastProjectId,
    PROJECT_ID
  );
});

test("normalizeStudioSettings falls back for a non-boolean resume toggle", () => {
  assert.equal(normalizeStudioSettings({ restoreLastSession: "yes" }).restoreLastSession, true);
  assert.equal(normalizeStudioSettings({ restoreLastSession: 0 }).restoreLastSession, true);
  assert.equal(normalizeStudioSettings({ restoreLastSession: false }).restoreLastSession, false);
});

test("launch restores only after the pointer and the library have hydrated", () => {
  // There is no DOM harness here, so guard the startup ordering statically: a
  // resume that runs before `refreshStudioSettings` reads a null pointer, and one
  // that runs before the library loads could drop a good pointer.
  const appSrc = readFileSync(
    new URL("../src/App.tsx", import.meta.url),
    "utf8"
  );
  const settingsAt = appSrc.indexOf("state.refreshStudioSettings()");
  const restoreAt = appSrc.indexOf("await state.restoreLastSession(true);");
  assert.ok(settingsAt > 0, "App.tsx must load Studio settings on launch");
  assert.ok(restoreAt > settingsAt, "resume must run after settings hydrate");
  // Settings must not be stranded behind the library read: a failed project query
  // still has to leave the user with their persisted preferences.
  assert.ok(
    appSrc.includes("const settingsReady = state.refreshStudioSettings();"),
    "Studio settings must load independently of the project library read"
  );
});

test("restoring all Studio defaults forgets the resume pointer", () => {
  const reset = normalizeStudioSettings(createDefaultStudioSettings());
  assert.equal(reset.lastProjectId, null);
  assert.equal(reset.restoreLastSession, true);
});