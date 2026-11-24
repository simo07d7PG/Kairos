import { useLayoutEffect, type RefObject } from "react";

/** Grows a textarea with its content, up to `maxPx`, then scrolls. */
export function useAutoGrow(ref: RefObject<HTMLTextAreaElement | null>, value: string, maxPx: number): void {
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    element.style.height = "auto";
    element.style.height = `${Math.min(element.scrollHeight, maxPx)}px`;
  }, [ref, value, maxPx]);
}

/** Enter sends, Shift+Enter breaks the line; Ctrl/Cmd+Enter also sends. Ignores IME composition. */
export function isSendKey(event: React.KeyboardEvent): boolean {
  if (event.key !== "Enter" || event.nativeEvent.isComposing) return false;
  if (event.ctrlKey || event.metaKey) return true;
  // On a phone the Enter key of the on-screen keyboard starts a new line; the send button sends.
  if (window.matchMedia("(pointer: coarse)").matches) return false;
  return !event.shiftKey;
}
