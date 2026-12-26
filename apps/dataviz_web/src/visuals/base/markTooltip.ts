import type React from 'react';

const OFFSET = 14;
const EDGE = 8;

let tip: HTMLDivElement | undefined;
let release: (() => void) | undefined;

function markTitle(target: EventTarget | null, plot: SVGSVGElement): SVGTitleElement | undefined {
  for (let node = target instanceof Element ? target : null; node && node !== plot; node = node.parentElement) {
    const title = [...node.children].find((child): child is SVGTitleElement => child instanceof SVGTitleElement);
    if (title?.textContent) {return title;}
  }
  return undefined;
}

function place(x: number, y: number) {
  if (!tip) {return;}
  const { height, width } = tip.getBoundingClientRect();
  const left = x + OFFSET + width > window.innerWidth - EDGE ? x - OFFSET - width : x + OFFSET;
  const top = y + OFFSET + height > window.innerHeight - EDGE ? y - OFFSET - height : y + OFFSET;
  tip.style.transform = `translate(${Math.max(EDGE, left)}px, ${Math.max(EDGE, top)}px)`;
}

function show(plot: SVGSVGElement, target: EventTarget | null, x: number, y: number) {
  const title = markTitle(target, plot);
  if (!title) {return;}
  release?.();
  const text = title.textContent ?? '';
  title.textContent = '';
  tip = document.createElement('div');
  tip.className = 'dv-mark-tooltip';
  tip.setAttribute('aria-hidden', 'true');
  tip.textContent = text;
  document.body.append(tip);
  place(x, y);
  const mark = title.parentNode;
  const leave = ({ target: next }: Event) => {
    if (!mark?.isConnected || !(next instanceof Node) || !mark.contains(next)) {release?.();}
  };
  const close = () => release?.();
  const move = (event: PointerEvent) => place(event.clientX, event.clientY);
  document.addEventListener('pointermove', move);
  document.addEventListener('pointerover', leave, true);
  document.addEventListener('focusin', leave, true);
  document.addEventListener('focusout', close, true);
  document.documentElement.addEventListener('pointerleave', close);
  window.addEventListener('scroll', close, true);
  release = () => {
    release = undefined;
    if (!title.textContent) {title.textContent = text;}
    tip?.remove();
    tip = undefined;
    document.removeEventListener('pointermove', move);
    document.removeEventListener('pointerover', leave, true);
    document.removeEventListener('focusin', leave, true);
    document.removeEventListener('focusout', close, true);
    document.documentElement.removeEventListener('pointerleave', close);
    window.removeEventListener('scroll', close, true);
  };
}

export const markTooltip = {
  onFocus: (event: React.FocusEvent<SVGSVGElement>) => {
    if (!(event.target instanceof Element) || !event.target.matches(':focus-visible')) {return;}
    const { bottom, left, width } = event.target.getBoundingClientRect();
    show(event.currentTarget, event.target.querySelector('title')?.parentElement ?? event.target, left + width / 2, bottom - OFFSET);
  },
  onPointerOver: (event: React.PointerEvent<SVGSVGElement>) => show(event.currentTarget, event.target, event.clientX, event.clientY),
};
