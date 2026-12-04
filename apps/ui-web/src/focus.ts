/**
 * Dialog focus management: traps Tab navigation inside an open sheet/modal,
 * moves initial focus into the dialog, and restores focus to the previously
 * focused element when the dialog closes.
 */

const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

function focusableWithin(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => el.getClientRects().length > 0
  );
}

/**
 * Arms a focus trap on `root`. Returns a disposer that removes the trap and
 * restores focus. Elements marked `data-autofocus` receive initial focus,
 * otherwise the first focusable control inside the dialog.
 */
export function startFocusTrap(root: HTMLElement): () => void {
  const previouslyFocused =
    document.activeElement instanceof HTMLElement ? document.activeElement : null;

  if (!root.hasAttribute("tabindex")) {
    root.setAttribute("tabindex", "-1");
  }

  const initial =
    root.querySelector<HTMLElement>("[data-autofocus]") ?? focusableWithin(root)[0];
  // Defer one tick so the entrance animation and browser focus settling don't fight.
  const initialTimer = window.setTimeout(() => {
    (initial ?? root).focus({ preventScroll: true });
  }, 0);

  const onKeyDown = (evt: KeyboardEvent) => {
    if (evt.key !== "Tab") return;
    const list = focusableWithin(root);
    if (list.length === 0) {
      evt.preventDefault();
      root.focus();
      return;
    }
    const first = list[0];
    const last = list[list.length - 1];
    const active = document.activeElement;
    const inside = active instanceof HTMLElement && root.contains(active);
    if (evt.shiftKey) {
      if (!inside || active === first) {
        evt.preventDefault();
        last.focus();
      }
    } else if (!inside || active === last) {
      evt.preventDefault();
      first.focus();
    }
  };

  window.addEventListener("keydown", onKeyDown, true);

  return () => {
    window.clearTimeout(initialTimer);
    window.removeEventListener("keydown", onKeyDown, true);
    if (previouslyFocused && previouslyFocused.isConnected) {
      previouslyFocused.focus({ preventScroll: true });
    }
  };
}

/**
 * Solid ref-callback helper: `let trap = useFocusTrap();` then pass `trap`
 * as the `ref` of the dialog root. Re-arms when the element mounts (e.g.
 * inside <Show>) and restores focus when it unmounts.
 */
export function useFocusTrap(): (el: HTMLElement | null) => void {
  let dispose: (() => void) | null = null;
  return (el) => {
    dispose?.();
    dispose = null;
    if (el) dispose = startFocusTrap(el);
  };
}