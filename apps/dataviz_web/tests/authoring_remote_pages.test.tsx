import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { InteractionIR } from '../src/interactions/types';
import { compileLocalRuntimePayload } from '../src/authoring/localRuntime';
import { visualToIR } from '../src/authoring/presentationBridge';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import type { PresentationIR, RemoteDraftRequest, SemanticModel } from '../src/authoring/types';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';

beforeEach(() => { localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); localStorage.clear(); });

interface Snapshot { presentation: PresentationIR; interaction: InteractionIR; semantic: SemanticModel }

function startingPoint(): Snapshot {
  const seed = getHeadVersion(createAuthoringDocument());
  const [page] = seed.presentation_ir.pages;
  const visuals = ['visual-1', 'visual-2', 'visual-3'].map((id, index) => (
    visualToIR(createVisual(index === 0 ? 'slicer' : 'bar', index, { id, name: id, title: `Gráfico ${index + 1}` }))
  ));
  return {
    interaction: {
      doc_id: seed.presentation_ir.doc_id,
      global_filters: [],
      metadata: {},
      pages: [
        {
          cross_filters: [
            { behavior: 'none', bidirectional: false, rule_id: 'off', source_visual_id: 'visual-1', target_visual_ids: ['visual-2', 'visual-3'] },
            { behavior: 'filter', bidirectional: false, rule_id: 'only-second', source_visual_id: 'visual-3', target_visual_ids: ['visual-2'] },
          ],
          drills: [],
          filters: [
            { filter_id: 'visual-1::0', is_interactive_slicer: true, name: 'Region', operator: 'in', scope: 'page', target_field: 'Region', target_visual_ids: [], values: ['Norte'] },
            { filter_id: 'second', is_interactive_slicer: false, name: 'Region', operator: 'in', scope: 'visual', target_field: 'Region', target_visual_ids: ['visual-2'], values: ['Sur'] },
          ],
          navigations: [], page_id: 'main', selections: [], tooltips: [],
        },
        {
          cross_filters: [], drills: [], filters: [],
          navigations: [{ action_id: 'go', kind: 'page_nav', parameters: {}, target_page_id: 'main', target_url: null, trigger_source_id: 'button' }],
          page_id: 'hidden-tip', selections: [], tooltips: [],
        },
      ],
      schema_version: '1.1.0',
    },
    presentation: {
      ...seed.presentation_ir,
      pages: [
        { ...page, display_name: 'Principal', name: 'main', page_id: 'main', visuals },
        { ...page, display_name: 'Detalle', height: 240, is_hidden: true, name: 'hidden-tip', page_id: 'hidden-tip', visuals: [] },
      ],
    },
    semantic: {
      ...seed.model,
      filters: [{ applies_to: ['page:main'], name: 'Zona', operator: 'eq', target: { entity: 'sales', kind: 'field_ref', name: 'Region' }, values: ['Norte'] }],
    },
  };
}

function apply<T>(items: readonly T[], idOf: (item: T) => string, ops: readonly { kind: string; name: string; payload?: unknown }[]): T[] {
  const result = new Map(items.map((item) => [idOf(item), item]));
  for (const { kind, name, payload } of ops) {
    if (result.has(name) === (kind === 'add')) {throw new Error(`cannot ${kind} ${name}`);}
    if (kind === 'remove') {result.delete(name);} else {result.set(name, payload as T);}
  }
  return [...result.values()];
}

function rejection({ presentation, interaction }: Snapshot): string {
  const ids = presentation.pages.flatMap((page) => page.visuals.map((visual) => visual.visual_id));
  if (new Set(ids).size !== ids.length) {return 'empty or duplicate visual name';}
  for (const page of interaction.pages ?? []) {
    const visuals = presentation.pages.find((item) => item.page_id === page.page_id)?.visuals.map((visual) => visual.visual_id);
    if (!visuals) {return `InteractionIR references nonexistent presentation page(s): ['${page.page_id}']`;}
    const used = [
      ...(page.cross_filters ?? []).flatMap((rule) => [rule.source_visual_id, ...rule.target_visual_ids ?? []]),
      ...(page.filters ?? []).flatMap((filter) => filter.target_visual_ids ?? []),
    ];
    if (used.some((id) => !visuals.includes(id))) {return `page '${page.page_id}' references nonexistent visual(s)`;}
    if (page.navigations?.some((action) => action.kind !== 'bookmark' && action.target_page_id && !presentation.pages.some((item) => item.page_id === action.target_page_id))) {
      return 'Navigation references nonexistent target_page_id';
    }
  }
  return '';
}

function service(start: Snapshot) {
  const versions = [start];
  const drafts: RemoteDraftRequest[] = [];
  const metadata = (number: number) => ({
    checksum: number.toString(16).padStart(64, '0'), created_at: '2026-01-01T00:00:00Z', created_by: 'synthetic', id: `v${number}`,
    message: 'Revision', parent_version_id: number > 1 ? `v${number - 1}` : null, version_number: number,
  });
  const fetchImpl: typeof fetch = async (input, init) => {
    const { pathname } = new URL(String(input));
    const envelope = { project_id: 'project', schema_version: '1.0' };
    if (pathname.endsWith('/runtime')) {return Response.json({ error: 'RUNTIME_NOT_MATERIALIZED' }, { status: 409 });}
    if (pathname.endsWith('/rollback')) {
      const { target_version: target } = JSON.parse(String(init?.body)) as { target_version: number };
      versions.push(versions[target - 1]);
      return Response.json({ ...metadata(versions.length), is_active: false, project_id: 'project' }, { status: 201 });
    }
    if (pathname.endsWith('/drafts')) {
      const draft = JSON.parse(String(init?.body)) as RemoteDraftRequest;
      drafts.push(draft);
      const base = versions.at(-1)!;
      const pages = apply(base.presentation.pages, (page) => page.page_id, draft.presentation_ops.filter((op) => op.target === 'page'))
        .map((page) => ({ ...page, visuals: apply(page.visuals, (visual) => visual.visual_id, draft.presentation_ops.filter((op) => op.target === 'visual' && op.page_id === page.page_id)) }));
      const next: Snapshot = {
        interaction: { ...base.interaction, pages: apply(base.interaction.pages!, (page) => page.page_id, draft.interaction_ops) },
        presentation: { ...base.presentation, pages },
        semantic: { ...base.semantic, filters: apply(base.semantic.filters, (filter) => filter.name, draft.semantic_ops) },
      };
      const detail = rejection(next);
      if (detail) {return Response.json({ detail, error: 'BAD_REQUEST' }, { status: 400 });}
      versions.push(next);
      return Response.json({ ...metadata(versions.length), is_active: false, project_id: 'project' }, { status: 201 });
    }
    if (pathname.endsWith('/versions')) {
      return Response.json({
        ...envelope, anchor: { id: `v${versions.length}`, version_number: versions.length }, has_more: false, next_cursor: null,
        published_version: null, published_version_id: null, versions: versions.map((_, index) => metadata(versions.length - index)),
      });
    }
    const number = Number(pathname.split('/v').at(-1));
    return Response.json({ ...envelope, version: { ...metadata(number), ...versions[number - 1] } });
  };
  return { drafts, fetchImpl, head: () => versions.at(-1)! };
}

async function open(start = startingPoint()) {
  const remote = service(start);
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://synthetic.test', fetchImpl: remote.fetchImpl, projectId: 'project' }} />);
  await screen.findByRole('tab', { name: 'Principal' });
  await screen.findByText('Guardado en el servicio');
  return remote;
}
const saved = async (version: number) => {
  await waitFor(() => {
    expect(screen.queryByTestId('remote-error-banner')?.textContent).toBeUndefined();
    expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio');
    expect(screen.getByText(new RegExp(`Versión de trabajo v${version}\\b`))).toBeTruthy();
  });
};
const selectedPage = () => document.querySelector('.dv-page-tab[aria-selected="true"]')?.textContent;
const pageAction = (page: string, action: string) => {
  fireEvent.contextMenu(screen.getByRole('tab', { name: page }));
  fireEvent.click(screen.getByRole('menuitem', { name: action }));
};

test('a connected project saves an added page, its visuals and its new name, and can undo', async () => {
  const remote = await open();
  fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
  await saved(2);
  expect(selectedPage()).toBe('Página 3');
  expect(remote.head().presentation.pages[2]).toMatchObject({ height: 760, is_hidden: false, visuals: [] });
  fireEvent.click(screen.getByRole('button', { name: 'Agregar un KPI' }));
  await saved(3);
  expect(remote.head().presentation.pages[2].visuals.map((visual) => visual.visual_id)).toEqual(['visual-4']);
  pageAction('Página 3', 'Renombrar página');
  const name = screen.getByRole('textbox', { name: 'Nombre de la página' });
  expect(document.activeElement).toBe(name);
  fireEvent.change(name, { target: { value: 'Resumen' } });
  fireEvent.keyDown(name, { key: 'Enter' });
  await saved(4);
  expect(remote.head().presentation.pages.map((page) => page.display_name)).toEqual(['Principal', 'Detalle', 'Resumen']);
  expect(remote.drafts[2]).toMatchObject({ interaction_ops: [], presentation_ops: [{ kind: 'update', target: 'page' }], semantic_ops: [] });
  expect(selectedPage()).toBe('Resumen');
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ }).disabled).toBe(false));
  fireEvent.click(screen.getByRole('button', { name: /Ctrl \+ Z/ }));
  await saved(5);
  expect(screen.getByRole('tab', { name: 'Página 3' })).toBeTruthy();
});

test('duplicating a page keeps its filters and interactions on the copied visuals', async () => {
  const remote = await open();
  pageAction('Principal', 'Duplicar página');
  await saved(2);
  const { interaction, presentation, semantic } = remote.head();
  const copy = presentation.pages[2];
  expect(copy.visuals.map((visual) => visual.visual_id)).toEqual(['visual-4', 'visual-5', 'visual-6']);
  expect(interaction.pages![0]).toEqual(startingPoint().interaction.pages![0]);
  expect(interaction.pages![2]).toMatchObject({
    cross_filters: [
      { rule_id: `off::${copy.page_id}`, source_visual_id: 'visual-4', target_visual_ids: ['visual-5', 'visual-6'] },
      { source_visual_id: 'visual-6', target_visual_ids: ['visual-5'] },
    ],
    filters: [{ filter_id: 'visual-4::0', values: ['Norte'] }, { filter_id: `second::${copy.page_id}`, target_visual_ids: ['visual-5'] }],
    page_id: copy.page_id,
  });
  expect(semantic.filters.map(({ applies_to, name }) => [name, applies_to])).toEqual([['Zona', ['page:main']], ['Zona_2', [`page:${copy.page_id}`]]]);
  expect(copy.visuals.map((visual) => visual.properties.copied_from)).toEqual(['visual-1', 'visual-2', 'visual-3']);
});

const duplicate = (title: string) => {
  fireEvent.contextMenu(screen.getByRole('button', { name: `Editar ${title}` }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Duplicar visual' }));
};

test('duplicating a visual keeps its canonical bindings, names its source and copies what filters it', async () => {
  const start = startingPoint();
  const [page] = start.presentation.pages;
  const [binding] = page.visuals[1].bindings;
  page.visuals[1].bindings[0] = { ...binding, aggregation: 'avg', binding_id: 'imported', display_name: 'Year of Order Date', format_string: '0', sort_order: 'desc' };
  page.visuals[1].style.font_size_pt = 17;
  start.semantic.filters.push({ applies_to: ['visual:visual-2'], name: 'visual-2::filter_0', operator: 'eq', target: { entity: 'sales', kind: 'field_ref', name: 'Region' }, values: ['Sur'] });
  const remote = await open(start);
  duplicate('Gráfico 2');
  await saved(2);
  const { interaction, presentation, semantic } = remote.head();
  const [, source, , copy] = presentation.pages[0].visuals;
  expect(copy).toEqual({
    ...source,
    geometry: { ...source.geometry, x: copy.geometry.x, y: copy.geometry.y },
    properties: { ...source.properties, copied_from: 'visual-2', editor_name: 'visual-2 copia' },
    title: 'Gráfico 2 copia',
    visual_id: 'visual-4',
  });
  expect(interaction.pages![0].cross_filters).toMatchObject([
    { rule_id: 'off', target_visual_ids: ['visual-2', 'visual-3', 'visual-4'] },
    { rule_id: 'only-second', target_visual_ids: ['visual-2', 'visual-4'] },
  ]);
  expect(interaction.pages![0].filters!.map((filter) => [filter.filter_id, filter.target_visual_ids])).toEqual([
    ['visual-1::0', []], ['second', ['visual-2']], ['second::visual-4', ['visual-4']],
  ]);
  expect(semantic.filters.map(({ applies_to, name }) => [name, applies_to])).toEqual([
    ['Zona', ['page:main']], ['visual-2::filter_0', ['visual:visual-2']], ['visual-2::filter_0_2', ['visual:visual-4']],
  ]);
  duplicate('Gráfico 2 copia');
  await saved(3);
  expect(remote.head().presentation.pages[0].visuals[4].properties.copied_from).toBe('visual-4');
});

test('duplicating a visual that filters others copies its own rules', async () => {
  const remote = await open();
  duplicate('Gráfico 1');
  await saved(2);
  const [page] = remote.head().interaction.pages!;
  expect(page.cross_filters).toMatchObject([
    { rule_id: 'off', source_visual_id: 'visual-1' },
    { rule_id: 'off::visual-4', source_visual_id: 'visual-4', target_visual_ids: ['visual-2', 'visual-3'] },
    { rule_id: 'only-second' },
  ]);
  expect(page.filters!.map((filter) => filter.filter_id)).toEqual(['visual-1::0', 'visual-4::0', 'second']);
});

const press = (key: string, target: Element = document.body) => fireEvent.keyDown(target, { ctrlKey: true, key });
const showPage = (name: string) => fireEvent.click(screen.getByRole('tab', { name }));

test('a visual pasted on another page names its source and takes only what belongs to it', async () => {
  const start = startingPoint();
  start.semantic.filters.push({ applies_to: ['page:main', 'visual:visual-2'], name: 'Propio', operator: 'eq', target: { entity: 'sales', kind: 'field_ref', name: 'Region' }, values: ['Sur'] });
  const remote = await open(start);
  press('v');
  fireEvent.click(screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  press('c', screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  showPage('Detalle');
  press('v', screen.getByRole('tab', { name: 'Detalle' }));
  await saved(2);
  expect(selectedPage()).toBe('Detalle');
  const { interaction, presentation, semantic } = remote.head();
  expect(presentation.pages[0]).toEqual(start.presentation.pages[0]);
  const [copy] = presentation.pages[1].visuals;
  const source = start.presentation.pages[0].visuals[1];
  expect(copy).toMatchObject({ bindings: source.bindings, properties: { copied_from: 'visual-2' }, title: 'Gráfico 2', visual_id: 'visual-4' });
  expect(copy.geometry.y + copy.geometry.height).toBeLessThanOrEqual(240);
  expect(interaction.pages![0]).toEqual(start.interaction.pages![0]);
  expect(interaction.pages![1]).toMatchObject({ cross_filters: [], filters: [{ filter_id: 'second::visual-4', target_visual_ids: ['visual-4'] }], navigations: [{ action_id: 'go' }] });
  expect(semantic.filters.slice(2)).toMatchObject([{ applies_to: ['visual:visual-4'], name: 'Propio_2' }]);

  press('c');
  press('v');
  await saved(3);
  expect(remote.head().presentation.pages[1].visuals.map((visual) => [visual.visual_id, visual.properties.copied_from, visual.title]))
    .toEqual([['visual-4', 'visual-2', 'Gráfico 2'], ['visual-5', 'visual-4', 'Gráfico 2 copia']]);
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ }).disabled).toBe(false));
  press('z');
  await saved(4);
  expect(remote.head().presentation.pages[1].visuals).toHaveLength(1);
  pageAction('Principal', 'Eliminar página');
  await saved(5);
  expect(remote.head().presentation.pages[0].visuals).toEqual([copy]);
});

test('a pasted slicer keeps its default and drops the links to charts left behind', async () => {
  const remote = await open();
  fireEvent.contextMenu(screen.getByRole('button', { name: 'Editar Gráfico 1' }));
  expect(screen.getByRole<HTMLButtonElement>('menuitem', { name: 'Pegar visual' }).disabled).toBe(true);
  fireEvent.click(screen.getByRole('menuitem', { name: 'Copiar visual' }));
  pageAction('Detalle', 'Pegar visual');
  await saved(2);
  expect(remote.head().interaction.pages![1]).toMatchObject({ cross_filters: [], filters: [{ filter_id: 'visual-4::0', target_visual_ids: [], values: ['Norte'] }] });
});

test('the copy shortcuts leave text alone and explain a visual that is gone', async () => {
  const remote = await open();
  fireEvent.click(screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  const selection = vi.spyOn(window, 'getSelection').mockReturnValue({ isCollapsed: false } as Selection);
  expect(press('c')).toBe(true);
  selection.mockRestore();
  expect(press('v')).toBe(true);
  expect(press('c')).toBe(false);
  expect(press('v', screen.getByRole('button', { name: 'Saltar al área de trabajo' }))).toBe(true);
  fireEvent.contextMenu(screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Eliminar visual' }));
  await saved(2);
  press('v');
  expect(screen.getByText('El visual copiado ya no existe. Cópialo de nuevo.')).toBeTruthy();
  expect(remote.drafts).toHaveLength(1);
});

test('a copied page never applies a filter twice', async () => {
  const start = startingPoint();
  const [filter] = start.semantic.filters;
  start.semantic.filters = [
    { ...filter, applies_to: ['Principal', 'visual:visual-2'], name: 'Página' },
    { ...filter, applies_to: ['report', 'visual:visual-2'], name: 'Todo' },
  ];
  const [slicer, second] = start.interaction.pages![0].filters!;
  start.interaction.pages![0].filters = [{ ...slicer, scope: 'workbook' }, { ...second, scope: 'workbook', target_visual_ids: [] }];
  const remote = await open(start);
  pageAction('Principal', 'Duplicar página');
  await saved(2);
  const { interaction, presentation, semantic } = remote.head();
  expect(semantic.filters.slice(2)).toMatchObject([{ applies_to: [`page:${presentation.pages[2].page_id}`], name: 'Página_2' }]);
  expect(interaction.pages![2].filters).toMatchObject([{ filter_id: 'visual-4::0', scope: 'page' }]);
});

test('deleting a slicer removes its own selections only', async () => {
  const start = startingPoint();
  const conditions = start.interaction.pages![0].filters!;
  conditions.push({ ...conditions[0], filter_id: 'visual-1' }, { ...conditions[0], filter_id: 'visual-10::0' });
  const remote = await open(start);
  fireEvent.contextMenu(screen.getByRole('button', { name: 'Editar Gráfico 1' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Eliminar visual' }));
  await saved(2);
  expect(remote.head().interaction.pages![0].filters!.map((filter) => filter.filter_id)).toEqual(['second', 'visual-10::0']);
});

test('deleting a visual drops only the interactions that need it', async () => {
  const remote = await open();
  fireEvent.contextMenu(screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Eliminar visual' }));
  await saved(2);
  const [page] = remote.head().interaction.pages!;
  expect(page.cross_filters).toMatchObject([{ rule_id: 'off', target_visual_ids: ['visual-3'] }]);
  expect(page.filters!.map((filter) => filter.filter_id)).toEqual(['visual-1::0']);
});

test('deleting a visual prunes semantic scopes and undo restores them', async () => {
  const start = startingPoint();
  const [filter] = start.semantic.filters;
  start.semantic.filters = [
    { ...filter, applies_to: ['visual:visual-2'] },
    { ...filter, name: 'Shared', applies_to: ['visual:visual-2', 'visual:visual-3'] },
  ];
  const remote = await open(start);
  fireEvent.contextMenu(screen.getByRole('button', { name: 'Editar Gráfico 2' }));
  fireEvent.click(screen.getByRole('menuitem', { name: 'Eliminar visual' }));
  await saved(2);
  expect(remote.head().semantic.filters).toMatchObject([{ name: 'Shared', applies_to: ['visual:visual-3'] }]);
  fireEvent.click(screen.getByRole('button', { name: /Ctrl \+ Z/ }));
  await saved(3);
  expect(remote.head().semantic.filters).toEqual(start.semantic.filters);
});

test('deleting a page removes its links but keeps bookmark destinations for the reader notice', async () => {
  const start = startingPoint();
  const bookmark = { action_id: 'saved', kind: 'bookmark' as const, target_page_id: 'main', trigger_source_id: 'button', parameters: { label: 'Saved' } };
  start.interaction.pages![1].navigations!.push(bookmark);
  const remote = await open(start);
  pageAction('Principal', 'Eliminar página');
  await saved(2);
  expect(remote.head().presentation.pages.map((page) => page.page_id)).toEqual(['hidden-tip']);
  expect(remote.head().interaction.pages).toMatchObject([{ navigations: [bookmark], page_id: 'hidden-tip' }]);
  expect(selectedPage()).toBe('Detalle');
  expect(remote.head().semantic.filters).toEqual([]);
});

test('a viewer cannot change pages', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} permissions={['consume']} />);
  fireEvent.contextMenu(screen.getByRole('tab', { name: 'Canvas' }));
  for (const item of screen.getAllByRole<HTMLButtonElement>('menuitem')) {expect(item.disabled).toBe(true);}
  expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Agregar página' }).disabled).toBe(true);
});

const pageOrder = (remote: Awaited<ReturnType<typeof open>>) => remote.head().presentation.pages.map((page) => page.page_id);

test('an author sees hidden pages marked and can show, hide and undo', async () => {
  const remote = await open();
  const tab = (name: string) => screen.getByRole('tab', { name });
  expect(tab('Detalle').title).toContain('Oculta para los lectores');
  expect(tab('Principal').title).not.toContain('Oculta');
  fireEvent.contextMenu(tab('Principal'));
  expect(screen.getByRole<HTMLButtonElement>('menuitem', { name: 'Ocultar página' }).disabled).toBe(true);
  fireEvent.keyDown(document.body, { key: 'Escape' });
  pageAction('Detalle', 'Mostrar página');
  await saved(2);
  expect(remote.head().presentation.pages.map((page) => page.is_hidden)).toEqual([false, false]);
  expect(remote.drafts[0].presentation_ops).toMatchObject([{ kind: 'update', name: 'hidden-tip', target: 'page' }]);
  pageAction('Principal', 'Ocultar página');
  await saved(3);
  expect(remote.head().presentation.pages.map((page) => page.is_hidden)).toEqual([true, false]);
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ }).disabled).toBe(false));
  press('z');
  await saved(4);
  expect(remote.head().presentation.pages.map((page) => page.is_hidden)).toEqual([false, false]);
});

test('an author reorders pages from the menu and the keyboard, keeps the open page and can undo', async () => {
  const start = startingPoint();
  const remote = await open(start);
  pageAction('Principal', 'Mover a la derecha');
  await saved(2);
  expect(pageOrder(remote)).toEqual(['hidden-tip', 'main']);
  expect(remote.head().presentation.pages[1]).toEqual(start.presentation.pages[0]);
  expect(remote.head().interaction).toEqual(start.interaction);
  expect(remote.drafts[0].presentation_ops.map(({ kind, name }) => [kind, name])).toEqual([['remove', 'main'], ['add', 'main']]);
  expect(selectedPage()).toBe('Principal');
  const tab = screen.getByRole('tab', { name: 'Principal' });
  expect(document.activeElement).toBe(tab);
  fireEvent.keyDown(tab, { ctrlKey: true, key: 'ArrowRight', shiftKey: true });
  expect(remote.drafts).toHaveLength(1);
  fireEvent.keyDown(tab, { ctrlKey: true, key: 'ArrowLeft', shiftKey: true });
  await saved(3);
  expect(pageOrder(remote)).toEqual(['main', 'hidden-tip']);
  expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Principal' }));
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ }).disabled).toBe(false));
  press('z');
  await saved(4);
  expect(pageOrder(remote)).toEqual(['hidden-tip', 'main']);
});

test('local preview carries each accent under the final runtime name', () => {
  const doc = createAuthoringDocument();
  const ir = getHeadVersion(doc).presentation_ir;
  ir.pages = startingPoint().presentation.pages;
  ir.pages[0].visuals[1].style.primary_color = '#3d81ff';
  const { plan } = compileLocalRuntimePayload(doc);
  expect(plan.metadata?.visual_accents).toMatchObject({ [plan.visuals[1].name]: '#3d81ff' });
});

test('the local preview keeps hidden pages reachable and names them', () => {
  const draft = createAuthoringDocument();
  getHeadVersion(draft).presentation_ir.pages.push(startingPoint().presentation.pages[1]);
  const { metadata } = compileLocalRuntimePayload(draft).plan;
  expect(metadata?.hidden_pages).toEqual(['hidden-tip']);
  expect(metadata?.page_order).toContain('hidden-tip');
});
