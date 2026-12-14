import { describe, expect, it } from 'vitest';

import { presentationFromIR, presentationToIR, updatePresentationIRFromSnapshot, visualFromIR, visualToIR } from './presentationBridge';
import { validateCanonicalVisual } from './types';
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

  it('keeps bindings and query metadata when only presentation changes', () => {
    const saved = save((visual) => ({ ...visual, geometry: { ...visual.geometry, x: 40 }, title: 'Renamed' }));
    expect(saved.properties).toMatchObject(metadata);
    expect(saved.bindings.find((binding) => binding.role === 'value')?.aggregation).toBe('sum');
    expect(() => validateCanonicalVisual(saved)).not.toThrow();
  });

  it('treats reordered bindings as changed and never repeats a binding id', () => {
    const saved = save((visual) => ({ ...visual, data_roles: { value: 'measure:Revenue', category: 'field:region' } }));
    expect(saved.properties).not.toHaveProperty('query_limit');
    const ids = saved.bindings.map((binding) => binding.binding_id);
    expect(new Set(ids).size).toBe(ids.length);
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
