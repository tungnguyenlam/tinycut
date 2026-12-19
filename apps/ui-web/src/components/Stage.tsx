import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  onCleanup,
  onMount,
  type Component,
} from "solid-js";
import type {
  NormalizedBox,
  RedactionKind,
  RedactionTrack,
} from "../bindings";
import { convertFileSrc } from "../bridge";
import {
  buildKaraokeLine,
  computeVideoContentRect,
  describeABLoopRegion,
  formatABLoopSpan,
  formatTransportTimecode,
  frameToMs,
  interpolateTrackAt,
  msToFrame,
  safeFrameRate,
  resolveTimelineEndMs,
  wrapPlayheadInABLoop,
  type InterpolatedBox,
  type TransportTimecodeFormat,
  type VideoContentRect,
} from "../domainExt";
import {
  previewVolumePercent,
  resolvePreviewVolumeTier,
} from "../settings";
import { DEMO_MEDIA_PATH, useStudio } from "../state";
import {
  IconChevronDown,
  IconClose,
  IconExpand,
  IconLock,
  IconLoop,
  IconMinimize,
  IconPause,
  IconPlay,
  IconSkipBack,
  IconSkipForward,
  IconSliders,
  IconStepBack,
  IconStepForward,
  IconVolume,
  IconVolumeOff,
} from "./Icons";

interface RenderedTrackHit {
  track: RedactionTrack;
  idx: number;
  interp: InterpolatedBox;
}

type ResizeCorner = "nw" | "ne" | "sw" | "se";

type CanvasDragState =
  | {
      kind: "draw";
      maskKind: RedactionKind;
      pointerId: number;
      startX: number;
      startY: number;
      curX: number;
      curY: number;
    }
  | {
      kind: "move";
      pointerId: number;
      trackId: number;
      frameIndex: number;
      origRaw: NormalizedBox;
      startClientX: number;
      startClientY: number;
      undoPushed: boolean;
    }
  | {
      kind: "resize";
      corner: ResizeCorner;
      pointerId: number;
      trackId: number;
      frameIndex: number;
      origRaw: NormalizedBox;
      startClientX: number;
      startClientY: number;
      undoPushed: boolean;
    };

const MIN_BOX_SIZE = 0.02;
const MIN_DRAW_SIZE = 0.015;
const HANDLE_HIT_RADIUS_PX = 10;

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(hi, v));
}

function kindColor(kind: RedactionKind): string {
  switch (kind) {
    case "license_plate":
      return "#f59e0b";
    case "face":
      return "#f43f5e";
    case "screen_pii":
    case "qr_code":
      return "#a855f7";
  }
}

function kindDisplayName(kind: RedactionKind): string {
  switch (kind) {
    case "license_plate":
      return "Plate";
    case "face":
      return "Face";
    case "screen_pii":
      return "Screen PII";
    case "qr_code":
      return "QR";
  }
}

function upsertTrackKeyframe(
  track: RedactionTrack,
  frameIndex: number,
  bbox: NormalizedBox
): RedactionTrack {
  const existingIdx = track.keyframes.findIndex(
    (kf) => kf.frame_index === frameIndex
  );
  if (existingIdx >= 0) {
    const nextKfs = track.keyframes.map((kf, i) =>
      i === existingIdx ? { ...kf, bbox } : kf
    );
    return { ...track, keyframes: nextKfs };
  }
  const nextKfs = [
    ...track.keyframes,
    { frame_index: frameIndex, bbox, confidence: 1.0 },
  ].sort((a, b) => a.frame_index - b.frame_index);
  return { ...track, keyframes: nextKfs };
}

function trackColor(track: RedactionTrack, isRejected: boolean): string {
  if (isRejected || (!track.enabled && !track.whitelisted)) {
    return "rgba(180, 186, 198, 0.75)";
  }
  if (track.whitelisted) return "#34d399";
  return kindColor(track.kind);
}

function trackKindLabel(track: RedactionTrack): string {
  switch (track.kind) {
    case "license_plate":
      return "Plate";
    case "face":
      return track.whitelisted ? "Creator" : "Face";
    case "screen_pii":
      return "Screen PII";
    case "qr_code":
      return "QR";
  }
}

export const Stage: Component = () => {
  const state = useStudio();
  let videoEl: HTMLVideoElement | undefined;
  let canvasEl: HTMLCanvasElement | undefined;
  let viewportEl: HTMLDivElement | undefined;
  let stageAreaEl: HTMLDivElement | undefined;
  let pixelateOffscreen: HTMLCanvasElement | undefined;
  let lastHits: RenderedTrackHit[] = [];
  let dragState: CanvasDragState | null = null;
  const [canvasCursor, setCanvasCursor] = createSignal<string>("pointer");
  const [videoLoadError, setVideoLoadError] = createSignal<boolean>(false);
  // In-flight drag value for the transport volume slider (null when idle).
  // The slider commits to the persisted setting on release; while dragging we
  // track the raw value here so the element volume follows every input event
  // without a settings write (and Tauri round-trip) per pixel of drag.
  const [dragVolume, setDragVolume] = createSignal<number | null>(null);
  // Fullscreen cinema preview (F key / transport button / Esc to exit).
  const [isFullscreen, setIsFullscreen] = createSignal<boolean>(false);

  const toggleStageFullscreen = (): void => {
    if (document.fullscreenElement) {
      void document.exitFullscreen().catch(() => undefined);
      return;
    }
    if (stageAreaEl) {
      void stageAreaEl.requestFullscreen().catch(() => {
        setIsFullscreen(document.fullscreenElement === stageAreaEl);
      });
    }
  };
  const [viewportDims, setViewportDims] = createSignal<{ w: number; h: number }>({
    w: 16,
    h: 9,
  });

  function getContentRect(canvasW: number, canvasH: number): VideoContentRect {
    if (activeVideoSrc() === null) {
      return { x: 0, y: 0, w: canvasW, h: canvasH };
    }
    const vw =
      videoEl && videoEl.videoWidth > 0
        ? videoEl.videoWidth
        : state.project().media.width;
    const vh =
      videoEl && videoEl.videoHeight > 0
        ? videoEl.videoHeight
        : state.project().media.height;
    return computeVideoContentRect(canvasW, canvasH, vw, vh);
  }

  const fps = () => safeFrameRate(state.project().media.fps);
  // Transport timecode display style — SMPTE frames by default, wall clock
  // when toggled (click the readout or Settings › Interface).
  const tcFormat = (): TransportTimecodeFormat =>
    state.settings().transportTimecodeSmpte ? "smpte" : "clock";
  const currentFrame = () => msToFrame(state.currentMs(), fps());
  const totalFrames = () =>
    Math.max(1, msToFrame(state.project().media.duration_ms, fps()));
  // Shared with the `End` key so the capsule button and the shortcut land on
  // the same frame, even before media has been measured.
  const timelineEndMs = () =>
    resolveTimelineEndMs(state.project().media.duration_ms);

  const videoSrc = createMemo(() => {
    if (state.isDemoMedia()) {
      return DEMO_MEDIA_PATH;
    }
    const rawPath = state.previewProxyPath() ?? state.project().media.path;
    // Browser drag & drop projects use object URLs, which play natively in <video>.
    if (rawPath.startsWith("blob:") || /^https?:\/\//.test(rawPath)) {
      return rawPath;
    }
    return convertFileSrc(rawPath);
  });

  const activeVideoSrc = () => (videoLoadError() ? null : videoSrc());

  createEffect(() => {
    videoSrc();
    setVideoLoadError(false);
    state.setVideoReady(false);
  });

  const activeSeg = createMemo(() => {
    const ms = state.currentMs();
    return (
      state
        .transcript()
        .segments.find((s) => ms >= s.start_ms && ms <= s.end_ms) ?? null
    );
  });

  const isActiveBeeped = () => {
    const seg = activeSeg();
    return seg ? state.beepedSegments().has(seg.id) : false;
  };

  // Karaoke word highlighting for the burn-in subtitle preview: pairs the line's
  // words with their ASR timings so the word at the playhead stays lit. Falls
  // back to plain text for lines without usable word timings (imports, retypes).
  const karaokeLine = createMemo(() => {
    const seg = activeSeg();
    if (!seg || !state.settings().karaokeHighlightWords) return null;
    return buildKaraokeLine(seg, state.currentMs());
  });

  // Bidirectional sync: StudioState -> HTML <video>
  createEffect(() => {
    const src = activeVideoSrc();
    const playing = state.playing();
    const rate = state.playbackRate();
    const loop = state.loopPlayback();
    if (!src || !videoEl) return;

    videoEl.playbackRate = rate;
    // Native loop keeps real-video playback seamless across the timeline end.
    if (videoEl.loop !== loop) {
      videoEl.loop = loop;
    }
    if (playing) {
      if (videoEl.paused) {
        void videoEl.play().catch((err: unknown) => {
          // Ignore AbortError when preview proxy finishes loading mid-playback; onCanPlay will resume.
          if (err instanceof DOMException && err.name === "AbortError") {
            return;
          }
          state.setPlaying(false);
        });
      }
    } else if (!videoEl.paused) {
      videoEl.pause();
    }
  });

  let lastAppliedSeekNonce = state.seekNonce();
  createEffect(() => {
    const src = activeVideoSrc();
    const ms = state.currentMs();
    const nonce = state.seekNonce();
    if (!src || !videoEl) return;
    const isExplicitSeek = nonce !== lastAppliedSeekNonce;
    lastAppliedSeekNonce = nonce;
    const videoMs = videoEl.currentTime * 1000;
    if (isExplicitSeek || !state.playing() || Math.abs(videoMs - ms) > 85) {
      if (Math.abs(videoMs - ms) > 1) {
        videoEl.currentTime = ms / 1000;
      }
    }
  });

  // Live preview muting: manual mute (V / transport button) plus the armed
  // Spoken PII Auto-Beep / Mute segments. Volume rides the same effect: the
  // element volume is the persisted setting (or the in-flight drag value),
  // and the element mute flag stays the single source for audibility so the
  // PII auto-mute can never be bypassed by the slider.
  createEffect(() => {
    const src = activeVideoSrc();
    const muted =
      state.previewMuted() ||
      (state.settings().muteAudioOnBeepPreview && isActiveBeeped());
    const volume = dragVolume() ?? state.settings().previewVolume;
    if (!src || !videoEl) return;
    if (videoEl.muted !== muted) {
      videoEl.muted = muted;
    }
    if (Math.abs(videoEl.volume - volume) > 0.001) {
      videoEl.volume = volume;
    }
  });

  // High-performance 60fps <canvas> redaction overlay loop (no whole-tree DOM churn)
  function drawRedactionCanvas(): void {
    const canvas = canvasEl;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    const dpr = window.devicePixelRatio || 1;
    const targetW = Math.round(rect.width * dpr);
    const targetH = Math.round(rect.height * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.save();
    ctx.scale(dpr, dpr);
    ctx.clearRect(0, 0, rect.width, rect.height);

    const frame = msToFrame(state.currentMs(), safeFrameRate(state.project().media.fps));
    const cfg = state.shieldCfg();
    const tracks = state.tracks();
    const verdicts = state.trackVerdicts();
    const selectedId = state.selectedTrackId();
    const showMasks = state.showMasks();
    const showMargin = state.showZeroLeakMargin();
    const showTrackBoxes = state.settings().showTrackBoxes;
    const hasLiveVideo =
      activeVideoSrc() !== null &&
      videoEl !== undefined &&
      videoEl.readyState >= 2 &&
      videoEl.videoWidth > 0;
    const vr = getContentRect(rect.width, rect.height);

    const hits: RenderedTrackHit[] = [];

    for (let idx = 0; idx < tracks.length; idx++) {
      const track = tracks[idx];
      const interp = interpolateTrackAt(track, frame, cfg);
      if (!interp) continue;
      hits.push({ track, idx, interp });

      const p = interp.padded;
      const r = interp.raw;
      const x = vr.x + p.x * vr.w;
      const y = vr.y + p.y * vr.h;
      const w = p.w * vr.w;
      const h = p.h * vr.h;

      const isRejected = verdicts[track.track_id] === "not_pii";
      const isSelected = selectedId === track.track_id;
      const color = trackColor(track, isRejected);
      const shouldMask =
        showMasks && track.enabled && !track.whitelisted && !isRejected;

      // 1. Mask Fill (Gaussian / Pixelate / Solid)
      if (shouldMask && w > 1 && h > 1) {
        ctx.save();
        ctx.beginPath();
        ctx.roundRect(x, y, w, h, 4);
        ctx.clip();

        if (cfg.blur_style === "solid_mask") {
          ctx.fillStyle = "#0b0c0e";
          ctx.fillRect(x, y, w, h);
        } else if (cfg.blur_style === "pixelate") {
          const cell = Math.max(6, Math.round(Math.min(w, h) / 6));
          if (hasLiveVideo && videoEl) {
            ctx.imageSmoothingEnabled = false;
            const sx = p.x * videoEl.videoWidth;
            const sy = p.y * videoEl.videoHeight;
            const sw = Math.max(1, p.w * videoEl.videoWidth);
            const sh = Math.max(1, p.h * videoEl.videoHeight);
            const tmpW = Math.max(2, Math.round(w / cell));
            const tmpH = Math.max(2, Math.round(h / cell));
            if (!pixelateOffscreen) {
              pixelateOffscreen = document.createElement("canvas");
            }
            if (
              pixelateOffscreen.width !== tmpW ||
              pixelateOffscreen.height !== tmpH
            ) {
              pixelateOffscreen.width = tmpW;
              pixelateOffscreen.height = tmpH;
            }
            const octx = pixelateOffscreen.getContext("2d");
            if (octx) {
              octx.clearRect(0, 0, tmpW, tmpH);
              octx.drawImage(videoEl, sx, sy, sw, sh, 0, 0, tmpW, tmpH);
              ctx.drawImage(pixelateOffscreen, 0, 0, tmpW, tmpH, x, y, w, h);
            }
            ctx.imageSmoothingEnabled = true;
          } else {
            for (let py = y; py < y + h; py += cell) {
              for (let px = x; px < x + w; px += cell) {
                const odd =
                  (Math.floor((px - x) / cell) + Math.floor((py - y) / cell)) % 2 === 0;
                ctx.fillStyle = odd
                  ? "rgba(22, 26, 36, 0.88)"
                  : "rgba(38, 44, 58, 0.88)";
                ctx.fillRect(px, py, cell, cell);
              }
            }
          }
        } else {
          // Gaussian blur preview
          if (hasLiveVideo && videoEl) {
            ctx.filter = "blur(12px)";
            ctx.drawImage(
              videoEl,
              p.x * videoEl.videoWidth,
              p.y * videoEl.videoHeight,
              Math.max(1, p.w * videoEl.videoWidth),
              Math.max(1, p.h * videoEl.videoHeight),
              x - 10,
              y - 10,
              w + 20,
              h + 20
            );
            ctx.filter = "none";
          } else {
            ctx.fillStyle = "rgba(18, 22, 30, 0.72)";
            ctx.fillRect(x, y, w, h);
            const grad = ctx.createRadialGradient(
              x + w * 0.5,
              y + h * 0.5,
              2,
              x + w * 0.5,
              y + h * 0.5,
              Math.max(w, h) * 0.6
            );
            grad.addColorStop(0, "rgba(255, 255, 255, 0.16)");
            grad.addColorStop(1, "rgba(10, 12, 18, 0.35)");
            ctx.fillStyle = grad;
            ctx.fillRect(x, y, w, h);
          }
        }
        ctx.restore();
      }

      // 2. Zero-Leak inner raw detection box (+10% margin visualization)
      if (showMargin && cfg.spatial_padding_ratio > 0.001 && !isRejected) {
        ctx.save();
        ctx.strokeStyle = "rgba(255, 255, 255, 0.45)";
        ctx.lineWidth = 1;
        ctx.setLineDash([3, 3]);
        ctx.strokeRect(
          vr.x + r.x * vr.w,
          vr.y + r.y * vr.h,
          r.w * vr.w,
          r.h * vr.h
        );
        ctx.restore();
      }

      // 3. Outer Padded Detection Box Border, Corner Handles & Tag
      if (showTrackBoxes) {
        ctx.save();
        ctx.strokeStyle = color;
        ctx.lineWidth = isSelected ? 2 : 1.5;
        if (track.whitelisted) {
          ctx.setLineDash([5, 4]);
        } else if (isRejected || (!track.enabled && !track.whitelisted)) {
          ctx.setLineDash([2, 3]);
          ctx.globalAlpha = 0.55;
        }
        ctx.strokeRect(x, y, w, h);
        ctx.restore();

        // 4. Corner Handles for Selected Track
        if (isSelected) {
          ctx.save();
          ctx.fillStyle = "#ffffff";
          ctx.strokeStyle = "rgba(0,0,0,0.45)";
          ctx.lineWidth = 1;
          const hs = 7;
          const corners = [
            [x - hs / 2, y - hs / 2],
            [x + w - hs / 2, y - hs / 2],
            [x - hs / 2, y + h - hs / 2],
            [x + w - hs / 2, y + h - hs / 2],
          ];
          for (const [cx, cy] of corners) {
            ctx.fillRect(cx, cy, hs, hs);
            ctx.strokeRect(cx, cy, hs, hs);
          }
          ctx.restore();
        }

        // 5. Track Label Tag
        const tagText = `${trackKindLabel(track)} #${track.track_id}`;
        ctx.save();
        ctx.font = '600 10px ui-monospace, SFMono-Regular, Menlo, monospace';
        const tm = ctx.measureText(tagText);
        const tagW = tm.width + 10;
        const tagH = 16;
        const tagY = y >= tagH + 4 ? y - tagH - 3 : y + 3;
        const tagX = clamp(x, vr.x + 2, Math.max(vr.x + 2, vr.x + vr.w - tagW - 2));
        ctx.fillStyle = color;
        ctx.beginPath();
        ctx.roundRect(tagX, tagY, tagW, tagH, 4);
        ctx.fill();
        ctx.fillStyle = track.kind === "face" && !track.whitelisted && !isRejected ? "#ffffff" : "#0b0d10";
        ctx.fillText(tagText, tagX + 5, tagY + 11.5);
        ctx.restore();
      }
    }

    lastHits = hits;

    // 6. Live Dashed Manual Mask Preview while dragging in draw mode
    if (dragState && dragState.kind === "draw") {
      const dx1 = Math.min(dragState.startX, dragState.curX);
      const dy1 = Math.min(dragState.startY, dragState.curY);
      const dx2 = Math.max(dragState.startX, dragState.curX);
      const dy2 = Math.max(dragState.startY, dragState.curY);
      const rx = vr.x + dx1 * vr.w;
      const ry = vr.y + dy1 * vr.h;
      const rw = (dx2 - dx1) * vr.w;
      const rh = (dy2 - dy1) * vr.h;
      const drawColor = kindColor(dragState.maskKind);

      ctx.save();
      ctx.fillStyle = "rgba(10, 132, 255, 0.16)";
      ctx.fillRect(rx, ry, rw, rh);
      ctx.strokeStyle = drawColor;
      ctx.lineWidth = 2;
      ctx.setLineDash([6, 4]);
      ctx.strokeRect(rx, ry, rw, rh);
      ctx.setLineDash([]);

      const previewLabel = `New ${kindDisplayName(dragState.maskKind)}`;
      ctx.font = "600 10px ui-monospace, SFMono-Regular, Menlo, monospace";
      const tm = ctx.measureText(previewLabel);
      const tagW = tm.width + 10;
      const tagH = 16;
      const tagY = ry >= tagH + 4 ? ry - tagH - 3 : ry + 3;
      ctx.fillStyle = drawColor;
      ctx.beginPath();
      ctx.roundRect(rx, tagY, tagW, tagH, 4);
      ctx.fill();
      ctx.fillStyle = dragState.maskKind === "face" ? "#ffffff" : "#0b0d10";
      ctx.fillText(previewLabel, rx + 5, tagY + 11.5);
      ctx.restore();
    }

    ctx.restore();
  }

  // Redraw redaction canvas reactively whenever state changes while paused (avoiding idle 60fps CPU burn)
  createEffect(() => {
    state.currentMs();
    state.tracks();
    state.trackVerdicts();
    state.shieldCfg();
    state.showMasks();
    state.showZeroLeakMargin();
    state.settings().showTrackBoxes;
    state.selectedTrackId();
    state.videoReady();
    viewportDims();
    drawRedactionCanvas();
  });

  onMount(() => {
    let rafId = 0;
    const tick = () => {
      const isActiveVideoPlaying =
        activeVideoSrc() !== null &&
        videoEl !== undefined &&
        !videoEl.paused &&
        !videoEl.ended;
      // If real video is playing (and not mid-seek), pull its smooth timestamp into state
      if (isActiveVideoPlaying && videoEl && !videoEl.seeking) {
        const rawMs = Math.round(videoEl.currentTime * 1000);
        // A/B loop review points: when the video runs past B, jump the element
        // back to A so the passage repeats (the state playhead follows below).
        const region = state.abLoopRegion();
        const ms = wrapPlayheadInABLoop(rawMs, region);
        if (ms !== rawMs && videoEl) {
          videoEl.currentTime = ms / 1000;
        }
        if (Math.abs(ms - state.currentMs()) >= 8) {
          state.setCurrentMs(ms);
        }
      }
      if (state.playing() || isActiveVideoPlaying || dragState !== null) {
        drawRedactionCanvas();
      }
      rafId = window.requestAnimationFrame(tick);
    };
    rafId = window.requestAnimationFrame(tick);

    const syncViewportDims = () => {
      if (!viewportEl) return;
      const r = viewportEl.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        setViewportDims({ w: r.width, h: r.height });
      }
    };
    syncViewportDims();
    const ro = new ResizeObserver(() => {
      syncViewportDims();
      drawRedactionCanvas();
    });
    if (viewportEl) ro.observe(viewportEl);

    // Keep the fullscreen icon in sync with the browser's fullscreen state
    // (covers Esc-to-exit, which bypasses the toggle).
    const onFullscreenChange = (): void => {
      setIsFullscreen(document.fullscreenElement === stageAreaEl);
    };
    document.addEventListener("fullscreenchange", onFullscreenChange);

    // Single-key F toggles the fullscreen cinema preview, honouring the same
    // guards as the global NLE shortcuts (IME composition, text editing, and
    // the "single-key shortcuts" setting). The global ⌘F search shortcut is
    // unaffected because it always carries a modifier.
    const isTextEditableElement = (el: EventTarget | null): boolean => {
      if (!(el instanceof HTMLElement)) return false;
      const tag = el.tagName;
      return (
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        el.isContentEditable
      );
    };
    const onFullscreenKey = (evt: KeyboardEvent): void => {
      if (evt.isComposing || evt.keyCode === 229) return;
      if (evt.key.toLowerCase() !== "f" || evt.ctrlKey || evt.metaKey || evt.altKey) {
        return;
      }
      if (isTextEditableElement(evt.target) || isTextEditableElement(document.activeElement)) {
        return;
      }
      if (!state.settings().enableSingleKeyShortcuts) return;
      evt.preventDefault();
      toggleStageFullscreen();
    };
    document.addEventListener("keydown", onFullscreenKey);

    onCleanup(() => {
      window.cancelAnimationFrame(rafId);
      ro.disconnect();
      document.removeEventListener("fullscreenchange", onFullscreenChange);
      document.removeEventListener("keydown", onFullscreenKey);
    });
  });

  function hitTestTrack(clientX: number, clientY: number): RenderedTrackHit | null {
    const canvas = canvasEl;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const vr = getContentRect(rect.width, rect.height);
    if (vr.w <= 0 || vr.h <= 0) return null;
    const nx = (clientX - rect.left - vr.x) / vr.w;
    const ny = (clientY - rect.top - vr.y) / vr.h;

    // Check in reverse paint order so topmost boxes win
    for (let i = lastHits.length - 1; i >= 0; i--) {
      const h = lastHits[i];
      const b = h.interp.padded;
      if (nx >= b.x && nx <= b.x + b.w && ny >= b.y && ny <= b.y + b.h) {
        return h;
      }
    }
    return null;
  }

  function hitTestSelectedCorner(
    clientX: number,
    clientY: number
  ): { hit: RenderedTrackHit; corner: ResizeCorner } | null {
    const canvas = canvasEl;
    const selectedId = state.selectedTrackId();
    if (!canvas || selectedId === null) return null;
    const hit = lastHits.find((h) => h.track.track_id === selectedId);
    if (!hit) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return null;
    const vr = getContentRect(rect.width, rect.height);
    const px = clientX - rect.left;
    const py = clientY - rect.top;
    const p = hit.interp.padded;
    const corners: [ResizeCorner, number, number][] = [
      ["nw", vr.x + p.x * vr.w, vr.y + p.y * vr.h],
      ["ne", vr.x + (p.x + p.w) * vr.w, vr.y + p.y * vr.h],
      ["sw", vr.x + p.x * vr.w, vr.y + (p.y + p.h) * vr.h],
      ["se", vr.x + (p.x + p.w) * vr.w, vr.y + (p.y + p.h) * vr.h],
    ];
    for (const [corner, cx, cy] of corners) {
      if (Math.hypot(px - cx, py - cy) <= HANDLE_HIT_RADIUS_PX) {
        return { hit, corner };
      }
    }
    return null;
  }

  function cursorForCorner(corner: ResizeCorner): string {
    return corner === "nw" || corner === "se" ? "nwse-resize" : "nesw-resize";
  }

  function releaseCanvasPointer(
    el: HTMLCanvasElement,
    pointerId: number
  ): void {
    try {
      if (el.hasPointerCapture(pointerId)) {
        el.releasePointerCapture(pointerId);
      }
    } catch {
      // Ignore if pointer capture already released
    }
  }

  function onCanvasPointerDown(e: PointerEvent & { currentTarget: HTMLCanvasElement }): void {
    if (e.button !== 0) return;
    const canvas = e.currentTarget;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    const vr = getContentRect(rect.width, rect.height);
    if (vr.w <= 0 || vr.h <= 0) return;

    const drawKind = state.drawingMaskKind();
    if (drawKind !== null) {
      const nx = clamp((e.clientX - rect.left - vr.x) / vr.w, 0, 1);
      const ny = clamp((e.clientY - rect.top - vr.y) / vr.h, 0, 1);
      dragState = {
        kind: "draw",
        maskKind: drawKind,
        pointerId: e.pointerId,
        startX: nx,
        startY: ny,
        curX: nx,
        curY: ny,
      };
      canvas.setPointerCapture(e.pointerId);
      setCanvasCursor("crosshair");
      return;
    }

    // 1. Check corner handles of currently selected visible track first
    const cornerHit = hitTestSelectedCorner(e.clientX, e.clientY);
    if (cornerHit) {
      dragState = {
        kind: "resize",
        corner: cornerHit.corner,
        pointerId: e.pointerId,
        trackId: cornerHit.hit.track.track_id,
        frameIndex: currentFrame(),
        origRaw: { ...cornerHit.hit.interp.raw },
        startClientX: e.clientX,
        startClientY: e.clientY,
        undoPushed: false,
      };
      canvas.setPointerCapture(e.pointerId);
      setCanvasCursor(cursorForCorner(cornerHit.corner));
      return;
    }

    // 2. Else check hit against any visible track -> select & start move
    const hit = hitTestTrack(e.clientX, e.clientY);
    if (hit) {
      state.setSelectedTrackId(hit.track.track_id);
      state.setMode("shield");
      dragState = {
        kind: "move",
        pointerId: e.pointerId,
        trackId: hit.track.track_id,
        frameIndex: currentFrame(),
        origRaw: { ...hit.interp.raw },
        startClientX: e.clientX,
        startClientY: e.clientY,
        undoPushed: false,
      };
      canvas.setPointerCapture(e.pointerId);
      setCanvasCursor("grabbing");
      return;
    }

    // 3. Clicked empty background -> deselect
    state.setSelectedTrackId(null);
  }

  function onCanvasPointerMove(e: PointerEvent & { currentTarget: HTMLCanvasElement }): void {
    const canvas = e.currentTarget;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;

    const drag = dragState;
    if (!drag) {
      if (state.drawingMaskKind() !== null) {
        setCanvasCursor("crosshair");
        return;
      }
      const cornerHit = hitTestSelectedCorner(e.clientX, e.clientY);
      if (cornerHit) {
        setCanvasCursor(cursorForCorner(cornerHit.corner));
        return;
      }
      const hit = hitTestTrack(e.clientX, e.clientY);
      setCanvasCursor(hit ? "move" : "pointer");
      return;
    }

    if (drag.pointerId !== e.pointerId) return;

    const vr = getContentRect(rect.width, rect.height);
    if (vr.w <= 0 || vr.h <= 0) return;

    if (drag.kind === "draw") {
      drag.curX = clamp((e.clientX - rect.left - vr.x) / vr.w, 0, 1);
      drag.curY = clamp((e.clientY - rect.top - vr.y) / vr.h, 0, 1);
      return;
    }

    const dxPx = e.clientX - drag.startClientX;
    const dyPx = e.clientY - drag.startClientY;
    if (!drag.undoPushed) {
      if (Math.hypot(dxPx, dyPx) <= 3) return;
      state.pushUndo(drag.kind === "move" ? "Move redaction box" : "Resize redaction box");
      drag.undoPushed = true;
    }

    const dnx = dxPx / vr.w;
    const dny = dyPx / vr.h;
    let nextBox: NormalizedBox;

    if (drag.kind === "move") {
      const w = clamp(drag.origRaw.w, MIN_BOX_SIZE, 1);
      const h = clamp(drag.origRaw.h, MIN_BOX_SIZE, 1);
      const x = clamp(drag.origRaw.x + dnx, 0, 1 - w);
      const y = clamp(drag.origRaw.y + dny, 0, 1 - h);
      nextBox = { x, y, w, h };
    } else {
      const origLeft = drag.origRaw.x;
      const origTop = drag.origRaw.y;
      const origRight = drag.origRaw.x + drag.origRaw.w;
      const origBottom = drag.origRaw.y + drag.origRaw.h;

      let left = origLeft;
      let top = origTop;
      let right = origRight;
      let bottom = origBottom;

      if (drag.corner === "nw" || drag.corner === "sw") {
        left = clamp(origLeft + dnx, 0, origRight - MIN_BOX_SIZE);
      } else {
        right = clamp(origRight + dnx, origLeft + MIN_BOX_SIZE, 1);
      }
      if (drag.corner === "nw" || drag.corner === "ne") {
        top = clamp(origTop + dny, 0, origBottom - MIN_BOX_SIZE);
      } else {
        bottom = clamp(origBottom + dny, origTop + MIN_BOX_SIZE, 1);
      }

      nextBox = {
        x: left,
        y: top,
        w: Math.max(MIN_BOX_SIZE, right - left),
        h: Math.max(MIN_BOX_SIZE, bottom - top),
      };
    }

    const targetTrackId = drag.trackId;
    const targetFrame = drag.frameIndex;
    state.setTracks((prev) =>
      prev.map((tr) =>
        tr.track_id === targetTrackId
          ? upsertTrackKeyframe(tr, targetFrame, nextBox)
          : tr
      )
    );
  }

  function onCanvasPointerUp(e: PointerEvent & { currentTarget: HTMLCanvasElement }): void {
    const canvas = e.currentTarget;
    const drag = dragState;
    if (!drag || drag.pointerId !== e.pointerId) return;

    dragState = null;
    releaseCanvasPointer(canvas, e.pointerId);

    if (drag.kind === "draw") {
      const x = Math.min(drag.startX, drag.curX);
      const y = Math.min(drag.startY, drag.curY);
      const w = Math.abs(drag.curX - drag.startX);
      const h = Math.abs(drag.curY - drag.startY);

      if (w > MIN_DRAW_SIZE && h > MIN_DRAW_SIZE) {
        const bbox: NormalizedBox = {
          x: clamp(x, 0, 1 - MIN_BOX_SIZE),
          y: clamp(y, 0, 1 - MIN_BOX_SIZE),
          w: clamp(w, MIN_BOX_SIZE, 1 - x),
          h: clamp(h, MIN_BOX_SIZE, 1 - y),
        };
        const startFrame = currentFrame();
        const maskDurSec = Math.max(1, state.settings().manualMaskDurationSec);
        const endFrame = Math.min(
          totalFrames(),
          startFrame + Math.round(fps() * maskDurSec)
        );
        const newTrackId =
          state.tracks().reduce((maxId, t) => Math.max(maxId, t.track_id), 0) + 1;
        const keyframes =
          endFrame > startFrame
            ? [
                { frame_index: startFrame, bbox, confidence: 1.0 },
                { frame_index: endFrame, bbox: { ...bbox }, confidence: 1.0 },
              ]
            : [{ frame_index: startFrame, bbox, confidence: 1.0 }];

        const newTrack: RedactionTrack = {
          track_id: newTrackId,
          kind: drag.maskKind,
          enabled: true,
          whitelisted: false,
          keyframes,
        };

        state.pushUndo("Draw manual redaction");
        state.setTracks((prev) => [...prev, newTrack]);
        state.setManualTrackIds((prev) => {
          const next = new Set(prev);
          next.add(newTrackId);
          return next;
        });
        state.setSelectedTrackId(newTrackId);
        state.setMode("shield");
        state.setDrawingMaskKind(null);
        setCanvasCursor("pointer");
        state.recordLabelCorrection({
          feature: "vision_shield",
          correction: "missing_label",
          machine_label: null,
          user_label: drag.maskKind,
          user_bbox: bbox,
          user_start_ms: frameToMs(startFrame, fps()),
          user_end_ms: frameToMs(endFrame, fps()),
          model_version: state.visionModelVersionForKind(drag.maskKind),
        });
        state.notify(
          "success",
          `Added manual ${kindDisplayName(drag.maskKind)} mask #${newTrackId}`
        );
      } else {
        setCanvasCursor("crosshair");
      }
      return;
    }

    if ((drag.kind === "move" || drag.kind === "resize") && drag.undoPushed) {
      const updatedTrack = state
        .tracks()
        .find((t) => t.track_id === drag.trackId);
      if (updatedTrack) {
        const kf = updatedTrack.keyframes.find(
          (k) => k.frame_index === drag.frameIndex
        );
        if (kf) {
          const tsMs = frameToMs(drag.frameIndex, fps());
          state.recordLabelCorrection({
            feature: "vision_shield",
            correction: "adjusted_bounds",
            machine_label: updatedTrack.kind,
            user_label: updatedTrack.kind,
            machine_bbox: drag.origRaw,
            user_bbox: kf.bbox,
            machine_start_ms: tsMs,
            machine_end_ms: tsMs,
            user_start_ms: tsMs,
            user_end_ms: tsMs,
            model_version: state.visionModelVersionForKind(updatedTrack.kind),
            machine_confidence: updatedTrack.keyframes[0]?.confidence ?? null,
          });
        }
      }
    }

    setCanvasCursor("pointer");
  }

  function onCanvasPointerCancel(e: PointerEvent & { currentTarget: HTMLCanvasElement }): void {
    const drag = dragState;
    if (drag && drag.pointerId === e.pointerId) {
      dragState = null;
      releaseCanvasPointer(e.currentTarget, e.pointerId);
      setCanvasCursor(state.drawingMaskKind() !== null ? "crosshair" : "pointer");
    }
  }

  function toggleWhitelist(trackId: number): void {
    state.toggleFaceWhitelist(trackId, "Host");
  }

  const selectedVisibleTrack = createMemo(() => {
    const tid = state.selectedTrackId();
    if (tid === null) return null;
    const track = state.tracks().find((t) => t.track_id === tid);
    if (!track) return null;
    const interp = interpolateTrackAt(track, currentFrame(), state.shieldCfg());
    if (!interp) return null;
    return { track, interp };
  });

  const demoSubjects = createMemo(() => {
    if (!state.isDemoMedia() || activeVideoSrc() !== null) return [];
    const frame = currentFrame();
    const cfg = state.shieldCfg();
    return state
      .tracks()
      .map((track) => {
        const interp = interpolateTrackAt(track, frame, cfg);
        return interp ? { track, interp } : null;
      })
      .filter((x): x is { track: RedactionTrack; interp: InterpolatedBox } => x !== null);
  });

  return (
    <section class="tc-stage-wrap">
      <div class="tc-stage-canvas-area" ref={stageAreaEl}>
        {/* Hover-revealed Minimal Stage HUD */}
        <Show
          when={
            state.settings().stageHudMode !== "hidden" ||
            state.drawingMaskKind() !== null ||
            state.showViewMenu()
          }
        >
          <div
            class={
              state.showViewMenu() ||
              state.drawingMaskKind() !== null ||
              state.settings().stageHudMode === "always"
                ? "tc-stage-hud tc-stage-hud--pinned"
                : "tc-stage-hud tc-stage-hud--hoverable"
            }
          >
          <div class="tc-stage-hud__group">
            <Show when={state.isDemoMedia()}>
              <span class="tc-hud-chip">Demo</span>
            </Show>
            <Show when={state.project().is_nda_private}>
              <span class="tc-hud-chip tc-hud-chip--nda">
                <IconLock />
                NDA
              </span>
            </Show>
            <Show when={state.drawingMaskKind()}>
              {(drawKind) => (
                <button aria-label="Click or press Esc to exit manual mask draw mode"
                  class="tc-hud-chip tc-hud-chip--btn"
                  title="Click or press Esc to exit manual mask draw mode"
                  onClick={() => state.setDrawingMaskKind(null)}
                >
                  Draw {kindDisplayName(drawKind())} · Esc to cancel
                </button>
              )}
            </Show>
          </div>

          <div class="tc-stage-hud__group">
            <button aria-label="Viewer overlay options"
              class="tc-hud-chip tc-hud-chip--btn"
              title="Viewer overlay options"
              onClick={() => {
                const next = !state.showViewMenu();
                state.closeOverlays();
                state.setShowViewMenu(next);
              }}
            >
              <IconSliders />
              View
              <IconChevronDown />
            </button>
          </div>
          </div>
        </Show>

        {/* View Options Glass Popover */}
        <Show when={state.showViewMenu()}>
          <div
            class="tc-click-away"
            onClick={() => state.setShowViewMenu(false)}
          />
          <div class="tc-popover tc-popover--view tc-glass-thick">
            <div class="tc-popover__heading">Stage Overlays</div>
            <div class="tc-form-row">
              <span class="tc-form-row__label">Live blur masks</span>
              <button
                class={state.showMasks() ? "tc-switch tc-switch--on" : "tc-switch"}
                role="switch"
                aria-checked={state.showMasks()}
                onClick={() => state.setShowMasks(!state.showMasks())}
              />
            </div>
            <div class="tc-form-row">
              <span class="tc-form-row__label">Zero-Leak margin</span>
              <button
                class={
                  state.showZeroLeakMargin()
                    ? "tc-switch tc-switch--on"
                    : "tc-switch"
                }
                role="switch"
                aria-checked={state.showZeroLeakMargin()}
                onClick={() =>
                  state.setShowZeroLeakMargin(!state.showZeroLeakMargin())
                }
              />
            </div>
            <div class="tc-form-row">
              <span class="tc-form-row__label">Subtitle preview</span>
              <button
                class={
                  state.showSubtitlesOverlay()
                    ? "tc-switch tc-switch--on"
                    : "tc-switch"
                }
                role="switch"
                aria-checked={state.showSubtitlesOverlay()}
                onClick={() =>
                  state.setShowSubtitlesOverlay(!state.showSubtitlesOverlay())
                }
              />
            </div>
          </div>
        </Show>

        {/* 16:9 Cinema Frame */}
        <div class="tc-stage-viewport" ref={viewportEl}>
          <Show
            when={activeVideoSrc()}
            fallback={
              <div class="tc-demo-scene">
                <div class="tc-demo-scene__sky-glow" />
                <div class="tc-demo-scene__city" />
                <div class="tc-demo-scene__road">
                  <div class="tc-demo-scene__lane-dash" />
                </div>

                <For each={demoSubjects()}>
                  {({ track, interp }) => {
                    const style = () => ({
                      left: `${(interp.raw.x * 100).toFixed(2)}%`,
                      top: `${(interp.raw.y * 100).toFixed(2)}%`,
                      width: `${(interp.raw.w * 100).toFixed(2)}%`,
                      height: `${(interp.raw.h * 100).toFixed(2)}%`,
                    });

                    if (track.kind === "license_plate") {
                      return (
                        <div
                          class="tc-demo-subject tc-demo-subject--plate"
                          style={style()}
                        >
                          <span>59-X3</span>
                          <span>829.41</span>
                        </div>
                      );
                    }
                    if (track.kind === "face" && track.whitelisted) {
                      return (
                        <div
                          class="tc-demo-subject tc-demo-subject--creator"
                          style={style()}
                        >
                          <span class="tc-demo-subject__cap">HOST</span>
                        </div>
                      );
                    }
                    if (track.kind === "face") {
                      return (
                        <div
                          class="tc-demo-subject tc-demo-subject--bystander"
                          style={style()}
                        >
                          <span class="tc-demo-subject__cap">PASSERBY</span>
                        </div>
                      );
                    }
                    return (
                      <div
                        class="tc-demo-subject tc-demo-subject--pii"
                        style={style()}
                      >
                        <span class="tc-demo-subject__sub">
                          Notification · Zalo
                        </span>
                        <span>OTP: 482910 · minh@tinycut.dev</span>
                      </div>
                    );
                  }}
                </For>
              </div>
            }
          >
            {(src) => (
              <video
                ref={videoEl}
                class="tc-video-el"
                src={src()}
                preload="auto"
                playsinline
                onLoadedMetadata={(e) => {
                  const v = e.currentTarget;
                  if (Number.isFinite(v.duration) && v.duration > 0) {
                    const durMs = Math.round(v.duration * 1000);
                    if (Math.abs(durMs - state.project().media.duration_ms) > 500) {
                      state.setProject((p) => ({
                        ...p,
                        media: { ...p.media, duration_ms: durMs },
                      }));
                    }
                  }
                  v.currentTime = state.currentMs() / 1000;
                }}
                onLoadedData={() => {
                  state.setVideoReady(true);
                }}
                onCanPlay={(e) => {
                  state.setVideoReady(true);
                  const v = e.currentTarget;
                  if (state.playing() && v.paused) {
                    void v.play().catch(() => {
                      state.setPlaying(false);
                    });
                  }
                }}
                onError={() => {
                  setVideoLoadError(true);
                  state.setVideoReady(false);
                }}
                onEnded={() => state.setPlaying(false)}
              />
            )}
          </Show>

          {/* 60fps <canvas> Redaction Overlay */}
          <canvas
            ref={canvasEl}
            class="tc-redaction-canvas"
            style={{
              cursor:
                state.drawingMaskKind() !== null
                  ? "crosshair"
                  : canvasCursor(),
            }}
            onPointerDown={onCanvasPointerDown}
            onPointerMove={onCanvasPointerMove}
            onPointerUp={onCanvasPointerUp}
            onPointerCancel={onCanvasPointerCancel}
            onLostPointerCapture={(e) => {
              if (dragState && dragState.pointerId === e.pointerId) {
                dragState = null;
                setCanvasCursor(
                  state.drawingMaskKind() !== null ? "crosshair" : "pointer"
                );
              }
            }}
            onDblClick={(e) => {
              if (state.drawingMaskKind() !== null) return;
              const hit = hitTestTrack(e.clientX, e.clientY);
              if (hit && hit.track.kind === "face") {
                toggleWhitelist(hit.track.track_id);
              }
            }}
          />

          {/* Floating Quick-Action Pill for Selected Track */}
          <Show
            when={
              state.settings().showTrackActionPill &&
              state.drawingMaskKind() === null &&
              selectedVisibleTrack()
            }
          >
            {(sel) => {
              const p = () => sel().interp.padded;
              const t = () => sel().track;
              const confPct = () => Math.round(sel().interp.confidence * 100);
              const pillPos = () => {
                const dims = viewportDims();
                const vr = getContentRect(dims.w, dims.h);
                const halfPillPx = t().kind === "face" ? 128 : 76;
                const cxPx = vr.x + (p().x + p().w * 0.5) * vr.w;
                const clampedX =
                  dims.w <= halfPillPx * 2 + 16
                    ? dims.w * 0.5
                    : clamp(cxPx, halfPillPx + 8, dims.w - halfPillPx - 8);
                const byPx = clamp(
                  vr.y + (p().y + p().h) * vr.h,
                  8,
                  Math.max(8, dims.h - 36)
                );
                return {
                  left: `${clampedX.toFixed(1)}px`,
                  top: `${byPx.toFixed(1)}px`,
                };
              };
              return (
                <div
                  class="tc-rbox-selected-bar"
                  style={pillPos()}
                  onClick={(e) => e.stopPropagation()}
                >
                  <span class="tc-rbox__pill-conf tc-mono">{confPct()}%</span>
                  <Show when={t().kind === "face"}>
                    <button
                      class="tc-rbox__pill-btn tc-rbox__pill-btn--wl"
                      onClick={() => toggleWhitelist(t().track_id)}
                    >
                      {t().whitelisted ? "Un-whitelist" : "Keep Creator"}
                    </button>
                  </Show>
                  <button
                    class="tc-rbox__pill-btn tc-rbox__pill-btn--rej"
                    onClick={() => state.markTrackNotPii(t().track_id)}
                  >
                    Not PII
                  </button>
                  <button
                    class="tc-rbox__pill-btn"
                    onClick={() => {
                      const tid = t().track_id;
                      state.pushUndo("Toggle privacy track blur");
                      let nowEnabled = false;
                      state.setTracks((prev) =>
                        prev.map((tr) => {
                          if (tr.track_id === tid) {
                            nowEnabled = !tr.enabled;
                            return {
                              ...tr,
                              enabled: nowEnabled,
                              whitelisted: nowEnabled ? false : tr.whitelisted,
                            };
                          }
                          return tr;
                        })
                      );
                      if (nowEnabled) {
                        state.setTrackVerdicts((v) => {
                          const next = { ...v };
                          delete next[tid];
                          return next;
                        });
                      }
                    }}
                  >
                    {t().enabled ? "Disable" : "Blur"}
                  </button>
                </div>
              );
            }}
          </Show>

          {/* Burn-In Subtitle Preview */}
          <Show when={state.showSubtitlesOverlay() && activeSeg()}>
            {(seg) => (
              <div class="tc-sub-overlay">
                <Show when={seg().speaker}>
                  {(sp) => <span class="tc-sub-overlay__speaker">{sp()}</span>}
                </Show>
                <div class="tc-sub-overlay__box">
                  <Show when={isActiveBeeped()}>
                    <span class="tc-sub-overlay__beep">[BEEP]</span>
                  </Show>
                  <Show
                    when={karaokeLine()}
                    fallback={<span>{seg().text}</span>}
                  >
                    {(line) => (
                      <For each={line().chunks}>
                        {(chunk) =>
                          chunk.isWord ? (
                            <span
                              class={
                                chunk.wordIndex === line().activeWordIndex
                                  ? "tc-sub-overlay__word tc-sub-overlay__word--active"
                                  : "tc-sub-overlay__word"
                              }
                            >
                              {chunk.text}
                            </span>
                          ) : (
                            chunk.text
                          )
                        }
                      </For>
                    )}
                  </Show>
                </div>
              </div>
            )}
          </Show>
        </div>

        {/* Floating Liquid Glass Transport Capsule */}
        <div class="tc-transport">
          <div class="tc-transport__group">
            <button aria-label="Jump to start (Home)"
              class="tc-transport__icon"
              title="Jump to start (Home)"
              onClick={() => state.seekMs(0)}
            >
              <IconSkipBack />
            </button>
            <button aria-label="Step back 1 frame"
              class="tc-transport__icon"
              title="Step back 1 frame"
              onClick={() => {
                const step = Math.max(16, Math.round(1000 / fps()));
                state.seekMs(Math.max(0, state.currentMs() - step));
              }}
            >
              <IconStepBack />
            </button>
            <button aria-label="Play / Pause (Space)"
              class="tc-transport__play"
              title="Play / Pause (Space)"
              onClick={() => state.togglePlay()}
            >
              <Show when={state.playing()} fallback={<IconPlay />}>
                <IconPause />
              </Show>
            </button>
            <button aria-label="Toggle loop playback (R)"
              class={
                state.loopPlayback()
                  ? "tc-transport__icon tc-transport__icon--active"
                  : "tc-transport__icon"
              }
              aria-pressed={state.loopPlayback()}
              title="Toggle loop playback (R)"
              onClick={() => {
                const next = !state.loopPlayback();
                state.setLoopPlayback(next);
                state.notify(
                  "info",
                  next
                    ? "Loop playback on — playhead wraps at the end"
                    : "Loop playback off"
                );
              }}
            >
              <IconLoop />
            </button>
            <Show when={state.loopPointAMs() !== null || state.loopPointBMs() !== null}>
              <div class="tc-transport__ab" role="group" aria-label="A/B loop">
                <button
                  class="tc-transport__ab-seek tc-mono"
                  aria-label={
                    state.abLoopRegion() !== null
                      ? `Jump to loop point A (A/B loop: ${describeABLoopRegion(state.abLoopRegion()!)})`
                      : "A/B loop incomplete — press { then } at the playhead"
                  }
                  title={
                    state.abLoopRegion() !== null
                      ? `A/B loop: ${describeABLoopRegion(state.abLoopRegion()!)} — click to jump to A`
                      : "A/B loop incomplete — place both points with { and }"
                  }
                  disabled={state.abLoopRegion() === null}
                  onClick={() => {
                    const region = state.abLoopRegion();
                    if (region !== null) {
                      state.seekMs(region.startMs);
                    }
                  }}
                >
                  <span class="tc-transport__ab-pt" data-set={state.loopPointAMs() !== null ? "true" : "false"}>A</span>
                  <span class="tc-transport__ab-dash" aria-hidden="true">–</span>
                  <span class="tc-transport__ab-pt" data-set={state.loopPointBMs() !== null ? "true" : "false"}>B</span>
                  <Show when={state.abLoopRegion()}>
                    {(region) => (
                      <span class="tc-transport__ab-span">
                        {formatABLoopSpan(region().endMs - region().startMs)}
                      </span>
                    )}
                  </Show>
                </button>
                <button
                  class="tc-transport__ab-clear"
                  aria-label="Clear A/B loop"
                  title="Clear A/B loop points"
                  onClick={() => state.clearABLoop()}
                >
                  <IconClose />
                </button>
              </div>
            </Show>
            <button aria-label="Step forward 1 frame"
              class="tc-transport__icon"
              title="Step forward 1 frame"
              onClick={() => {
                const step = Math.max(16, Math.round(1000 / fps()));
                state.seekMs(state.currentMs() + step);
              }}
            >
              <IconStepForward />
            </button>
            <button aria-label="Jump to end (End)"
              class="tc-transport__icon"
              title="Jump to end (End)"
              onClick={() => state.seekMs(timelineEndMs())}
            >
              <IconSkipForward />
            </button>
          </div>

          <div class="tc-transport__tc tc-mono">
            <button
              class="tc-transport__tc-toggle"
              aria-label={
                tcFormat() === "smpte"
                  ? "Switch timecode display to wall clock (HH:MM:SS.mmm)"
                  : "Switch timecode display to SMPTE frames (HH:MM:SS:FF)"
              }
              title={
                tcFormat() === "smpte"
                  ? "SMPTE timecode (HH:MM:SS:FF) — click for wall clock"
                  : "Wall clock (HH:MM:SS.mmm) — click for SMPTE frames"
              }
              onClick={() => {
                const next = tcFormat() === "smpte" ? "clock" : "smpte";
                state.updateSettings({ transportTimecodeSmpte: next === "smpte" });
                state.notify(
                  "info",
                  next === "smpte"
                    ? "Timecode display: SMPTE frames (HH:MM:SS:FF)"
                    : "Timecode display: wall clock (HH:MM:SS.mmm)"
                );
              }}
            >
              <span>{formatTransportTimecode(state.currentMs(), fps(), tcFormat())}</span>
              <span class="tc-transport__tc-total">
                {" "}
                /{" "}
                {formatTransportTimecode(state.project().media.duration_ms, fps(), tcFormat())}
              </span>
            </button>
          </div>

          <div class="tc-transport__group tc-transport__group--end">
            <button aria-label={state.previewMuted() ? "Unmute preview audio (V)" : "Mute preview audio (V)"}
              class={
                state.previewMuted()
                  ? "tc-transport__icon tc-transport__icon--active"
                  : "tc-transport__icon"
              }
              aria-pressed={state.previewMuted()}
              title={state.previewMuted() ? "Unmute preview audio (V)" : "Mute preview audio (V)"}
              onClick={() => {
                const next = !state.previewMuted();
                if (!next && state.settings().previewVolume <= 0) {
                  // Unmuting into a zeroed slider would stay silent and look
                  // broken; bring the level back to full with the mute.
                  state.setPreviewVolume(1);
                }
                state.setPreviewMuted(next);
                state.notify(
                  "info",
                  next
                    ? "Preview audio muted (V)"
                    : `Preview audio on at ${previewVolumePercent(state.settings().previewVolume)}% (V)`
                );
              }}
            >
              <Show
                when={resolvePreviewVolumeTier(
                  state.settings().previewVolume,
                  state.previewMuted()
                ) === "muted"}
                fallback={<IconVolume />}
              >
                <IconVolumeOff />
              </Show>
            </button>
            <div class="tc-transport__volume">
              <input
                type="range"
                class="tc-volume-slider"
                min="0"
                max="1"
                step="0.01"
                value={dragVolume() ?? state.settings().previewVolume}
                aria-label={`Preview volume, ${previewVolumePercent(
                  dragVolume() ?? state.settings().previewVolume
                )} percent`}
                title={
                  state.previewMuted()
                    ? `Preview audio muted (V) — volume ${previewVolumePercent(
                        dragVolume() ?? state.settings().previewVolume
                      )}% — drag to unmute at this level`
                    : `Preview volume ${previewVolumePercent(
                        dragVolume() ?? state.settings().previewVolume
                      )}%`
                }
                onInput={(e) => {
                  const v = Number((e.currentTarget as HTMLInputElement).value);
                  const next = Number.isFinite(v) ? Math.max(0, Math.min(1, v)) : null;
                  setDragVolume(next);
                  // Dragging away from silence means "play this at this level":
                  // a slider moved while muted unmutes, so the preview never
                  // stays silent against the user's intent.
                  if (next !== null && next > 0 && state.previewMuted()) {
                    state.setPreviewMuted(false);
                  }
                }}
                onChange={(e) => {
                  const v = Number((e.currentTarget as HTMLInputElement).value);
                  const next = Number.isFinite(v) ? Math.max(0, Math.min(1, v)) : null;
                  setDragVolume(null);
                  if (next !== null) state.setPreviewVolume(next);
                }}
              />
            </div>
            <button aria-label={isFullscreen() ? "Exit fullscreen preview (F)" : "Fullscreen preview (F)"}
              class={
                isFullscreen()
                  ? "tc-transport__icon tc-transport__icon--active"
                  : "tc-transport__icon"
              }
              aria-pressed={isFullscreen()}
              title={isFullscreen() ? "Exit fullscreen preview (F / Esc)" : "Fullscreen preview (F)"}
              onClick={() => toggleStageFullscreen()}
            >
              <Show when={isFullscreen()} fallback={<IconExpand />}>
                <IconMinimize />
              </Show>
            </button>
            <button aria-label="Cycle playback speed (J / K / L)"
              class="tc-transport__rate tc-mono"
              title="Cycle playback speed (J / K / L)"
              onClick={() => {
                const r = state.playbackRate();
                const next =
                  Math.abs(r - 1.0) < 0.05
                    ? 1.5
                    : Math.abs(r - 1.5) < 0.05
                      ? 2.0
                      : 1.0;
                state.setPlaybackRate(next);
              }}
            >
              {state.playbackRate().toFixed(1)}×
            </button>
          </div>
        </div>
      </div>
    </section>
  );
};
