import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { blockedSwitchNotice } from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const studioBarSrc = readFileSync(
  new URL("../src/components/StudioBar.tsx", import.meta.url),
  "utf8"
);
const mediaInspectorSrc = readFileSync(
  new URL("../src/components/MediaInspector.tsx", import.meta.url),
  "utf8"
);

// ---------------------------------------------------------------------------
// blockedSwitchNotice copy
// ---------------------------------------------------------------------------

test("the blocked-switch notice names both projects and the way through", () => {
  const notice = blockedSwitchNotice("Street Vlog Take 3", "Interview Raw");
  assert.equal(notice.tone, "warning");
  // The project whose edits are at stake and the one being switched to.
  assert.match(notice.message, /Street Vlog Take 3/);
  assert.match(notice.message, /Interview Raw/);
  assert.match(notice.message, /not saved yet/i);
  assert.match(notice.message, /blocked/i);
  // Both escape hatches are named: the keyboard shortcut and the toast button.
  assert.match(notice.message, /Save & switch/);
  assert.match(notice.message, /Ctrl\/⌘\+S/);
});

// ---------------------------------------------------------------------------
// state.ts wiring — a switch whose pending flush did not persist is blocked
// ---------------------------------------------------------------------------

test("the project-switch flush blocks the switch when the save did not persist", () => {
  const fnStart = stateSrc.indexOf("async function loadProjectWorkspace");
  assert.ok(fnStart > 0);
  const fnEnd = stateSrc.indexOf("async function saveAndSwitchTo", fnStart);
  assert.ok(fnEnd > fnStart);
  const region = stateSrc.slice(fnStart, fnEnd);

  // The synchronous save attempt's outcome is captured…
  const flush = region.indexOf("const flushed = await persistWorkspaceNow(true);");
  assert.ok(flush > 0, "the switch flush must capture the save outcome");
  // …and a flush that did not fully persist refuses the switch.
  const block = region.indexOf("if (!flushed) {");
  assert.ok(block > flush, "an unpersisted flush must block the switch");
  assert.match(region, /blockedSwitchNotice\(project\(\)\.title, proj\.title\)/);
  // The toast carries the manual-save escape hatch the guard itself points to.
  assert.match(region, /label: "Save & switch"/);
  assert.match(region, /void saveAndSwitchTo\(proj\);/);

  // The block returns *before* any project state is mutated: the user stays
  // on the outgoing project with every in-memory edit intact.
  const blockReturn = region.indexOf("return false;", block);
  const setProject = region.indexOf("setProject(proj);");
  assert.ok(
    blockReturn > block && setProject > blockReturn,
    "the blocked switch must return before setProject touches any state"
  );
});

test("the Save & switch action re-runs the safe path: manual save, then the switch", () => {
  const sasStart = stateSrc.indexOf("async function saveAndSwitchTo");
  assert.ok(sasStart > 0, "the blocked switch needs a manual-save escape hatch");
  const sasEnd = stateSrc.indexOf("async function openMediaPath", sasStart);
  const region = stateSrc.slice(sasStart, sasEnd);
  // A manual save is the user's explicit intent: it passes the load guard and
  // reports its own error verbatim. Only a write that fully persisted proceeds.
  assert.match(region, /if \(!\(await persistWorkspaceNow\(false\)\)\) return;/);
  assert.match(region, /await loadProjectWorkspace\(target\);/);
});

test("openMediaPath only claims success when the project actually opened", () => {
  const openStart = stateSrc.indexOf("async function openMediaPath");
  const browserStart = stateSrc.indexOf("async function openBrowserMediaFile");
  assert.ok(openStart > 0 && browserStart > openStart);
  const region = stateSrc.slice(openStart, browserStart);
  const guard = region.indexOf("if (project().id !== proj.id) {");
  assert.ok(guard > 0, "openMediaPath must verify the project actually opened");
  const toast = region.indexOf("`Opened ${proj.title}");
  assert.ok(
    toast > guard,
    "the success toast must come after the blocked-switch guard"
  );
});

// ---------------------------------------------------------------------------
// Component wiring — success toasts follow the switch, not the click
// ---------------------------------------------------------------------------

test("recent-project switches only toast after the project actually changed", () => {
  // StudioBar's recent-projects popover awaits the load and verifies the
  // project changed before announcing success.
  assert.match(studioBarSrc, /await state\.loadProjectWorkspace\(proj\);/);
  assert.match(
    studioBarSrc,
    /if \(state\.project\(\)\.id === proj\.id\) \{\s*state\.notify\("info", `Opened/
  );
  // MediaInspector's recent-projects list does the same, and keeps the path
  // input naming the project that is still on screen when the switch is
  // blocked.
  assert.match(mediaInspectorSrc, /await state\.loadProjectWorkspace\(proj\);/);
  assert.match(
    mediaInspectorSrc,
    /if \(state\.project\(\)\.id !== proj\.id\) return;\s*setPathInput\(proj\.media\.path\);\s*state\.notify\("info", `Switched/
  );
});

test("deleting the current project never re-saves (resurrects) it", () => {
  // Deleting a project wipes its row *and* workspace; the switch's flush must
  // not run for the deleted project, or the upserting save would put the row
  // straight back. The delete handler therefore clears the dirty flag before
  // switching, so the flush condition never fires.
  const delStart = mediaInspectorSrc.indexOf("async function onDeleteRecentProject");
  assert.ok(delStart > 0);
  const wasCurrent = mediaInspectorSrc.indexOf("if (wasCurrent) {", delStart);
  assert.ok(wasCurrent > delStart);
  const clearDirty = mediaInspectorSrc.indexOf("state.setDirty(false);", delStart);
  const switchCall = mediaInspectorSrc.indexOf(
    "void state.loadProjectWorkspace(updated[0]);",
    delStart
  );
  assert.ok(
    clearDirty > wasCurrent && switchCall > clearDirty,
    "the deleted project's dirty flag must be cleared before the switch flush runs"
  );
});