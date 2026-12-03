import { For, Show, createEffect, createSignal, type Component } from "solid-js";
import type { ModelType, Project } from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import { formatSegTime } from "../domainExt";
import { DEMO_MEDIA_PATH, useStudio } from "../state";
import { IconClose, IconLock, IconUpload } from "./Icons";

const LOCALE_OPTIONS: { code: string; label: string }[] = [
  { code: "en-US", label: "en-US · English (US)" },
  { code: "en-GB", label: "en-GB · English (UK)" },
  { code: "en-AU", label: "en-AU · English (Australia)" },
  { code: "en-CA", label: "en-CA · English (Canada)" },
  { code: "vi-VN", label: "vi-VN · Vietnamese (Vietnam)" },
  { code: "ja-JP", label: "ja-JP · Japanese (Japan)" },
  { code: "ko-KR", label: "ko-KR · Korean (Korea)" },
  { code: "es-ES", label: "es-ES · Spanish" },
  { code: "fr-FR", label: "fr-FR · French" },
  { code: "de-DE", label: "de-DE · German" },
];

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
    state.project().is_nda_private
  );
  const [showFeedbackAudit, setShowFeedbackAudit] = createSignal(false);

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

  async function onDeleteRecentProject(
    proj: Project,
    e: MouseEvent
  ): Promise<void> {
    e.stopPropagation();
    const wasCurrent = proj.id === state.project().id;
    try {
      let updated: Project[];
      if (isTauriRuntime()) {
        updated = await commands.deleteProject(proj.id);
      } else {
        updated = state.recentProjects().filter((p) => p.id !== proj.id);
      }
      state.setRecentProjects(updated);
      state.notify("info", `Removed ${proj.title} from recent projects`);
      if (wasCurrent) {
        if (updated.length > 0) {
          setPathInput(updated[0].media.path);
          void state.loadProjectWorkspace(updated[0]);
        } else {
          state.loadDemo();
        }
      }
    } catch (err) {
      state.notify("error", `Delete project failed: ${String(err)}`);
    }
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
            <button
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
                  {Math.round(state.project().media.fps)}fps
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
                        <button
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
                  <button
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
            <span class="tc-group__sub tc-mono">
              {state.recentProjects().length}
            </span>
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
                  onClick={() => {
                    setPathInput(proj.media.path);
                    void state.loadProjectWorkspace(proj);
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
                      <Show when={!isDemoProj()}>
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
