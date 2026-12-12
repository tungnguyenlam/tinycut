import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import type { Project } from "../src/bindings.ts";
import {
  MAX_PROJECT_TITLE_CHARS,
  copyTitleFor,
  insertDuplicateIntoRecent,
} from "../src/domainExt.ts";

const mediaInspectorSrc = readFileSync(
  new URL("../src/components/MediaInspector.tsx", import.meta.url),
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
// Pure: the "(copy)" title stays unique and inside the rename cap
// ---------------------------------------------------------------------------

test("copyTitleFor appends (copy) and steps to (copy 2), (copy 3), …", () => {
  assert.equal(copyTitleFor("Street Vlog", ["Other"]), "Street Vlog (copy)");
  assert.equal(
    copyTitleFor("Street Vlog", ["Street Vlog (copy)"]),
    "Street Vlog (copy 2)"
  );
  assert.equal(
    copyTitleFor("Street Vlog", [
      "Street Vlog (copy)",
      "Street Vlog (copy 2)",
    ]),
    "Street Vlog (copy 3)"
  );
});

test("copyTitleFor trims whitespace and falls back to untitled", () => {
  assert.equal(copyTitleFor("  Vlog  ", []), "Vlog (copy)");
  assert.equal(copyTitleFor("   ", []), "untitled (copy)");
});

test("copyTitleFor keeps the suffix intact and caps at MAX_PROJECT_TITLE_CHARS", () => {
  const long = "x".repeat(200);
  const first = copyTitleFor(long, []);
  assert.ok(first.length <= MAX_PROJECT_TITLE_CHARS);
  assert.ok(first.endsWith("(copy)"));
  // Different copy numbers stay different strings even for a maxed-out title.
  const second = copyTitleFor(long, [first]);
  assert.ok(second.length <= MAX_PROJECT_TITLE_CHARS);
  assert.ok(second.endsWith("(copy 2)"));
  assert.notEqual(second, first);
});

// ---------------------------------------------------------------------------
// Pure: the web fallback inserts the copy directly below its source
// ---------------------------------------------------------------------------

test("insertDuplicateIntoRecent inserts the copy right below the source", () => {
  const a = makeProject("a", "A");
  const b = makeProject("b", "B");
  const recents = [a, b];
  const copy = makeProject("copy-1", "A (copy)");
  const next = insertDuplicateIntoRecent(recents, a, copy);
  assert.deepEqual(
    next.map((p) => p.id),
    ["a", "copy-1", "b"]
  );
  // The copy is inserted verbatim, keeping its store-assigned id and title.
  assert.equal(next[1], copy);
});

test("insertDuplicateIntoRecent never mutates the caller's list", () => {
  const a = makeProject("a", "A");
  const recents = [a];
  const next = insertDuplicateIntoRecent(recents, a, makeProject("copy-1", "A (copy)"));
  assert.deepEqual(
    recents.map((p) => p.id),
    ["a"]
  );
  assert.notEqual(next, recents);
});

test("insertDuplicateIntoRecent replaces a stale id and prepends for a missing source", () => {
  const a = makeProject("a", "A");
  // A stale copy already in the list (double-clicked the button) is replaced.
  const stale = makeProject("copy-1", "A (copy)");
  const next = insertDuplicateIntoRecent([a, stale], a, stale);
  assert.deepEqual(
    next.map((p) => p.id),
    ["a", "copy-1"]
  );
  // A source no longer in the list falls back to the front, never dropped.
  const ghost = makeProject("ghost", "Gone");
  const front = insertDuplicateIntoRecent(
    [a],
    ghost,
    makeProject("copy-9", "Gone (copy)")
  );
  assert.deepEqual(
    front.map((p) => p.id),
    ["copy-9", "a"]
  );
});

// ---------------------------------------------------------------------------
// Wiring: the recent-projects row offers Duplicate next to Remove
// ---------------------------------------------------------------------------

test("recent project rows wire Duplicate through the store command with a web fallback", () => {
  assert.ok(mediaInspectorSrc.includes("commands.duplicateProject(proj.id)"));
  assert.ok(
    mediaInspectorSrc.includes("insertDuplicateIntoRecent(rec, proj, duplicate)"),
    "both runtimes must place the copy below its source"
  );
  assert.ok(mediaInspectorSrc.includes("copyTitleFor("));
  assert.ok(
    mediaInspectorSrc.includes('title={`Duplicate ${proj.title}`}'),
    "the duplicate button must be labelled for screen readers"
  );
});