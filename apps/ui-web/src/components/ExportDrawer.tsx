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
  prepareExportTranscript,
  remapTranscriptForCuts,
  renderExportLocal,
} from "../domainExt";
import {
  EXPORT_FORMATS,
  getExportFormatInfo,
  useStudio,
} from "../state";
import { IconClose, IconExport, IconScissors, IconShield } from "./Icons";

export const ExportDrawer: Component = () => {
  const state = useStudio();

  const fmtInfo = () => getExportFormatInfo(state.exportFormat());
  const [savePath, setSavePath] = createSignal(
    `./${state.project().title}.${fmtInfo().extension}`
  );
  const [videoOutPath, setVideoOutPath] = createSignal(
    `./${state.project().title}_redacted.mp4`
  );
  const [alphaOutPath, setAlphaOutPath] = createSignal(
    `./${state.project().title}_mask_alpha.mov`
  );
  const [smartCutOutPath, setSmartCutOutPath] = createSignal(
    `./${state.project().title}_smartcut.mp4`
  );
  const [exportingVideo, setExportingVideo] = createSignal(false);
  const [exportingAlpha, setExportingAlpha] = createSignal(false);
  const [exportingSmartCut, setExportingSmartCut] = createSignal(false);

  createEffect(() => {
    const title = state.project().title;
    const ext = fmtInfo().extension;
    setSavePath(`./${title}.${ext}`);
  });

  createEffect(() => {
    const title = state.project().title;
    setVideoOutPath(`./${title}_redacted.mp4`);
    setAlphaOutPath(`./${title}_mask_alpha.mov`);
    setSmartCutOutPath(`./${title}_smartcut.mp4`);
  });

  const prepared = createMemo(() =>
    prepareExportTranscript(
      state.transcript(),
      state.exportStripFillers(),
      state.exportIncludeSpeaker(),
      state.exportMaxChars()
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

  const previewText = createMemo(() =>
    renderExportLocal(
      previewTranscript(),
      state.project().media,
      state.exportFormat()
    )
  );

  const lines = createMemo(() => previewText().split("\n"));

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
    try {
      await copyToClipboard(previewText());
      state.setExportCopied(true);
      state.notify("success", `Copied ${fmtInfo().label} to clipboard`);
    } catch (e) {
      state.notify("error", `Copy failed: ${String(e)}`);
    }
  }

  async function onSave(): Promise<void> {
    const targetPath = savePath().trim();
    const fname = `${state.project().title}.${fmtInfo().extension}`;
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
            cutsToApply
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
    setExportingVideo(true);
    state.setBusyJob("Exporting Redacted MP4");
    try {
      const saved = await commands.exportRedactedVideo(
        state.project().media,
        state.tracks(),
        state.shieldCfg(),
        state.getAudioRedactionRanges(),
        outPath
      );
      state.notify("success", `Exported redacted MP4 → ${saved}`);
    } catch (e) {
      state.notify("error", `Video export failed: ${String(e)}`);
    } finally {
      setExportingVideo(false);
      state.setBusyJob(null);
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
      const xml = await commands.exportRedactionXml(
        state.tracks(),
        state.project().media,
        state.shieldCfg(),
        format
      );
      const picked = await commands.pickSavePath(defaultName, ext);
      if (picked === null) return;
      const saved = await commands.saveTextFile(picked, xml);
      state.notify("success", `Exported ${label} → ${saved}`);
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
    setExportingAlpha(true);
    state.setBusyJob("Exporting Alpha Mask MOV");
    try {
      const saved = await commands.exportAlphaMaskVideo(
        state.project().media,
        state.tracks(),
        state.shieldCfg(),
        outPath
      );
      state.notify("success", `Exported Alpha Mask MOV → ${saved}`);
    } catch (e) {
      state.notify("error", `Alpha mask export failed: ${String(e)}`);
    } finally {
      setExportingAlpha(false);
      state.setBusyJob(null);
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
    setExportingSmartCut(true);
    state.setBusyJob("Exporting Smart Auto-Cut MP4");
    try {
      const saved = await commands.exportSmartCutVideo(
        state.project().media,
        state.cutSpans(),
        state.getAudioRedactionRanges(),
        outPath
      );
      state.notify("success", `Exported Jump-Cut MP4 → ${saved}`);
    } catch (e) {
      state.notify("error", `Jump-Cut MP4 export failed: ${String(e)}`);
    } finally {
      setExportingSmartCut(false);
      state.setBusyJob(null);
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
        state.cutSpans()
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
        aria-label="Export Studio Output"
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
                <span class="tc-form-row__label">Include speaker label</span>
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
                      `${state.project().title}.${fmtInfo().extension}`,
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
              <span class="tc-group__sub tc-mono">{lines().length} lines</span>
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
                          `${state.project().title}_redacted.mp4`,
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
                <span class="tc-form-row__sub">
                  Zero-Leak +{Math.round(state.shieldCfg().spatial_padding_ratio * 100)}% · ±
                  {state.shieldCfg().temporal_padding_frames}f ·{" "}
                  {audioRedactions().length} Spoken PII{" "}
                  {state.audioRedactMode() === "beep" ? "beep" : "mute"}(s)
                </span>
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
                  Export keyframed blur metadata for Final Cut Pro, Premiere Pro, or DaVinci Resolve, or render a lossless transparent alpha matte (.mov).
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
                          `${state.project().title}_mask_alpha.mov`,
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
                      placeholder="./output_smartcut.mp4"
                      onFocus={() => state.setEditingText(true)}
                      onBlur={() => state.setEditingText(false)}
                      onInput={(e) => setSmartCutOutPath(e.currentTarget.value)}
                    />
                    <Show when={isTauriRuntime()}>
                      <button
                        class="tc-btn"
                        onClick={() =>
                          void onPickSave(
                            `${state.project().title}_smartcut.mp4`,
                            "mp4",
                            setSmartCutOutPath
                          )
                        }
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
                      {exportingSmartCut() ? "Cutting MP4…" : "Jump-Cut MP4"}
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
