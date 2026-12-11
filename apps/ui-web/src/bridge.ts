import { convertFileSrc as tauriConvertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { commands } from "./bindings";

export { commands };

export interface JobProgressPayload {
  job: string;
  stage: string;
  percent: number;
  message: string;
}

export async function listenJobProgress(
  onUpdate: (payload: JobProgressPayload) => void
): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  try {
    return await listen<JobProgressPayload>("tinycut://job-progress", (ev) => {
      if (ev.payload) onUpdate(ev.payload);
    });
  } catch {
    return () => {};
  }
}

export async function listenFileDrop(
  onPaths: (paths: string[]) => void
): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  try {
    return await getCurrentWebview().onDragDropEvent((ev) => {
      if (ev.payload.type === "drop" && ev.payload.paths.length > 0) {
        onPaths(ev.payload.paths);
      }
    });
  } catch {
    return () => {};
  }
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    window.__TAURI_INTERNALS__ !== undefined &&
    window.__TAURI_INTERNALS__ !== null
  );
}

export function convertFileSrc(path: string): string | null {
  const trimmed = path.trim();
  if (!isTauriRuntime() || !trimmed) {
    return null;
  }
  try {
    return tauriConvertFileSrc(trimmed);
  } catch {
    return null;
  }
}

// ============================================================================
// Browser / WebView Helpers (Theme, Clipboard & Download Fallback)
// ============================================================================

import {
  createDefaultStudioSettings,
  normalizeStudioSettings,
  normalizeUiTextScale,
  uiChromeScaleFor,
  uiTextScaleMultiplier,
  type StudioSettings,
  type UiTextScaleId,
} from "./settings";

const THEME_STORAGE_KEY = "tinycut-theme";
const TELEMETRY_OPT_IN_KEY = "tinycut-telemetry-opt-in";
const STUDIO_SETTINGS_KEY = "tinycut-studio-settings-v1";

export function loadWebStudioSettings(): StudioSettings {
  if (typeof window === "undefined") return createDefaultStudioSettings();
  try {
    const raw = window.localStorage.getItem(STUDIO_SETTINGS_KEY);
    if (!raw) return createDefaultStudioSettings();
    return normalizeStudioSettings(JSON.parse(raw));
  } catch {
    return createDefaultStudioSettings();
  }
}

export function saveWebStudioSettings(settings: StudioSettings): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(STUDIO_SETTINGS_KEY, JSON.stringify(settings));
  } catch {
    // Ignore storage errors in restricted webviews
  }
}

export function loadWebTelemetryOptIn(): boolean {
  if (typeof window === "undefined") return false;
  try {
    return window.localStorage.getItem(TELEMETRY_OPT_IN_KEY) === "true";
  } catch {
    return false;
  }
}

export function saveWebTelemetryOptIn(enabled: boolean): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(TELEMETRY_OPT_IN_KEY, enabled ? "true" : "false");
  } catch {
    // Ignore storage errors in restricted webviews
  }
}

export function detectInitialIsLight(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  try {
    const saved = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (saved === "light") return true;
    if (saved === "dark") return false;
  } catch {
    // Ignore storage access errors in restricted webviews
  }
  return window.matchMedia?.("(prefers-color-scheme: light)").matches ?? false;
}

export function applyThemeToDocument(isLight: boolean, persist: boolean): void {
  if (typeof window === "undefined") return;
  const value = isLight ? "light" : "dark";
  document.documentElement.setAttribute("data-theme", value);
  if (persist) {
    try {
      window.localStorage.setItem(THEME_STORAGE_KEY, value);
    } catch {
      // Ignore storage errors
    }
  }
}

// ============================================================================
// Interface Text Size (accessibility)
// ============================================================================

/**
 * Writes the interface text size onto `<html>` as two custom properties:
 *
 * - `--ui-text-scale` multiplies every typography token in `studio.css`.
 * - `--ui-chrome-scale` grows control heights at half that rate, so an enlarged
 *   label still clears its button without reflowing the whole NLE layout.
 *
 * `data-ui-text-scale` is kept in sync for CSS hooks and for tests that assert
 * the stylesheet's default token really is the neutral `1`. Calling this twice
 * with the same id is a no-op on the DOM.
 */
export function applyUiTextScaleToDocument(scale: UiTextScaleId): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (!root?.style) return;
  // Normalized first so the attribute can never name a step the stylesheet has
  // no rule for, even if a caller hands through a stale stored id.
  const safe = normalizeUiTextScale(scale);
  root.style.setProperty("--ui-text-scale", String(uiTextScaleMultiplier(safe)));
  root.style.setProperty("--ui-chrome-scale", String(uiChromeScaleFor(safe)));
  root.setAttribute("data-ui-text-scale", safe);
}

export async function copyToClipboard(text: string): Promise<void> {
  if (navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.style.position = "fixed";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  ta.select();
  document.execCommand("copy");
  document.body.removeChild(ta);
}

export function downloadTextWeb(filename: string, content: string): void {
  const blob = new Blob([content], { type: "text/plain;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  URL.revokeObjectURL(url);
}
