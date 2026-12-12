import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import type { Project } from "../src/bindings.ts";
import {
  resolveToastAction,
  restoreProjectIntoRecent,
} from "../src/domainExt.ts";

const mediaInspectorSrc = readFileSync(
  new URL("../src/components/MediaInspector.tsx", import.meta.url),
  "utf8"
);
const overlaysSrc = readFileSync(
  new URL("../src/components/Overlays.tsx", import.meta.url),
  "utf8"
);
const stateSrc = readFileSync(
  new URL("../src/state.ts", import.meta.url),
  "utf8"
);

function makeProject(id: string, title: string): Project {
  return {
    id,
    title,
    media: {
      id: `media-${id}`,
      path: `/tmp/${id}.mp4`,
      duration_ms: 1_000,
      width: 1920,
      height: 1080,
      fps: 30,
      has_audio: true,
    },
    is_nda_private: false,
    inference_mode: "local",
    locale: "en-US",
    content_domain: "creator",
  } as Project;
}

// ---------------------------------------------------------------------------
// Pure: putting a deleted project back into the recent list
// ---------------------------------------------------------------------------

test("restoreProjectIntoRecent re-inserts at the original position", () => {
  const a = makeProject("a", "A");
  const b = makeProject("b", "B");
  const c = makeProject("c", "C");
  const restored = restoreProjectIntoRecent([a, c], b, 1);
  assert.deepEqual(
    restored.map((p) => p.id),
    ["a", "b", "c"]
  );
});

test("restoreProjectIntoRecent clamps an out-of-range index instead of dropping the project", () => {
  const a = makeProject("a", "A");
  const b = makeProject("b", "B");
  // Index past the end of the (now shorter) list lands at the tail.
  assert.deepEqual(
    restoreProjectIntoRecent([a], b, 5).map((p) => p.id),
    ["a", "b"]
  );
  // Negative / non-finite indices fall back to the front.
  assert.deepEqual(
    restoreProjectIntoRecent([a], b, -2).map((p) => p.id),
    ["b", "a"]
  );
  assert.deepEqual(
    restoreProjectIntoRecent([a], b, Number.NaN).map((p) => p.id),
    ["b", "a"]
  );
});

test("restoreProjectIntoRecent never duplicates an id already in the list", () => {
  const a = makeProject("a", "A");
  const b = makeProject("b", "B");
  // The project was reopened through its media path while the toast was up.
  const restored = restoreProjectIntoRecent([b, a], a, 0);
  assert.deepEqual(
    restored.map((p) => p.id),
    ["b", "a"]
  );
});

test("restoreProjectIntoRecent does not mutate the caller's list", () => {
  const a = makeProject("a", "A");
  const b = makeProject("b", "B");
  const recents = [a];
  const restored = restoreProjectIntoRecent(recents, b, 0);
  assert.deepEqual(
    recents.map((p) => p.id),
    ["a"]
  );
  assert.notEqual(restored, recents);
});

// ---------------------------------------------------------------------------
// Pure: the delete toast still follows the message-promises-a-button rule
// ---------------------------------------------------------------------------

test("resolveToastAction ignores the removal message itself — only the custom action carries Restore", () => {
  // The removal text promises no keyboard gesture, so no history button is
  // invented; the Restore button comes from the caller's custom action.
  assert.equal(
    resolveToastAction("Removed Interview.mp4 from recent projects", 3, 0),
    null
  );
});

// ---------------------------------------------------------------------------
// Wiring: delete snapshots the workspace, toasts with Restore, Restore re-saves
// ---------------------------------------------------------------------------

test("project delete snapshots the workspace before deleting and offers Restore", () => {
  // The workspace snapshot must be captured *before* the delete runs.
  const snapshotAt = mediaInspectorSrc.indexOf("loadWorkspaceState(proj.id)");
  const deleteAt = mediaInspectorSrc.indexOf("commands.deleteProject(proj.id)");
  assert.ok(snapshotAt > 0, "delete flow reads the saved workspace first");
  assert.ok(deleteAt > snapshotAt, "workspace snapshot precedes the delete");
  assert.match(
    mediaInspectorSrc,
    /onActivate: \(\) => \{\s*void restoreDeletedProject\(proj, workspace, originalIndex\);/,
    "the removal toast carries a Restore action wired to the restore flow"
  );
  // The restore path re-saves both halves and re-inserts into the recent list.
  assert.match(
    mediaInspectorSrc,
    /await commands\.saveProject\(proj\);/
  );
  assert.match(
    mediaInspectorSrc,
    /await commands\.saveWorkspaceState\(\{ \.\.\.workspace, project_id: proj\.id \}\);/
  );
  assert.match(
    mediaInspectorSrc,
    /restoreProjectIntoRecent\(rec, proj, originalIndex\)/
  );
});

test("the toast stack runs a custom action instead of the history stacks", () => {
  assert.match(
    overlaysSrc,
    /const activate = action\(\)\.onActivate;\s*if \(activate\) activate\(\);/,
    "Overlays dispatches onActivate before falling back to undo/redo"
  );
  assert.match(
    stateSrc,
    /customAction \?\?\s*resolveToastAction\(/,
    "notify prefers a caller-supplied action over the message-derived one"
  );
});