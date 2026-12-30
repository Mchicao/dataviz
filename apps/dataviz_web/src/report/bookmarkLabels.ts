import type { RenderPlan, VisualSpec } from '../runtime/types';
import { pageLabel, tr } from '../uiText';
import { displayTitle } from '../visuals/base/title';

function caption(text: unknown, id: string): string {
  if (typeof text !== 'string' || text.trim() === id || /::|^(?:ReportSection|VisualContainer)[\da-f]*$|^[\da-f-]{20,}$/i.test(text.trim())) {return '';}
  return text.trim();
}

export function missingPage(plan: RenderPlan, id: string): string {
  const titles = plan.metadata?.page_titles;
  const title = titles && typeof titles === 'object' && Object.hasOwn(titles, id) ? caption(Reflect.get(titles, id), id) : '';
  return title ? pageLabel(title) : tr('una página que ya no existe', 'a page that no longer exists');
}

export const missingVisual = () => tr('un visual que ya no existe', 'a visual that no longer exists');

export function visualCaption(spec: VisualSpec, ref?: string): string {
  const label = ref && caption(spec.role_labels?.[ref], ref);
  return label || displayTitle(caption(spec.title, spec.name));
}
