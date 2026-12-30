import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, test } from 'vitest';
import type { InteractionIR, PageInteractionSpec } from '../src/interactions/types';
import { visualToIR } from '../src/authoring/presentationBridge';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import type { PresentationIR, RemoteDraftRequest } from '../src/authoring/types';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';

beforeEach(() => { localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); localStorage.clear(); });

const KINDS = { chart: 'bar', other: 'bar', picker: 'slicer', plain: 'shape', third: 'table' };
type Rules = NonNullable<PageInteractionSpec['cross_filters']>;
const rule = (rule_id: string, source_visual_id: string, behavior: Rules[number]['behavior'], target_visual_ids: string[]) => (
  { behavior, bidirectional: false, rule_id, source_visual_id, target_visual_ids }
);

async function open(rules: Rules, { filters = [], origin, reject }: { filters?: PageInteractionSpec['filters']; origin?: string; reject?: () => Response } = {}) {
  const seed = getHeadVersion(createAuthoringDocument());
  const visuals = Object.entries(KINDS).map(([id, kind], index) => visualToIR(createVisual(kind, index, { id, name: id, title: `Visual ${id}` })));
  let interaction: InteractionIR = { doc_id: seed.presentation_ir.doc_id, global_filters: [], pages: [{ cross_filters: rules, filters, page_id: 'main' }], schema_version: '1.1.0' };
  const presentation: PresentationIR = {
    ...seed.presentation_ir,
    metadata: { ...seed.presentation_ir.metadata, ...(origin ? { origin } : {}) },
    pages: [{ ...seed.presentation_ir.pages[0], display_name: 'Principal', name: 'main', page_id: 'main', visuals }],
  };
  const drafts: RemoteDraftRequest[] = [];
  let version = 1;
  const metadata = () => ({
    checksum: version.toString(16).padStart(64, '0'), created_at: '2026-01-01T00:00:00Z', created_by: 'synthetic', id: `v${version}`,
    message: 'Revision', parent_version_id: null, version_number: version,
  });
  const fetchImpl: typeof fetch = async (input, init) => {
    const { pathname } = new URL(String(input));
    const envelope = { project_id: 'project', schema_version: '1.0' };
    if (pathname.endsWith('/runtime')) {return Response.json({ error: 'RUNTIME_NOT_MATERIALIZED' }, { status: 409 });}
    if (init?.method === 'POST') {
      if (reject) {return reject();}
      const draft = JSON.parse(String(init.body)) as RemoteDraftRequest;
      drafts.push(draft);
      interaction = { ...interaction, pages: [draft.interaction_ops[0].payload as PageInteractionSpec] };
      version += 1;
      return Response.json({ ...metadata(), is_active: false, project_id: 'project' }, { status: 201 });
    }
    if (pathname.endsWith('/versions')) {
      return Response.json({
        ...envelope, anchor: { id: `v${version}`, version_number: version }, has_more: false, next_cursor: null,
        published_version: null, published_version_id: null, versions: [metadata()],
      });
    }
    return Response.json({ ...envelope, version: { ...metadata(), interaction, presentation, semantic: seed.model } });
  };
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} remote={{ endpoint: 'https://synthetic.test', fetchImpl, projectId: 'project' }} />);
  await screen.findByRole('tab', { name: 'Principal' });
  await screen.findByText('Guardado en el servicio');
  return { drafts, page: () => interaction.pages![0] };
}

const select = (id: string) => fireEvent.click(screen.getByRole('button', { name: `Editar Visual ${id}` }));
const panel = async () => (await screen.findByRole('heading', { name: 'Interacciones' })).closest('section')!;
const control = (id: string) => screen.getByRole<HTMLSelectElement>('combobox', { name: `Visual ${id}` });
const shown = async () => Object.fromEntries(within(await panel()).getAllByRole<HTMLSelectElement>('combobox')
  .map((item) => [item.closest('label')!.querySelector('span')!.textContent!.replace('Visual ', ''), item.value]));
const change = async (id: string, value: string, version: number) => {
  fireEvent.change(control(id), { target: { value } });
  await waitFor(() => {
    expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio');
    expect(screen.getByText(new RegExp(`Versión de trabajo v${version}\\b`))).toBeTruthy();
  });
};

test('without rules a slicer filters its page, a chart does nothing and a shape has no control', async () => {
  const { drafts, page } = await open([]);
  select('chart');
  await expect(shown()).resolves.toEqual({ other: 'none', picker: 'none', third: 'none' });
  select('picker');
  await expect(shown()).resolves.toEqual({ chart: 'filter', other: 'filter', third: 'filter' });
  await change('other', 'none', 2);
  expect(drafts[0]).toMatchObject({ interaction_ops: [{ kind: 'update', name: 'main', target: 'page' }], presentation_ops: [], semantic_ops: [] });
  expect(page().cross_filters).toEqual([rule('picker::none', 'picker', 'none', ['other']), rule('picker::filter', 'picker', 'filter', ['chart', 'third'])]);
  await expect(shown()).resolves.toEqual({ chart: 'filter', other: 'none', third: 'filter' });
  await change('chart', 'none', 3);
  await change('third', 'none', 4);
  expect(page().cross_filters).toEqual([rule('picker::none', 'picker', 'none', ['other', 'chart', 'third', 'plain'])]);
  await expect(shown()).resolves.toEqual({ chart: 'none', other: 'none', third: 'none' });
  select('plain');
  await waitFor(() => expect(screen.queryByRole('heading', { name: 'Interacciones' })).toBeNull());
});

test('imported rules show their state and only the edited target changes', async () => {
  const imported = [
    rule('action-1', 'chart', 'filter', ['other', 'third']),
    rule('action-2', 'chart', 'highlight', ['picker', 'third']),
    rule('action-3', 'other', 'filter', ['chart', 'third']),
  ];
  const { page } = await open(imported);
  select('chart');
  await expect(shown()).resolves.toEqual({ other: 'filter', picker: 'highlight', third: 'filter' });
  const options = (id: string) => [...control(id).options].map((option) => option.value);
  expect(options('other')).toEqual(['filter', 'none']);
  expect(options('picker')).toEqual(['filter', 'highlight', 'none']);
  await change('third', 'highlight', 2);
  expect(page().cross_filters).toEqual([rule('action-1', 'chart', 'filter', ['other']), imported[1], imported[2]]);
  await change('other', 'none', 3);
  expect(page().cross_filters).toEqual([imported[1], imported[2], rule('chart::none', 'chart', 'none', ['other'])]);
  await change('other', 'filter', 4);
  expect(page().cross_filters).toEqual([imported[1], imported[2], rule('chart::filter', 'chart', 'filter', ['other'])]);
});

test('an imported slicer keeps its selection on the visuals it still reaches', async () => {
  const saved = { filter_id: 'picker', is_interactive_slicer: true, name: 'Region', operator: 'equals' as const, scope: 'page' as const, target_field: 'Region', target_visual_ids: ['chart', 'third'], values: ['Norte'] };
  const { page } = await open([], { filters: [saved] });
  select('picker');
  await expect(shown()).resolves.toEqual({ chart: 'filter', other: 'none', third: 'filter' });
  await change('chart', 'none', 2);
  expect(page().filters).toEqual([{ ...saved, target_visual_ids: ['third'] }]);
  await expect(shown()).resolves.toEqual({ chart: 'none', other: 'none', third: 'filter' });
});

test('the default filters of a Power BI import can be turned off and on again', async () => {
  const highlight = rule('main::pbir_interaction_0', 'chart', 'highlight', ['third']);
  const { page } = await open([rule('chart::cross', 'chart', 'filter', ['other', 'picker']), highlight], { origin: 'power_bi' });
  select('chart');
  await expect(shown()).resolves.toEqual({ other: 'filter', picker: 'filter', third: 'highlight' });
  expect(control('third').selectedOptions[0].textContent).toBe('Resaltar (sin efecto)');
  expect(control('other').disabled).toBe(false);
  await change('other', 'none', 2);
  expect(page().cross_filters).toEqual([rule('chart::cross', 'chart', 'filter', ['picker']), highlight, rule('chart::none', 'chart', 'none', ['other'])]);
  await change('other', 'filter', 3);
  expect(page().cross_filters).toEqual([rule('chart::cross', 'chart', 'filter', ['picker']), highlight, rule('chart::filter', 'chart', 'filter', ['other'])]);
});

test('visible buttons open and close the menus of the active page and the selected visual', async () => {
  await open([]);
  expect(screen.queryByRole('button', { name: /^Acciones de Visual/ })).toBeNull();
  const page = screen.getByRole('button', { name: 'Acciones de la página activa' });
  fireEvent.click(page);
  expect(document.activeElement).toBe(screen.getByRole('menuitem', { name: 'Renombrar página' }));
  fireEvent.keyDown(window, { key: 'Escape' });
  expect(document.activeElement).toBe(page);
  select('other');
  const visual = screen.getByRole('button', { name: 'Acciones de Visual other' });
  expect(visual.tabIndex).toBe(0);
  fireEvent.click(visual);
  expect(visual.getAttribute('aria-expanded')).toBe('true');
  expect(screen.getByRole('menuitem', { name: 'Duplicar visual' })).toBeTruthy();
  fireEvent.click(visual);
  expect(screen.queryByRole('menu')).toBeNull();
  expect(screen.getByRole('button', { name: 'Editar Visual other' }).getAttribute('aria-pressed')).toBe('true');
});

test('a relationship rejected by the service comes back to its form', async () => {
  await open([], { reject: () => Response.json({ error: 'BAD_REQUEST' }, { status: 400 }) });
  fireEvent.click(screen.getByRole('tab', { name: 'Modelo' }));
  const name = await screen.findByLabelText<HTMLInputElement>('Nombre de relación');
  fireEvent.change(name, { target: { value: 'pedidos' } });
  fireEvent.change(screen.getByLabelText('Campo De 1'), { target: { value: 'OrderId' } });
  fireEvent.change(screen.getByLabelText('Campo A 1'), { target: { value: 'OrderId' } });
  fireEvent.click(screen.getByRole('button', { name: 'Crear relación' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Recargar desde el servicio' }));
  await waitFor(() => expect(name.value).toBe('pedidos'));
  expect(screen.getByLabelText<HTMLSelectElement>('Campo De 1').value).toBe('OrderId');
});

test.each([
  [403, 'ACCESS_DENIED', 'Pide permiso'],
  [409, 'PUBLICATION_CONFLICT', 'usa una reversión'],
  [429, 'QUOTA_EXCEEDED', 'Espera un minuto'],
  [500, 'INTERNAL_SERVER_ERROR', 'Reintenta en unos minutos'],
  [502, '', 'Reintenta en unos minutos'],
])('a publication refused with %i says what to do', async (status, error, advice) => {
  await open([], { reject: () => Response.json(error ? { error } : { message: 'Bad gateway' }, { status }) });
  fireEvent.click(screen.getByRole('button', { name: 'Solicitar publicación v1' }));
  const banner = (await screen.findByTestId('remote-error-banner')).textContent ?? '';
  expect(banner).toContain(advice);
  expect(banner).not.toMatch(/HTTP \d+|ACCESS_DENIED|PUBLICATION_CONFLICT|QUOTA_EXCEEDED|INTERNAL_SERVER_ERROR|Bad gateway/);
});
