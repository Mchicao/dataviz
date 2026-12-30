import { describe, expect, it } from 'vitest';

import { chosenAccent, presentationFromIR, presentationToIR, updatePresentationIRFromSnapshot, visualFromIR, visualToIR } from './presentationBridge';
import { validateCanonicalPresentationIR, validateCanonicalVisual } from './types';
import type { CanonicalVisualPresentation, VisualLayoutSpec } from './types';

function layout(kind: string): VisualLayoutSpec {
  return {
    data_roles: { category: 'field:region', value: 'measure:Revenue' },
    format_settings: { accent_color: '#2563EB', background_color: '#FFFFFF', show_title: true, text_color: '#1F2937' },
    geometry: { height: 300, width: 400, x: 0, y: 0 },
    id: `v_${kind}`,
    kind,
    name: kind,
    title: kind,
  };
}

describe('presentation bridge analysis visuals', () => {
  it.each([
    ['decomposition_tree', 'decompositionTreeVisual'],
    ['key_influencers', 'keyDriversVisual'],
    ['qna', 'qnaVisual'],
  ])('carries %s through the custom_visual contract', (kind, pbirType) => {
    const ir = visualToIR(layout(kind));
    expect(ir.intent).toBe('custom_visual');
    expect(ir.properties?.pbir_visual_type).toBe(pbirType);
    expect(visualFromIR(ir).kind).toBe(kind);
    const { editor_kind: _editorKind, ...withoutEditorKind } = ir.properties ?? {};
    expect(visualFromIR({ ...ir, properties: withoutEditorKind }).kind).toBe(kind);
  });

  it('leaves unrelated custom visuals untouched', () => {
    const ir = visualToIR(layout('custom_visual'));
    expect(ir.properties).not.toHaveProperty('pbir_visual_type');
    const { editor_kind: _editorKind, ...rest } = ir.properties ?? {};
    expect(visualFromIR({ ...ir, properties: { ...rest, pbir_visual_type: 'actionButton' } }).kind).toBe('custom_visual');
  });
});

describe('presentation bridge explain-by fields', () => {
  const tree = (): VisualLayoutSpec => ({
    ...layout('decomposition_tree'),
    data_roles: { category: 'field:region', category_2: 'field:segment', value: 'measure:Revenue' },
  });

  it('writes every explain-by field as an x_axis binding and reads it back', () => {
    const ir = visualToIR(tree());
    expect(ir.bindings.filter((binding) => binding.role === 'x_axis').map((binding) => binding.field_name))
      .toEqual(['region', 'segment']);
    expect(visualFromIR(ir).data_roles).toEqual(tree().data_roles);
    expect(() => validateCanonicalVisual(ir)).not.toThrow();
  });

  it('keeps repeated bindings distinct when editor roles are absent', () => {
    const { editor_data_roles: _roles, ...properties } = visualToIR(tree()).properties ?? {};
    const roles = visualFromIR({ ...visualToIR(tree()), properties }).data_roles;
    expect(roles.category).toBe('field:region');
    expect(roles.category_2).toBe('field:segment');
  });
});

describe('presentation bridge PBIR tags on save', () => {
  const canvas = { background_color: '#FFFFFF', height: 760, width: 1200 };

  it.each([['#2563eb', undefined], ['#ABCDEF', '#ABCDEF']])('keeps palette %s separate from explicit chart color', (first, expected) => {
    const base = visualToIR(layout('bar'));
    base.style = { ...base.style, primary_color: '#111827', color_palette: [first] };
    const visual = visualFromIR(base);
    expect(chosenAccent(visual)).toBe(expected);
    expect(visualToIR({ ...visual, title: 'Moved' }, base).style).toEqual(base.style);
    visual.format_settings.accent_color = '#1677b8';
    const edited = visualToIR(visual, base);
    expect(edited.style.primary_color).toBe('#1677b8');
    expect(chosenAccent(visualFromIR(edited))).toBe('#1677b8');
  });

  function savedWith(tags: Record<string, string>, edit: (visual: VisualLayoutSpec) => VisualLayoutSpec) {
    const base = presentationToIR({ canvas, visuals: [layout('custom_visual'), layout('bar')] }, 'doc');
    base.pages[0].visuals = base.pages[0].visuals.map((visual): CanonicalVisualPresentation => ({
      ...visual, properties: { ...visual.properties, pbir_visual_type: tags[visual.visual_id] },
    }));
    const snapshot = presentationFromIR(base);
    const saved = updatePresentationIRFromSnapshot(base, { ...snapshot, visuals: snapshot.visuals.map(edit) }, 'doc');
    return Object.fromEntries(saved.pages[0].visuals.map((visual) => [visual.visual_id, visual.properties?.pbir_visual_type]));
  }

  it('preserves imported tags while the kind is unchanged', () => {
    const tags = { v_bar: 'clusteredBarChart', v_custom_visual: 'actionButton' };
    expect(savedWith(tags, (visual) => ({ ...visual, title: 'Renamed' }))).toEqual(tags);
  });

  it('drops a stale tag when the kind changes and tags analysis kinds', () => {
    const tags = { v_bar: 'clusteredBarChart', v_custom_visual: 'actionButton' };
    const saved = savedWith(tags, (visual) => ({ ...visual, kind: visual.kind === 'bar' ? 'line' : 'qna' }));
    expect(saved).toEqual({ v_bar: undefined, v_custom_visual: 'qnaVisual' });
  });
});

describe('presentation bridge query metadata on save', () => {
  const canvas = { background_color: '#FFFFFF', height: 760, width: 1200 };
  const metadata = { data_reduction: { count: 100, strategy: 'top' }, query_limit: 100 };

  function save(edit: (visual: VisualLayoutSpec) => VisualLayoutSpec) {
    const base = presentationToIR({ canvas, visuals: [layout('bar')] }, 'doc');
    const [visual] = base.pages[0].visuals;
    base.pages[0].visuals = [{
      ...visual,
      bindings: visual.bindings.map((binding) => ({ ...binding, aggregation: binding.role === 'value' ? 'sum' : null })),
      properties: { ...visual.properties, ...metadata },
    }];
    const snapshot = presentationFromIR(base);
    return updatePresentationIRFromSnapshot(base, { ...snapshot, visuals: snapshot.visuals.map(edit) }, 'doc').pages[0].visuals[0];
  }

  it.each(['column', 'pie', 'card', 'table', 'scatter'])('keeps the same binding semantics on a switch to %s', (kind) => {
    const base = visualToIR(layout('bar'));
    base.bindings[0].aggregation = 'year';
    base.bindings[1].aggregation = 'avg';
    const shown = visualFromIR(base);
    expect(visualToIR({ ...shown, kind }, base).bindings.map((item) => item.aggregation)).toEqual(['year', 'avg']);
    expect(visualToIR({ ...shown, kind, data_roles: { category: 'measure:Revenue' } }, base).bindings[0].aggregation).toBeNull();
  });

  it('keeps binding semantics when an imported horizontal bar becomes a pie', () => {
    const base = visualToIR({ ...layout('bar'), data_roles: { x_axis: 'field:Sales', y_axis: 'field:OrderDate' } });
    base.bindings = base.bindings.map((binding) => ({
      ...binding, aggregation: binding.field_name === 'Sales' ? 'avg' : 'year', role: binding.field_name === 'Sales' ? 'x_axis' : 'y_axis',
    }));
    const pie = visualToIR({ ...visualFromIR(base), kind: 'pie', data_roles: { category: 'field:OrderDate', value: 'field:Sales' } }, base);
    expect(pie.bindings.map((item) => [item.field_name, item.role, item.aggregation]))
      .toEqual([['OrderDate', 'x_axis', 'year'], ['Sales', 'value', 'avg']]);
  });

  it('keeps bindings and query metadata when only presentation changes', () => {
    const saved = save((visual) => ({ ...visual, geometry: { ...visual.geometry, x: 40 }, title: 'Renamed' }));
    expect(saved.properties).toMatchObject(metadata);
    expect(saved.bindings.find((binding) => binding.role === 'value')?.aggregation).toBe('sum');
    expect(() => validateCanonicalVisual(saved)).not.toThrow();
  });

  it('opens the colors, axes and paragraphs of an imported visual', () => {
    const [visual] = presentationToIR({ canvas, visuals: [layout('bar')] }, 'doc').pages[0].visuals;
    const drawn = (properties: Record<string, unknown>) => () => validateCanonicalVisual({ ...visual, properties });
    expect(drawn({
      axes: { category: { reversed: true }, value: { show: false, show_title: false } },
      axis_ranges: { y_axis: { end: 1200, start: 700 } },
      line_type: 'step_after',
      panel_marks: { y_axis_2: 'column' },
      shared_axis: ['y_axis', 'y_axis_2'],
      reference_lines: [{ axis: 'value', compute: 'average', label: 'Avg: <Value>', measure: 'measure:Sales', scope: 'table', show_label: true }],
      category_colors: { East: '#FF0000' },
      color_scale: { max_color: '#B71D3E', min_color: '#F4D166' },
      paragraphs: [{ align: 'center', runs: [{ bold: true, text: 'Overview' }] }],
      series_colors: { Home: '#4E79A7' },
    })).not.toThrow();
    expect(drawn({ paragraphs: [{ runs: [{ token: 'abc' }] }] })).toThrow(/forbidden carrier key/);
    expect(drawn({ paragraphs: [{ align: 'center' }] })).toThrow(/must list runs/);
    expect(drawn({ axes: { value: { show: { nested: true } } } })).toThrow(/must be a scalar/);
    expect(drawn({ series_colors: { Home: { nested: true } } })).toThrow(/must be a scalar/);
  });

  it('drops redundant subtotal levels when a matrix hierarchy shrinks', () => {
    const matrix = { ...layout('matrix'), data_roles: { row: 'field:Region', row_2: 'field:City', value: 'measure:Sales' } };
    const visual = visualToIR(matrix);
    const totals = { columns: [], row_position: 'top', rows: [0, 1] };
    const base = { ...visual, properties: { ...visual.properties, display_style: { totals } } };
    const saved = visualToIR({ ...matrix, data_roles: { row: 'field:Region', value: 'measure:Sales' } }, base);
    expect(saved.properties.display_style).toEqual({ totals: { columns: [], rows: [0] } });
  });

  it('keeps imported matrix totals and rejects invalid levels and extra fields', () => {
    const base = presentationToIR({ canvas, visuals: [layout('matrix')] }, 'doc');
    const [visual] = base.pages[0].visuals;
    const styled = (totals: unknown) => ({ ...visual, properties: { ...visual.properties, display_style: { totals } } });
    const totals = { columns: [0], row_position: 'top', rows: [0, 2, 63] };
    base.pages[0].visuals = [styled(totals)];
    expect(() => validateCanonicalPresentationIR(base)).not.toThrow();
    const saved = updatePresentationIRFromSnapshot(base, presentationFromIR(base), 'doc');
    expect(saved.pages[0].visuals[0].properties.display_style).toEqual({ totals });
    expect(() => validateCanonicalVisual(styled({ columns: [], rows: [] }))).not.toThrow();
    for (const invalid of [null, { rows: [] }, { ...totals, row_position: 'other' }, { ...totals, token: 'x' }, ...[[64], [-1], [0.2], [1, 0], [0, 0], ['1'], [{}]].map((rows) => ({ ...totals, rows }))]) {
      expect(() => validateCanonicalVisual(styled(invalid))).toThrow(/totals/);
    }
  });

  it('round trips cell formatting and restricts nested fields to safe colors and options', () => {
    const base = presentationToIR({ canvas, visuals: [layout('matrix')] }, 'doc');
    const [visual] = base.pages[0].visuals;
    const styled = (cell_formats: unknown) => ({ ...visual, properties: { ...visual.properties, display_style: { cell_formats } } });
    const bars = { negative: '#ff0011', positive: '#00aaff', reverse: false };
    const icons = {
      layout: 'before' as const,
      rules: [
        { gte: { percent: 0.75 }, icon: 'SignalBarFull' },
        { gte: { percent: 0.25 }, icon: 'Circle25', lt: { percent: 0.75 } },
      ],
    };
    const scale = { max: '#D4EDFC', min: '#FFFFFF', null_as_zero: true };
    const cell_formats = { 'measure:Revenue': { bars, icons, scale } };
    base.pages[0].visuals = [styled(cell_formats)];
    expect(() => validateCanonicalPresentationIR(base)).not.toThrow();
    const saved = updatePresentationIRFromSnapshot(base, presentationFromIR(base), 'doc');
    expect(saved.pages[0].visuals[0].properties.display_style).toEqual({ cell_formats });
    const rebound = visualToIR({ ...layout('matrix'), data_roles: { value: 'measure:Profit' } }, styled(cell_formats));
    expect(rebound.properties.display_style).toBeUndefined();
    expect(base.pages[0].visuals[0].properties.display_style).toEqual({ cell_formats });
    for (const invalid of [
      {},
      { bars: { positive: 'url(invalid)' } },
      { bars: { ...bars, token: 'x' } },
      { icons: { layout: 'side', rules: icons.rules } },
      { icons: { layout: 'before', rules: [] } },
      { icons: { layout: 'before', rules: [{ icon: 'SignalBarFull' }] } },
      { icons: { layout: 'before', rules: [{ gt: { percent: 0.1 }, gte: { percent: 0.2 }, icon: 'SignalBarFull' }] } },
      { icons: { layout: 'before', rules: [{ gte: { percent: 1.5 }, icon: 'SignalBarFull' }] } },
      { icons: { layout: 'before', rules: [{ gte: { percent: 0.5, value: 1 }, icon: 'SignalBarFull' }] } },
      { icons: { layout: 'before', rules: [{ gte: { value: 1 }, icon: '1BadIcon' }] } },
      { icons: { layout: 'before', rules: [{ gte: { value: 1 }, icon: 'SignalBarFull', token: 'x' }] } },
      { scale: { ...scale, null_as_zero: 1 } },
    ]) {
      expect(() => validateCanonicalVisual(styled({ 'measure:Revenue': invalid }))).toThrow(/cell_formats/);
    }
  });

  it('opens and keeps an imported display style until the kind changes', () => {
    const display_style = { second_axis: { end: 1, show: true, start: 0 }, show_category_labels: false };
    const base = presentationToIR({ canvas, visuals: [layout('bar')] }, 'doc');
    const [visual] = base.pages[0].visuals;
    const styled = (style: unknown) => ({ ...visual, properties: { ...visual.properties, display_style: style } });
    base.pages[0].visuals = [styled(display_style)];
    expect(() => validateCanonicalPresentationIR(base)).not.toThrow();
    expect(() => validateCanonicalVisual(styled({ second_axis: { token: 'abc' } }))).toThrow(/forbidden carrier key/);
    expect(() => validateCanonicalVisual(styled({ horizontal: { nested: true } }))).toThrow(/must be a scalar/);
    const snapshot = presentationFromIR(base);
    const savedAs = (changes: Partial<VisualLayoutSpec>) => updatePresentationIRFromSnapshot(
      base, { ...snapshot, visuals: snapshot.visuals.map((item) => ({ ...item, ...changes })) }, 'doc',
    ).pages[0].visuals[0].properties;
    expect(savedAs({ title: 'Renamed' })).toMatchObject({ display_style });
    expect(savedAs({ kind: 'line' })).toMatchObject({ display_style: { show_category_labels: false } });
    expect(savedAs({ kind: 'line' })?.display_style).not.toHaveProperty('second_axis');
  });

  it('treats reordered bindings as changed and never repeats a binding id', () => {
    const saved = save((visual) => ({ ...visual, data_roles: { value: 'measure:Revenue', category: 'field:region' } }));
    expect(saved.properties).not.toHaveProperty('query_limit');
    const ids = saved.bindings.map((binding) => binding.binding_id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it.each(['visual filter has no exact query translation', 'a filter of this visual uses a field that could not be migrated'])('keeps an unresolved restriction during field repair: %s', (reason) => {
    const base = visualToIR(layout('bar'));
    base.properties.query_unavailable_reason = reason;
    const changed = { ...visualFromIR(base), data_roles: { value: 'measure:Profit' } };
    expect(visualToIR(changed, base).properties.query_unavailable_reason).toBe(reason);
    expect(changed.queryBlock).toBe(reason);
    base.properties.query_unavailable_reason = 'the data source no longer has a field that this visual uses';
    expect(visualToIR(changed, base).properties).not.toHaveProperty('query_unavailable_reason');
  });

  it('drops query metadata once a binding changes', () => {
    const saved = save((visual) => ({ ...visual, data_roles: { ...visual.data_roles, category: 'field:segment' } }));
    expect(saved.properties).not.toHaveProperty('query_limit');
    expect(saved.properties).not.toHaveProperty('data_reduction');
    expect(saved.bindings.find((binding) => binding.role === 'value')?.aggregation).toBe('sum');
  });
});

describe('presentation bridge preserves canonical fields on save', () => {
  const canvas = { background_color: '#FFFFFF', height: 760, width: 1200 };

  function imported(): CanonicalVisualPresentation {
    const visual = visualToIR(layout('bar'));
    return {
      ...visual,
      accessibility: { ...visual.accessibility, alt_text: 'Sales by region', aria_label: 'Sales chart', tab_index: 3 },
      geometry: { ...visual.geometry, padding: [4, 4, 4, 4], z_index: 7 },
      is_visible: false,
      properties: { ...visual.properties, pbir_visual_type: 'clusteredBarChart', query_limit: 100, source_object_id: 'obj-1' },
      style: { ...visual.style, border_width_px: 2, color_palette: ['#123456'], font_size_pt: 14 },
      subtitle: 'Imported subtitle',
    };
  }

  function save(edit: (visual: VisualLayoutSpec) => VisualLayoutSpec): CanonicalVisualPresentation {
    const base = presentationToIR({ canvas, visuals: [layout('bar')] }, 'doc');
    base.pages[0].visuals = [imported()];
    const snapshot = presentationFromIR(base);
    return updatePresentationIRFromSnapshot(base, { ...snapshot, visuals: snapshot.visuals.map(edit) }, 'doc').pages[0].visuals[0];
  }

  it('keeps visibility, accessibility, style, geometry extras and properties on a title edit', () => {
    const saved = save((visual) => ({ ...visual, title: 'Renamed' }));
    const original = imported();
    expect(saved.title).toBe('Renamed');
    expect(saved.is_visible).toBe(false);
    expect(saved.accessibility).toEqual(original.accessibility);
    expect(saved.subtitle).toBe('Imported subtitle');
    expect(saved.style).toEqual(original.style);
    expect(saved.geometry).toEqual(original.geometry);
    expect(saved.properties).toMatchObject({ pbir_visual_type: 'clusteredBarChart', query_limit: 100, source_object_id: 'obj-1' });
    expect(() => validateCanonicalVisual(saved)).not.toThrow();
  });

  it('keeps presentation fields but drops kind and query bound tags when the kind changes', () => {
    const saved = save((visual) => ({
      ...visual, format_settings: { ...visual.format_settings, accent_color: '#FF0000' }, kind: 'line',
    }));
    expect(saved.is_visible).toBe(false);
    expect(saved.accessibility.alt_text).toBe('Sales by region');
    expect(saved.style).toMatchObject({ border_width_px: 2, font_size_pt: 14, primary_color: '#FF0000' });
    expect(saved.geometry.z_index).toBe(7);
    expect(saved.properties).not.toHaveProperty('pbir_visual_type');
    expect(saved.properties).not.toHaveProperty('query_limit');
    expect(saved.properties.source_object_id).toBe('obj-1');
    expect(() => validateCanonicalVisual(saved)).not.toThrow();
  });
});

describe('presentation bridge inline ranked text metadata', () => {
  const inline_values = [
    { value_ref: 'field:__inline_1', entity: 'Sales', key: 'Manager', column: 'Manager', measure: 'Close %', direction: 'desc' },
    { value_ref: 'field:__inline_2', entity: 'Sales', key: 'Manager', measure: 'Close %', direction: 'desc', format_string: '0.0%' },
  ];
  const paragraphs = [{
    runs: [
      { bold: true, text: '…', value_ref: 'field:__inline_1' },
      { text: ' had the highest Close % at ' },
      { text: '…', value_ref: 'field:__inline_2' },
    ],
  }];

  function rankedBox(): CanonicalVisualPresentation {
    const base = visualToIR({ ...layout('text_box'), data_roles: {}, title: '… had the highest Close % at …' });
    return { ...base, properties: { ...base.properties, inline_values, paragraphs } };
  }

  it('keeps paragraphs and inline_values unchanged when text is not edited and drops both on text edit or kind change', () => {
    const base = rankedBox();
    expect(() => validateCanonicalVisual(base)).not.toThrow();
    const shown = visualFromIR(base);
    expect(shown.data_roles).toEqual({});

    const moved = visualToIR({ ...shown, geometry: { ...shown.geometry, x: 50 } }, base);
    expect(moved.properties.paragraphs).toEqual(paragraphs);
    expect(moved.properties.inline_values).toEqual(inline_values);
    expect(() => validateCanonicalVisual(moved)).not.toThrow();

    const edited = visualToIR({ ...shown, title: 'Custom note' }, base);
    expect(edited.properties).not.toHaveProperty('paragraphs');
    expect(edited.properties).not.toHaveProperty('inline_values');
    expect(() => validateCanonicalVisual(edited)).not.toThrow();

    const switched = visualToIR({ ...shown, kind: 'bar' }, base);
    expect(switched.properties).not.toHaveProperty('inline_values');
    expect(() => validateCanonicalVisual(switched)).not.toThrow();
  });

  it('validates inline_values and paragraph value_ref strictly against the backend contract', () => {
    const base = rankedBox();
    const entry = inline_values[1];
    const withProps = (properties: Record<string, unknown>, extra: Partial<CanonicalVisualPresentation> = {}) => ({
      ...base, ...extra, properties: { ...base.properties, ...properties },
    });
    const nine = Array.from({ length: 9 }, (_, index) => ({ ...entry, value_ref: `field:__inline_${index + 1}` }));
    for (const bad of [
      withProps({ inline_values: [] }),
      withProps({ inline_values: null }),
      withProps({ inline_values: nine }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_2' }] }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_1' }, { ...entry, value_ref: 'field:__inline_1' }] }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_2' }, { ...entry, value_ref: 'field:__inline_1' }] }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_0' }] }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_01' }] }),
      withProps({ inline_values: [{ ...entry, direction: 'down' }] }),
      withProps({ inline_values: [{ ...entry, key: ' ' }] }),
      withProps({ inline_values: [{ ...entry, column: 'Manager' }] }),
      withProps({ inline_values: [{ ...entry, column: null }] }),
      withProps({ inline_values: [{ ...entry, format_string: '0'.repeat(257) }] }),
      withProps({ inline_values: [{ ...entry, query: {} }] }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_1' }] }, { intent: 'table' }),
      withProps({ inline_values: [{ ...entry, value_ref: 'field:__inline_1' }] }, {
        bindings: [{ binding_id: 'b1', field_name: 'Sales', role: 'tooltip', aggregation: null, format_string: null, display_name: 'Sales', sort_order: null }],
      }),
      withProps({ paragraphs: [{ runs: [{ measure_ref: 'measure:Sales', text: '…', value_ref: 'field:__inline_1' }] }] }),
      withProps({ paragraphs: [{ runs: [{ text: '…', value_ref: 'field:Manager' }] }] }),
    ]) {
      expect(() => validateCanonicalVisual(bad)).toThrow();
    }
  });
});
