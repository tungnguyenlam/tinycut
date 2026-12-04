import { createSignal, onCleanup, onMount, Show, type Component } from "solid-js";
import { isTauriRuntime } from "../bridge";
import { useStudio } from "../state";
import { IconUpload } from "./Icons";

const MEDIA_EXT = /\.(mp4|mov|mkv|webm|avi|m4v|mp3|wav|m4a|aac|flac|ogg|opus)$/i;

function pickMediaFile(files: FileList | File[]): File | null {
  for (const f of files) {
    if (
      f.type.startsWith("video/") ||
      f.type.startsWith("audio/") ||
      MEDIA_EXT.test(f.name)
    ) {
      return f;
    }
  }
  return null;
}

/**
 * Full-window drag & drop affordance for the browser runtime. Tauri delivers
 * native drops through `onDragDropEvent`, so this only arms in plain browsers,
 * where it also prevents the window from navigating away on a stray drop.
 */
export const FileDropOverlay: Component = () => {
  const state = useStudio();
  const [visible, setVisible] = createSignal(false);
  let dragDepth = 0;

  onMount(() => {
    if (isTauriRuntime()) return;

    const hasFiles = (evt: DragEvent): boolean =>
      Array.from(evt.dataTransfer?.types ?? []).includes("Files");

    const onDragEnter = (evt: DragEvent) => {
      if (!hasFiles(evt)) return;
      evt.preventDefault();
      dragDepth += 1;
      setVisible(true);
    };

    const onDragOver = (evt: DragEvent) => {
      if (!hasFiles(evt)) return;
      evt.preventDefault(); // allow drop instead of navigating to the file
      if (evt.dataTransfer) evt.dataTransfer.dropEffect = "copy";
    };

    const onDragLeave = () => {
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) setVisible(false);
    };

    const onDrop = (evt: DragEvent) => {
      evt.preventDefault();
      dragDepth = 0;
      setVisible(false);
      const files = evt.dataTransfer?.files;
      if (!files || files.length === 0) return;
      const media = pickMediaFile(files);
      if (!media) {
        state.notify(
          "warning",
          "That file type isn't supported — drop a video or audio file"
        );
        return;
      }
      void state.openBrowserMediaFile(media).then((ok) => {
        if (ok) state.setMode("subtitles");
      });
    };

    window.addEventListener("dragenter", onDragEnter);
    window.addEventListener("dragover", onDragOver);
    window.addEventListener("dragleave", onDragLeave);
    window.addEventListener("drop", onDrop);
    onCleanup(() => {
      window.removeEventListener("dragenter", onDragEnter);
      window.removeEventListener("dragover", onDragOver);
      window.removeEventListener("dragleave", onDragLeave);
      window.removeEventListener("drop", onDrop);
    });
  });

  return (
    <Show when={visible()}>
      <div class="tc-drop-overlay" role="status" aria-live="assertive">
        <div class="tc-drop-overlay__card tc-glass-thick">
          <span class="tc-drop-overlay__icon">
            <IconUpload />
          </span>
          <div class="tc-drop-overlay__title">Drop video or audio to open</div>
          <div class="tc-drop-overlay__hint">
            MP4 · MOV · MKV · WebM · MP3 · WAV — playback stays in this browser
            tab
          </div>
        </div>
      </div>
    </Show>
  );
};