import { useCallback, useState } from 'react';
import type React from 'react';

export const FALLBACK_PLOT = { height: 300, width: 480 };

export function useMeasuredSize(): { ref: React.RefCallback<HTMLElement>; width: number; height: number; measured: boolean } {
  const [size, setSize] = useState(FALLBACK_PLOT);
  const ref = useCallback((node: HTMLElement | null) => {
    if (!node || typeof ResizeObserver === 'undefined') {return;}
    let observing = true;
    const observer = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (!observing || !rect || rect.width < 1 || rect.height < 1) {return;}
      setSize((prev) => (
        Math.abs(prev.width - rect.width) < 1 && Math.abs(prev.height - rect.height) < 1
          ? prev
          : { height: rect.height, width: rect.width }
      ));
    });
    observer.observe(node);
    return () => {
      observing = false;
      observer.disconnect();
    };
  }, []);
  return { height: size.height, measured: size !== FALLBACK_PLOT, ref, width: size.width };
}
