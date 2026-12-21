import { For, Show, createEffect, createMemo, createSignal, onCleanup, type Component } from "solid-js";
import type { Project } from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  formatSegTime,
  HISTORY_PANEL_SHORTCUT,
  normalizeProjectTitle,
  resolveHistoryAffordance,
  resolveSaveIndicator,
  safeFrameRate,
} from "../domainExt";
import { useStudio } from "../state";
import {
  IconBrand,
  IconCheck,
  IconChevronDown,
  IconEdit,
  IconExport,
  IconHistory,
  IconLock,
  IconMoon,
  IconPlay,
  IconPlus,
  IconRedo,
  IconSun,
  IconUndo,
} from "./Icons";

export const StudioBar: Component = () => {
  const state = useStudio();

  // The Undo / Redo buttons name the step they revert, so a toolbar with ten
  // different edits behind it still says what Ctrl+Z is about to take back
  // instead of the anonymous "Undo".
  const undoAffordance = createMemo(() =>
    resolveHistoryAffordance({
      direction: "undo",
      label: state.undoStack().at(-1)?.label,
      depth: state.undoStack().length,
    })
  );
  const redoAffordance = createMemo(() =>
    resolveHistoryAffordance({
      direction: "redo",
      label: state.redoStack().at(-1)?.label,
      depth: state.redoStack().length,
    })
  );

  // The panel is the whole stack in one view, so its button says how deep the
  // history runs instead of hiding that behind two arrow buttons.
  const historyDepth = () => state.undoStack().length + state.redoStack().length;
  const historyAffordance = (): { ariaLabel: string; title: string } => {
    const base = `Edit history (${HISTORY_PANEL_SHORTCUT})`;
    if (historyDepth() === 0) {
      return { ariaLabel: base, title: `${base} — no edits recorded yet` };
    }
    return {
      ariaLabel: base,
      title: `${base} — ${historyDepth()} recorded step${
        historyDepth() === 1 ? "" : "s"
      }, ${state.redoStack().length} to redo`,
    };
  };

  const resLabel = () => {
    const w = state.project().media.width;
    if (w >= 3840) return "4K";
    if (w >= 1920) return "1080p";
    if (w > 0) return "HD";
    return "Audio";
  };

  // The "Saved 3 min ago" label has to age on its own; a 20 s tick is far below
  // what a human reads as "just now" turning stale, and it only runs when there
  // is a real store to age against.
  const hasLocalStore = isTauriRuntime() && !state.isDemoMedia();
  const [nowMs, setNowMs] = createSignal<number>(Date.now());
  createEffect(() => {
    if (!hasLocalStore) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 20_000);
    onCleanup(() => window.clearInterval(timer));
  });

  // One resolver feeds the dot colour, the visible label, the tooltip and the
  // accessible name, so the pill can never claim a save that did not happen.
  const saveIndicator = createMemo(() =>
    resolveSaveIndicator({
      state: state.saveState(),
      autoSaveEnabled: state.settings().autoSaveWorkspace,
      desktop: hasLocalStore,
      consecutiveFailures: state.saveFailures(),
      retryInMs: state.saveRetryInMs(),
      // The store's own words, so a wedged disk says "disk full" instead of
      // making the user guess.
      lastError: state.saveError(),
      lastSavedAt: state.lastSavedAt(),
      nowMs: nowMs(),
    })
  );

  const modeTitle = () => {
    switch (state.mode()) {
      case "media":
        return "Media & Projects";
      case "subtitles":
        return "Subtitles & 3-Way Diff";
      case "shield":
        return "Visual Privacy Shield";
      case "glossary":
        return "Personal Glossary";
      case "settings":
        return "Settings";
    }
  };

  function persistProject(updated: Project): void {
    state.setProject(updated);
    state.setRecentProjects((rec) =>
      rec.map((p) => (p.id === updated.id ? updated : p))
    );
    if (isTauriRuntime() && !state.isDemoMedia()) {
      void commands.saveProject(updated).catch(() => {});
    }
  }

  // Inline rename inside the project popover: the title seeds the export
  // filenames, so it used to be fixed at import time. Enter or Save commits,
  // Escape cancels, and closing the popover always leaves rename mode.
  const [renamingProject, setRenamingProject] = createSignal(false);
  const [renameDraft, setRenameDraft] = createSignal("");
  createEffect(() => {
    if (!state.showProjectMenu()) setRenamingProject(false);
  });

  const renamePreview = () =>
    normalizeProjectTitle(renameDraft(), state.project().title);

  function startProjectRename(): void {
    setRenameDraft(state.project().title);
    setRenamingProject(true);
  }

  function commitProjectRename(): void {
    const current = state.project();
    const next = renamePreview();
    setRenamingProject(false);
    if (next === current.title) return;
    persistProject({ ...current, title: next });
    state.notify("success", `Renamed project to “${next}”`);
  }

  return (
    <>
      <header class="tc-bar" data-tauri-drag-region="true">
        {/* Left Floating Liquid Glass Capsule: Brand + Project Menu */}
        <div class="tc-capsule tc-glass">
          <div class="tc-brand">
            <div class="tc-brand__mark">
              <IconBrand />
            </div>
            <span>TinyCut</span>
          </div>
          <div class="tc-sep-v" />
          <button aria-label="Switch project or import media"
            class="tc-proj-trigger"
            title="Switch project or import media"
            onClick={() => {
              const next = !state.showProjectMenu();
              state.closeOverlays();
              state.setShowProjectMenu(next);
            }}
          >
            <span class="tc-proj-trigger__name">{state.project().title}</span>
            <span class="tc-proj-trigger__meta tc-mono">
              {resLabel()} · {Math.round(safeFrameRate(state.project().media.fps))}fps
            </span>
            <span class="tc-muted">
              <IconChevronDown />
            </span>
          </button>
          {/* Save state, beside the project it describes. A failed autosave used
              to be a silent amber dot; now it says so and offers the way out. */}
          <button
            class={`tc-save-pill tc-save-pill--${saveIndicator().tone}`}
            title={saveIndicator().title}
            aria-label={saveIndicator().ariaLabel}
            disabled={!saveIndicator().interactive}
            onClick={() => {
              void state.persistWorkspaceNow(false);
            }}
          >
            <span class="tc-save-pill__dot" />
            <span class="tc-save-pill__label">{saveIndicator().label}</span>
          </button>
        </div>

        {/* Center: Quiet Current Mode Title */}
        <div class="tc-bar__center">
          <span>{modeTitle()}</span>
        </div>

        {/* Right Floating Liquid Glass Capsule */}
        <div class="tc-capsule tc-glass">
          <button aria-label="Inference & Privacy Posture"
            class="tc-privacy-btn"
            title="Inference & Privacy Posture"
            onClick={() => {
              const next = !state.showPrivacyMenu();
              state.closeOverlays();
              state.setShowPrivacyMenu(next);
            }}
          >
            <span
              class={
                state.project().inference_mode === "cloud_boost" &&
                !state.project().is_nda_private
                  ? "tc-privacy-btn__dot tc-privacy-btn__dot--cloud"
                  : "tc-privacy-btn__dot"
              }
            />
            <span>
              {state.project().inference_mode === "cloud_boost" &&
              !state.project().is_nda_private
                ? "Cloud Boost"
                : "Local"}
            </span>
            <Show when={state.project().is_nda_private}>
              <span class="tc-privacy-btn__nda">
                ·<IconLock />
                NDA
              </span>
            </Show>
            <span class="tc-muted">
              <IconChevronDown />
            </span>
          </button>

          <div class="tc-sep-v" />

          <button aria-label={undoAffordance().ariaLabel}
            class="tc-btn tc-btn--ghost tc-btn--icon"
            disabled={state.undoStack().length === 0}
            title={undoAffordance().title}
            onClick={() => state.undo()}
          >
            <IconUndo />
          </button>
          <button aria-label={redoAffordance().ariaLabel}
            class="tc-btn tc-btn--ghost tc-btn--icon"
            disabled={state.redoStack().length === 0}
            title={redoAffordance().title}
            onClick={() => state.redo()}
          >
            <IconRedo />
          </button>
          <button
            aria-label={historyAffordance().ariaLabel}
            class="tc-btn tc-btn--ghost tc-btn--icon"
            disabled={historyDepth() === 0}
            title={historyAffordance().title}
            onClick={() => {
              const cur = state.showHistorySheet();
              state.closeOverlays();
              state.setShowHistorySheet(!cur);
            }}
          >
            <IconHistory />
          </button>

          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            title={
              state.theme() === "light"
                ? "Switch to Dark Theme (Ctrl/⌘+Shift+L)"
                : "Switch to Light Theme (Ctrl/⌘+Shift+L)"
            }
            onClick={() => state.toggleTheme()}
          >
            <Show when={state.theme() === "light"} fallback={<IconSun />}>
              <IconMoon />
            </Show>
          </button>

          <div class="tc-sep-v" />

          <button aria-label="Export Subtitles & Video (Ctrl/⌘+E)"
            class="tc-btn tc-btn--primary"
            title="Export Subtitles & Video (Ctrl/⌘+E)"
            onClick={() => {
              state.closeOverlays();
              state.setShowExportDrawer(true);
            }}
          >
            <IconExport />
            Export
          </button>
        </div>
      </header>

      {/* Project Switcher Glass Popover */}
      <Show when={state.showProjectMenu()}>
        <div
          class="tc-click-away"
          onClick={() => state.setShowProjectMenu(false)}
        />
        <div class="tc-popover tc-popover--project tc-glass-thick">
          <Show
            when={renamingProject()}
            fallback={<>
          <div class="tc-popover__heading">Recent Projects</div>
          <For each={state.recentProjects()}>
            {(proj) => {
              const isCur = () => proj.id === state.project().id;
              return (
                <button
                  class={
                    isCur()
                      ? "tc-popover__item tc-popover__item--active"
                      : "tc-popover__item"
                  }
                  onClick={async () => {
                    await state.loadProjectWorkspace(proj);
                    state.setShowProjectMenu(false);
                    // The switch can be blocked (unsaved edits not safely on
                    // disk); the block notice already said so, so only claim
                    // success when the project actually changed.
                    if (state.project().id === proj.id) {
                      state.notify("info", `Opened ${proj.title}`);
                    }
                  }}
                >
                  <div>
                    <div>{proj.title}</div>
                    <div class="tc-mono tc-muted">
                      {proj.media.width}×{proj.media.height} ·{" "}
                      {formatSegTime(proj.media.duration_ms)}
                    </div>
                  </div>
                  <Show when={proj.is_nda_private}>
                    <span class="tc-privacy-btn__nda">
                      <IconLock />
                    </span>
                  </Show>
                </button>
              );
            }}
          </For>
          <div class="tc-popover__sep" />
          <button
            class="tc-popover__item"
            onClick={() => startProjectRename()}
          >
            <span class="tc-flex-row">
              <IconEdit />
              Rename project…
            </span>
            <span class="tc-muted">
              {state.project().title}
            </span>
          </button>
          <button
            class="tc-popover__item"
            onClick={() => {
              state.setMode("media");
              state.setShowProjectMenu(false);
            }}
          >
            <span class="tc-flex-row">
              <IconPlus />
              Import local media…
            </span>
            <span class="tc-kbd">⌘O</span>
          </button>
          <button
            class="tc-popover__item"
            onClick={() => {
              state.loadDemo();
              state.setShowProjectMenu(false);
            }}
          >
            <span class="tc-flex-row">
              <IconPlay />
              Reload TinyCut Demo
            </span>
          </button>
            </>}
          >
            <div class="tc-popover__heading">Rename Project</div>
            <div class="tc-popover__rename">
              <input
                class="tc-search-input"
                type="text"
                aria-label="Project title"
                placeholder="Project title"
                maxlength="200"
                value={renameDraft()}
                ref={(el) => {
                  // The popover is not a focus trap, so pull focus (and select
                  // the old title) as soon as the rename form mounts.
                  queueMicrotask(() => {
                    el.focus();
                    el.select();
                  });
                }}
                onInput={(e) => setRenameDraft(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.isComposing) {
                    e.preventDefault();
                    e.stopPropagation();
                    commitProjectRename();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    e.stopPropagation();
                    setRenamingProject(false);
                  }
                }}
              />
              <div class="tc-flex-row tc-gap-1">
                <button
                  class="tc-btn tc-btn--primary tc-btn--sm"
                  disabled={renamePreview() === state.project().title}
                  onClick={() => commitProjectRename()}
                >
                  Rename
                </button>
                <button
                  class="tc-btn tc-btn--ghost tc-btn--sm"
                  onClick={() => setRenamingProject(false)}
                >
                  Cancel
                </button>
              </div>
              <div class="tc-form-row__sub">
                The title also seeds export filenames
                {renamePreview() !== state.project().title
                  ? ` — exports will start with “${renamePreview()}”.`
                  : "."}
              </div>
            </div>
          </Show>
        </div>
      </Show>

      {/* Consolidated Privacy & Inference Glass Popover */}
      <Show when={state.showPrivacyMenu()}>
        <div
          class="tc-click-away"
          onClick={() => state.setShowPrivacyMenu(false)}
        />
        <div class="tc-popover tc-popover--privacy tc-glass-thick">
          <div class="tc-popover__heading">Inference Mode</div>

          <button
            class={
              state.project().inference_mode === "local"
                ? "tc-popover__item tc-popover__item--active"
                : "tc-popover__item"
            }
            onClick={() => {
              persistProject({ ...state.project(), inference_mode: "local" });
              state.notify("success", "Switched to Local (100% offline)");
            }}
          >
            <div>
              <div>Local On-Device</div>
              <div class="tc-form-row__sub">
                Whisper + Qwen + ONNX. Zero internet required.
              </div>
            </div>
            <Show when={state.project().inference_mode === "local"}>
              <IconCheck />
            </Show>
          </button>

          <button
            class={
              state.project().inference_mode === "cloud_boost" &&
              !state.project().is_nda_private &&
              !state.settings().disableCloudBoostGlobally
                ? "tc-popover__item tc-popover__item--active"
                : "tc-popover__item"
            }
            disabled={
              state.project().is_nda_private ||
              state.settings().disableCloudBoostGlobally
            }
            onClick={() => {
              if (
                state.project().is_nda_private ||
                state.settings().disableCloudBoostGlobally
              ) {
                return;
              }
              persistProject({
                ...state.project(),
                inference_mode: "cloud_boost",
              });
              state.notify("info", "Cloud Boost ready (proxy-only offload)");
            }}
          >
            <div>
              <div>Cloud Boost (Pro)</div>
              <div class="tc-form-row__sub">
                {state.project().is_nda_private
                  ? "Blocked while NDA Privacy Lock is enabled."
                  : state.settings().disableCloudBoostGlobally
                    ? "Disabled globally in Settings."
                    : "Uploads compact Opus/720p proxy only; raw 4K stays local."}
              </div>
            </div>
            <Show
              when={
                state.project().inference_mode === "cloud_boost" &&
                !state.project().is_nda_private &&
                !state.settings().disableCloudBoostGlobally
              }
            >
              <IconCheck />
            </Show>
          </button>

          <div class="tc-popover__sep" />

          <div class="tc-form-row">
            <div>
              <div class="tc-form-row__label">
                <IconLock />
                NDA Privacy Lock
              </div>
              <div class="tc-form-row__sub">
                Blocks Cloud Boost &amp; all telemetry
              </div>
            </div>
            <button
              class={
                state.project().is_nda_private
                  ? "tc-switch tc-switch--warn tc-switch--on"
                  : "tc-switch tc-switch--warn"
              }
              role="switch"
              aria-checked={state.project().is_nda_private}
              onClick={() => {
                const cur = state.project();
                const nextNda = !cur.is_nda_private;
                const updated: Project = {
                  ...cur,
                  is_nda_private: nextNda,
                  inference_mode: nextNda ? "local" : cur.inference_mode,
                };
                if (nextNda) {
                  state.notify(
                    "warning",
                    "NDA Lock ON — Cloud Boost & telemetry blocked for this project"
                  );
                } else {
                  state.notify("info", "NDA Lock disabled");
                }
                persistProject(updated);
              }}
            />
          </div>

          <div class="tc-popover__sep" />

          <div class="tc-form-row">
            <div>
              <div class="tc-form-row__label">Model improvement feedback</div>
              <div class="tc-form-row__sub">
                {state.project().is_nda_private
                  ? "Blocked while NDA Privacy Lock is ON."
                  : state.optInTelemetry()
                    ? `Opted in · ${state.pendingFeedbackCount()} anonymized fix(es) queued`
                    : "Opted out · manual edits are never collected"}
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
        </div>
      </Show>
    </>
  );
};
