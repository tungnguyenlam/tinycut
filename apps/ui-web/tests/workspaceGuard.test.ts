import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  guardBlocksAutomaticWrite,
  guardWritePausedNotice,
  workspaceLoadGuardNotice,
} from "../src/domainExt.ts";

const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");

// ---------------------------------------------------------------------------
// guardBlocksAutomaticWrite truth table
// ---------------------------------------------------------------------------

test("the guard holds back automatic writes only", () => {
  // Guarded + automatic (debounced autosave, save retry, switch flush):
  // blocked, so the unreadable stored row survives.
  assert.equal(guardBlocksAutomaticWrite(true, true), true);
  // A manual save is the user's explicit intent to replace the row: allowed.
  assert.equal(guardBlocksAutomaticWrite(true, false), false);
  // Without a guard nothing changes.
  assert.equal(guardBlocksAutomaticWrite(false, true), false);
  assert.equal(guardBlocksAutomaticWrite(false, false), false);
});

// ---------------------------------------------------------------------------
// Toast copy
// ---------------------------------------------------------------------------

test("the load-failure notice names the project and promises the stored copy is untouched", () => {
  const notice = workspaceLoadGuardNotice("Street Vlog Take 3");
  assert.equal(notice.tone, "warning");
  assert.match(notice.message, /Street Vlog Take 3/);
  assert.match(notice.message, /empty workspace/i);
  assert.match(notice.message, /stored copy is untouched/i);
  // The escape hatch is named with the real save shortcut.
  assert.match(notice.message, /Ctrl\/⌘\+S/);
});

test("the paused-write notice explains the hold and the way out", () => {
  const notice = guardWritePausedNotice("Street Vlog Take 3");
  assert.equal(notice.tone, "warning");
  assert.match(notice.message, /Street Vlog Take 3/);
  assert.match(notice.message, /Autosave is paused/i);
  assert.match(notice.message, /edits stay in memory/i);
  assert.match(notice.message, /Ctrl\/⌘\+S/);
});

// ---------------------------------------------------------------------------
// state.ts wiring — the guard must actually gate every automatic write path
// ---------------------------------------------------------------------------

test("persistWorkspaceNow refuses guarded automatic writes before touching the store", () => {
  // The guard check sits inside persistWorkspaceNow, ahead of any
  // saveWorkspaceState call, so a blocked write never reaches the store.
  const guardCheck = stateSrc.indexOf(
    "guardBlocksAutomaticWrite(workspaceGuard() !== null, silent)"
  );
  assert.ok(guardCheck > 0, "persistWorkspaceNow must consult the load guard");
  const saveCall = stateSrc.indexOf("commands.saveWorkspaceState(workspace)");
  assert.ok(saveCall > guardCheck, "the guard must be checked before the store write");
  // A manual save clears the guard on success…
  assert.match(stateSrc, /if \(!silent\) setWorkspaceGuard\(null\);/);
  // …and every project open starts unguarded.
  assert.match(stateSrc, /setWorkspaceGuard\(null\);/);
});

test("a failed workspace load arms the guard instead of silently opening fresh", () => {
  // The load failure is distinguished from "no workspace yet" (null) and
  // surfaces a warning naming the project.
  assert.match(stateSrc, /loadFailed = true;/);
  assert.match(stateSrc, /workspaceLoadGuardNotice\(proj\.title\)/);
  assert.match(stateSrc, /setWorkspaceGuard\(proj\.title\)/);
  // The one-time paused notice fires from the blocked automatic write.
  assert.match(stateSrc, /guardWritePausedNotice\(project\(\)\.title\)/);
});