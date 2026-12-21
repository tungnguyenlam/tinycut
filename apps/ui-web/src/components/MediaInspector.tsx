import { For, Show, createEffect, createSignal, type Component } from "solid-js";
import type { ModelType, Project, ProjectWorkspaceState } from "../bindings";
import { commands, downloadTextWeb, isTauriRuntime } from "../bridge";
import {
  PROJECT_TRANSFER_MAX_BYTES,
  buildProjectTransfer,
  copyTitleFor,
  formatSegTime,
  insertDuplicateIntoRecent,
  planProjectTransferImport,
  projectTransferFilename,
  restoreProjectIntoRecent,
  safeFrameRate,
} from "../domainExt";
import { DEMO_MEDIA_PATH, newUuid, useStudio } from "../state";
import { LOCALE_OPTIONS } from "../settings";
import { IconClose, IconDuplicate, IconExport, IconLock, IconUpload } from "./Icons";

function formatModelSize(bytes: number): string {
  if (bytes >= 1_000_000) {
    return `${(bytes / 1_000_000).toFixed(1)} MB`;
  }
  if (bytes >= 1_000) {
    return `${Math.round(bytes / 1_000)} KB`;
  }
  return `${bytes} B`;
}

export const MediaInspector: Component = () => {
  const state = useStudio();
  const [pathInput, setPathInput] = createSignal(state.project().media.path);
  const [openAsNda, setOpenAsNda] = createSignal(
    state.project().is_nda_private || state.settings().defaultNdaPrivate
  );
  const [showFeedbackAudit, setShowFeedbackAudit] = createSignal(false);
  let importProjectInput: HTMLInputElement | undefined;

  createEffect(() => {
    setPathInput(state.project().media.path);
  });

  const installedCount = () => state.models().filter((m) => m.installed).length;
  const busy = () => state.busyJob() !== null;

  async function onOpenPath(): Promise<void> {
    const ok = await state.openMediaPath(pathInput(), openAsNda());
    if (ok && isTauriRuntime()) {
      state.setMode("subtitles");
    }
  }

  async function onBrowseMedia(): Promise<void> {
    if (!isTauriRuntime()) {
      state.notify(
        "info",
        "Native file picker requires the TinyCut desktop app."
      );
      return;
    }
    try {
      const picked = await commands.pickMediaFile();
      if (!picked) return;
      setPathInput(picked);
      const ok = await state.openMediaPath(picked, openAsNda());
      if (ok) {
        state.setMode("subtitles");
      }
    } catch (e) {
      state.notify("error", `File picker failed: ${String(e)}`);
    }
  }

  async function onLoadDemo(): Promise<void> {
    if (isTauriRuntime()) {
      try {
        const demoPath = await commands.getBundledDemoPath();
        if (demoPath) {
          setPathInput(demoPath);
          const ok = await state.openMediaPath(demoPath, false);
          if (ok) {
            state.setMode("subtitles");
            return;
          }
        }
      } catch {
        // Fall through to interactive sandbox demo
      }
      state.loadDemo();
      state.notify(
        "info",
        "Bundled demo MP4 not found on disk — loaded web demo preview"
      );
      return;
    }
    state.loadDemo();
  }

  async function onChangeLocale(nextLocale: string): Promise<void> {
    const updated: Project = { ...state.project(), locale: nextLocale };
    state.setProject(updated);
    state.setTranscript((tr) => ({ ...tr, locale: nextLocale }));
    state.setRecentProjects((rec) =>
      rec.map((p) => (p.id === updated.id ? updated : p))
    );
    if (isTauriRuntime() && !state.isDemoMedia()) {
      try {
        await commands.saveProject(updated);
      } catch (e) {
        state.notify("error", `Failed to save locale: ${String(e)}`);
        return;
      }
    }
    state.notify("info", `Locale set to ${nextLocale}`);
  }

  /**
   * Puts a deleted project back: the row first, then its saved workspace, each
   * reported on its own so a workspace write that fails still leaves the
   * project (and the rest of the library) restored rather than lost.
   */
  async function restoreDeletedProject(
    proj: Project,
    workspace: ProjectWorkspaceState | null,
    originalIndex: number
  ): Promise<void> {
    let workspaceRestored = true;
    try {
      if (isTauriRuntime()) {
        await commands.saveProject(proj);
        if (workspace) {
          try {
            await commands.saveWorkspaceState({ ...workspace, project_id: proj.id });
          } catch {
            workspaceRestored = false;
          }
        }
      }
      state.setRecentProjects((rec) =>
        restoreProjectIntoRecent(rec, proj, originalIndex)
      );
      if (workspaceRestored) {
        state.notify("success", `Restored ${proj.title}`);
      } else {
        state.notify(
          "warning",
          `Restored ${proj.title} without its saved workspace`
        );
      }
    } catch (err) {
      state.notify("error", `Restore failed: ${String(err)}`);
    }
  }

  async function onDeleteRecentProject(
    proj: Project,
    e: MouseEvent
  ): Promise<void> {
    e.stopPropagation();
    const recents = state.recentProjects();
    const originalIndex = recents.findIndex((p) => p.id === proj.id);
    const wasCurrent = proj.id === state.project().id;
    // Snapshot the saved workspace before the delete so the toast's Restore
    // button can put the whole project — transcript, cuts, shield tracks,
    // beeps — back, not just the library row. A failed snapshot never blocks
    // the delete; Restore then rebuilds the project row only.
    let workspace: ProjectWorkspaceState | null = null;
    if (isTauriRuntime()) {
      try {
        workspace = await commands.loadWorkspaceState(proj.id);
      } catch {
        workspace = null;
      }
    }
    try {
      let updated: Project[];
      if (isTauriRuntime()) {
        updated = await commands.deleteProject(proj.id);
      } else {
        updated = recents.filter((p) => p.id !== proj.id);
      }
      state.setRecentProjects(updated);
      // Deleting a project wipes its row *and* workspace, so the removal is
      // destructive even though it starts from a list: the toast carries a
      // one-click Restore instead of leaving only a 4-second goodbye.
      state.notify("warning", `Removed ${proj.title} from recent projects`, {
        label: "Restore",
        direction: "undo",
        shortcut: "",
        onActivate: () => {
          void restoreDeletedProject(proj, workspace, originalIndex);
        },
      });
      if (wasCurrent) {
        if (updated.length > 0) {
          setPathInput(updated[0].media.path);
          // Deleting a project wipes its row *and* workspace, and the Restore
          // toast holds the last saved snapshot — so the deleted project's
          // unsaved edits are abandoned on purpose. Clearing the dirty flag
          // here also keeps the switch's flush from re-saving (resurrecting)
          // the row that was just deleted.
          state.setDirty(false);
          void state.loadProjectWorkspace(updated[0]);
        } else {
          state.loadDemo();
        }
      }
    } catch (err) {
      state.notify("error", `Delete project failed: ${String(err)}`);
    }
  }

  /**
   * Copies a project under a fresh id: the Tauri runtime duplicates the library
   * row *and* its saved workspace (transcript, cuts, shield tracks, beeps) in
   * one atomic store call; the web preview duplicates the list entry alone.
   * The copy lands directly below its source with a unique "(copy)" title.
   */
  async function onDuplicateRecentProject(
    proj: Project,
    e: MouseEvent
  ): Promise<void> {
    e.stopPropagation();
    try {
      if (isTauriRuntime()) {
        const duplicate = await commands.duplicateProject(proj.id);
        state.setRecentProjects((rec) =>
          insertDuplicateIntoRecent(rec, proj, duplicate)
        );
        state.notify("success", `Duplicated as ${duplicate.title}`);
      } else {
        const recents = state.recentProjects();
        const title = copyTitleFor(
          proj.title,
          recents.map((p) => p.title)
        );
        const duplicate: Project = { ...proj, id: newUuid(), title };
        state.setRecentProjects((rec) =>
          insertDuplicateIntoRecent(rec, proj, duplicate)
        );
        state.notify("success", `Duplicated as ${title}`);
      }
    } catch (err) {
      state.notify("error", `Duplicate failed: ${String(err)}`);
    }
  }

  /**
   * Reads a project's saved workspace for the transfer file: from the store on
   * the desktop, or from the live signals when the browser preview exports the
   * project currently open (the web fallback has no per-project store rows).
   */
  async function workspaceForExport(
    proj: Project
  ): Promise<ProjectWorkspaceState | null> {
    if (isTauriRuntime()) {
      try {
        return await commands.loadWorkspaceState(proj.id);
      } catch {
        return null;
      }
    }
    if (proj.id !== state.project().id) return null;
    const overrides: ProjectWorkspaceState["spoken_pii_overrides"] = Object.entries(
      state.spokenPiiOverrides()
    ).map(([segment_id, pii_kind]) => ({ segment_id, pii_kind }));
    return {
      project_id: proj.id,
      transcript: state.transcript(),
      tracks: state.tracks(),
      shield_config: state.shieldCfg(),
      beeped_segment_ids: Array.from(state.beepedSegments()),
      cut_spans: state.cutSpans(),
      spoken_pii_overrides: overrides,
      manual_track_ids: Array.from(state.manualTrackIds()),
    };
  }

  /**
   * Exports a project as a portable `tinycut-project` JSON file: the library
   * row plus its saved workspace (transcript, cuts, shield tracks, beeps) in
   * one file, media bytes never included. Importing the file on any machine
   * restores the project under a fresh id.
   */
  async function onExportRecentProject(
    proj: Project,
    e: MouseEvent
  ): Promise<void> {
    e.stopPropagation();
    try {
      const workspace = await workspaceForExport(proj);
      const payload = buildProjectTransfer(proj, workspace);
      const filename = projectTransferFilename(proj.title);
      if (isTauriRuntime()) {
        const picked = await commands.pickSavePath(filename, "json");
        if (!picked) return;
        const saved = await commands.saveTextFile(picked, payload);
        state.notify(
          "success",
          `Exported ${proj.title}${workspace ? " with its workspace" : ""} → ${saved}`
        );
      } else {
        downloadTextWeb(filename, payload);
        state.notify(
          "success",
          `Exported ${proj.title}${workspace ? " with its workspace" : " (project only)"}`
        );
      }
    } catch (err) {
      state.notify("error", `Export failed: ${String(err)}`);
    }
  }

  /**
   * Imports a `tinycut-project` file as a new project: fresh id (never collides
   * with a local row, and the same file imports twice), normalized title, and
   * every field sanitized by the transfer planner. Desktop persists the row and
   * workspace; the browser preview keeps the list entry.
   */
  async function onImportProjectFile(file: File): Promise<void> {
    if (file.size > PROJECT_TRANSFER_MAX_BYTES) {
      state.notify(
        "error",
        `That file is larger than the ${Math.round(PROJECT_TRANSFER_MAX_BYTES / (1024 * 1024))} MiB project import limit.`
      );
      return;
    }
    let raw: string;
    try {
      raw = await file.text();
    } catch (e) {
      state.notify("error", `Could not read the project file: ${String(e)}`);
      return;
    }
    const plan = planProjectTransferImport(raw, newUuid());
    if (!plan.ok || !plan.project) {
      state.notify("error", `Project import failed: ${plan.error ?? "unknown error"}`);
      return;
    }
    const proj = plan.project;
    let workspaceStored = true;
    if (isTauriRuntime()) {
      try {
        await commands.saveProject(proj);
        if (plan.workspace) {
          try {
            await commands.saveWorkspaceState(plan.workspace);
          } catch {
            workspaceStored = false;
          }
        }
      } catch (err) {
        state.notify("error", `Project import failed: ${String(err)}`);
        return;
      }
    }
    state.setRecentProjects((rec) => [proj, ...rec.filter((p) => p.id !== proj.id)]);
    let msg = `Imported ${proj.title}`;
    if (!workspaceStored) msg += " without its saved workspace";
    if (plan.notes.length > 0) msg += ` — ${plan.notes.join(" ")}`;
    state.notify("success", msg);
  }

  async function onDownloadAll(): Promise<void> {
    state.setBusyJob("Downloading default models");
    try {
      if (isTauriRuntime()) {
        const updated = await commands.downloadAllDefaultModels();
        state.setModels(updated);
        state.notify("success", "All default lightweight models downloaded");
      } else {
        state.setModels((prev) =>
          prev.map((m) => ({
            ...m,
            installed: true,
            bytes_on_disk: m.spec.size_bytes,
          }))
        );
        state.notify("success", "Preview: marked all default models ready");
      }
    } catch (e) {
      state.notify("error", `Model download failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  async function onDownloadOne(task: ModelType, name: string): Promise<void> {
    state.setBusyJob(`Downloading ${name}`);
    try {
      if (isTauriRuntime()) {
        const updated = await commands.downloadModel(task);
        state.setModels(updated);
        state.notify("success", `Downloaded ${name}`);
      } else {
        state.setModels((prev) =>
          prev.map((m) =>
            m.spec.task === task
              ? { ...m, installed: true, bytes_on_disk: m.spec.size_bytes }
              : m
          )
        );
        state.notify("success", `Preview: ${name} ready`);
      }
    } catch (e) {
      state.notify("error", `Download failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  async function onDeleteOne(task: ModelType, name: string): Promise<void> {
    try {
      if (isTauriRuntime()) {
        const updated = await commands.deleteModel(task);
        state.setModels(updated);
        state.notify("info", `Removed ${name} from local cache`);
      } else {
        state.setModels((prev) =>
          prev.map((m) =>
            m.spec.task === task
              ? { ...m, installed: false, bytes_on_disk: 0 }
              : m
          )
        );
      }
    } catch (e) {
      state.notify("error", `Remove failed: ${String(e)}`);
    }
  }

  return (
    <>
      <div class="tc-insp-header">
        <div class="tc-insp-header__title">
          <span>Media &amp; Projects</span>
        </div>
        <div class="tc-flex-row tc-gap-1">
          <Show when={isTauriRuntime()}>
            <button aria-label="Reset to built-in TinyCut demo workspace"
              class="tc-btn tc-btn--ghost tc-btn--sm"
              title="Reset to built-in TinyCut demo workspace"
              onClick={() => state.loadDemo()}
            >
              Reset Demo
            </button>
          </Show>
          <button
            class="tc-btn tc-btn--sm"
            title={
              isTauriRuntime()
                ? "Open bundled tinycut_demo.mp4 (falls back to web demo)"
                : "Reload built-in TinyCut YouTube composite demo"
            }
            onClick={() => void onLoadDemo()}
          >
            {isTauriRuntime() ? "Demo Video" : "Load Demo"}
          </button>
        </div>
      </div>

      <div class="tc-insp-body">
        <div class="tc-insp-body--form">
          <div class="tc-dropzone">
            <div class="tc-dropzone__icon">
              <IconUpload />
            </div>
            <div class="tc-dropzone__title">Open Local Video or Audio</div>
            <div class="tc-dropzone__hint">
              Drop video/audio file anywhere or browse · raw 4K stays local
            </div>
            <div class="tc-flex-row tc-w-full">
              <input
                class="tc-input tc-mono tc-grow"
                placeholder="/path/to/street_vlog_4k.mp4"
                value={pathInput()}
                onFocus={() => state.setEditingText(true)}
                onBlur={() => state.setEditingText(false)}
                onInput={(e) => setPathInput(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.isComposing) void onOpenPath();
                }}
              />
              <Show when={isTauriRuntime()}>
                <button class="tc-btn" onClick={() => void onBrowseMedia()}>
                  Browse…
                </button>
              </Show>
              <button class="tc-btn tc-btn--primary" onClick={() => void onOpenPath()}>
                Open
              </button>
            </div>
            <div class="tc-flex-between tc-w-full">
              <span class="tc-form-row__sub tc-flex-row">
                <IconLock />
                Open with NDA Private Lock
              </span>
              <button
                class={
                  openAsNda()
                    ? "tc-switch tc-switch--warn tc-switch--on"
                    : "tc-switch tc-switch--warn"
                }
                role="switch"
                aria-checked={openAsNda()}
                onClick={() => setOpenAsNda(!openAsNda())}
              />
            </div>
          </div>

          {/* Active Media */}
          <div class="tc-group">
            <div class="tc-group__title">Active Media</div>
            <div class="tc-group__card">
              <div class="tc-form-row">
                <span class="tc-form-row__label">Title</span>
                <span class="tc-form-row__sub">{state.project().title}</span>
              </div>
              <div class="tc-form-row">
                <span class="tc-form-row__label">Resolution</span>
                <span class="tc-form-row__sub tc-mono">
                  {state.project().media.width}×{state.project().media.height} ·{" "}
                  {Math.round(safeFrameRate(state.project().media.fps))}fps
                </span>
              </div>
              <div class="tc-form-row">
                <span class="tc-form-row__label">Duration</span>
                <span class="tc-form-row__sub tc-mono">
                  {formatSegTime(state.project().media.duration_ms)}
                </span>
              </div>
              <div class="tc-form-row">
                <span class="tc-form-row__label">Locale</span>
                <select
                  class="tc-select tc-mono"
                  aria-label="Transcription Locale"
                  value={state.project().locale}
                  onFocus={() => state.setEditingText(true)}
                  onBlur={() => state.setEditingText(false)}
                  onChange={(e) => void onChangeLocale(e.currentTarget.value)}
                >
                  <For each={LOCALE_OPTIONS}>
                    {(opt) => <option value={opt.code}>{opt.label}</option>}
                  </For>
                  <Show
                    when={
                      !LOCALE_OPTIONS.some(
                        (o) => o.code === state.project().locale
                      )
                    }
                  >
                    <option value={state.project().locale}>
                      {state.project().locale}
                    </option>
                  </Show>
                </select>
              </div>
            </div>
          </div>

          {/* Local Lightweight AI Models */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Default Lightweight Models</span>
              <div class="tc-flex-row">
                <span class="tc-group__sub tc-mono">
                  {installedCount()}/{state.models().length}
                </span>
                <Show when={installedCount() < state.models().length}>
                  <button
                    class="tc-btn tc-btn--sm"
                    disabled={busy()}
                    onClick={() => void onDownloadAll()}
                  >
                    {busy() ? "Downloading…" : "Download All"}
                  </button>
                </Show>
              </div>
            </div>
            <div class="tc-group__card">
              <For each={state.models()}>
                {(model) => {
                  const sizeStr = () =>
                    formatModelSize(
                      model.installed
                        ? model.bytes_on_disk
                        : model.spec.size_bytes
                    );
                  return (
                    <div class="tc-form-row">
                      <div>
                        <div class="tc-form-row__label">
                          {model.spec.task_label}
                        </div>
                        <div class="tc-form-row__sub tc-mono">
                          {model.spec.display_name} · {sizeStr()} ·{" "}
                          {model.spec.license}
                        </div>
                      </div>
                      <Show
                        when={model.installed}
                        fallback={
                          <button
                            class="tc-btn tc-btn--sm"
                            disabled={busy()}
                            onClick={() =>
                              void onDownloadOne(
                                model.spec.task,
                                model.spec.display_name
                              )
                            }
                          >
                            Download
                          </button>
                        }
                      >
                        <button aria-label="Remove cached model file"
                          class="tc-btn tc-btn--ghost tc-btn--sm"
                          disabled={busy()}
                          title="Remove cached model file"
                          onClick={() =>
                            void onDeleteOne(
                              model.spec.task,
                              model.spec.display_name
                            )
                          }
                        >
                          Ready
                        </button>
                      </Show>
                    </div>
                  );
                }}
              </For>
              <div class="tc-form-row">
                <div>
                  <div class="tc-form-row__label">QR Code Detection</div>
                  <div class="tc-form-row__sub tc-mono">
                    rqrr (Pure Rust) · 0 MB · MIT/Apache-2.0
                  </div>
                </div>
                <span class="tc-form-row__sub tc-mono">Built-in</span>
              </div>
            </div>
          </div>

          {/* Privacy Firewall */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Privacy Firewall</span>
              <Show
                when={state.project().is_nda_private}
                fallback={<span class="tc-group__sub">Local Default</span>}
              >
                <span class="tc-privacy-btn__nda">
                  <IconLock />
                  NDA Locked
                </span>
              </Show>
            </div>
            <div class="tc-group__card">
              <div class="tc-form-row">
                <div>
                  <div class="tc-form-row__label">
                    Model improvement feedback (opt-in)
                  </div>
                  <div class="tc-form-row__sub">
                    {state.project().is_nda_private
                      ? "Blocked while NDA Lock is active."
                      : state.optInTelemetry()
                        ? "Opted in — PII-scrubbed manual corrections are queued locally."
                        : "Opted out — manual edits stay 100% local and are never collected."}
                  </div>
                </div>
                <button
                  class={
                    state.canCollectFeedback()
                      ? "tc-switch tc-switch--on"
                      : "tc-switch"
                  }
                  disabled={state.project().is_nda_private}
                  role="switch"
                  aria-checked={state.canCollectFeedback()}
                  onClick={() =>
                    void state.setTelemetryOptIn(!state.optInTelemetry())
                  }
                />
              </div>

              <div class="tc-form-row">
                <div>
                  <div class="tc-form-row__label">Local feedback queue</div>
                  <div class="tc-form-row__sub tc-mono">
                    {state.pendingFeedbackCount()} anonymized correction(s) · zero raw media
                  </div>
                </div>
                <div class="tc-flex-row tc-gap-1">
                  <Show when={state.recentFeedback().length > 0}>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        setShowFeedbackAudit(!showFeedbackAudit())
                      }
                    >
                      {showFeedbackAudit() ? "Hide" : "Inspect"}
                    </button>
                  </Show>
                  <button aria-label="Erase all locally queued opt-in feedback"
                    class="tc-btn tc-btn--ghost tc-btn--sm"
                    disabled={state.pendingFeedbackCount() === 0}
                    title="Erase all locally queued opt-in feedback"
                    onClick={() => void state.clearCollectedFeedback()}
                  >
                    Clear
                  </button>
                </div>
              </div>

              <Show
                when={showFeedbackAudit() && state.recentFeedback().length > 0}
              >
                <div class="tc-feedback-audit">
                  <For each={state.recentFeedback().slice(0, 8)}>
                    {(item) => (
                      <div class="tc-feedback-audit__row tc-mono">
                        <span class="tc-feedback-audit__tag">
                          {item.feature} · {item.correction}
                        </span>
                        <span class="tc-muted">
                          {item.machine_label ?? "∅"} → {item.user_label ?? "∅"}
                        </span>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </div>

          <div class="tc-group__title">
            <span>Recent Projects</span>
            <div class="tc-flex-row tc-gap-1">
              <span class="tc-group__sub tc-mono">
                {state.recentProjects().length}
              </span>
              <button
                class="tc-btn tc-btn--ghost tc-btn--sm"
                title="Import a project from a tinycut-project JSON file"
                onClick={() => importProjectInput?.click()}
              >
                Import…
              </button>
              <input
                ref={importProjectInput}
                type="file"
                accept=".json,application/json"
                style="display:none"
                aria-label="Import a project from a tinycut-project JSON file"
                onChange={(e) => {
                  const file = e.currentTarget.files?.[0];
                  e.currentTarget.value = "";
                  if (file) void onImportProjectFile(file);
                }}
              />
            </div>
          </div>
        </div>

        <div class="tc-insp-body--list">
          <For each={state.recentProjects()}>
            {(proj) => {
              const isCur = () => proj.id === state.project().id;
              const isDemoProj = () => proj.media.path === DEMO_MEDIA_PATH;
              return (
                <div
                  class={isCur() ? "tc-row tc-row--active" : "tc-row"}
                  onClick={async () => {
                    await state.loadProjectWorkspace(proj);
                    // Only claim the switch when it actually happened — a
                    // blocked one (unsaved edits not safely on disk) already
                    // announced itself with a "Save & switch" retry, and the
                    // path input still names the project on screen.
                    if (state.project().id !== proj.id) return;
                    setPathInput(proj.media.path);
                    state.notify("info", `Switched to ${proj.title}`);
                  }}
                >
                  <div class="tc-flex-between">
                    <div>
                      <div>{proj.title}</div>
                      <div class="tc-form-row__sub tc-mono">
                        {proj.media.width}×{proj.media.height} ·{" "}
                        {formatSegTime(proj.media.duration_ms)}
                      </div>
                    </div>
                    <div class="tc-flex-row tc-gap-1">
                      <Show when={proj.is_nda_private}>
                        <span class="tc-privacy-btn__nda">
                          <IconLock />
                        </span>
                      </Show>
                      <button
                        class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                        title={`Export ${proj.title} to a portable project file`}
                        aria-label={`Export ${proj.title} to a portable project file`}
                        onClick={(e) => void onExportRecentProject(proj, e)}
                      >
                        <IconExport />
                      </button>
                      <Show when={!isDemoProj()}>
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          title={`Duplicate ${proj.title}`}
                          aria-label={`Duplicate ${proj.title}`}
                          onClick={(e) => void onDuplicateRecentProject(proj, e)}
                        >
                          <IconDuplicate />
                        </button>
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
                          title={`Remove ${proj.title}`}
                          aria-label={`Remove ${proj.title}`}
                          onClick={(e) => void onDeleteRecentProject(proj, e)}
                        >
                          <IconClose />
                        </button>
                      </Show>
                    </div>
                  </div>
                </div>
              );
            }}
          </For>
        </div>
      </div>
    </>
  );
};
