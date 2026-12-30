import type { VisualSpec } from '../runtime/types';

function rank({ tab_order }: VisualSpec): number {
  return tab_order !== undefined && tab_order >= 0 ? tab_order : Infinity;
}

export function readingOrder({ spec: a }: { spec: VisualSpec }, { spec: b }: { spec: VisualSpec }): number {
  return rank(a) - rank(b)
    || Number(a.geometry?.y ?? 0) - Number(b.geometry?.y ?? 0)
    || Number(a.geometry?.x ?? 0) - Number(b.geometry?.x ?? 0);
}

const controls = 'a[href], button, input, select, textarea, summary, [contenteditable="true"], [tabindex], audio[controls], video[controls], iframe';

export function visualFocus(article: HTMLElement | null) {
  if (!article) {return;}
  const skipped = article.dataset.skipTab === 'true';
  const update = () => {
    const descendants = article.querySelectorAll<HTMLElement | SVGElement>(controls);
    if (skipped) {
      for (const node of descendants) {
        if (node.getAttribute('tabindex') !== '-1') {node.setAttribute('tabindex', '-1');}
      }
    }
    const focusable = !skipped && ![...descendants].some((node) => node.tabIndex >= 0 && !node.matches(':disabled, [hidden], input[type="hidden"]'));
    const index = focusable ? 0 : -1;
    if (article.getAttribute('tabindex') !== String(index)) {article.tabIndex = index;}
  };
  update();
  const observer = new MutationObserver(update);
  observer.observe(article, { attributeFilter: ['disabled', 'tabindex', 'hidden', 'href', 'contenteditable'], childList: true, subtree: true });
  return () => observer.disconnect();
}
