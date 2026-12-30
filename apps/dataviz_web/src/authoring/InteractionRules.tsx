import type { InteractionIR, PageInteractionSpec } from '../interactions/types';
import { tr } from '../uiText';
import type { VisualLayoutSpec } from './types';

type Rule = NonNullable<PageInteractionSpec['cross_filters']>[number];
type Effect = NonNullable<Rule['behavior']>;
type Source = Pick<VisualLayoutSpec, 'id' | 'kind'>;

const UNCLICKABLE_KINDS = new Set([
  'button', 'card', 'decomposition_tree', 'donut', 'funnel', 'gauge', 'image', 'key_influencers', 'kpi', 'matrix', 'pie', 'qna', 'shape', 'text_box', 'treemap',
]);

const hasData = (visual: VisualLayoutSpec) => Object.keys(visual.data_roles).length > 0;
const effectOf = (rule: Rule): Effect => rule.behavior ?? 'filter';
const rulesOf = (page: PageInteractionSpec | undefined, source: Source) => (
  (page?.cross_filters ?? []).filter((rule) => rule.source_visual_id === source.id)
);

function reach(page: PageInteractionSpec | undefined, source: Source) {
  const rules = rulesOf(page, source);
  const targets = (effect: Effect) => rules.filter((rule) => effectOf(rule) === effect).flatMap((rule) => rule.target_visual_ids ?? []);
  const selected = (page?.filters ?? []).filter((filter) => filter.is_interactive_slicer && filter.filter_id === source.id);
  const filtered = new Set([...targets('filter'), ...selected.flatMap((filter) => filter.target_visual_ids ?? [])]);
  const highlighted = new Set(targets('highlight'));
  const isWholePage = source.kind === 'slicer' && filtered.size + highlighted.size === 0
    && (rules.some((rule) => effectOf(rule) === 'filter') || !rules.some((rule) => effectOf(rule) === 'none'));
  const effect = (id: string): Effect => (isWholePage || filtered.has(id) ? 'filter' : highlighted.has(id) ? 'highlight' : 'none');
  return { effect, highlighted, isWholePage };
}

function changeEffect(
  interaction: InteractionIR, pageId: string, source: Source, visuals: readonly VisualLayoutSpec[], target: string, next: Effect,
): InteractionIR {
  const pages = interaction.pages ?? [];
  const page = pages.find((item) => item.page_id === pageId) ?? { page_id: pageId };
  const { effect, isWholePage } = reach(page, source);
  const others = visuals.filter((visual) => visual.id !== source.id);
  const filtered = others.filter((visual) => (visual.id === target ? next : effect(visual.id)) === 'filter' && (!isWholePage || hasData(visual)))
    .map((visual) => visual.id);
  const isKept = (rule: Rule) => next === 'highlight' && effectOf(rule) === 'highlight';
  let rules = (page.cross_filters ?? []).flatMap((rule) => {
    if (rule.source_visual_id !== source.id || isKept(rule)) {return [rule];}
    const before = rule.target_visual_ids ?? [];
    const after = before.filter((id) => id !== target);
    if (after.length === 0 && (before.length > 0 || effectOf(rule) === 'filter')) {return [];}
    return [after.length === before.length ? rule : { ...rule, target_visual_ids: after }];
  });
  const add = (behavior: Effect, targets: readonly string[]) => {
    const rule_id = `${source.id}::${behavior}`;
    const own = rules.find((rule) => rule.rule_id === rule_id);
    const target_visual_ids = [...new Set([...own?.target_visual_ids ?? [], ...targets])];
    rules = own
      ? rules.map((rule) => (rule === own ? { ...own, target_visual_ids } : rule))
      : [...rules, { behavior, bidirectional: false, rule_id, source_visual_id: source.id, target_visual_ids }];
  };
  if (next !== 'highlight') {add(next, [target]);}
  if (isWholePage) {add('filter', filtered);}
  if (source.kind === 'slicer' && filtered.length === 0) {add('none', others.map(({ id }) => id).filter((id) => (id === target ? next : effect(id)) !== 'highlight'));}
  const changesFilter = effect(target) === 'filter' || next === 'filter';
  const edited: PageInteractionSpec = {
    ...page,
    cross_filters: rules,
    filters: (page.filters ?? []).map((filter) => (
      changesFilter && filter.is_interactive_slicer && filter.scope !== 'workbook' && filter.filter_id.replace(/::\d+$/, '') === source.id
        ? { ...filter, target_visual_ids: filtered } : filter
    )),
  };
  return { ...interaction, pages: pages.includes(page) ? pages.map((item) => (item === page ? edited : item)) : [...pages, edited] };
}

interface InteractionRulesProps {
  readonly interaction: InteractionIR;
  readonly isPowerBi: boolean;
  readonly onChange: (interaction: InteractionIR, message: string) => void;
  readonly pageId: string;
  readonly source: VisualLayoutSpec;
  readonly visuals: readonly VisualLayoutSpec[];
}

export default function InteractionRules({ interaction, isPowerBi, onChange, pageId, source, visuals }: InteractionRulesProps) {
  const page = interaction.pages?.find((item) => item.page_id === pageId);
  const rules = rulesOf(page, source);
  const isClickable = source.kind === 'custom_visual' ? source.custom_spec?.selection : !UNCLICKABLE_KINDS.has(source.kind);
  const { effect, highlighted } = reach(page, source);
  const targets = visuals.filter((visual) => visual.id !== source.id && hasData(visual)
    && (!visual.hidden || effect(visual.id) !== 'none'));
  if (targets.length === 0 || (!isClickable && rules.length === 0)) {return null;}
  const nameOf = (visual: VisualLayoutSpec) => visual.title || visual.name;
  return (
    <section className="dv-property-section">
      <h2>{tr('Interacciones', 'Interactions')}</h2>
      <p className="dv-interaction-note">{tr('Al elegir un dato en este visual, qué pasa en los demás.', 'What happens in the other visuals when a value is selected in this one.')}</p>
      {targets.map((visual) => (
        <label className="dv-interaction-row" key={visual.id}>
          <span>{nameOf(visual)}</span>
          <select
            onChange={(event) => onChange(
              changeEffect(interaction, pageId, source, visuals, visual.id, event.target.value as Effect),
              tr(`Cambiar interacción de ${nameOf(source)} con ${nameOf(visual)}`, `Change interaction of ${nameOf(source)} with ${nameOf(visual)}`),
            )}
            value={effect(visual.id)}
          >
            <option value="filter">{tr('Filtrar', 'Filter')}</option>
            {highlighted.has(visual.id) && <option value="highlight">{isPowerBi ? tr('Resaltar (sin efecto)', 'Highlight (no effect)') : tr('Resaltar', 'Highlight')}</option>}
            <option value="none">{tr('Nada', 'Nothing')}</option>
          </select>
        </label>
      ))}
    </section>
  );
}
