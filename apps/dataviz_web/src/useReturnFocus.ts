import { useEffect, useRef, useState } from 'react';

export function useReturnFocus<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  const [selector, returnFocus] = useState('');
  useEffect(() => {
    const box = ref.current;
    const target = selector ? box?.querySelector<HTMLElement>(selector) : null;
    if (!target || target.matches(':disabled')) { return; }
    returnFocus('');
    if (document.activeElement?.contains(target) || box?.contains(document.activeElement)) { target.focus(); }
  });
  return [ref, returnFocus] as const;
}
