interface ToggleStep {
  readonly choice?: number;
  readonly source: string;
  readonly show: readonly string[];
  readonly hide: readonly string[];
}

export interface ToggledVisuals {
  readonly page: string;
  readonly steps: readonly ToggleStep[];
}

const FOCUSABLE = 'button:not(:disabled), a[href], input:not(:disabled), select:not(:disabled), [tabindex="0"]';

export function focusToggled(page: HTMLElement, { steps }: ToggledVisuals): void {
  const last = steps.at(-1);
  if (!last || !page.isConnected || document.activeElement !== document.body) {return;}
  const articles = new Map([...page.querySelectorAll<HTMLElement>('[data-visual]')].map((article) => [article.dataset.visual, article]));
  const opener = [...steps].reverse().find(({ show }) => show.includes(last.source));
  const target = [last.source, opener?.source, ...last.show]
    .map((name) => articles.get(name)?.querySelector<HTMLElement>(FOCUSABLE))
    .find(Boolean) ?? page;
  target.focus({ preventScroll: true });
}
