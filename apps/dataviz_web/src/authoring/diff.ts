import type { Change, Operation, PresentationIR, SemanticDiff, SemanticModel, TargetKind } from './types';
import type { InteractionIR } from '../interactions';
import { jsonEqual } from './jsonEqual';
import { materialize } from './operations';

const TARGET_SECTIONS: Record<TargetKind, keyof SemanticModel> = {
  entity: 'entities',
  filter: 'filters',
  metric: 'metrics',
  parameter: 'parameters',
  relationship: 'relationships',
  rls_intent: 'rls_intents',
};

function indexSection(
  model: SemanticModel,
  target: TargetKind,
): Map<string, unknown> {
  const sectionKey = TARGET_SECTIONS[target];
  const list = (model[sectionKey] as { name: string }[]) || [];
  const indexed = new Map<string, unknown>();
  for (const item of list) {
    if (indexed.has(item.name)) {throw new Error(`duplicate ${target} name "${item.name}"`);}
    indexed.set(item.name, item);
  }
  return indexed;
}

export function diff(before: SemanticModel, after: SemanticModel): SemanticDiff {
  const changes: Change[] = [];
  const targets: TargetKind[] = [
    'entity',
    'metric',
    'parameter',
    'filter',
    'relationship',
    'rls_intent',
  ];

  for (const target of targets) {
    const a = indexSection(before, target);
    const b = indexSection(after, target);

    for (const [name, afterVal] of b.entries()) {
      if (!a.has(name)) {
        changes.push({ after: afterVal, kind: 'added', name, target });
      }
    }

    for (const [name, beforeVal] of a.entries()) {
      if (!b.has(name)) {
        changes.push({ before: beforeVal, kind: 'removed', name, target });
      }
    }

    for (const [name, beforeVal] of a.entries()) {
      if (b.has(name)) {
        const afterVal = b.get(name);
        if (!jsonEqual(beforeVal, afterVal)) {
          changes.push({ after: afterVal, before: beforeVal, kind: 'changed', name, target });
        }
      }
    }
  }

  const added = changes.filter((c) => c.kind === 'added');
  const removed = changes.filter((c) => c.kind === 'removed');
  const changed = changes.filter((c) => c.kind === 'changed');

  return {
    added,
    changed,
    changes,
    is_empty: changes.length === 0,
    removed,
  };
}

export function preview(model: SemanticModel, ops: Operation[]): SemanticDiff {
  const nextModel = materialize(model, ops);
  return diff(model, nextModel);
}

interface ChangeItem {
  readonly id: string;
  readonly label: string;
  readonly section: string;
  readonly value: unknown;
}

export type CanonicalChange = Omit<ChangeItem, 'value'> & { readonly kind: Change['kind'] };

function canonicalItems(presentation: PresentationIR, interaction: InteractionIR): Map<string, ChangeItem> {
  const { pages, ...report } = presentation;
  const { pages: interactionPages, ...globalInteraction } = interaction;
  const items = new Map<string, ChangeItem>();
  const add = (id: string[], label: string, section: string, value: unknown) => {
    const key = JSON.stringify(id);
    items.set(key, { id: key, label, section, value });
  };
  add(['report'], report.title || 'Reporte', 'Presentation IR', report);
  for (const { visuals, ...page } of pages) {
    const label = page.display_name || page.name;
    add(['page', page.page_id], label, 'Presentation IR · Página', page);
    for (const visual of visuals) {
      add(['visual', page.page_id, visual.visual_id], visual.title || visual.visual_id, `Presentation IR · ${label} · ${visual.visual_id}`, visual);
    }
  }
  add(['interaction'], 'Interacciones del reporte', 'Interaction IR', globalInteraction);
  const pagesById = new Map(pages.map((page) => [page.page_id, page]));
  for (const page of interactionPages ?? []) {
    const matchingPage = pagesById.get(page.page_id);
    add(['interaction', page.page_id], matchingPage?.display_name || matchingPage?.name || page.page_id, 'Interaction IR · Página', page);
  }
  return items;
}

export function diffCanonicalAuthoring(
  before: { presentation: PresentationIR; interaction: InteractionIR },
  after: { presentation: PresentationIR; interaction: InteractionIR },
): CanonicalChange[] {
  const previous = canonicalItems(before.presentation, before.interaction);
  const current = canonicalItems(after.presentation, after.interaction);
  const changes: CanonicalChange[] = [];
  for (const [id, { value, ...item }] of current) {
    const base = previous.get(id);
    if (!base) {changes.push({ ...item, kind: 'added' });}
    else if (!jsonEqual(base.value, value)) {changes.push({ ...item, kind: 'changed' });}
  }
  for (const [id, { label, section }] of previous) {
    if (!current.has(id)) {changes.push({ id, label, section, kind: 'removed' });}
  }
  const previousOrder = before.presentation.pages.map((page) => page.page_id);
  const currentOrder = after.presentation.pages.map((page) => page.page_id);
  const beforePages = new Set(previousOrder);
  const afterPages = new Set(currentOrder);
  if (!jsonEqual(previousOrder.filter((id) => afterPages.has(id)), currentOrder.filter((id) => beforePages.has(id)))) {
    changes.push({ id: 'page-order', kind: 'changed', label: 'Orden de páginas', section: 'Presentation IR' });
  }
  return changes;
}
