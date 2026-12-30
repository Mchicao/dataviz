import React, { useLayoutEffect, useRef } from 'react';

const MIN_FONT = 9;
const PHONE = '(max-width: 600px)';

function fitText(text: HTMLElement, box: HTMLElement): void {
  text.style.fontSize = '';
  text.style.overflowWrap = '';
  if (text.clientWidth < 1 || (text.closest('.dv-canvas--geometry') && window.matchMedia?.(PHONE).matches)) {return;}
  const authored = Number(getComputedStyle(text).fontSize.replace('px', ''));
  const fits = (size: number) => {
    text.style.fontSize = `${size}px`;
    return text.offsetHeight <= box.clientHeight && text.scrollWidth <= text.clientWidth;
  };
  let low = Math.min(MIN_FONT, authored);
  let high = authored * 2;
  text.style.overflowWrap = 'normal';
  if (!fits(low)) {text.style.overflowWrap = 'anywhere';}
  if (fits(low)) {
    while (high - low > 0.25) {
      const middle = (low + high) / 2;
      if (fits(middle)) {low = middle;} else {high = middle;}
    }
  }
  text.style.fontSize = `min(100%, ${(low / text.clientWidth) * 100}cqw)`;
}

export const FittedText: React.FC<{ children: React.ReactNode; content: string }> = ({ children, content }) => {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const text = ref.current;
    const box = text?.closest<HTMLElement>('.dv-text-box, button');
    if (!text || !box || typeof ResizeObserver === 'undefined') {return;}
    const observer = new ResizeObserver(() => fitText(text, box));
    observer.observe(box);
    return () => observer.disconnect();
  }, [content]);
  return <span ref={ref} style={{ display: 'block', lineHeight: 1.15 }}>{children}</span>;
};
