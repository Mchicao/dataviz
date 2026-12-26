import { useLayoutEffect, useRef } from 'react';

function keepFocusInside(panel: HTMLElement): () => void {
  let last: Element | null = null;
  const track = (event: Event) => {last = event.target instanceof Element && panel.contains(event.target) ? event.target : null;};
  const restore = () => {
    if (!last) {return;}
    const usable = last.isConnected && !last.matches(':disabled');
    const { activeElement } = document;
    if (!usable && (activeElement === last || activeElement === document.body)) {
      const lost = last;
      panel.focus({ preventScroll: true });
      last = lost.isConnected ? lost : panel;
    } else if (usable && last !== panel && activeElement === panel && last instanceof HTMLElement) {
      last.focus({ preventScroll: true });
    }
  };
  const observer = new MutationObserver(restore);
  observer.observe(panel, { attributeFilter: ['disabled'], childList: true, subtree: true });
  document.addEventListener('focusin', track);
  document.addEventListener('pointerdown', track);
  return () => {
    observer.disconnect();
    document.removeEventListener('focusin', track);
    document.removeEventListener('pointerdown', track);
  };
}

export function usePanelFocus<T extends HTMLElement>(open: boolean, initialFocus?: string) {
  const ref = useRef<T>(null);
  useLayoutEffect(() => {
    const panel = ref.current;
    if (!open || !panel) {return;}
    const opener = document.activeElement;
    const release = keepFocusInside(panel);
    const target = initialFocus ? panel.querySelector<HTMLElement>(initialFocus) : panel;
    target?.focus();
    return () => {
      release();
      if (opener instanceof HTMLElement && (panel.contains(document.activeElement) || document.activeElement === document.body)) {
        opener.focus();
      }
    };
  }, [open, initialFocus]);
  return ref;
}
