import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  type Component,
} from "solid-js";
import {
  commands,
  copyToClipboard,
  downloadTextWeb,
  isTauriRuntime,
} from "../bridge";
import {
  AUDIO_REDACT_ZERO_LEAK_PAD_MS,
  prepareExportTranscript,
  remapTranscriptForCuts,
  renderExportLocal,
  resolveExportPreviewWindow,
  sanitizeFileTitle,
  smartCutExportPlan,
} from "../domainExt";
import { useFocusTrap } from "../focus";
import {
  EXPORT_FORMATS,
  SUBTITLE_STYLE_PRESETS,
  getExportFormatInfo,
  subtitleStyleBinding,
  useStudio,
  type SubtitleStyleSettings,
} from "../state";
import { IconClose, IconExport, IconScissors, IconShield } from "./Icons";

function defaultOutputDir(mediaPath: string, isDemo: boolean): string {
  if (isDemo) return ".";
  const trimmed = mediaPath.trim();
  const lastSlash = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (lastSlash > 0) {
    return trimmed.slice(0, lastSlash);
  }
  return ".";
}

function joinDir(dir: string, filename: string): string {
  if (dir === ".") return `./${filename}`;
  const sep = dir.includes("\\") ? "\\" : "/";
  return `${dir}${sep}${filename}`;
}

/** Default Smart Auto-Cut output name: jump-cut MP4 for video, jump-cut M4A for audio-only files. */
function smartCutDefaultPath(dir: string, title: string, width: number, height: number): string {
  const plan = smartCutExportPlan(width, height);
  return joinDir(dir, `${title}_smartcut.${plan.extension}`);
}

export const ExportDrawer: Component = () => {
  const state = useStudio();
  const trapFocus = useFocusTrap();

  const fmtInfo = () => getExportFormatInfo(state.exportFormat());
  const baseDir = () => defaultOutputDir(state.project().media.path, state.isDemoMedia());
  // Sanitize the title so reserved characters (`/`, `:`, quotes…) never break save paths or downloads.
  const fileTitle = () => sanitizeFileTitle(state.project().title);
  const [savePath, setSavePath] = createSignal(
    joinDir(baseDir(), `${fileTitle()}.${fmtInfo().extension}`)
  );
  const [videoOutPath, setVideoOutPath] = createSignal(
    joinDir(baseDir(), `${fileTitle()}_redacted.mp4`)
  );
  const [alphaOutPath, setAlphaOutPath] = createSignal(
    joinDir(baseDir(), `${fileTitle()}_mask_alpha.mov`)
  );
  const [smartCutOutPath, setSmartCutOutPath] = createSignal(
    smartCutDefaultPath(
      baseDir(),
      fileTitle(),
      state.project().media.width,
      state.project().media.height
    )
  );
  const [exportingVideo, setExportingVideo] = createSignal(false);
  const [exportingAlpha, setExportingAlpha] = createSignal(false);
  const [exportingSmartCut, setExportingSmartCut] = createSignal(false);

  // Only reset subtitle path when switching projects or export formats (never clobber user-browsed paths on metadata tweaks).
  let lastSubKey = `${state.project().id}:${fmtInfo().extension}`;
  createEffect(() => {
    const key = `${state.project().id}:${fmtInfo().extension}`;
    if (key !== lastSubKey) {
      lastSubKey = key;
      setSavePath(
        joinDir(baseDir(), `${fileTitle()}.${fmtInfo().extension}`)
      );
    }
  });

  // Only reset video/alpha/smartcut output paths when switching to a different project.
  let lastProjId = state.project().id;
  createEffect(() => {
    const pid = state.project().id;
    if (pid !== lastProjId) {
      lastProjId = pid;
      const dir = baseDir();
      const title = fileTitle();
      setVideoOutPath(joinDir(dir, `${title}_redacted.mp4`));
      setAlphaOutPath(joinDir(dir, `${title}_mask_alpha.mov`));
      setSmartCutOutPath(
        smartCutDefaultPath(
          dir,
          title,
          state.project().media.width,
          state.project().media.height
        )
      );
    }
  });

  const prepared = createMemo(() =>
    prepareExportTranscript(
      state.transcript(),
      state.exportStripFillers(),
      state.exportIncludeSpeaker(),
      state.exportMaxChars(),
      state.exportFormat()
    )
  );

  const enabledCuts = createMemo(() =>
    state.cutSpans().filter((c) => c.enabled && c.end_ms > c.start_ms)
  );

  const hasEnabledCuts = () => enabledCuts().length > 0;

  const previewTranscript = createMemo(() =>
    state.exportApplyCuts() && hasEnabledCuts()
      ? remapTranscriptForCuts(prepared(), state.cutSpans())
      : prepared()
  );

  const isAssFormat = () => state.exportFormat() === "ass";

  const subtitleStyleDto = createMemo(() =>
    isAssFormat() ? subtitleStyleBinding(state.subtitleStyle()) : null
  );

  const previewText = createMemo(() =>
    renderExportLocal(
      previewTranscript(),
      state.project().media,
      state.exportFormat(),
      subtitleStyleDto(),
      state.exportMaxChars()
    )
  );

  // The preview box is only ~10 rows tall, so a long transcript would otherwise
  // put thousands of DOM rows in the sheet (and rebuild them on every format,
  // style, or cut toggle). Window it and label the collapsed tail instead.
  const previewWindow = createMemo(() =>
    resolveExportPreviewWindow(previewText())
  );
  const lines = () => previewWindow().lines;

  const activeMasks = createMemo(
    () => state.tracks().filter((t) => t.enabled && !t.whitelisted).length
  );

  const audioRedactions = createMemo(() => state.getAudioRedactionRanges());

  const totalCutSeconds = createMemo(() => {
    const ms = enabledCuts().reduce(
      (acc, c) => acc + Math.max(0, c.end_ms - c.start_ms),
      0
    );
    return (ms / 1000).toFixed(1);
  });

  function updateSubtitleStyle(patch: Partial<SubtitleStyleSettings>): void {
    state.setSubtitleStyle({ ...state.subtitleStyle(), ...patch });
  }

  const activePresetId = createMemo(() => {
    const cur = state.subtitleStyle();
    const match = SUBTITLE_STYLE_PRESETS.find((p) =>
      (Object.keys(p.style) as (keyof SubtitleStyleSettings)[]).every(
        (k) => p.style[k] === cur[k]
      )
    );
    return match?.id ?? "custom";
  });

  const NumStepper: Component<{ value: number; min: number; max: number; step?: number; unit: string; onChange: (v: number) => void }> = (props) => (
    <div class="tc-stepper">
      <button
        class="tc-stepper__btn"
        aria-label="Decrease value"
        onClick={() => props.onChange(Math.max(props.min, props.value - (props.step ?? 1)))}
      >
        −
      </button>
      <span class="tc-stepper__val tc-mono">
        {props.value}
        {props.unit}
      </span>
      <button
        class="tc-stepper__btn"
        aria-label="Increase value"
        onClick={() => props.onChange(Math.min(props.max, props.value + (props.step ?? 1)))}
      >
        +
      </button>
    </div>
  );

  async function onPickSave(
    defaultFilename: string,
    extension: string,
    setter: (next: string) => void
  ): Promise<void> {
    if (!isTauriRuntime()) return;
    try {
      const picked = await commands.pickSavePath(defaultFilename, extension);
      if (picked) setter(picked);
    } catch (e) {
      state.notify("error", `Save dialog failed: ${String(e)}`);
    }
  }

  async function onCopy(): Promise<void> {
    const cutsToApply =
      state.exportApplyCuts() && hasEnabledCuts() ? state.cutSpans() : null;
    try {
      let content = previewText();
      if (isTauriRuntime()) {
        try {
          content = await commands.exportSubtitles(
            prepared(),
            state.project().media,
            state.exportFormat(),
            cutsToApply,
            subtitleStyleDto()
          );
        } catch {
          // Use local preview fallback
        }
      }
      await copyToClipboard(content);
      state.setExportCopied(true);
      state.notify("success", `Copied ${fmtInfo().label} to clipboard`);
    } catch (e) {
      state.notify("error", `Copy failed: ${String(e)}`);
    }
  }

  async function onSave(): Promise<void> {
    const targetPath = savePath().trim();
    const fname = `${fileTitle()}.${fmtInfo().extension}`;
    const fallbackText = previewText();
    const cutsToApply =
      state.exportApplyCuts() && hasEnabledCuts() ? state.cutSpans() : null;

    if (isTauriRuntime()) {
      try {
        let content = fallbackText;
        try {
          content = await commands.exportSubtitles(
            prepared(),
            state.project().media,
            state.exportFormat(),
            cutsToApply,
            subtitleStyleDto()
          );
        } catch {
          // Use local preview fallback
        }
        const saved = await commands.saveTextFile(targetPath, content);
        state.notify("success", `Exported ${fmtInfo().label} → ${saved}`);
      } catch (e) {
        state.notify("error", `Save failed: ${String(e)}`);
      }
    } else {
      try {
        downloadTextWeb(fname, fallbackText);
        state.notify("success", `Downloaded ${fname}`);
      } catch (e) {
        state.notify("error", `Download failed: ${String(e)}`);
      }
    }
  }

  async function onExportCensorReport(): Promise<void> {
    const label = "PII Censor Report";
    if (!isTauriRuntime()) {
      state.notify(
        "info",
        `${label} export requires the TinyCut desktop app.`
      );
      return;
    }
    try {
      // Cut-aware: the jump-cut exports trim audio after the censor pass, so the report
      // receives the media + cut spans and drops/clips windows the cuts remove.
      const report = await commands.exportPiiCensorReportCmd(
        state.getAudioRedactionRanges(),
        state.project().media,
        state.cutSpans()
      );
      const picked = await commands.pickSavePath(
        `${fileTitle()}_pii_censor_report.md`,
        "md"
      );
      if (picked === null) return;
      const saved = await commands.saveTextFile(picked, report);
      state.notify("success", `Exported ${label} → ${saved}`);
    } catch (e) {
      state.notify("error", `${label} export failed: ${String(e)}`);
    }
  }

  async function onExportRedactedVideo(): Promise<void> {
    const outPath = videoOutPath().trim();
    if (!outPath) {
      state.notify("warning", "Enter an output MP4 path");
      return;
    }
    if (!isTauriRuntime()) {
      state.notify(
        "info",
        "Burn-in MP4 export requires the TinyCut desktop app (FFmpeg local pipeline)."
      );
      return;
    }
    if (state.isDemoMedia()) {
      state.notify(
        "warning",
        "Open a local video file (or click 'Demo Video' in Media) before exporting MP4."
      );
      return;
    }
    const media = state.project().media;
    if (media.width === 0 || media.height === 0) {
      state.notify("warning", "Video export requires a file with a video stream.");
      return;
    }
    const cutsToApply =
      state.exportApplyCuts() && hasEnabledCuts() ? state.cutSpans() : null;
    setExportingVideo(true);
    state.setBusyJob(
      cutsToApply ? "Exporting Redacted Jump-Cut MP4" : "Exporting Redacted MP4"
    );
    try {
      const saved = await commands.exportRedactedVideo(
        media,
        state.tracks(),
        state.shieldCfg(),
        state.getAudioRedactionRanges(),
        cutsToApply,
        outPath
      );
      state.notify(
        "success",
        cutsToApply
          ? `Exported redacted Jump-Cut MP4 → ${saved}`
          : `Exported redacted MP4 → ${saved}`
      );
    } catch (e) {
      state.notify("error", `Video export failed: ${String(e)}`);
    } finally {
      setExportingVideo(false);
      state.clearBusyJob();
    }
  }

  async function onExportRedactionXml(
    format: "fcpxml" | "premiere_xml"
  ): Promise<void> {
    const ext = format === "fcpxml" ? "fcpxml" : "xml";
    const label =
      format === "fcpxml"
        ? "Keyframed Blur FCPXML"
        : "Keyframed Premiere/Resolve XML";
    const defaultName = `${state.project().title}_redaction.${ext}`;

    if (!isTauriRuntime()) {
      state.notify(
        "info",
        `${label} export requires the TinyCut desktop app.`
      );
      return;
    }

    try {
      // Cut-aware like the burn-in and report exports: when the "apply jump cuts" toggle is
      // on, keyframes are remapped onto the post-cut timeline the Smart Cut exports build.
      const cutsToApply =
        state.exportApplyCuts() && hasEnabledCuts() ? state.cutSpans() : null;
      const xml = await commands.exportRedactionXml(
        state.tracks(),
        state.project().media,
        state.shieldCfg(),
        format,
        cutsToApply
      );
      const picked = await commands.pickSavePath(defaultName, ext);
      if (picked === null) return;
      const saved = await commands.saveTextFile(picked, xml);
      state.notify(
        "success",
        `Exported ${label}${cutsToApply ? " (cut-aware)" : ""} → ${saved}`
      );
    } catch (e) {
      state.notify("error", `${label} export failed: ${String(e)}`);
    }
  }

  async function onExportAlphaMask(): Promise<void> {
    const outPath = alphaOutPath().trim();
    if (!outPath) {
      state.notify("warning", "Enter an output .mov path");
      return;
    }
    if (!isTauriRuntime()) {
      state.notify(
        "info",
        "Transparent Alpha Mask (.mov) export requires the TinyCut desktop app."
      );
      return;
    }
    if (state.isDemoMedia()) {
      state.notify(
        "warning",
        "Open a local video file (or click 'Demo Video' in Media) before exporting Alpha Mask."
      );
      return;
    }
    const media = state.project().media;
    if (media.width === 0 || media.height === 0) {
      state.notify("warning", "Alpha Mask export requires a file with a video stream.");
      return;
    }
    setExportingAlpha(true);
    state.setBusyJob("Exporting Alpha Mask MOV");
    try {
      // Cut-aware like every other export path: with the Smart Cut timing toggle on, the
      // matte drops the same frames the jump-cut MP4 export drops, so the NLE overlay
      // composites on the post-cut timeline instead of drifting across the jump.
      const cutsToApply =
        state.exportApplyCuts() && hasEnabledCuts() ? state.cutSpans() : null;
      const saved = await commands.exportAlphaMaskVideo(
        media,
        state.tracks(),
        state.shieldCfg(),
        cutsToApply,
        outPath
      );
      state.notify(
        "success",
        `Exported Alpha Mask MOV${cutsToApply ? " (cut-aware)" : ""} → ${saved}`
      );
    } catch (e) {
      state.notify("error", `Alpha mask export failed: ${String(e)}`);
    } finally {
      setExportingAlpha(false);
      state.clearBusyJob();
    }
  }

  async function onExportSmartCutVideo(): Promise<void> {
    const outPath = smartCutOutPath().trim();
    if (!outPath) {
      state.notify("warning", "Enter an output Smart Auto-Cut MP4 path");
      return;
    }
    if (!isTauriRuntime()) {
      state.notify(
        "info",
        "Jump-Cut MP4 export requires the TinyCut desktop app (FFmpeg local pipeline)."
      );
      return;
    }
    if (state.isDemoMedia()) {
      state.notify(
        "warning",
        "Open a local video file (or click 'Demo Video' in Media) before exporting Jump-Cut MP4."
      );
      return;
    }
    const media = state.project().media;
    const plan = smartCutExportPlan(media.width, media.height);
    if (plan.kind === "audio") {
      // Audio-only files (podcasts, voice memos) jump-cut to M4A with the same
      // keep ranges and spoken-PII censor; there is no video stream to burn masks into.
      setExportingSmartCut(true);
      state.setBusyJob("Exporting Jump-Cut Audio (M4A)");
      try {
        const saved = await commands.exportSmartCutAudio(
          media,
          state.cutSpans(),
          state.getAudioRedactionRanges(),
          outPath
        );
        state.notify("success", `Exported Jump-Cut Audio → ${saved}`);
      } catch (e) {
        state.notify("error", `Jump-Cut Audio export failed: ${String(e)}`);
      } finally {
        setExportingSmartCut(false);
        state.clearBusyJob();
      }
      return;
    }
    const hasMasks = activeMasks() > 0;
    setExportingSmartCut(true);
    state.setBusyJob(
      hasMasks ? "Exporting Jump-Cut + Privacy MP4" : "Exporting Smart Auto-Cut MP4"
    );
    try {
      // Never leak active visual privacy masks when exporting a Smart Auto-Cut Jump-Cut MP4:
      // route through the unified GPU burn-in + cut pipeline whenever active masks exist.
      const saved = hasMasks
        ? await commands.exportRedactedVideo(
            media,
            state.tracks(),
            state.shieldCfg(),
            state.getAudioRedactionRanges(),
            state.cutSpans(),
            outPath
          )
        : await commands.exportSmartCutVideo(
            media,
            state.cutSpans(),
            state.getAudioRedactionRanges(),
            outPath
          );
      state.notify(
        "success",
        hasMasks
          ? `Exported Jump-Cut + Privacy Blur MP4 → ${saved}`
          : `Exported Jump-Cut MP4 → ${saved}`
      );
    } catch (e) {
      state.notify("error", `Jump-Cut MP4 export failed: ${String(e)}`);
    } finally {
      setExportingSmartCut(false);
      state.clearBusyJob();
    }
  }

  async function onExportCutList(format: "cut_edl" | "cut_fcpxml"): Promise<void> {
    const ext = format === "cut_edl" ? "edl" : "fcpxml";
    const label = format === "cut_edl" ? "Cut EDL" : "Cut FCPXML";
    const defaultName = `${state.project().title}_cuts.${ext}`;

    if (!isTauriRuntime()) {
      state.notify("info", `${label} export requires the TinyCut desktop app.`);
      return;
    }

    try {
      const content = await commands.exportSubtitles(
        prepared(),
        state.project().media,
        format,
        state.cutSpans(),
        null
      );
      const picked = await commands.pickSavePath(defaultName, ext);
      if (picked === null) return;
      const saved = await commands.saveTextFile(picked, content);
      state.notify("success", `Exported ${label} → ${saved}`);
    } catch (e) {
      state.notify("error", `${label} export failed: ${String(e)}`);
    }
  }

  return (
    <Show when={state.showExportDrawer()}>
      <div
        class="tc-backdrop"
        onClick={() => state.setShowExportDrawer(false)}
      />

      <div
        class="tc-sheet tc-glass-thick"
        role="dialog"
        aria-modal="true"
        aria-label="Export Studio Output"
        ref={trapFocus}
      >
        <div class="tc-sheet__head">
          <div>
            <div class="tc-sheet__title">Export</div>
            <div class="tc-sheet__sub">
              {state.project().title} · {state.transcript().segments.length}{" "}
              subtitles · {activeMasks()} active masks
              <Show when={audioRedactions().length > 0}>
                {` · ${audioRedactions().length} audio ${state.audioRedactMode()}`}
              </Show>
            </div>
          </div>
          <button
            class="tc-btn tc-btn--ghost tc-btn--icon"
            onClick={() => state.setShowExportDrawer(false)}
          >
            <IconClose />
          </button>
        </div>

        <div class="tc-sheet__body">
          {/* Format Radio List */}
          <div class="tc-group">
            <div class="tc-group__title">Subtitle Format</div>
            <div class="tc-radio-list">
              <For each={EXPORT_FORMATS}>
                {(fmt) => (
                  <button
                    class={
                      state.exportFormat() === fmt.id
                        ? "tc-radio-row tc-radio-row--active"
                        : "tc-radio-row"
                    }
                    onClick={() => {
                      state.setExportFormat(fmt.id);
                      state.setExportCopied(false);
                    }}
                  >
                    <div class="tc-flex-row">
                      <span class="tc-radio-dot" />
                      <span>{fmt.label}</span>
                    </div>
                    <span class="tc-form-row__sub">{fmt.hint}</span>
                  </button>
                )}
              </For>
            </div>
          </div>

          {/* Formatting Options */}
          <div class="tc-group">
            <div class="tc-group__title">Options</div>
            <div class="tc-group__card">
              <div class="tc-form-row">
                <span class="tc-form-row__label">Strip speech fillers</span>
                <button
                  class={
                    state.exportStripFillers()
                      ? "tc-switch tc-switch--on"
                      : "tc-switch"
                  }
                  role="switch"
                  aria-checked={state.exportStripFillers()}
                  onClick={() =>
                    state.setExportStripFillers(!state.exportStripFillers())
                  }
                />
              </div>
              <div class="tc-form-row">
                <div>
                  <span class="tc-form-row__label">Include speaker label</span>
                  <div class="tc-form-row__sub">
                    Prefixes formats without a speaker field; TXT, Markdown,
                    WebVTT, ASS, CSV &amp; JSON are labeled natively either way
                  </div>
                </div>
                <button
                  class={
                    state.exportIncludeSpeaker()
                      ? "tc-switch tc-switch--on"
                      : "tc-switch"
                  }
                  role="switch"
                  aria-checked={state.exportIncludeSpeaker()}
                  onClick={() =>
                    state.setExportIncludeSpeaker(!state.exportIncludeSpeaker())
                  }
                />
              </div>
              <Show when={hasEnabledCuts()}>
                <div class="tc-form-row">
                  <div>
                    <div class="tc-form-row__label">
                      Apply Smart Auto-Cut timing
                    </div>
                    <div class="tc-form-row__sub">
                      Shifts timestamps across {enabledCuts().length} enabled cut(s) (−
                      {totalCutSeconds()}s)
                    </div>
                  </div>
                  <button
                    class={
                      state.exportApplyCuts()
                        ? "tc-switch tc-switch--on"
                        : "tc-switch"
                    }
                    role="switch"
                    aria-checked={state.exportApplyCuts()}
                    onClick={() =>
                      state.setExportApplyCuts(!state.exportApplyCuts())
                    }
                  />
                </div>
              </Show>
              <div class="tc-form-row">
                <span class="tc-form-row__label">Line wrap width</span>
                <div class="tc-stepper">
                  <button
                    class="tc-stepper__btn"
                    aria-label="Decrease line wrap width"
                    onClick={() =>
                      state.setExportMaxChars(
                        Math.max(24, state.exportMaxChars() - 4)
                      )
                    }
                  >
                    −
                  </button>
                  <span class="tc-stepper__val tc-mono">
                    {state.exportMaxChars()} ch
                  </span>
                  <button
                    class="tc-stepper__btn"
                    aria-label="Increase line wrap width"
                    onClick={() =>
                      state.setExportMaxChars(
                        Math.min(80, state.exportMaxChars() + 4)
                      )
                    }
                  >
                    +
                  </button>
                </div>
              </div>
            </div>
          </div>

          <Show when={isAssFormat()}>
            <div class="tc-group">
              <div class="tc-group__title">
                <span>Subtitle Style (ASS)</span>
                <span class="tc-group__sub tc-mono">burn-in typography</span>
              </div>
              <div class="tc-group__card">
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Preset</span>
                  <select
                    class="tc-select tc-grow"
                    value={activePresetId()}
                    onChange={(e) => {
                      const preset = SUBTITLE_STYLE_PRESETS.find(
                        (p) => p.id === e.currentTarget.value
                      );
                      if (preset) {
                        state.setSubtitleStyle({ ...preset.style });
                      }
                    }}
                  >
                    <For each={SUBTITLE_STYLE_PRESETS}>
                      {(preset) => (
                        <option value={preset.id}>{preset.label}</option>
                      )}
                    </For>
                    <Show when={activePresetId() === "custom"}>
                      <option value="custom" disabled>
                        Custom
                      </option>
                    </Show>
                  </select>
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Font</span>
                  <input
                    class="tc-input tc-grow"
                    value={state.subtitleStyle().fontName}
                    placeholder="Inter"
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onInput={(e) =>
                      updateSubtitleStyle({ fontName: e.currentTarget.value })
                    }
                  />
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Font size</span>
                  <NumStepper
                    value={state.subtitleStyle().fontSize}
                    min={12}
                    max={288}
                    step={2}
                    unit=" px"
                    onChange={(fontSize) => updateSubtitleStyle({ fontSize })}
                  />
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Bold</span>
                  <button
                    class={
                      state.subtitleStyle().bold
                        ? "tc-switch tc-switch--on"
                        : "tc-switch"
                    }
                    role="switch"
                    aria-checked={state.subtitleStyle().bold}
                    onClick={() =>
                      updateSubtitleStyle({ bold: !state.subtitleStyle().bold })
                    }
                  />
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Fill color</span>
                  <span class="tc-color-swatch">
                    <input
                      type="color"
                      class="tc-color-swatch__input"
                      value={state.subtitleStyle().primaryColor}
                      onInput={(e) =>
                        updateSubtitleStyle({
                          primaryColor: e.currentTarget.value.toUpperCase(),
                        })
                      }
                    />
                    <span class="tc-color-swatch__hex tc-mono">
                      {state.subtitleStyle().primaryColor}
                    </span>
                  </span>
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Outline color</span>
                  <span class="tc-color-swatch">
                    <input
                      type="color"
                      class="tc-color-swatch__input"
                      value={state.subtitleStyle().outlineColor}
                      onInput={(e) =>
                        updateSubtitleStyle({
                          outlineColor: e.currentTarget.value.toUpperCase(),
                        })
                      }
                    />
                    <span class="tc-color-swatch__hex tc-mono">
                      {state.subtitleStyle().outlineColor}
                    </span>
                  </span>
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Outline width</span>
                  <NumStepper
                    value={state.subtitleStyle().outlineWidth}
                    min={0}
                    max={16}
                    unit=" px"
                    onChange={(outlineWidth) => updateSubtitleStyle({ outlineWidth })}
                  />
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Shadow</span>
                  <NumStepper
                    value={state.subtitleStyle().shadow}
                    min={0}
                    max={16}
                    unit=" px"
                    onChange={(shadow) => updateSubtitleStyle({ shadow })}
                  />
                </div>
                <div class="tc-form-row">
                  <span class="tc-form-row__label">Bottom margin</span>
                  <NumStepper
                    value={state.subtitleStyle().marginV}
                    min={0}
                    max={1080}
                    step={8}
                    unit=" px"
                    onChange={(marginV) => updateSubtitleStyle({ marginV })}
                  />
                </div>
              </div>
            </div>
          </Show>

          <Show when={isTauriRuntime()}>
            <div class="tc-group">
              <div class="tc-group__title">Subtitle Destination Path</div>
              <div class="tc-export-path-row">
                <input
                  class="tc-input tc-mono tc-grow"
                  value={savePath()}
                  onFocus={() => state.setEditingText(true)}
                  onBlur={() => state.setEditingText(false)}
                  onInput={(e) => setSavePath(e.currentTarget.value)}
                />
                <button
                  class="tc-btn"
                  onClick={() =>
                    void onPickSave(
                      `${fileTitle()}.${fmtInfo().extension}`,
                      fmtInfo().extension,
                      setSavePath
                    )
                  }
                >
                  Browse…
                </button>
              </div>
            </div>
          </Show>

          {/* Live Preview */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Preview ({fmtInfo().label})</span>
              <span class="tc-group__sub tc-mono">
                {previewWindow().truncated
                  ? `${previewWindow().shownLines} of ${previewWindow().totalLines} lines`
                  : `${previewWindow().totalLines} lines`}
              </span>
            </div>
            <div class="tc-code-box">
              <For each={lines()}>
                {(line, idx) => {
                  const lineCls = () => {
                    if (
                      line.includes("-->") ||
                      line.startsWith("Dialogue:") ||
                      line.startsWith("00")
                    ) {
                      return "tc-code-line__text tc-code-line__text--tc";
                    }
                    if (
                      line.trimStart().startsWith("<") ||
                      line.startsWith("[")
                    ) {
                      return "tc-code-line__text tc-code-line__text--tag";
                    }
                    return "tc-code-line__text";
                  };
                  return (
                    <div class="tc-code-line">
                      <span class="tc-code-line__num">{idx() + 1}</span>
                      <span class={lineCls()}>{line}</span>
                    </div>
                  );
                }}
              </For>
              <Show when={previewWindow().truncated}>
                <div class="tc-code-box__more tc-muted">
                  Preview shows the first {previewWindow().shownLines} of{" "}
                  {previewWindow().totalLines} lines — Save and Copy still write
                  the full file.
                </div>
              </Show>
            </div>
          </div>

          <div class="tc-export-section-sep" />

          {/* Burn-In Redacted Video (MP4) Export Section */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Burn-In Redacted Video (MP4)</span>
              <span class="tc-group__sub tc-mono">
                {activeMasks()} mask(s) · {audioRedactions().length} audio{" "}
                {state.audioRedactMode()} · {state.shieldCfg().blur_style}
              </span>
            </div>
            <div class="tc-group__card">
              <div class="tc-form-row tc-form-row--stack">
                <div class="tc-export-path-row">
                  <input
                    class="tc-input tc-mono tc-grow"
                    value={videoOutPath()}
                    placeholder="./output_redacted.mp4"
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onInput={(e) => setVideoOutPath(e.currentTarget.value)}
                  />
                  <Show when={isTauriRuntime()}>
                    <button
                      class="tc-btn"
                      onClick={() =>
                        void onPickSave(
                          `${fileTitle()}_redacted.mp4`,
                          "mp4",
                          setVideoOutPath
                        )
                      }
                    >
                      Browse…
                    </button>
                  </Show>
                </div>
              </div>
              <div class="tc-burnin-actions">
                <span class="tc-form-row__sub" title={`Each Spoken PII censor window is grown by ±${AUDIO_REDACT_ZERO_LEAK_PAD_MS}ms so a spoken phone or card number cannot leak its first or last phoneme`}>
                  Zero-Leak +{Math.round(state.shieldCfg().spatial_padding_ratio * 100)}% · ±
                  {state.shieldCfg().temporal_padding_frames}f · audio ±
                  {AUDIO_REDACT_ZERO_LEAK_PAD_MS}ms ·{" "}
                  {audioRedactions().length} Spoken PII{" "}
                  {state.audioRedactMode() === "beep" ? "beep" : "mute"}(s)
                </span>
                <button
                  class="tc-btn tc-btn--sm"
                  disabled={state.busyJob() !== null}
                  title="Export a Markdown audit of the exact beep/mute windows the exporter will apply, including Zero-Leak padding and Smart Auto-Cut trimming — timings only, never transcript text"
                  onClick={() => void onExportCensorReport()}
                >
                  <IconExport />
                  Censor Report (.md)
                </button>
                <button
                  class="tc-btn tc-btn--primary tc-btn--sm"
                  disabled={exportingVideo() || state.busyJob() !== null}
                  onClick={() => void onExportRedactedVideo()}
                >
                  <IconShield />
                  {exportingVideo() ? "Rendering MP4…" : "Export Redacted MP4"}
                </button>
              </div>
            </div>
          </div>

          {/* Non-Destructive Privacy Exports (NLE Pro Section) */}
          <div class="tc-group">
            <div class="tc-group__title">
              <span>Non-Destructive Privacy Exports (NLE Pro)</span>
              <span class="tc-group__sub tc-mono">{activeMasks()} mask(s)</span>
            </div>
            <div class="tc-group__card">
              <div class="tc-form-row tc-form-row--stack">
                <div class="tc-form-row__sub">
                  Export keyframed blur metadata for Final Cut Pro, Premiere Pro, or DaVinci
                  Resolve, or render a lossless transparent alpha matte (.mov). With
                  &ldquo;Apply jump cuts&rdquo; on, keyframed XML is remapped onto the cut timeline.
                </div>
                <div class="tc-export-btn-row">
                  <button
                    class="tc-btn tc-btn--sm"
                    disabled={state.busyJob() !== null}
                    onClick={() => void onExportRedactionXml("fcpxml")}
                  >
                    <IconExport />
                    Keyframed Blur FCPXML
                  </button>
                  <button
                    class="tc-btn tc-btn--sm"
                    disabled={state.busyJob() !== null}
                    onClick={() => void onExportRedactionXml("premiere_xml")}
                  >
                    <IconExport />
                    Keyframed Premiere/Resolve XML
                  </button>
                </div>
              </div>

              <div class="tc-form-row tc-form-row--stack">
                <div class="tc-export-path-row">
                  <input
                    class="tc-input tc-mono tc-grow"
                    value={alphaOutPath()}
                    placeholder="./output_mask_alpha.mov"
                    onFocus={() => state.setEditingText(true)}
                    onBlur={() => state.setEditingText(false)}
                    onInput={(e) => setAlphaOutPath(e.currentTarget.value)}
                  />
                  <Show when={isTauriRuntime()}>
                    <button
                      class="tc-btn"
                      onClick={() =>
                        void onPickSave(
                          `${fileTitle()}_mask_alpha.mov`,
                          "mov",
                          setAlphaOutPath
                        )
                      }
                    >
                      Browse…
                    </button>
                  </Show>
                </div>
                <div class="tc-flex-between">
                  <span class="tc-form-row__sub">
                    Transparent RGBA matte overlay for compositing
                    {hasEnabledCuts() && state.exportApplyCuts()
                      ? " — cut-aware: dropped frames match the jump-cut export"
                      : ""}
                  </span>
                  <button
                    class="tc-btn tc-btn--sm"
                    disabled={exportingAlpha() || state.busyJob() !== null}
                    onClick={() => void onExportAlphaMask()}
                  >
                    <IconShield />
                    {exportingAlpha()
                      ? "Rendering Alpha…"
                      : "Transparent Alpha Mask (.mov)"}
                  </button>
                </div>
              </div>
            </div>
          </div>

          {/* Smart Auto-Cut Export Section */}
          <Show when={hasEnabledCuts()}>
            <div class="tc-group">
              <div class="tc-group__title">
                <span>Smart Auto-Cut Export</span>
                <span class="tc-group__sub tc-mono">
                  {enabledCuts().length} cut(s) · −{totalCutSeconds()}s removed
                </span>
              </div>
              <div class="tc-group__card">
                <div class="tc-form-row tc-form-row--stack">
                  <div class="tc-export-path-row">
                    <input
                      class="tc-input tc-mono tc-grow"
                      value={smartCutOutPath()}
                      placeholder={`./output_smartcut.${smartCutExportPlan(state.project().media.width, state.project().media.height).extension}`}
                      onFocus={() => state.setEditingText(true)}
                      onBlur={() => state.setEditingText(false)}
                      onInput={(e) => setSmartCutOutPath(e.currentTarget.value)}
                    />
                    <Show when={isTauriRuntime()}>
                      <button
                        class="tc-btn"
                        onClick={() => {
                          const plan = smartCutExportPlan(
                            state.project().media.width,
                            state.project().media.height
                          );
                          void onPickSave(
                            `${fileTitle()}_smartcut.${plan.extension}`,
                            plan.extension,
                            setSmartCutOutPath
                          );
                        }}
                      >
                        Browse…
                      </button>
                    </Show>
                  </div>
                  <div class="tc-export-btn-row">
                    <button
                      class="tc-btn tc-btn--primary tc-btn--sm"
                      disabled={exportingSmartCut() || state.busyJob() !== null}
                      onClick={() => void onExportSmartCutVideo()}
                    >
                      <IconScissors />
                      {exportingSmartCut()
                        ? smartCutExportPlan(
                            state.project().media.width,
                            state.project().media.height
                          ).kind === "audio"
                          ? "Rendering audio…"
                          : "Rendering MP4…"
                        : smartCutExportPlan(
                            state.project().media.width,
                            state.project().media.height
                          ).kind === "audio"
                          ? "Jump-Cut Audio (M4A)"
                          : activeMasks() > 0
                            ? `Jump-Cut + ${activeMasks()} Mask(s) MP4`
                            : "Jump-Cut MP4"}
                    </button>
                    <button
                      class="tc-btn tc-btn--sm"
                      disabled={state.busyJob() !== null}
                      onClick={() => void onExportCutList("cut_edl")}
                    >
                      <IconExport />
                      Cut EDL
                    </button>
                    <button
                      class="tc-btn tc-btn--sm"
                      disabled={state.busyJob() !== null}
                      onClick={() => void onExportCutList("cut_fcpxml")}
                    >
                      <IconExport />
                      Cut FCPXML
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </Show>
        </div>

        <div class="tc-sheet__foot">
          <button class="tc-btn" onClick={() => void onCopy()}>
            {state.exportCopied() ? "Copied" : "Copy"}
          </button>
          <button
            class="tc-btn tc-btn--primary"
            onClick={() => void onSave()}
          >
            <IconExport />
            {isTauriRuntime()
              ? "Save to Disk"
              : `Download .${fmtInfo().extension}`}
          </button>
        </div>
      </div>
    </Show>
  );
};
