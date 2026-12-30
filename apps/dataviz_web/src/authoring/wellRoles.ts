interface Well {
  readonly optional?: boolean;
  readonly role: string;
  readonly source: 'fields' | 'values';
}

interface AssignedWell {
  readonly ref: string;
  readonly role: string;
}

const SOURCES: Readonly<Record<string, readonly [axes: readonly string[], others: readonly string[]]>> = {
  category: [['category', 'x_axis', 'y_axis'], ['row', 'detail', 'filter_target', 'label', 'color', 'series']],
  column: [['column', 'category', 'x_axis'], []],
  row: [['row', 'y_axis'], []],
  series: [['series', 'color'], []],
  value: [['value', 'y_axis', 'x_axis', 'category'], ['size', 'label', 'color']],
  x_axis: [['x_axis', 'category'], []],
};

export function assignWells(
  wells: readonly Well[],
  roles: Readonly<Record<string, string>>,
  isMeasure: (ref: string) => boolean,
): ReadonlyMap<string, AssignedWell> {
  const used = new Set<string>();
  const assigned = new Map<string, AssignedWell>();
  const own = new Set(wells.map(({ role }) => role));
  const names = Object.keys(roles);
  for (const { optional, role, source } of [...wells].sort((left, right) => Number(right.role === 'x_axis') - Number(left.role === 'x_axis'))) {
    const [axes, others] = (role === 'value' && source === 'fields' ? undefined : SOURCES[role]) ?? [[role], []];
    const fitting = (families: readonly string[]) => families
      .flatMap((family) => names.filter((name) => name === family || (!own.has(name) && name.replace(/_\d+$/, '') === family)))
      .find((name) => !used.has(name) && isMeasure(roles[name]) === (source === 'values'));
    const kept = [role, ...(role === 'category' ? ['filter_target'] : [])].find((name) => name in roles && !used.has(name));
    const found = fitting(axes) ?? kept ?? (optional && role === 'value' ? undefined : fitting(others));
    if (found) {used.add(found);}
    assigned.set(role, { ref: found ? roles[found] : '', role: found ?? role });
  }
  return assigned;
}
