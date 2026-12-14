import {
  For,
  Show,
  createMemo,
  createSignal,
  onMount,
  type Component,
  type JSX,
} from "solid-js";
import type {
  AudioRedactMode,
  BackendConnectionReport,
  BlurStyle,
  ModelType,
  Project,
  ShieldConfig,
} from "../bindings";
import { commands, isTauriRuntime } from "../bridge";
import {
  EXPORT_FORMATS,
  LOCALE_OPTIONS,
  UI_TEXT_SCALE_STEPS,
  uiTextScalePercent,
  type ExportFormat,
  type StageHudMode,
} from "../settings";
import { useStudio } from "../state";
import {
  resolveModelIntegrityBadge,
  resolveModelIntegrityNotice,
  summarizeModelIntegrity,
  describeBackendConnection,
} from "../domainExt";
import {
  IconArrowLeft,
  IconClose,
  IconCpu,
  IconEdit,
  IconEye,
  IconGlossary,
  IconKeyboard,
  IconLock,
  IconRotateCcw,
  IconScissors,
  IconSearch,
  IconSettings,
  IconShield,
  IconSliders,
  IconSubtitles,
  IconWave,
} from "./Icons";

type SettingsCategoryId =
  | "all"
  | "general"
  | "interface"
  | "privacy"
  | "subtitles"
  | "spoken_pii"
  | "shield"
  | "autocut"
  | "timeline"
  | "export"
  | "models";

interface CategoryDef {
  id: SettingsCategoryId;
  label: string;
  subtitle: string;
  icon: () => JSX.Element;
}

const CATEGORIES: CategoryDef[] = [
  {
    id: "all",
    label: "All Settings",
    subtitle: "Browse or search every Studio option and feature toggle",
    icon: () => <IconSettings />,
  },
  {
    id: "general",
    label: "General & Workspace",
    subtitle: "Theme, auto-save, keyboard shortcuts, notifications, and chrome",
    icon: () => <IconSliders />,
  },
  {
    id: "interface",
    label: "Stage & Overlays",
    subtitle: "Blur masks, bounding boxes, Zero-Leak margins, HUD, and diffs",
    icon: () => <IconEye />,
  },
  {
    id: "privacy",
    label: "Privacy & Firewall",
    subtitle: "NDA lock, Cloud Boost kill-switch, and opt-in telemetry queue",
    icon: () => <IconLock />,
  },
  {
    id: "subtitles",
    label: "Subtitles, ASR & LLM",
    subtitle: "Locale, Qwen cleanup, Personal Glossary, fillers, and suggestions",
    icon: () => <IconSubtitles />,
  },
  {
    id: "spoken_pii",
    label: "Spoken PII & Audio",
    subtitle: "Per-category PII detectors, censor beep/mute, and live preview mute",
    icon: () => <IconWave />,
  },
  {
    id: "shield",
    label: "Visual Privacy Shield",
    subtitle: "ONNX object detectors, blur style, padding, and Creator Whitelist",
    icon: () => <IconShield />,
  },
  {
    id: "autocut",
    label: "Smart Auto-Cut",
    subtitle: "Silence threshold, repeated take detection, and playback skip",
    icon: () => <IconScissors />,
  },
  {
    id: "timeline",
    label: "Timeline & Playback",
    subtitle: "Speed, frame snap, zoom, waveform, and individual lane visibility",
    icon: () => <IconGlossary />,
  },
  {
    id: "export",
    label: "Export & Rendering",
    subtitle: "Default subtitle format, filler stripping, speaker tags, line wrap",
    icon: () => <IconEdit />,
  },
  {
    id: "models",
    label: "Models & Storage",
    subtitle: "Background proxy/waveform workers and local AI model cache",
    icon: () => <IconCpu />,
  },
];

function formatBytes(bytes: number): string {
  if (bytes >= 1_000_000_000) return `${(bytes / 1_000_000_000).toFixed(2)} GB`;
  if (bytes >= 1_000_000) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  if (bytes >= 1_000) return `${Math.round(bytes / 1_000)} KB`;
  return `${bytes} B`;
}

export const SettingsPage: Component = () => {
  const state = useStudio();
  const [activeCat, setActiveCat] = createSignal<SettingsCategoryId>("all");
  const [query, setQuery] = createSignal("");
  const [showFeedbackAudit, setShowFeedbackAudit] = createSignal(false);

  const s = () => state.settings();
  const q = () => query().trim().toLowerCase();
  const busy = () => state.busyJob() !== null;

  const matchesQuery = (...parts: string[]): boolean => {
    const needle = q();
    if (!needle) return true;
    return parts.some((p) => p.toLowerCase().includes(needle));
  };

  /** Desktop-only: measures the on-disk preview proxy cache when Settings opens. */
  onMount(() => {
    void state.refreshPreviewCacheUsage();
  });

  const [clearingCache, setClearingCache] = createSignal(false);

  /** What the cache row says: footprint when known, an honest note in the browser demo. */
  const previewCacheLabel = (): string => {
    if (!isTauriRuntime()) {
      return "Preview proxies are a desktop-only disk cache — nothing to free in the browser demo";
    }
    const usage = state.previewCacheUsage();
    if (!usage) return "Checking the on-disk preview proxy cache…";
    if (usage.proxy_files === 0 && usage.temp_files === 0) {
      return "No cached preview proxies on disk — they are created automatically as clips are opened";
    }
    return `${state.describePreviewCacheUsage(usage)} — cached proxies speed up reopening clips and rebuild automatically after clearing`;
  };

  const clearPreviewCacheNow = (): void => {
    if (clearingCache()) return;
    setClearingCache(true);
    void state.clearPreviewCache().finally(() => setClearingCache(false));
  };

  const showSection = (cat: Exclude<SettingsCategoryId, "all">, keywords: string): boolean => {
    if (q()) {
      return matchesQuery(cat, keywords);
    }
    return activeCat() === "all" || activeCat() === cat;
  };

  /**
   * Title of the project the resume-session pointer names, so the toggle can say
   * what it will actually reopen instead of promising something abstract. Empty
   * when nothing is remembered, the pointer is stale, or resume is off.
   */
  const lastSessionLabel = (): string => {
    if (!s().restoreLastSession) return "";
    const id = s().lastProjectId;
    if (!id) return "";
    return state.recentProjects().find((p) => p.id === id)?.title ?? "";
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

  function updateActiveShield(updater: (c: ShieldConfig) => ShieldConfig): void {
    const nextCfg = updater(state.shieldCfg());
    state.setShieldCfg(nextCfg);
    state.setDirty(true);
    state.updateSettings({ defaultShieldConfig: nextCfg });
  }

  function applyStrictMinimalPreset(): void {
    state.updateSettings({
      disableCloudBoostGlobally: true,
      defaultNdaPrivate: true,
      defaultShowMasks: false,
      defaultShowZeroLeakMargin: false,
      defaultShowSubtitlesOverlay: false,
      defaultShowDiffs: false,
      showTrackBoxes: false,
      showTrackActionPill: false,
      stageHudMode: "hidden",
      autoFollowPlayhead: false,
      enableLlmCleanup: false,
      enableGlossaryInjection: false,
      enableFillerDetection: false,
      enableGlossarySuggestions: false,
      enableSpokenPiiDetection: false,
      enableFaceWhitelist: false,
      enableSilenceDetection: false,
      enableBadTakeDetection: false,
      showSilenceHints: false,
      showTimelinePiiPins: false,
      enablePreviewProxy: false,
      enableWaveformExtraction: false,
      defaultShieldConfig: {
        ...state.shieldCfg(),
        detect_plates: false,
        detect_faces: false,
        detect_screen_pii: false,
        detect_qr: false,
      },
    });
    state.setShowMasks(false);
    state.setShowZeroLeakMargin(false);
    state.setShowSubtitlesOverlay(false);
    state.setShowDiffs(false);
    state.setShieldCfg((c) => ({
      ...c,
      detect_plates: false,
      detect_faces: false,
      detect_screen_pii: false,
      detect_qr: false,
    }));
    if (state.optInTelemetry()) {
      void state.setTelemetryOptIn(false);
    }
    state.notify(
      "warning",
      "Strict Minimal Mode — AI detectors, Cloud Boost, telemetry & overlays disabled"
    );
  }

  function applyFullStudioPreset(): void {
    state.resetAllSettings();
    state.notify("success", "Full AI Studio defaults restored");
  }

  const installedModelsCount = createMemo(
    () => state.models().filter((m) => m.installed).length
  );
  const installedDiskBytes = createMemo(() =>
    state
      .models()
      .filter((m) => m.installed)
      .reduce((acc, m) => acc + (m.bytes_on_disk || m.spec.size_bytes), 0)
  );
  const integritySummary = createMemo(() =>
    summarizeModelIntegrity(Object.values(state.modelIntegrity()))
  );
  const corruptModelCount = createMemo(() => integritySummary().corrupted);

  /**
   * Last `GET /v1/version` probe verdict, or `null` before the first check. Kept in component
   * state on purpose: the probe is a read-only diagnostic, never project data.
   */
  const [backendReport, setBackendReport] = createSignal<BackendConnectionReport | null>(null);

  /**
   * Probes the configured `/v1` backend and reports whether it is reachable and speaks the
   * protocol version this build implements — the user-visible face of the contract's
   * compatibility gate, so a foreign or missing backend is one click away from being explained
   * instead of surfacing later as a confusing per-job failure.
   */
  async function onCheckBackendConnection(): Promise<void> {
    state.setBusyJob("Checking backend connection");
    try {
      if (!isTauriRuntime()) {
        state.notify(
          "info",
          "Preview build: backend connection check needs the desktop app"
        );
        return;
      }
      const report = await commands.checkBackendConnection();
      setBackendReport(report);
      const notice = describeBackendConnection(report);
      state.notify(notice.tone, notice.message);
    } catch (e) {
      state.notify("error", `Backend connection check failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  /**
   * Hash-checks every cached weights file against the digest its catalog entry pins, so a
   * download cut short by a full disk (or a bit-rotted cache) shows up here instead of later
   * as an opaque model-load failure.
   */
  async function onVerifyIntegrity(): Promise<void> {
    state.setBusyJob("Verifying model digests");
    try {
      if (!isTauriRuntime()) {
        state.notify(
          "info",
          "Preview build: model digest verification needs the desktop app"
        );
        return;
      }
      const reports = await commands.verifyModelIntegrity();
      const keyed: Record<string, (typeof reports)[number]> = {};
      for (const report of reports) {
        keyed[report.task] = report;
      }
      state.setModelIntegrity(keyed);
      const notice = resolveModelIntegrityNotice(summarizeModelIntegrity(reports));
      state.notify(notice.tone, notice.message);
    } catch (e) {
      state.notify("error", `Model integrity check failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
    }
  }

  /** Drops one row's verdict so a stale chip never outlives the file it described. */
  function forgetIntegrityFor(task: string): void {
    state.setModelIntegrity((prev) => {
      if (!(task in prev)) return prev;
      const next = { ...prev };
      delete next[task];
      return next;
    });
  }

  /**
   * Pulls the latest `/v1/models/manifest` from the configured API into the local cache,
   * so the next download merges the backend's promoted releases onto the built-in catalog.
   * Purely optional: with no cached manifest the pinned defaults stay authoritative.
   */
  async function onRefreshCatalog(): Promise<void> {
    state.setBusyJob("Refreshing model catalog");
    try {
      if (!isTauriRuntime()) {
        state.notify(
          "info",
          "Preview build: model catalog refresh needs the desktop app"
        );
        return;
      }
      const manifest = await commands.refreshModelManifest();
      state.notify(
        "success",
        `Model catalog updated — downloads now use ${manifest.models.length} backend-pinned release(s)`
      );
    } catch (e) {
      state.notify("error", `Model catalog refresh failed: ${String(e)}`);
    } finally {
      state.clearBusyJob();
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
        // The re-downloaded bytes were never covered by the previous sweep, so retire its
        // verdict for this row instead of leaving a stale chip next to fresh weights.
        forgetIntegrityFor(task);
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
        forgetIntegrityFor(task);
        state.notify("info", `Removed ${name} from local cache`);
      } else {
        state.setModels((prev) =>
          prev.map((m) =>
            m.spec.task === task ? { ...m, installed: false, bytes_on_disk: 0 } : m
          )
        );
        state.notify("info", `Removed ${name} from cache`);
      }
    } catch (e) {
      state.notify("error", `Remove failed: ${String(e)}`);
    }
  }

  const SwitchRow: Component<{
    title: string;
    desc: string;
    checked: boolean;
    disabled?: boolean;
    warn?: boolean;
    keywords?: string;
    onToggle: (next: boolean) => void;
  }> = (props) => (
    <Show when={matchesQuery(props.title, props.desc, props.keywords ?? "")}>
      <div class="tc-form-row">
        <div class="tc-settings-row__info">
          <div class="tc-form-row__label">{props.title}</div>
          <div class="tc-form-row__sub">{props.desc}</div>
        </div>
        <button
          class={[
            "tc-switch",
            props.warn ? "tc-switch--warn" : "",
            props.checked ? "tc-switch--on" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          role="switch"
          aria-label={props.title}
          aria-checked={props.checked}
          disabled={props.disabled}
          onClick={() => props.onToggle(!props.checked)}
        />
      </div>
    </Show>
  );

  const StepperRow: Component<{
    title: string;
    desc: string;
    valueText: string;
    keywords?: string;
    onDec: () => void;
    onInc: () => void;
  }> = (props) => (
    <Show when={matchesQuery(props.title, props.desc, props.keywords ?? "")}>
      <div class="tc-form-row">
        <div class="tc-settings-row__info">
          <div class="tc-form-row__label">{props.title}</div>
          <div class="tc-form-row__sub">{props.desc}</div>
        </div>
        <div class="tc-stepper">
          <button
            class="tc-stepper__btn"
            aria-label={`Decrease ${props.title}`}
            onClick={() => props.onDec()}
          >
            −
          </button>
          <span class="tc-stepper__val tc-mono">{props.valueText}</span>
          <button
            class="tc-stepper__btn"
            aria-label={`Increase ${props.title}`}
            onClick={() => props.onInc()}
          >
            +
          </button>
        </div>
      </div>
    </Show>
  );

  const activeCategoryMeta = createMemo(
    () => CATEGORIES.find((c) => c.id === activeCat()) ?? CATEGORIES[0]
  );

  const visibleCategoryIds = createMemo(() => {
    const out: Exclude<SettingsCategoryId, "all">[] = [];
    if (showSection("general", "theme dark light autosave auto save shortcuts toast status bar text size font accessibility readability zoom"))
      out.push("general");
    if (
      showSection(
        "interface",
        "masks blur zero leak margin track boxes handles labels pill hud subtitle preview overlay diff auto follow playhead"
      )
    )
      out.push("interface");
    if (
      showSection(
        "privacy",
        "nda lock private cloud boost local telemetry feedback queue firewall"
      )
    )
      out.push("privacy");
    if (
      showSection(
        "subtitles",
        "locale language whisper asr qwen llm glossary filler suggestions manual edit"
      )
    )
      out.push("subtitles");
    if (
      showSection(
        "spoken_pii",
        "spoken pii phone email api key card luhn id cccd number audio beep mute preview auto arm"
      )
    )
      out.push("spoken_pii");
    if (
      showSection(
        "shield",
        "license plate face screen pii qr code gaussian pixelate solid padding margin whitelist creator duration"
      )
    )
      out.push("shield");
    if (
      showSection(
        "autocut",
        "silence vad bad repeated take skip cuts playback hints manual"
      )
    )
      out.push("autocut");
    if (
      showSection(
        "timeline",
        "playback speed rate snap zoom waveform pii pins subtitles audio plates faces lane visibility hide disable"
      )
    )
      out.push("timeline");
    if (
      showSection(
        "export",
        "srt ass fcpxml premiere edl txt vtt csv filler speaker auto-cut timing line wrap width"
      )
    )
      out.push("export");
    if (
      showSection(
        "models",
        "proxy waveform extraction whisper qwen yunet sface rt-detr pp-ocr model download cache storage"
      )
    )
      out.push("models");
    return out;
  });

  return (
    <main class="tc-settings-page" aria-label="TinyCut Studio Settings">
      {/* Left Category Navigation Sidebar */}
      <aside class="tc-settings-nav">
        <div class="tc-settings-nav__search">
          <div class="tc-search-wrap">
            <span class="tc-search-wrap__icon">
              <IconSearch />
            </span>
            <input
              class="tc-search-input"
              placeholder="Search settings…"
              aria-label="Search settings"
              value={query()}
              onFocus={() => state.setEditingText(true)}
              onBlur={() => state.setEditingText(false)}
              onInput={(e) => setQuery(e.currentTarget.value)}
            />
          </div>
          <Show when={q().length > 0}>
            <button
              class="tc-btn tc-btn--ghost tc-btn--sm tc-btn--icon"
              title="Clear search"
              onClick={() => setQuery("")}
            >
              <IconClose />
            </button>
          </Show>
        </div>

        <div class="tc-settings-nav__list">
          <For each={CATEGORIES}>
            {(cat) => {
              const isActive = () => !q() && activeCat() === cat.id;
              return (
                <button
                  class={
                    isActive()
                      ? "tc-settings-nav__item tc-settings-nav__item--active"
                      : "tc-settings-nav__item"
                  }
                  onClick={() => {
                    setQuery("");
                    setActiveCat(cat.id);
                  }}
                >
                  <span class="tc-settings-nav__icon">{cat.icon()}</span>
                  <span class="tc-settings-nav__label">{cat.label}</span>
                </button>
              );
            }}
          </For>
        </div>

        <div class="tc-settings-nav__foot">
          <button
            class="tc-btn tc-btn--sm tc-w-full"
            title="Disable all AI detectors, telemetry, Cloud Boost, and stage overlays"
            onClick={applyStrictMinimalPreset}
          >
            <IconLock />
            Strict Minimal Mode
          </button>
          <button
            class="tc-btn tc-btn--ghost tc-btn--sm tc-w-full"
            title="Restore all Studio settings to default values"
            onClick={() => state.resetAllSettings()}
          >
            <IconRotateCcw />
            Reset All Defaults
          </button>
        </div>
      </aside>

      {/* Right Scrollable Settings Content */}
      <section class="tc-settings-main">
        <header class="tc-settings-head">
          <div>
            <h1 class="tc-settings-head__title">
              {q()
                ? `Search results for “${query().trim()}”`
                : activeCategoryMeta().label}
            </h1>
            <p class="tc-settings-head__sub">
              {q()
                ? "Showing matching toggles and options across all categories"
                : activeCategoryMeta().subtitle}
            </p>
          </div>
          <div class="tc-flex-row tc-gap-2">
            <button
              class="tc-btn tc-btn--sm"
              title="Restore full AI Studio preset"
              onClick={applyFullStudioPreset}
            >
              Full AI Defaults
            </button>
            <button
              class="tc-btn tc-btn--primary tc-btn--sm"
              onClick={() => state.setMode(state.lastEditorMode())}
            >
              <IconArrowLeft />
              Back to Editor
            </button>
          </div>
        </header>

        <div class="tc-settings-scroll">
          <div class="tc-settings-stack">
            <Show when={visibleCategoryIds().length === 0}>
              <div class="tc-group__card tc-settings-empty">
                <div class="tc-form-row__label">No matching settings</div>
                <div class="tc-form-row__sub">
                  Try another search term or clear the filter to browse all options.
                </div>
                <button class="tc-btn tc-btn--sm" onClick={() => setQuery("")}>
                  Clear Search
                </button>
              </div>
            </Show>

            {/* 1. General & Workspace */}
            <Show when={visibleCategoryIds().includes("general")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>General &amp; Workspace</span>
                  <span class="tc-group__sub">Appearance, persistence &amp; input</span>
                </div>
                <div class="tc-group__card">
                  <Show
                    when={matchesQuery(
                      "Appearance Theme Dark Light",
                      "Switch between macOS Dark and Light surfaces"
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Appearance theme</div>
                        <div class="tc-form-row__sub">
                          Switch between grading-safe Dark and Light studio themes (⌘⇧L)
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "160px" }}>
                        <button
                          class={
                            state.theme() === "dark"
                              ? "tc-seg__btn tc-seg__btn--active"
                              : "tc-seg__btn"
                          }
                          onClick={() => {
                            if (state.theme() !== "dark") state.toggleTheme();
                          }}
                        >
                          Dark
                        </button>
                        <button
                          class={
                            state.theme() === "light"
                              ? "tc-seg__btn tc-seg__btn--active"
                              : "tc-seg__btn"
                          }
                          onClick={() => {
                            if (state.theme() !== "light") state.toggleTheme();
                          }}
                        >
                          Light
                        </button>
                      </div>
                    </div>
                  </Show>

                  <Show
                    when={matchesQuery(
                      "Interface text size Larger Smaller accessibility readability",
                      "Scale every label and control in the Studio UI for readability",
                      "font size zoom text scale ui dpi large print readability accessibility"
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Interface text size</div>
                        <div class="tc-form-row__sub">
                          Enlarge every label and control in Studio for readability — applies
                          immediately and stays after a restart (⌘⌥↑ / ⌘⌥↓). Now{" "}
                          {uiTextScalePercent(s().uiTextScale)}.
                        </div>
                      </div>
                      {/* Maps the shared step table, so adding a step to
                          `UI_TEXT_SCALE_STEPS` can never leave an option
                          unreachable here. */}
                      <div class="tc-seg tc-seg--text-scale" role="group" aria-label="Interface text size">
                        {UI_TEXT_SCALE_STEPS.map((step) => (
                          <button
                            class={
                              s().uiTextScale === step.id
                                ? "tc-seg__btn tc-seg__btn--active"
                                : "tc-seg__btn"
                            }
                            aria-pressed={s().uiTextScale === step.id}
                            title={`${step.label} — ${step.percent}`}
                            aria-label={`${step.label} — ${step.percent}`}
                            onClick={() => state.updateSettings({ uiTextScale: step.id })}
                          >
                            {step.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Auto-save workspace to SQLite"
                    desc="Automatically save subtitle, mask, and cut edits in the background (Ctrl/⌘+S always works)"
                    checked={s().autoSaveWorkspace}
                    keywords="autosave persist sqlite"
                    onToggle={(v) => state.updateSettings({ autoSaveWorkspace: v })}
                  />

                  <Show when={s().autoSaveWorkspace}>
                    <StepperRow
                      title="Auto-save debounce delay"
                      desc="Wait time after your last edit before writing workspace state to disk"
                      valueText={`${(s().autoSaveDelayMs / 1000).toFixed(1)}s`}
                      keywords="autosave interval delay"
                      onDec={() =>
                        state.updateSettings({
                          autoSaveDelayMs: Math.max(500, s().autoSaveDelayMs - 500),
                        })
                      }
                      onInc={() =>
                        state.updateSettings({
                          autoSaveDelayMs: Math.min(10_000, s().autoSaveDelayMs + 500),
                        })
                      }
                    />
                  </Show>

                  <SwitchRow
                    title="Resume last session"
                    desc={
                      lastSessionLabel()
                        ? `Reopen “${lastSessionLabel()}” on launch instead of the demo workspace — turn off to always start from the demo`
                        : "Reopen the project you were last editing on launch instead of the demo workspace — turn off to always start from the demo"
                    }
                    checked={s().restoreLastSession}
                    keywords="resume session restore reopen launch startup last project"
                    onToggle={(v) =>
                      state.updateSettings({ restoreLastSession: v })
                    }
                  />

                  <Show
                    when={matchesQuery(
                      "Preview Cache",
                      "disk space proxies free up storage temp",
                      previewCacheLabel()
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Preview cache storage</div>
                        <div class="tc-form-row__sub">{previewCacheLabel()}</div>
                      </div>
                      <button
                        class="tc-btn tc-btn--sm"
                        disabled={!isTauriRuntime() || clearingCache()}
                        onClick={() => clearPreviewCacheNow()}
                      >
                        <IconRotateCcw />
                        {clearingCache() ? "Clearing…" : "Free Up Space"}
                      </button>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Single-key NLE shortcuts"
                    desc="Enable Space, J/K/L, D, M, W, N, and arrow shortcuts when not typing in an input"
                    checked={s().enableSingleKeyShortcuts}
                    keywords="keyboard hotkeys space jkl"
                    onToggle={(v) =>
                      state.updateSettings({ enableSingleKeyShortcuts: v })
                    }
                  />

                  <SwitchRow
                    title="Floating toast notifications"
                    desc="Show temporary pill notifications at the bottom center (status bar still updates)"
                    checked={s().enableToastNotifications}
                    keywords="toast alerts popups"
                    onToggle={(v) =>
                      state.updateSettings({ enableToastNotifications: v })
                    }
                  />

                  <SwitchRow
                    title="Bottom status bar"
                    desc="Display active job progress, frame counter, and inference status bar"
                    checked={s().showStatusBar}
                    keywords="footer statusbar chrome"
                    onToggle={(v) => state.updateSettings({ showStatusBar: v })}
                  />

                  <SwitchRow
                    title="SMPTE timecode display"
                    desc="Show transport timecode as SMPTE frames (HH:MM:SS:FF) instead of wall clock (HH:MM:SS.mmm) — you can also click the timecode readout to flip it"
                    checked={s().transportTimecodeSmpte}
                    keywords="timecode smpte frames clock transport readout"
                    onToggle={(v) =>
                      state.updateSettings({ transportTimecodeSmpte: v })
                    }
                  />

                  <Show when={matchesQuery("Keyboard Shortcuts reference")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Keyboard shortcuts reference</div>
                        <div class="tc-form-row__sub">
                          Inspect all editing, playback, and mask shortcuts
                        </div>
                      </div>
                      <button
                        class="tc-btn tc-btn--sm"
                        onClick={() => {
                          state.closeOverlays();
                          state.setShowShortcutsModal(true);
                        }}
                      >
                        <IconKeyboard />
                        View Shortcuts
                      </button>
                    </div>
                  </Show>
                </div>
              </div>
            </Show>

            {/* 2. Stage & Overlays */}
            <Show when={visibleCategoryIds().includes("interface")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Stage &amp; Overlays</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() => {
                        state.setShowMasks(false);
                        state.setShowZeroLeakMargin(false);
                        state.setShowSubtitlesOverlay(false);
                        state.setShowDiffs(false);
                        state.updateSettings({
                          defaultShowMasks: false,
                          defaultShowZeroLeakMargin: false,
                          defaultShowSubtitlesOverlay: false,
                          defaultShowDiffs: false,
                          showTrackBoxes: false,
                          showTrackActionPill: false,
                          stageHudMode: "hidden",
                          autoFollowPlayhead: false,
                        });
                      }}
                    >
                      Disable All
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() => {
                        state.setShowMasks(true);
                        state.setShowZeroLeakMargin(true);
                        state.setShowSubtitlesOverlay(true);
                        state.setShowDiffs(true);
                        state.updateSettings({
                          defaultShowMasks: true,
                          defaultShowZeroLeakMargin: true,
                          defaultShowSubtitlesOverlay: true,
                          defaultShowDiffs: true,
                          showTrackBoxes: true,
                          showTrackActionPill: true,
                          stageHudMode: "hover",
                          autoFollowPlayhead: true,
                        });
                      }}
                    >
                      Enable All
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <SwitchRow
                    title="Live blur masks on stage (M)"
                    desc="Render Gaussian, Pixelate, or Solid privacy masks live in the video preview"
                    checked={state.showMasks()}
                    keywords="blur redaction preview"
                    onToggle={(v) => {
                      state.setShowMasks(v);
                      state.updateSettings({ defaultShowMasks: v });
                    }}
                  />

                  <SwitchRow
                    title="Zero-Leak spatial margin outline"
                    desc="Draw dashed inner raw detection box inside padded redaction regions"
                    checked={state.showZeroLeakMargin()}
                    keywords="zero leak padding dashed outline"
                    onToggle={(v) => {
                      state.setShowZeroLeakMargin(v);
                      state.updateSettings({ defaultShowZeroLeakMargin: v });
                    }}
                  />

                  <SwitchRow
                    title="Track bounding boxes, handles & ID labels"
                    desc="Show colored track borders, corner resize handles, and #ID badges over the video"
                    checked={s().showTrackBoxes}
                    keywords="boxes borders handles tags canvas"
                    onToggle={(v) => state.updateSettings({ showTrackBoxes: v })}
                  />

                  <SwitchRow
                    title="Selected track floating action pill"
                    desc="Show quick Keep Creator / Not PII / Disable pill beneath selected track on stage"
                    checked={s().showTrackActionPill}
                    keywords="floating pill quick actions"
                    onToggle={(v) => state.updateSettings({ showTrackActionPill: v })}
                  />

                  <SwitchRow
                    title="Subtitle burn-in preview overlay"
                    desc="Display live subtitle captions over the bottom of the stage player"
                    checked={state.showSubtitlesOverlay()}
                    keywords="captions preview overlay"
                    onToggle={(v) => {
                      state.setShowSubtitlesOverlay(v);
                      state.updateSettings({ defaultShowSubtitlesOverlay: v });
                    }}
                  />

                  <SwitchRow
                    title="Karaoke word highlight in subtitle preview"
                    desc="Highlight the word being spoken in the burn-in subtitle overlay using ASR word timings; lines without word timings stay plain text"
                    checked={state.settings().karaokeHighlightWords}
                    keywords="karaoke word highlight spoken caption timing"
                    onToggle={(v) => state.updateSettings({ karaokeHighlightWords: v })}
                  />

                  <Show
                    when={matchesQuery(
                      "Stage top HUD chips",
                      "Control Demo, NDA, and View popover button visibility"
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Stage top HUD chips</div>
                        <div class="tc-form-row__sub">
                          Control when Demo / NDA badges and View button appear over the viewer
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "210px" }}>
                        {(["hover", "always", "hidden"] as StageHudMode[]).map((m) => (
                          <button
                            class={
                              s().stageHudMode === m
                                ? "tc-seg__btn tc-seg__btn--active"
                                : "tc-seg__btn"
                            }
                            onClick={() => state.updateSettings({ stageHudMode: m })}
                          >
                            {m === "hover" ? "Hover" : m === "always" ? "Always" : "Hidden"}
                          </button>
                        ))}
                      </div>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Inline 3-way subtitle diffs (D)"
                    desc="Show Raw ASR → LLM → User word-level diff highlights inside expanded subtitles"
                    checked={state.showDiffs()}
                    keywords="diffs changes asr llm"
                    onToggle={(v) => {
                      state.setShowDiffs(v);
                      state.updateSettings({ defaultShowDiffs: v });
                    }}
                  />

                  <SwitchRow
                    title="Auto-follow playhead in Subtitles list"
                    desc="Automatically select and scroll to the active subtitle segment during playback"
                    checked={s().autoFollowPlayhead}
                    keywords="scroll follow playhead selection"
                    onToggle={(v) => state.updateSettings({ autoFollowPlayhead: v })}
                  />
                </div>
              </div>
            </Show>

            {/* 3. Privacy & Firewall */}
            <Show when={visibleCategoryIds().includes("privacy")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Privacy &amp; Security Firewall</span>
                  <span class="tc-group__sub">Zero-trust local enforcement</span>
                </div>
                <div class="tc-group__card">
                  <SwitchRow
                    title="Active project NDA Privacy Lock"
                    desc="Locks the active project to 100% offline processing and blocks Cloud Boost & telemetry"
                    checked={state.project().is_nda_private}
                    warn
                    keywords="nda lock private offline"
                    onToggle={(nextNda) => {
                      const cur = state.project();
                      persistProject({
                        ...cur,
                        is_nda_private: nextNda,
                        inference_mode: nextNda ? "local" : cur.inference_mode,
                      });
                      state.notify(
                        nextNda ? "warning" : "info",
                        nextNda
                          ? "NDA Lock ON — Cloud Boost & telemetry blocked for this project"
                          : "NDA Lock disabled for active project"
                      );
                    }}
                  />

                  <SwitchRow
                    title="Default NDA Lock for newly opened media"
                    desc="Automatically enable NDA Privacy Lock whenever you import or drop a new file"
                    checked={s().defaultNdaPrivate}
                    warn
                    keywords="default nda import drop"
                    onToggle={(v) => state.updateSettings({ defaultNdaPrivate: v })}
                  />

                  <SwitchRow
                    title="Disable Cloud Boost globally"
                    desc="Master kill-switch that blocks Cloud Boost proxy offloading across all projects"
                    checked={s().disableCloudBoostGlobally}
                    warn
                    keywords="cloud boost disable offline killswitch"
                    onToggle={(v) =>
                      state.updateSettings({ disableCloudBoostGlobally: v })
                    }
                  />

                  <Show
                    when={matchesQuery(
                      "Active project inference mode",
                      "Local On-Device Cloud Boost"
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">
                          Active project inference mode
                        </div>
                        <div class="tc-form-row__sub">
                          {state.project().is_nda_private
                            ? "Locked to Local because NDA Privacy Lock is ON"
                            : s().disableCloudBoostGlobally
                              ? "Locked to Local because Cloud Boost is disabled globally"
                              : "Choose between 100% local models or proxy-only Cloud Boost"}
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "210px" }}>
                        <button
                          class={
                            state.project().inference_mode === "local" ||
                            state.project().is_nda_private ||
                            s().disableCloudBoostGlobally
                              ? "tc-seg__btn tc-seg__btn--active"
                              : "tc-seg__btn"
                          }
                          onClick={() => {
                            persistProject({
                              ...state.project(),
                              inference_mode: "local",
                            });
                            state.notify("success", "Switched to Local On-Device");
                          }}
                        >
                          Local
                        </button>
                        <button
                          class={
                            state.project().inference_mode === "cloud_boost" &&
                            !state.project().is_nda_private &&
                            !s().disableCloudBoostGlobally
                              ? "tc-seg__btn tc-seg__btn--active"
                              : "tc-seg__btn"
                          }
                          disabled={
                            state.project().is_nda_private ||
                            s().disableCloudBoostGlobally
                          }
                          onClick={() => {
                            persistProject({
                              ...state.project(),
                              inference_mode: "cloud_boost",
                            });
                            state.notify("info", "Cloud Boost enabled for active project");
                          }}
                        >
                          Cloud Boost
                        </button>
                      </div>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Model improvement feedback (opt-in telemetry)"
                    desc={
                      state.project().is_nda_private
                        ? "Blocked while NDA Privacy Lock is active"
                        : "Queue PII-scrubbed manual corrections locally; raw media is never collected"
                    }
                    checked={state.canCollectFeedback()}
                    disabled={state.project().is_nda_private}
                    keywords="telemetry opt in feedback"
                    onToggle={() =>
                      void state.setTelemetryOptIn(!state.optInTelemetry())
                    }
                  />

                  <Show when={matchesQuery("Local feedback queue inspect clear erase")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Backend connection</div>
                        <div class="tc-form-row__sub tc-mono">
                          <Show
                            when={backendReport()}
                            fallback={
                              "Probes GET /v1/version on the configured endpoint — never sends project data"
                            }
                          >
                            {(report) =>
                              report().compatible
                                ? `Reachable — speaks protocol ${report().protocol_version} (probe ${report().latency_ms} ms)`
                                : `Reachable, but speaks protocol ${report().protocol_version}; this build implements ${report().expected_protocol_version} — jobs and telemetry would be refused`
                            }
                          </Show>
                        </div>
                      </div>
                      <div class="tc-flex-row tc-gap-1">
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm"
                          title="Probe the configured /v1 backend for reachability and protocol compatibility"
                          onClick={() => void onCheckBackendConnection()}
                        >
                          Check connection
                        </button>
                      </div>
                    </div>
                  </Show>

                  <Show when={matchesQuery("Local feedback queue inspect clear erase")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Local feedback queue</div>
                        <div class="tc-form-row__sub tc-mono">
                          {state.pendingFeedbackCount()} anonymized correction(s) queued
                        </div>
                      </div>
                      <div class="tc-flex-row tc-gap-1">
                        <Show when={state.recentFeedback().length > 0}>
                          <button
                            class="tc-btn tc-btn--ghost tc-btn--sm"
                            onClick={() => setShowFeedbackAudit(!showFeedbackAudit())}
                          >
                            {showFeedbackAudit() ? "Hide" : "Inspect"}
                          </button>
                        </Show>
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm"
                          disabled={state.pendingFeedbackCount() === 0 || !state.optInTelemetry()}
                          title={
                            state.optInTelemetry()
                              ? "Push queued feedback to the configured /v1 telemetry endpoint"
                              : "Opt in to feedback collection before syncing"
                          }
                          onClick={() => void state.syncTelemetryQueue()}
                        >
                          Sync Now
                        </button>
                        <button
                          class="tc-btn tc-btn--ghost tc-btn--sm"
                          disabled={state.pendingFeedbackCount() === 0}
                          onClick={() => void state.clearCollectedFeedback()}
                        >
                          Clear Queue
                        </button>
                        <button
                          class="tc-btn tc-btn--danger tc-btn--sm"
                          title="Erase my data: delete every queued correction, turn telemetry off, retire your anonymous id, and ask the configured endpoint to erase what it holds for it"
                          onClick={() => void state.eraseAllTelemetry()}
                        >
                          Erase My Data
                        </button>
                      </div>
                    </div>
                  </Show>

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
            </Show>

            {/* 4. Subtitles, ASR & LLM */}
            <Show when={visibleCategoryIds().includes("subtitles")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Subtitles, ASR &amp; LLM Cleanup</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          enableLlmCleanup: false,
                          enableGlossaryInjection: false,
                          enableFillerDetection: false,
                          enableGlossarySuggestions: false,
                        })
                      }
                    >
                      Disable All AI Assists
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          enableLlmCleanup: true,
                          enableGlossaryInjection: true,
                          enableFillerDetection: true,
                          enableGlossarySuggestions: true,
                        })
                      }
                    >
                      Enable All
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <Show when={matchesQuery("Active project locale language")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">
                          Active project transcription locale
                        </div>
                        <div class="tc-form-row__sub">
                          Language hint passed to Whisper ASR and subtitle cleanup
                        </div>
                      </div>
                      <select
                        class="tc-select tc-mono"
                        aria-label="Active Project Locale"
                        value={state.project().locale}
                        onFocus={() => state.setEditingText(true)}
                        onBlur={() => state.setEditingText(false)}
                        onChange={(e) => {
                          const nextLocale = e.currentTarget.value;
                          const updated = { ...state.project(), locale: nextLocale };
                          state.setTranscript((tr) => ({ ...tr, locale: nextLocale }));
                          persistProject(updated);
                          state.notify("info", `Active locale set to ${nextLocale}`);
                        }}
                      >
                        <For each={LOCALE_OPTIONS}>
                          {(opt) => <option value={opt.code}>{opt.label}</option>}
                        </For>
                      </select>
                    </div>
                  </Show>

                  <Show when={matchesQuery("Default locale new projects")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">
                          Default locale for new projects
                        </div>
                        <div class="tc-form-row__sub">
                          Initial language preset when opening new media
                        </div>
                      </div>
                      <select
                        class="tc-select tc-mono"
                        aria-label="Default Locale"
                        value={s().defaultLocale}
                        onFocus={() => state.setEditingText(true)}
                        onBlur={() => state.setEditingText(false)}
                        onChange={(e) =>
                          state.updateSettings({ defaultLocale: e.currentTarget.value })
                        }
                      >
                        <For each={LOCALE_OPTIONS}>
                          {(opt) => <option value={opt.code}>{opt.label}</option>}
                        </For>
                      </select>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Local LLM subtitle polish (Qwen2.5)"
                    desc="Post-process raw Whisper output for punctuation and grammar cleanup"
                    checked={s().enableLlmCleanup}
                    keywords="qwen llm cleanup fix subtitles"
                    onToggle={(v) => state.updateSettings({ enableLlmCleanup: v })}
                  />

                  <SwitchRow
                    title="Personal Glossary injection"
                    desc="Inject saved glossary terms into Whisper initial_prompt and LLM cleanup"
                    checked={s().enableGlossaryInjection}
                    keywords="glossary prompt terms"
                    onToggle={(v) =>
                      state.updateSettings({ enableGlossaryInjection: v })
                    }
                  />

                  <SwitchRow
                    title="Filler word detection & highlighting"
                    desc="Highlight speech fillers (uh, um, er, ờ, à, ừm) and show one-click Fillers cleanup"
                    checked={s().enableFillerDetection}
                    keywords="fillers um uh er ờ à ừm"
                    onToggle={(v) =>
                      state.updateSettings({ enableFillerDetection: v })
                    }
                  />

                  <SwitchRow
                    title="Glossary suggestion pills in 3-way diffs"
                    desc="Show '+ Add to glossary' chips when your edits differ from raw ASR"
                    checked={s().enableGlossarySuggestions}
                    keywords="glossary suggestions pills"
                    onToggle={(v) =>
                      state.updateSettings({ enableGlossarySuggestions: v })
                    }
                  />

                  <SwitchRow
                    title="Subtitles Manual Edit Mode"
                    desc="Show missing-line & Spoken PII override controls inside the Subtitles inspector"
                    checked={state.subtitlesManualEdit()}
                    keywords="manual edit subtitles"
                    onToggle={(v) => state.setSubtitlesManualEdit(v)}
                  />

                  <SwitchRow
                    title="Glossary Manual Edit Mode"
                    desc="Show inline term edit & false-term removal buttons in Personal Glossary"
                    checked={state.glossaryManualEdit()}
                    keywords="manual edit glossary"
                    onToggle={(v) => state.setGlossaryManualEdit(v)}
                  />
                </div>
              </div>
            </Show>

            {/* 5. Spoken PII & Audio Redaction */}
            <Show when={visibleCategoryIds().includes("spoken_pii")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Spoken PII &amp; Audio Redaction</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          enableSpokenPiiDetection: false,
                          piiDetectPhone: false,
                          piiDetectEmail: false,
                          piiDetectApiKey: false,
                          piiDetectCard: false,
                          piiDetectIdNumber: false,
                          autoArmSpokenPii: false,
                        })
                      }
                    >
                      Disable All
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          enableSpokenPiiDetection: true,
                          piiDetectPhone: true,
                          piiDetectEmail: true,
                          piiDetectApiKey: true,
                          piiDetectCard: true,
                          piiDetectIdNumber: true,
                        })
                      }
                    >
                      Enable All
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <SwitchRow
                    title="Automatic Spoken PII scanning"
                    desc="Scan transcript lines for sensitive spoken info (manual flags remain available)"
                    checked={s().enableSpokenPiiDetection}
                    keywords="spoken pii scan master"
                    onToggle={(v) =>
                      state.updateSettings({ enableSpokenPiiDetection: v })
                    }
                  />

                  <SwitchRow
                    title="Detect spoken phone numbers"
                    desc="Flag VN, US/Canada, UK, AU & NZ mobile and landline sequences (e.g. 0901 234 567, 415 555 0132, 07946 012345, +1/+44/+61/+84)"
                    checked={s().piiDetectPhone}
                    disabled={!s().enableSpokenPiiDetection}
                    keywords="phone mobile number us uk au nz nanp toll-free landline"
                    onToggle={(v) => state.updateSettings({ piiDetectPhone: v })}
                  />

                  <SwitchRow
                    title="Detect spoken email addresses"
                    desc="Flag email patterns, including addresses spoken word by word"
                    checked={s().piiDetectEmail}
                    disabled={!s().enableSpokenPiiDetection}
                    keywords="email address"
                    onToggle={(v) => state.updateSettings({ piiDetectEmail: v })}
                  />

                  <SwitchRow
                    title="Detect API keys, tokens & credentials"
                    desc="Flag sk-, sk_live_/rk_live_, pk_live_, ghp_/gho_/ghu_/ghs_/ghr_/github_pat_, AIza, AKIA, xox*/xapp-, and long hf_ token prefixes, JWT tokens, PEM private-key blocks, password/secret assignments, and connection strings with embedded passwords"
                    checked={s().piiDetectApiKey}
                    disabled={!s().enableSpokenPiiDetection}
                    keywords="api key secret token jwt pem private key password credential connection string"
                    onToggle={(v) => state.updateSettings({ piiDetectApiKey: v })}
                  />

                  <SwitchRow
                    title="Detect spoken card numbers"
                    desc="Flag 13-19 digit spans passing the Luhn checksum (Visa, Mastercard, Amex) as Card # instead of a vague ID / Number"
                    checked={s().piiDetectCard}
                    disabled={!s().enableSpokenPiiDetection}
                    keywords="card visa mastercard amex discover luhn credit debit pan"
                    onToggle={(v) => state.updateSettings({ piiDetectCard: v })}
                  />

                  <SwitchRow
                    title="Detect ID / CCCD / bank number spans"
                    desc="Flag 9+ digit numeric identifiers not matched as phone numbers or card numbers"
                    checked={s().piiDetectIdNumber}
                    disabled={!s().enableSpokenPiiDetection}
                    keywords="cccd id bank number"
                    onToggle={(v) => state.updateSettings({ piiDetectIdNumber: v })}
                  />

                  <Show when={matchesQuery("Audio redaction mode beep mute")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">
                          Audio censorship export mode
                        </div>
                        <div class="tc-form-row__sub">
                          Replace armed Spoken PII segments with a 1 kHz censor beep or silence
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "190px" }}>
                        {(["beep", "mute"] as AudioRedactMode[]).map((m) => (
                          <button
                            class={
                              state.audioRedactMode() === m
                                ? "tc-seg__btn tc-seg__btn--active"
                                : "tc-seg__btn"
                            }
                            onClick={() => {
                              state.setAudioRedactMode(m);
                              state.updateSettings({ defaultAudioRedactMode: m });
                            }}
                          >
                            {m === "beep" ? "1 kHz Beep" : "Silent Mute"}
                          </button>
                        ))}
                      </div>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Mute stage preview during armed PII segments"
                    desc="Automatically mute stage video playback while playhead passes an armed Beep/Mute line"
                    checked={s().muteAudioOnBeepPreview}
                    keywords="mute preview playback beep"
                    onToggle={(v) =>
                      state.updateSettings({ muteAudioOnBeepPreview: v })
                    }
                  />

                  <SwitchRow
                    title="Auto-arm Beep/Mute after transcription"
                    desc="Automatically mark segments with detected Spoken PII for audio censorship after Transcribe"
                    checked={s().autoArmSpokenPii}
                    keywords="auto arm beep transcribe"
                    onToggle={(v) => state.updateSettings({ autoArmSpokenPii: v })}
                  />
                </div>
              </div>
            </Show>

            {/* 6. Visual Privacy Shield */}
            <Show when={visibleCategoryIds().includes("shield")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Visual Privacy Shield</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        updateActiveShield((c) => ({
                          ...c,
                          detect_plates: false,
                          detect_faces: false,
                          detect_screen_pii: false,
                          detect_qr: false,
                        }))
                      }
                    >
                      Disable All Detectors
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        updateActiveShield((c) => ({
                          ...c,
                          detect_plates: true,
                          detect_faces: true,
                          detect_screen_pii: true,
                          detect_qr: true,
                        }))
                      }
                    >
                      Enable All
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <SwitchRow
                    title="Detect license plates (RT-DETRv2)"
                    desc="Scan video frames for vehicle license plates"
                    checked={state.shieldCfg().detect_plates}
                    keywords="license plate detector"
                    onToggle={(v) =>
                      updateActiveShield((c) => ({ ...c, detect_plates: v }))
                    }
                  />

                  <SwitchRow
                    title="Detect bystander faces (YuNet)"
                    desc="Scan video frames for human faces"
                    checked={state.shieldCfg().detect_faces}
                    keywords="face detector yunet"
                    onToggle={(v) =>
                      updateActiveShield((c) => ({ ...c, detect_faces: v }))
                    }
                  />

                  <SwitchRow
                    title="Detect on-screen PII (PP-OCR)"
                    desc="Scan notifications, chats, OTPs, emails, and sensitive screen text"
                    checked={state.shieldCfg().detect_screen_pii}
                    keywords="screen pii ocr text"
                    onToggle={(v) =>
                      updateActiveShield((c) => ({ ...c, detect_screen_pii: v }))
                    }
                  />

                  <SwitchRow
                    title="Detect QR codes (rqrr)"
                    desc="Scan frames for QR codes using built-in pure Rust detector"
                    checked={state.shieldCfg().detect_qr}
                    keywords="qr code detector"
                    onToggle={(v) =>
                      updateActiveShield((c) => ({ ...c, detect_qr: v }))
                    }
                  />

                  <Show when={matchesQuery("Mask blur style gaussian pixelate solid")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Redaction mask style</div>
                        <div class="tc-form-row__sub">
                          Used by both live stage preview and GPU/FFmpeg burn-in export
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "220px" }}>
                        {(
                          [
                            ["gaussian", "Gaussian"],
                            ["pixelate", "Pixelate"],
                            ["solid_mask", "Solid"],
                          ] as [BlurStyle, string][]
                        ).map(([opt, label]) => (
                          <button
                            class={
                              state.shieldCfg().blur_style === opt
                                ? "tc-seg__btn tc-seg__btn--active"
                                : "tc-seg__btn"
                            }
                            onClick={() =>
                              updateActiveShield((c) => ({ ...c, blur_style: opt }))
                            }
                          >
                            {label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </Show>

                  <StepperRow
                    title="Spatial Zero-Leak box margin"
                    desc="Expand every bounding box outward to prevent edge leaks during motion"
                    valueText={`+${Math.round(state.shieldCfg().spatial_padding_ratio * 100)}%`}
                    keywords="spatial padding zero leak"
                    onDec={() =>
                      updateActiveShield((c) => ({
                        ...c,
                        spatial_padding_ratio: Math.max(
                          0,
                          Number((c.spatial_padding_ratio - 0.05).toFixed(2))
                        ),
                      }))
                    }
                    onInc={() =>
                      updateActiveShield((c) => ({
                        ...c,
                        spatial_padding_ratio: Math.min(
                          0.3,
                          Number((c.spatial_padding_ratio + 0.05).toFixed(2))
                        ),
                      }))
                    }
                  />

                  <StepperRow
                    title="Temporal lead / trail padding"
                    desc="Extend redaction tracks before first and after last detected frame"
                    valueText={`±${state.shieldCfg().temporal_padding_frames}f`}
                    keywords="temporal frames padding"
                    onDec={() =>
                      updateActiveShield((c) => ({
                        ...c,
                        temporal_padding_frames: Math.max(
                          0,
                          c.temporal_padding_frames - 1
                        ),
                      }))
                    }
                    onInc={() =>
                      updateActiveShield((c) => ({
                        ...c,
                        temporal_padding_frames: Math.min(
                          15,
                          c.temporal_padding_frames + 1
                        ),
                      }))
                    }
                  />

                  <SwitchRow
                    title="Creator Face Whitelist Re-ID (SFace)"
                    desc="Skip blurring enrolled creator faces during scans; disable to blur every face"
                    checked={s().enableFaceWhitelist}
                    keywords="creator face whitelist sface"
                    onToggle={(v) => state.updateSettings({ enableFaceWhitelist: v })}
                  />

                  <StepperRow
                    title="Default manual mask span duration"
                    desc="Initial duration applied when drawing a new manual mask on the video"
                    valueText={`${s().manualMaskDurationSec}s`}
                    keywords="manual mask draw duration"
                    onDec={() =>
                      state.updateSettings({
                        manualMaskDurationSec: Math.max(
                          1,
                          s().manualMaskDurationSec - 1
                        ),
                      })
                    }
                    onInc={() =>
                      state.updateSettings({
                        manualMaskDurationSec: Math.min(
                          15,
                          s().manualMaskDurationSec + 1
                        ),
                      })
                    }
                  />

                  <SwitchRow
                    title="Privacy Shield Manual Edit Mode"
                    desc="Show manual mask drawing bar and track reclassification controls"
                    checked={state.shieldManualEdit()}
                    keywords="manual edit shield"
                    onToggle={(v) => {
                      state.setShieldManualEdit(v);
                      if (!v) state.setDrawingMaskKind(null);
                    }}
                  />

                  <Show
                    when={
                      state.whitelistedFaces().length > 0 &&
                      matchesQuery("enrolled creator faces whitelist")
                    }
                  >
                    <For each={state.whitelistedFaces()}>
                      {(face) => (
                        <div class="tc-form-row">
                          <div class="tc-form-row__label">
                            <span class="tc-swatch tc-swatch--wl" />
                            <span>Enrolled: {face.label}</span>
                            <span class="tc-form-row__sub tc-mono">
                              {face.embedding_dim}d SFace
                            </span>
                          </div>
                          <button
                            class="tc-btn tc-btn--ghost tc-btn--sm"
                            onClick={() => state.removeWhitelistedFace(face)}
                          >
                            Remove
                          </button>
                        </div>
                      )}
                    </For>
                  </Show>
                </div>
              </div>
            </Show>

            {/* 7. Smart Auto-Cut */}
            <Show when={visibleCategoryIds().includes("autocut")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Smart Auto-Cut</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() => {
                        state.setSkipCutsOnPlayback(false);
                        state.updateSettings({
                          enableSilenceDetection: false,
                          enableBadTakeDetection: false,
                          defaultSkipCutsOnPlayback: false,
                          showSilenceHints: false,
                        });
                      }}
                    >
                      Disable All
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          enableSilenceDetection: true,
                          enableBadTakeDetection: true,
                          showSilenceHints: true,
                        })
                      }
                    >
                      Enable All
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <SwitchRow
                    title="Silence detection (Silero-VAD)"
                    desc="Allow detecting dead-air pauses from the timeline toolbar"
                    checked={s().enableSilenceDetection}
                    keywords="silence vad auto cut"
                    onToggle={(v) =>
                      state.updateSettings({ enableSilenceDetection: v })
                    }
                  />

                  <StepperRow
                    title="Minimum silence duration"
                    desc="Ignore pauses shorter than this threshold when running Detect Silences"
                    valueText={`${s().minSilenceMs}ms`}
                    keywords="silence threshold ms duration"
                    onDec={() =>
                      state.updateSettings({
                        minSilenceMs: Math.max(200, s().minSilenceMs - 50),
                      })
                    }
                    onInc={() =>
                      state.updateSettings({
                        minSilenceMs: Math.min(2000, s().minSilenceMs + 50),
                      })
                    }
                  />

                  <SwitchRow
                    title="Repeated / bad take detection"
                    desc="Allow scanning transcript segments for restarted or repeated takes"
                    checked={s().enableBadTakeDetection}
                    keywords="bad takes repeated"
                    onToggle={(v) =>
                      state.updateSettings({ enableBadTakeDetection: v })
                    }
                  />

                  <SwitchRow
                    title="Skip enabled cuts during playback"
                    desc="Automatically jump over cut regions during preview playback"
                    checked={state.skipCutsOnPlayback()}
                    keywords="skip cuts playback jump"
                    onToggle={(v) => {
                      state.setSkipCutsOnPlayback(v);
                      state.updateSettings({ defaultSkipCutsOnPlayback: v });
                    }}
                  />

                  <SwitchRow
                    title="Show uncut silence hints on audio lane"
                    desc="Shade silent gaps between subtitles on the waveform when no cuts are created"
                    checked={s().showSilenceHints}
                    keywords="silence hints shading waveform"
                    onToggle={(v) => state.updateSettings({ showSilenceHints: v })}
                  />

                  <SwitchRow
                    title="Auto-Cut Manual Edit Mode"
                    desc="Enable painting and dragging custom cut spans directly on the audio lane"
                    checked={state.autoCutManualEdit()}
                    keywords="manual cuts paint"
                    onToggle={(v) => state.setAutoCutManualEdit(v)}
                  />
                </div>
              </div>
            </Show>

            {/* 8. Timeline & Playback */}
            <Show when={visibleCategoryIds().includes("timeline")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Timeline &amp; Playback</span>
                  <div class="tc-flex-row tc-gap-1">
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          showTimelineWaveform: false,
                          showTimelinePiiPins: false,
                          showTimelineSubtitlesLane: false,
                          showTimelineAudioLane: false,
                          showTimelinePlatesLane: false,
                          showTimelineFacesLane: false,
                          showTimelinePiiLane: false,
                        })
                      }
                    >
                      Hide All Lanes
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      onClick={() =>
                        state.updateSettings({
                          showTimelineWaveform: true,
                          showTimelinePiiPins: true,
                          showTimelineSubtitlesLane: true,
                          showTimelineAudioLane: true,
                          showTimelinePlatesLane: true,
                          showTimelineFacesLane: true,
                          showTimelinePiiLane: true,
                        })
                      }
                    >
                      Show All Lanes
                    </button>
                  </div>
                </div>
                <div class="tc-group__card">
                  <Show when={matchesQuery("Playback speed rate")}>
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Playback speed</div>
                        <div class="tc-form-row__sub">
                          Current and default viewer playback rate
                        </div>
                      </div>
                      <div class="tc-seg" style={{ width: "210px" }}>
                        {[0.5, 1.0, 1.5, 2.0].map((rate) => (
                          <button
                            class={
                              Math.abs(state.playbackRate() - rate) < 0.05
                                ? "tc-seg__btn tc-seg__btn--active"
                                : "tc-seg__btn"
                            }
                            onClick={() => {
                              state.setPlaybackRate(rate);
                              state.updateSettings({ defaultPlaybackRate: rate });
                            }}
                          >
                            {rate.toFixed(1)}×
                          </button>
                        ))}
                      </div>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Frame-snapped timeline scrubbing"
                    desc="Align timeline scrubs and cut boundaries to exact video frame intervals"
                    checked={state.timelineSnap()}
                    keywords="snap frame scrub"
                    onToggle={(v) => {
                      state.setTimelineSnap(v);
                      state.updateSettings({ defaultTimelineSnap: v });
                    }}
                  />

                  <StepperRow
                    title="Timeline zoom scale"
                    desc="Horizontal pixels per second on the multi-track timeline"
                    valueText={`${Math.round(state.timelineZoom())} px/s`}
                    keywords="zoom timeline scale"
                    onDec={() => {
                      const next = Math.max(32, Math.round(state.timelineZoom() - 16));
                      state.setTimelineZoom(next);
                      state.updateSettings({ defaultTimelineZoom: next });
                    }}
                    onInc={() => {
                      const next = Math.min(240, Math.round(state.timelineZoom() + 16));
                      state.setTimelineZoom(next);
                      state.updateSettings({ defaultTimelineZoom: next });
                    }}
                  />

                  <SwitchRow
                    title="Show audio waveform"
                    desc="Render mirrored audio amplitude waveform inside the Audio lane"
                    checked={s().showTimelineWaveform}
                    keywords="waveform audio lane"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelineWaveform: v })
                    }
                  />

                  <SwitchRow
                    title="Show Spoken PII pins on audio lane"
                    desc="Display cyan PII indicator pins across spoken segments with PII"
                    checked={s().showTimelinePiiPins}
                    keywords="pii pins audio lane"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelinePiiPins: v })
                    }
                  />

                  <SwitchRow
                    title="Show Subtitles lane"
                    desc="Display subtitle clips track in the timeline"
                    checked={s().showTimelineSubtitlesLane}
                    keywords="subtitles lane visibility"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelineSubtitlesLane: v })
                    }
                  />

                  <SwitchRow
                    title="Show Audio & Auto-Cut lane"
                    desc="Display audio waveform and Smart Auto-Cut regions in the timeline"
                    checked={s().showTimelineAudioLane}
                    keywords="audio lane visibility"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelineAudioLane: v })
                    }
                  />

                  <SwitchRow
                    title="Show License Plates lane"
                    desc="Display tracked license plate redactions in the timeline"
                    checked={s().showTimelinePlatesLane}
                    keywords="plates lane visibility"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelinePlatesLane: v })
                    }
                  />

                  <SwitchRow
                    title="Show Faces lane"
                    desc="Display bystander and creator face tracks in the timeline"
                    checked={s().showTimelineFacesLane}
                    keywords="faces lane visibility"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelineFacesLane: v })
                    }
                  />

                  <SwitchRow
                    title="Show Screen PII / QR lane"
                    desc="Display screen text PII and QR code redaction tracks in the timeline"
                    checked={s().showTimelinePiiLane}
                    keywords="screen pii qr lane visibility"
                    onToggle={(v) =>
                      state.updateSettings({ showTimelinePiiLane: v })
                    }
                  />
                </div>
              </div>
            </Show>

            {/* 9. Export & Rendering */}
            <Show when={visibleCategoryIds().includes("export")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Export &amp; Rendering Defaults</span>
                  <button
                    class="tc-btn tc-btn--ghost tc-btn--sm"
                    onClick={() => {
                      state.closeOverlays();
                      state.setShowExportDrawer(true);
                    }}
                  >
                    Open Export Sheet
                  </button>
                </div>
                <div class="tc-group__card">
                  <Show
                    when={matchesQuery(
                      "Default subtitle export format srt ass fcpxml premiere edl"
                    )}
                  >
                    <div class="tc-form-row">
                      <div class="tc-settings-row__info">
                        <div class="tc-form-row__label">Default subtitle format</div>
                        <div class="tc-form-row__sub">
                          Pre-selected format when opening the Export dialog (⌘E)
                        </div>
                      </div>
                      <select
                        class="tc-select"
                        aria-label="Default Subtitle Format"
                        value={state.exportFormat()}
                        onFocus={() => state.setEditingText(true)}
                        onBlur={() => state.setEditingText(false)}
                        onChange={(e) => {
                          const fmt = e.currentTarget.value as ExportFormat;
                          state.setExportFormat(fmt);
                          state.updateSettings({ defaultExportFormat: fmt });
                        }}
                      >
                        <For each={EXPORT_FORMATS}>
                          {(fmt) => (
                            <option value={fmt.id}>
                              {fmt.label} — {fmt.hint}
                            </option>
                          )}
                        </For>
                      </select>
                    </div>
                  </Show>

                  <SwitchRow
                    title="Strip speech fillers on export"
                    desc="Remove filler words automatically when generating SRT/ASS/XML exports"
                    checked={state.exportStripFillers()}
                    keywords="strip fillers export"
                    onToggle={(v) => {
                      state.setExportStripFillers(v);
                      state.updateSettings({ defaultExportStripFillers: v });
                    }}
                  />

                  <SwitchRow
                    title="Include speaker labels on export"
                    desc="Prefix exported subtitle lines with [Speaker] when speaker metadata exists"
                    checked={state.exportIncludeSpeaker()}
                    keywords="speaker label export"
                    onToggle={(v) => {
                      state.setExportIncludeSpeaker(v);
                      state.updateSettings({ defaultExportIncludeSpeaker: v });
                    }}
                  />

                  <SwitchRow
                    title="Apply Smart Auto-Cut timing on export"
                    desc="Shift subtitle timestamps and drop cut segments during export by default"
                    checked={state.exportApplyCuts()}
                    keywords="apply cuts export timing"
                    onToggle={(v) => {
                      state.setExportApplyCuts(v);
                      state.updateSettings({ defaultExportApplyCuts: v });
                    }}
                  />

                  <StepperRow
                    title="Subtitle line wrap width"
                    desc="Maximum characters per line when wrapping exported subtitles"
                    valueText={`${state.exportMaxChars()} ch`}
                    keywords="line wrap width characters export"
                    onDec={() => {
                      const next = Math.max(24, state.exportMaxChars() - 4);
                      state.setExportMaxChars(next);
                      state.updateSettings({ defaultExportMaxChars: next });
                    }}
                    onInc={() => {
                      const next = Math.min(80, state.exportMaxChars() + 4);
                      state.setExportMaxChars(next);
                      state.updateSettings({ defaultExportMaxChars: next });
                    }}
                  />
                </div>
              </div>
            </Show>

            {/* 10. Models, Media & Storage */}
            <Show when={visibleCategoryIds().includes("models")}>
              <div class="tc-group">
                <div class="tc-group__title">
                  <span>Media Workers &amp; Local AI Models</span>
                  <div class="tc-flex-row tc-gap-2">
                    <span class="tc-group__sub tc-mono">
                      {installedModelsCount()}/{state.models().length} ready ·{" "}
                      {formatBytes(installedDiskBytes())}
                      <Show when={corruptModelCount() > 0}>
                        {` · ${corruptModelCount()} corrupt`}
                      </Show>
                    </span>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      disabled={busy()}
                      title="Hash every cached model file and compare it with the digest its catalog entry pins"
                      onClick={() => void onVerifyIntegrity()}
                    >
                      {busy() && state.busyJob()?.startsWith("Verifying")
                        ? "Verifying…"
                        : "Verify integrity"}
                    </button>
                    <button
                      class="tc-btn tc-btn--ghost tc-btn--sm"
                      disabled={busy()}
                      title="Fetch the latest model catalog from the configured API so downloads pick up promoted model releases (needs TINYCUT_API_BASE_URL)"
                      onClick={() => void onRefreshCatalog()}
                    >
                      {busy() && state.busyJob()?.startsWith("Refreshing")
                        ? "Refreshing…"
                        : "Refresh catalog"}
                    </button>
                    <Show when={installedModelsCount() < state.models().length}>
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
                  <SwitchRow
                    title="Generate preview proxy on media open"
                    desc="Transcode high-res footage into a fast scrub proxy in the background (disable for direct source playback)"
                    checked={s().enablePreviewProxy}
                    keywords="preview proxy transcode ffmpeg"
                    onToggle={(v) => state.updateSettings({ enablePreviewProxy: v })}
                  />

                  <SwitchRow
                    title="Extract audio waveform on media open"
                    desc="Run FFmpeg peak extraction when opening a video/audio file (disable to use synthetic fallback)"
                    checked={s().enableWaveformExtraction}
                    keywords="waveform extract ffmpeg"
                    onToggle={(v) =>
                      state.updateSettings({ enableWaveformExtraction: v })
                    }
                  />

                  <For each={state.models()}>
                    {(model) => {
                      // Digest verdict for this row, recomputed when the sweep signal moves.
                      const report = () => state.modelIntegrity()[model.spec.task];
                      const badge = () =>
                        model.installed
                          ? resolveModelIntegrityBadge(report())
                          : null;
                      const isCorrupt = () => report()?.state === "corrupted";
                      return (
                      <Show
                        when={matchesQuery(
                          model.spec.task_label,
                          model.spec.display_name,
                          model.spec.runtime,
                          model.spec.license
                        )}
                      >
                        <div class="tc-form-row">
                          <div class="tc-settings-row__info">
                            <div class="tc-form-row__label">
                              {model.spec.task_label}
                              <Show when={badge()}>
                                {(b) => (
                                  <span
                                    class={`tc-integrity-chip tc-integrity-chip--${b().tone}`}
                                    title={b().detail}
                                  >
                                    {b().label}
                                  </span>
                                )}
                              </Show>
                            </div>
                            <div class="tc-form-row__sub tc-mono">
                              {model.spec.display_name} ·{" "}
                              {formatBytes(
                                model.installed
                                  ? model.bytes_on_disk
                                  : model.spec.size_bytes
                              )}{" "}
                              · {model.spec.runtime} · {model.spec.license}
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
                            <Show
                              when={isCorrupt()}
                              fallback={
                                <button
                                  class="tc-btn tc-btn--ghost tc-btn--sm"
                                  disabled={busy()}
                                  onClick={() =>
                                    void onDeleteOne(
                                      model.spec.task,
                                      model.spec.display_name
                                    )
                                  }
                                >
                                  Remove
                                </button>
                              }
                            >
                              <button
                                class="tc-btn tc-btn--sm"
                                disabled={busy()}
                                title="Re-download this model and verify its SHA-256 digest"
                                onClick={() =>
                                  void onDownloadOne(
                                    model.spec.task,
                                    model.spec.display_name
                                  )
                                }
                              >
                                Repair
                              </button>
                            </Show>
                          </Show>
                        </div>
                      </Show>
                      );
                    }}
                  </For>
                </div>
              </div>
            </Show>
          </div>
        </div>
      </section>
    </main>
  );
};
