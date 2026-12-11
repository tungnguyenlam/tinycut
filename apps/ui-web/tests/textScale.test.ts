import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  DEFAULT_UI_TEXT_SCALE,
  UI_TEXT_SCALE_STEPS,
  createDefaultStudioSettings,
  isUiTextScaleId,
  normalizeStudioSettings,
  normalizeUiTextScale,
  stepUiTextScale,
  stepUiTextScaleWithReport,
  uiChromeScaleFor,
  uiChromeScaleFactor,
  uiTextScaleMultiplier,
  uiTextScalePercent,
  uiTextScaleStep,
  type StudioSettings,
  type UiTextScaleId,
} from "../src/settings.ts";

// ---------------------------------------------------------------------------
// Source under test, read as text for the wiring guards below
// ---------------------------------------------------------------------------

const bridgeSrc = readFileSync(new URL("../src/bridge.ts", import.meta.url), "utf8");
const stateSrc = readFileSync(new URL("../src/state.ts", import.meta.url), "utf8");
const appSrc = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
const overlaysSrc = readFileSync(
  new URL("../src/components/Overlays.tsx", import.meta.url),
  "utf8"
);
const settingsPageSrc = readFileSync(
  new URL("../src/components/SettingsPage.tsx", import.meta.url),
  "utf8"
);
const studioCss = readFileSync(
  new URL("../src/styles/studio.css", import.meta.url),
  "utf8"
);

const ALL_IDS = UI_TEXT_SCALE_STEPS.map((s) => s.id);

// ---------------------------------------------------------------------------
// Pure: the step table itself
// ---------------------------------------------------------------------------

test("the text-size steps run small → large with exactly one neutral default", () => {
  assert.deepEqual(ALL_IDS, ["compact", "default", "large", "x-large"]);

  const multipliers = UI_TEXT_SCALE_STEPS.map((s) => s.multiplier);
  for (let i = 1; i < multipliers.length; i++) {
    assert.ok(
      multipliers[i] > multipliers[i - 1],
      `step ${i} (${UI_TEXT_SCALE_STEPS[i].id}) must be larger than step ${i - 1}`
    );
  }

  // Exactly one step is the shipped design; that one is the default.
  const neutral = UI_TEXT_SCALE_STEPS.filter((s) => s.multiplier === 1);
  assert.equal(neutral.length, 1, "exactly one step may be 100%");
  assert.equal(neutral[0].id, DEFAULT_UI_TEXT_SCALE);
  assert.equal(DEFAULT_UI_TEXT_SCALE, "default");

  // Every label is human-readable and unique, so the segmented control can be
  // read aloud and matched by an accessible name.
  const labels = UI_TEXT_SCALE_STEPS.map((s) => s.label);
  assert.equal(new Set(labels).size, labels.length);
  for (const label of labels) assert.match(label, /^[A-Z][A-Za-z ]+$/);
});

test("every step's percentage label matches its multiplier", () => {
  for (const step of UI_TEXT_SCALE_STEPS) {
    assert.equal(
      step.percent,
      `${Math.round(step.multiplier * 100)}%`,
      `${step.id} percent label disagrees with its multiplier`
    );
    assert.equal(uiTextScalePercent(step.id), step.percent);
  }
  assert.equal(uiTextScalePercent("default"), "100%");
  assert.equal(uiTextScalePercent("x-large"), "130%");
});

test("the multiplier helper is always finite and positive, even for junk input", () => {
  for (const id of ALL_IDS) {
    const m = uiTextScaleMultiplier(id);
    assert.ok(Number.isFinite(m) && m > 0, `${id} produced ${m}`);
    assert.equal(m, uiTextScaleStep(id).multiplier);
  }
  // A garbage id must not blank the UI with NaN or 0 — it lands on the default.
  for (const junk of [undefined, null, "", "huge", 42, {}, NaN, -1, 0]) {
    const m = uiTextScaleMultiplier(junk);
    assert.ok(Number.isFinite(m) && m > 0, `junk ${String(junk)} produced ${m}`);
    assert.equal(m, uiTextScaleMultiplier(DEFAULT_UI_TEXT_SCALE));
  }
});

// ---------------------------------------------------------------------------
// Pure: normalization of stored values
// ---------------------------------------------------------------------------

test("normalizeUiTextScale keeps real steps and repairs anything else", () => {
  for (const id of ALL_IDS) {
    assert.equal(normalizeUiTextScale(id), id);
    assert.ok(isUiTextScaleId(id));
  }
  for (const junk of [undefined, null, "", "medium", "LARGE", 1.15, [], {}, NaN]) {
    assert.equal(normalizeUiTextScale(junk), DEFAULT_UI_TEXT_SCALE);
    assert.ok(!isUiTextScaleId(junk));
  }
  // A renamed step from a future build must degrade to the default, not throw.
  assert.equal(normalizeUiTextScale("xx-large"), DEFAULT_UI_TEXT_SCALE);
});

// ---------------------------------------------------------------------------
// Pure: stepping (the ⌘⌥↑ / ⌘⌥↓ path)
// ---------------------------------------------------------------------------

test("stepping the text size moves one step and clamps at both ends", () => {
  assert.equal(stepUiTextScale("compact", 1), "default");
  assert.equal(stepUiTextScale("default", 1), "large");
  assert.equal(stepUiTextScale("large", 1), "x-large");
  assert.equal(stepUiTextScale("x-large", -1), "large");
  assert.equal(stepUiTextScale("default", -1), "compact");

  // Clamped, never wrapped: holding the key must not teleport to the far end.
  assert.equal(stepUiTextScale("x-large", 1), "x-large");
  assert.equal(stepUiTextScale("compact", -1), "compact");

  // Junk starts from the default rather than from an arbitrary index.
  assert.equal(stepUiTextScale("nope", 1), "large");
  assert.equal(stepUiTextScale("nope", -1), "compact");

  // Repeated presses walk the whole list without ever leaving it.
  let id: UiTextScaleId = "default";
  for (let i = 0; i < 10; i++) id = stepUiTextScale(id, 1);
  assert.equal(id, "x-large");
  // Overshooting past the far end parks on it rather than skipping a step.
  for (let i = 0; i < 10; i++) id = stepUiTextScale(id, -1);
  assert.equal(id, "compact");
  for (let i = 0; i < 10; i++) id = stepUiTextScale(id, 1);
  assert.equal(id, "x-large");

  // Every step is reachable from its neighbour in one press, both ways, so no
  // size is orphaned by the clamped ends.
  for (let i = 1; i < UI_TEXT_SCALE_STEPS.length; i++) {
    assert.equal(stepUiTextScale(UI_TEXT_SCALE_STEPS[i - 1].id, 1), UI_TEXT_SCALE_STEPS[i].id);
    assert.equal(stepUiTextScale(UI_TEXT_SCALE_STEPS[i].id, -1), UI_TEXT_SCALE_STEPS[i - 1].id);
  }
  // Up-then-down returns where you started, for every step that has a larger
  // neighbour; the clamped top step is the one exception.
  for (let i = 0; i < UI_TEXT_SCALE_STEPS.length - 1; i++) {
    const step = UI_TEXT_SCALE_STEPS[i].id;
    assert.equal(stepUiTextScale(stepUiTextScale(step, 1), -1), step);
  }
  for (let i = 1; i < UI_TEXT_SCALE_STEPS.length; i++) {
    const step = UI_TEXT_SCALE_STEPS[i].id;
    assert.equal(stepUiTextScale(stepUiTextScale(step, -1), 1), step);
  }
});

test("the step report names the size it landed on and flags the edges", () => {
  const up = stepUiTextScaleWithReport("default", 1);
  assert.equal(up.id, "large");
  assert.equal(up.label, "Large");
  assert.equal(up.percent, "115%");
  assert.equal(up.unchanged, false);

  const down = stepUiTextScaleWithReport("x-large", -1);
  assert.equal(down.id, "large");
  assert.equal(down.unchanged, false);

  // At an edge the toast has to say "already" rather than claim a change.
  const top = stepUiTextScaleWithReport("x-large", 1);
  assert.equal(top.id, "x-large");
  assert.equal(top.unchanged, true);
  const bottom = stepUiTextScaleWithReport("compact", -1);
  assert.equal(bottom.id, "compact");
  assert.equal(bottom.unchanged, true);
});

// ---------------------------------------------------------------------------
// Pure: control heights follow the type at half strength
// ---------------------------------------------------------------------------

test("chrome heights grow at half the rate of the type, and never invert", () => {
  assert.equal(uiChromeScaleFactor(1), 1);
  assert.ok(uiChromeScaleFactor(0.9) < 1);
  for (const step of UI_TEXT_SCALE_STEPS) {
    const chrome = uiChromeScaleFactor(step.multiplier);
    assert.ok(Number.isFinite(chrome) && chrome > 0, `${step.id} chrome = ${chrome}`);
    // Damped: some growth, but strictly less than the text multiplier above 100%.
    if (step.multiplier > 1) {
      assert.ok(chrome > 1 && chrome < step.multiplier, `${step.id} chrome ${chrome}`);
    }
    assert.equal(chrome, uiChromeScaleFor(step.id));
  }
  // Nonsense input degrades to the neutral stylesheet default.
  for (const junk of [NaN, Infinity, -Infinity, 0, -2]) {
    assert.equal(uiChromeScaleFactor(junk), 1);
  }
});

// ---------------------------------------------------------------------------
// Persistence: the setting survives a restart and a corrupt blob
// ---------------------------------------------------------------------------

test("the default settings ship the neutral text size", () => {
  assert.equal(createDefaultStudioSettings().uiTextScale, DEFAULT_UI_TEXT_SCALE);
});

test("normalizeStudioSettings repairs a missing, renamed, or hand-edited text size", () => {
  const base = createDefaultStudioSettings();

  // Key absent entirely (an older persisted blob).
  const { uiTextScale: _omit, ...withoutScale } = base as StudioSettings & Record<string, unknown>;
  assert.equal(normalizeStudioSettings(withoutScale).uiTextScale, DEFAULT_UI_TEXT_SCALE);

  for (const junk of ["medium", "LARGE", 1.3, null, {}, "", NaN]) {
    assert.equal(
      normalizeStudioSettings({ ...base, uiTextScale: junk }).uiTextScale,
      DEFAULT_UI_TEXT_SCALE,
      `junk ${String(junk)} was not repaired`
    );
  }

  // A real step survives, and the rest of the blob is untouched by the repair.
  assert.equal(normalizeStudioSettings({ ...base, uiTextScale: "x-large" }).uiTextScale, "x-large");
  const repaired = normalizeStudioSettings({ ...base, uiTextScale: "nope", autoSaveDelayMs: 4000 });
  assert.equal(repaired.uiTextScale, DEFAULT_UI_TEXT_SCALE);
  assert.equal(repaired.autoSaveDelayMs, 4000);
});

test("the chosen text size round-trips through JSON persistence", () => {
  const saved = normalizeStudioSettings({
    ...createDefaultStudioSettings(),
    uiTextScale: "large",
  });
  const reloaded = normalizeStudioSettings(JSON.parse(JSON.stringify(saved)));
  assert.equal(reloaded.uiTextScale, "large");
});

// ---------------------------------------------------------------------------
// Wiring: the document actually receives the scale
// ---------------------------------------------------------------------------

test("bridge derives both custom properties from the shared step table", () => {
  assert.match(bridgeSrc, /export function applyUiTextScaleToDocument\(/);
  // Values come from the resolvers the pure tests above exercise, so the
  // stylesheet, the toast copy, and the settings row can never disagree.
  assert.match(bridgeSrc, /uiTextScaleMultiplier\(safe\)/);
  assert.match(bridgeSrc, /uiChromeScaleFor\(safe\)/);
  assert.match(bridgeSrc, /setProperty\("--ui-text-scale"/);
  assert.match(bridgeSrc, /setProperty\("--ui-chrome-scale"/);
  assert.match(bridgeSrc, /setAttribute\("data-ui-text-scale", safe\)/);
  // Normalized before writing, so the attribute can never name a step the
  // stylesheet has no rule for.
  assert.match(bridgeSrc, /const safe = normalizeUiTextScale\(scale\)/);
  // Headless-safe: a storeless SSR/test context must not throw.
  assert.match(bridgeSrc, /typeof document === "undefined"/);
});

test("the store applies the text size before first paint and on every change", () => {
  assert.match(stateSrc, /applyUiTextScaleToDocument\(initialSettings\.uiTextScale\)/);
  // A reactive effect covers every settings writer (updateSettings,
  // resetAllSettings, refreshStudioSettings, setLastProjectId) at once.
  assert.match(stateSrc, /createEffect\(\(\) => \{\s*applyUiTextScaleToDocument\(settings\(\)\.uiTextScale\);/);
  // The ⌘⌥↑ / ⌘⌥↓ action persists and names the new size.
  assert.match(stateSrc, /function stepInterfaceTextSize\(dir: 1 \| -1\)/);
  assert.match(stateSrc, /stepUiTextScaleWithReport\(before, dir\)/);
  assert.match(stateSrc, /updateSettings\(\{ uiTextScale: change\.id \}\)/);
  assert.match(
    stateSrc,
    /Interface text size: \$\{change\.label\} \(\$\{change\.percent\}\)/
  );
  // Edge presses explain themselves instead of silently doing nothing.
  assert.match(stateSrc, /already at its largest step/);
  assert.match(stateSrc, /already at its smallest step/);
});

test("⌘⌥↑ / ⌘⌥↓ steps the interface text size and is documented", () => {
  assert.match(appSrc, /evt\.altKey && \(key === "ArrowUp" \|\| key === "ArrowDown"\)/);
  assert.match(appSrc, /state\.stepInterfaceTextSize\(key === "ArrowUp" \? 1 : -1\)/);
  // The handler claims the keys so the bare-arrow prev/next-cue gesture can't
  // also fire underneath it.
  const handler = appSrc.slice(
    appSrc.indexOf('evt.altKey && (key === "ArrowUp"'),
    appSrc.indexOf('state.stepInterfaceTextSize(key === "ArrowUp" ? 1 : -1)') + 60
  );
  assert.match(handler, /evt\.preventDefault\(\)/);
  assert.match(overlaysSrc, /\["Larger \/ Smaller Interface Text", "⌘⌥↑ \/ ⌘⌥↓"\]/);
});

test("Settings maps the shared step table instead of hardcoding labels", () => {
  assert.match(settingsPageSrc, /UI_TEXT_SCALE_STEPS\.map\(\(step\) =>/);
  assert.match(settingsPageSrc, /state\.updateSettings\(\{ uiTextScale: step\.id \}\)/);
  // The control is announced as a group with a per-option percentage.
  assert.match(settingsPageSrc, /aria-label="Interface text size"/);
  assert.match(settingsPageSrc, /aria-pressed=\{s\(\)\.uiTextScale === step\.id\}/);
  // The row states the current size, so the value is readable without opening it.
  assert.match(settingsPageSrc, /uiTextScalePercent\(s\(\)\.uiTextScale\)/);
  // Searchable by the words a user would actually type.
  assert.match(settingsPageSrc, /Interface text size Larger Smaller accessibility/);
  // No duplicated literal labels: the options come from the one table.
  assert.ok(!/>\s*Extra Large\s*</.test(settingsPageSrc));
  assert.ok(!/>\s*Compact\s*</.test(settingsPageSrc));
});

// ---------------------------------------------------------------------------
// Stylesheet: every typographic knob routes through the scale
// ---------------------------------------------------------------------------

interface CssRule {
  selector: string;
  decls: Map<string, string>;
}

/** Flat CSS rule parser: good enough for the hand-written studio stylesheet. */
function parseRules(source: string): CssRule[] {
  const withoutComments = source.replace(/\/\*[\s\S]*?\*\//g, "");
  const rules: CssRule[] = [];
  const pattern = /([^{}]+)\{([^{}]*)\}/g;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(withoutComments)) !== null) {
    const selector = match[1].trim().replace(/\s+/g, " ");
    if (selector.startsWith("@")) continue;
    const decls = new Map<string, string>();
    for (const decl of match[2].split(";")) {
      const idx = decl.indexOf(":");
      if (idx < 0) continue;
      decls.set(decl.slice(0, idx).trim(), decl.slice(idx + 1).trim());
    }
    rules.push({ selector, decls });
  }
  return rules;
}

const rootVars = parseRules(studioCss).find((r) => r.selector === ":root");

test("the stylesheet defaults both scale tokens to the neutral 1", () => {
  assert.ok(rootVars, "no :root rule found");
  // Neutral defaults mean the CSS alone renders exactly the shipped design, and
  // a JS failure degrades to the shipped size instead of collapsing the type.
  assert.equal(rootVars!.decls.get("--ui-text-scale"), "1");
  assert.equal(rootVars!.decls.get("--ui-chrome-scale"), "1");
});

test("every typography token is derived from --ui-text-scale", () => {
  assert.ok(rootVars);
  const tokens = [...rootVars!.decls.entries()].filter(([name]) =>
    /^--t-/.test(name)
  );
  assert.ok(tokens.length >= 4, `expected the --t-* scale, found ${tokens.length}`);
  for (const [name, value] of tokens) {
    assert.match(
      value,
      /^calc\([\d.]+px \* var\(--ui-text-scale\)\)$/,
      `${name} = ${value} escapes the interface text size setting`
    );
  }
});

test("every control-height token follows the type at damped strength", () => {
  assert.ok(rootVars);
  const tokens = [...rootVars!.decls.entries()].filter(([name]) =>
    /^--h-/.test(name)
  );
  assert.ok(tokens.length >= 3, `expected the --h-* scale, found ${tokens.length}`);
  for (const [name, value] of tokens) {
    assert.match(
      value,
      /^calc\([\d.]+px \* var\(--ui-chrome-scale\)\)$/,
      `${name} = ${value} would clip enlarged text inside its control`
    );
  }
});

test("no font-size escapes the interface text size setting", () => {
  // Two deliberate exceptions: the stage subtitle burn-in and the two demo-scene
  // plates are drawn over the *video frame*, so they track the viewport, not the
  // UI. Anything else written in bare px would silently ignore the setting.
  const VIEWPORT_OVERLAYS = new Set([
    ".tc-demo-subject--plate",
    ".tc-demo-subject--pii",
    ".tc-sub-overlay__box",
  ]);
  const offenders: string[] = [];
  for (const rule of parseRules(studioCss)) {
    const size = rule.decls.get("font-size");
    if (!size) continue;
    // Scaled either directly or through one of the derived `--t-*` tokens.
    if (/var\(--ui-text-scale\)/.test(size)) continue;
    if (/var\(--t-/.test(size)) continue;
    if (size === "inherit") continue;
    if (size.startsWith("clamp(") && VIEWPORT_OVERLAYS.has(rule.selector)) continue;
    offenders.push(`${rule.selector} { font-size: ${size} }`);
  }
  assert.deepEqual(offenders, [], `unscaled font-size declarations:\n${offenders.join("\n")}`);
});

test("the four-step control has room for its widest label", () => {
  const rule = parseRules(studioCss).find((r) => r.selector === ".tc-seg--text-scale");
  assert.ok(rule, "no .tc-seg--text-scale rule");
  assert.equal(rule!.decls.get("width"), "340px");
  // Never wider than the settings column on a narrow window.
  assert.equal(rule!.decls.get("max-width"), "100%");
});