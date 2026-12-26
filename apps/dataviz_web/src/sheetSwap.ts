import type { RuntimeResults, VisualSpec } from './runtime/types';

interface SwapFilter { expression?: { name?: string }; op?: string; values?: unknown[] }
interface Rect { height: number; width: number; x: number; y: number }

const JOIN_GAP = 24;

const rectOf = ({ geometry }: VisualSpec): Rect => {
  const [height, width, x, y] = ['height', 'width', 'x', 'y'].map((key) => Number(geometry?.[key]));
  return { height, width, x, y };
};
const near = (left: number, right: number, reach = 1): boolean => Math.abs(left - right) <= reach;

function joined(one: Rect, other: Rect): Rect | null {
  const beside = near(one.y, other.y) && near(one.height, other.height);
  if (!beside && !(near(one.x, other.x) && near(one.width, other.width))) {return null;}
  const [start, size] = beside ? ['x', 'width'] as const : ['y', 'height'] as const;
  const from = Math.min(one[start], other[start]);
  const to = Math.max(one[start] + one[size], other[start] + other[size]);
  return to - from <= one[size] + other[size] + JOIN_GAP ? { ...one, [size]: to - from, [start]: from } : null;
}

export function swapSheets<T extends { spec: VisualSpec }>(visuals: T[], results: RuntimeResults): T[] {
  const sheets = new Map<string, Map<string, T[]>>();
  for (const visual of visuals) {
    const { filters, parameters } = visual.spec.query ?? {};
    if (!Array.isArray(filters) || !parameters || Object.keys(parameters).length === 0) {continue;}
    for (const { expression, op, values } of filters as SwapFilter[]) {
      if (op !== 'eq' || !expression?.name || values?.length !== 1) {continue;}
      const byValue = sheets.get(expression.name) ?? new Map<string, T[]>();
      sheets.set(expression.name, byValue);
      byValue.set(String(values[0]), [...byValue.get(String(values[0])) ?? [], visual]);
    }
  }
  const isEmpty = ({ spec }: T): boolean => {
    const columns = Object.values(results.visuals[spec.name] ?? {});
    return columns.length > 0 && columns.every((column) => Array.isArray(column) && column.length === 0);
  };
  let shown = visuals;
  for (const byValue of sheets.values()) {
    const groups = [...byValue.values()];
    const hidden = groups.filter((group) => group.every(isEmpty)).flat();
    if (hidden.length === 0 || groups.length - groups.filter((group) => group.every(isEmpty)).length !== 1) {continue;}
    const spare = hidden.map(({ spec }) => rectOf(spec));
    const chosen = groups.find((group) => !group.every(isEmpty)) ?? [];
    shown = shown.filter((visual) => !hidden.includes(visual)).map((visual) => {
      if (!chosen.includes(visual)) {return visual;}
      const own = rectOf(visual.spec);
      let rect = own;
      for (let index = spare.length - 1; index >= 0; index -= 1) {
        const wider = joined(rect, spare[index]);
        if (!wider) {continue;}
        rect = wider;
        spare.splice(index, 1);
        index = spare.length;
      }
      return rect === own ? visual : { ...visual, spec: { ...visual.spec, geometry: { ...visual.spec.geometry, ...rect } } };
    });
  }
  return shown;
}
