import { useLayoutEffect, useRef } from 'react';
import { keepFocusInside } from './keepFocus';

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
