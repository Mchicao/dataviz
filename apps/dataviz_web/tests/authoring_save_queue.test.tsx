import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, test } from 'vitest';
import { visualToIR } from '../src/authoring/presentationBridge';
import { createAuthoringDocument, createVisual } from '../src/authoring/seed';
import type { PresentationIR, RemoteDraftRequest } from '../src/authoring/types';
import { getHeadVersion } from '../src/authoring/versioning';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';

beforeEach(() => { localStorage.setItem('dataviz-demo-lang', 'es'); });
afterEach(() => { cleanup(); localStorage.clear(); });

type Kind = 'draft' | 'rollback' | 'reload';
const seed = getHeadVersion(createAuthoringDocument());
const [canvas] = seed.presentation_ir.pages;
const start: PresentationIR = {
  ...seed.presentation_ir,
  pages: [{ ...canvas, visuals: ['visual-1', 'visual-2'].map((id, index) => (
    visualToIR(createVisual('bar', index, { id, name: id, title: `Gráfico ${index + 1}` }))
  )) }],
};

function change<T>(items: readonly T[], idOf: (item: T) => string, op: { kind: string; name: string; payload?: unknown }): T[] {
  if (items.some((item) => idOf(item) === op.name) === (op.kind === 'add')) {throw new Error(`cannot ${op.kind} ${op.name}`);}
  if (op.kind === 'add') {return [...items, op.payload as T];}
  return items.flatMap((item) => (idOf(item) === op.name ? op.kind === 'remove' ? [] : [op.payload as T] : [item]));
}

function service() {
  const versions = [start];
  const drafts: (RemoteDraftRequest & { key: string | null })[] = [];
  const held: { kind: Kind; release: () => void }[] = [];
  const holding = new Set<Kind>();
  const failures: Response[] = [];
  const metadata = (number: number) => ({
    checksum: number.toString(16).padStart(64, '0'), created_at: '2026-01-01T00:00:00Z', created_by: 'synthetic', id: `v${number}`,
    message: 'Revision', parent_version_id: number > 1 ? `v${number - 1}` : null, version_number: number,
  });
  const wait = (kind: Kind) => (holding.has(kind) ? new Promise<void>((resolve) => { held.push({ kind, release: resolve }); }) : Promise.resolve());
  const created = () => Response.json({ ...metadata(versions.length), is_active: false, project_id: 'project' }, { status: 201 });
  const fetchImpl: typeof fetch = async (input, init) => {
    const { pathname } = new URL(String(input));
    const envelope = { project_id: 'project', schema_version: '1.0' };
    if (pathname.endsWith('/runtime')) {return Response.json({ error: 'RUNTIME_NOT_MATERIALIZED' }, { status: 409 });}
    if (pathname.endsWith('/rollback')) {
      await wait('rollback');
      versions.push(versions[(JSON.parse(String(init?.body)) as { target_version: number }).target_version - 1]);
      return created();
    }
    if (pathname.endsWith('/drafts')) {
      const draft = JSON.parse(String(init?.body)) as RemoteDraftRequest;
      drafts.push({ ...draft, key: new Headers(init?.headers).get('Idempotency-Key') });
      await wait('draft');
      const failure = failures.shift();
      if (failure) {return failure;}
      if (draft.base_version !== versions.length || draft.base_checksum !== metadata(versions.length).checksum) {
        return Response.json({ error: 'IDEMPOTENCY_CONFLICT' }, { status: 409 });
      }
      let { pages } = versions.at(-1)!;
      for (const op of draft.presentation_ops) {
        pages = op.target === 'page' ? change(pages, (page) => page.page_id, op)
          : pages.map((page) => (page.page_id === op.page_id ? { ...page, visuals: change(page.visuals, (visual) => visual.visual_id, op) } : page));
      }
      versions.push({ ...start, pages });
      return created();
    }
    if (pathname.endsWith('/versions')) {
      const anchor = versions.length;
      await wait('reload');
      return Response.json({
        ...envelope, anchor: { id: `v${anchor}`, version_number: anchor }, has_more: false, next_cursor: null,
        published_version: null, published_version_id: null, versions: Array.from({ length: anchor }, (_, index) => metadata(anchor - index)),
      });
    }
    const number = Number(pathname.split('/v').at(-1));
    return Response.json({ ...envelope, version: { ...metadata(number), interaction: seed.interaction_ir, presentation: versions[number - 1], semantic: seed.model } });
  };
  return {
    drafts, failures, fetchImpl, versions,
    hold: (kind: Kind) => { holding.add(kind); },
    release: async (kind: Kind) => {
      holding.delete(kind);
      await act(async () => { for (const item of held.splice(0)) {item.release();} });
    },
    releaseNext: async () => { await act(async () => { held.shift()!.release(); }); },
    visual: (index = 0) => versions.at(-1)!.pages[0].visuals[index],
    waiting: (kind: Kind) => waitFor(() => expect(held.some((item) => item.kind === kind)).toBe(true)),
  };
}

async function open() {
  const remote = service();
  const editor = () => <VisualAuthoringEditor initialDocument={initial} remote={config} />;
  const initial = createAuthoringDocument();
  const config = { endpoint: 'https://synthetic.test', fetchImpl: remote.fetchImpl, projectId: 'project' };
  const view = render(editor());
  await settled(1);
  fireEvent.click(screen.getByRole('button', { name: 'Editar Gráfico 1' }));
  await within(inspector()).findByLabelText('Título');
  return { ...remote, view, config, initial };
}
const inspector = () => screen.getByRole('complementary', { name: 'Propiedades y modelo' });
const field = (label: string) => within(inspector()).getByLabelText(label) as HTMLInputElement;
const edit = (label: string, value: string) => {
  fireEvent.change(field(label), { target: { value } });
  fireEvent.blur(field(label));
};
const settled = (version: number) => waitFor(() => {
  expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardado en el servicio');
  expect(screen.getByText(new RegExp(`Versión de trabajo v${version}\\b`))).toBeTruthy();
});
const undo = () => screen.getByRole<HTMLButtonElement>('button', { name: /Ctrl \+ Z/ });
const refusal = () => screen.queryByText('No se aplicó el cambio.')?.closest('[role="alert"]')?.textContent;
const leaves = () => window.dispatchEvent(new Event('beforeunload', { cancelable: true }));

test('edits made while a save is in flight show at once and are saved together after it', async () => {
  const remote = await open();
  remote.hold('draft');
  edit('Título', 'Ventas');
  edit('X', '120');
  edit('Y', '64');
  edit('Título', 'Ventas netas');
  expect(field('X').value).toBe('120');
  expect(screen.getByRole('button', { name: 'Editar Ventas netas' })).toBeTruthy();
  expect(refusal()).toBeUndefined();
  expect(screen.getByRole<HTMLButtonElement>('button', { name: /Solicitar publicación/ }).disabled).toBe(true);
  expect(remote.drafts).toHaveLength(1);
  expect(leaves()).toBe(false);
  await remote.release('draft');
  await settled(3);
  expect(remote.drafts.map((draft) => [draft.base_version, draft.presentation_ops.length])).toEqual([[1, 1], [2, 1]]);
  expect(remote.drafts[1].key).not.toBe(remote.drafts[0].key);
  expect(remote.visual()).toMatchObject({ geometry: { x: 120, y: 64 }, title: 'Ventas netas' });
  expect(field('X').value).toBe('120');
  expect(leaves()).toBe(true);
});

test('changing the label well and then the values well keeps both', async () => {
  const remote = await open();
  remote.hold('draft');
  fireEvent.change(field('Etiqueta'), { target: { value: 'measure:Profit' } });
  fireEvent.change(field('Eje X · valores'), { target: { value: 'measure:Orders' } });
  await remote.release('draft');
  await settled(3);
  expect(remote.visual().properties?.editor_data_roles).toMatchObject({ label: 'measure:Profit', value: 'measure:Orders' });
});

test('added visuals and pages wait for the save in order', async () => {
  const remote = await open();
  remote.hold('draft');
  edit('Título', 'Ventas');
  fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
  fireEvent.click(screen.getByRole('button', { name: 'Agregar página' }));
  fireEvent.click(screen.getByRole('button', { name: 'Agregar un KPI' }));
  await remote.release('draft');
  await settled(3);
  expect(remote.drafts).toHaveLength(2);
  expect(remote.versions.at(-1)!.pages.map((page) => page.visuals.map((visual) => visual.visual_id))).toEqual([['visual-1', 'visual-2', 'visual-3'], ['visual-4']]);
  expect(remote.visual().title).toBe('Ventas');
});

test('an edit made during the reload is saved on the confirmed version and stays on screen', async () => {
  const remote = await open();
  remote.hold('reload');
  edit('Título', 'Ventas');
  await remote.waiting('reload');
  remote.hold('draft');
  edit('X', '120');
  await remote.waiting('draft');
  expect(remote.drafts[1]).toMatchObject({ base_checksum: '2'.padStart(64, '0'), base_version: 2 });
  await remote.releaseNext();
  expect(field('X').value).toBe('120');
  expect(screen.getByTestId('remote-save-state').textContent).toContain('Guardando');
  expect(screen.getByTestId('remote-save-state').getAttribute('role')).toBe('status');
  await remote.release('draft');
  await remote.release('reload');
  await settled(3);
  expect(remote.visual()).toMatchObject({ geometry: { x: 120 }, title: 'Ventas' });
  expect(remote.drafts).toHaveLength(2);
});

test('a conflict names every edit that was not saved until the author acts', async () => {
  const remote = await open();
  remote.hold('draft');
  edit('Título', 'Ventas');
  edit('X', '120');
  remote.versions.push(start);
  await remote.release('draft');
  const banner = await screen.findByTestId('remote-stale-banner');
  const names = [...remote.drafts.map((draft) => draft.message), 'Ajustar x'];
  await waitFor(() => { for (const name of names) {expect(banner.textContent).toContain(name);} });
  expect(remote.drafts).toHaveLength(1);
  fireEvent.click(screen.getByRole('button', { name: 'Usar versión vigente' }));
  fireEvent.click(screen.getByRole('button', { name: 'Editar Gráfico 1' }));
  edit('X', '120');
  await settled(3);
  expect(remote.visual()).toMatchObject({ geometry: { x: 120 }, title: 'Gráfico 1' });
});

test.each([[500, 'INTERNAL'], [403, 'FORBIDDEN']])('a save answered with %s keeps the edits behind it for the retry', async (status, error) => {
  const remote = await open();
  remote.failures.push(Response.json({ error }, { status }));
  remote.hold('draft');
  edit('Título', 'Ventas');
  edit('X', '120');
  await remote.release('draft');
  const banner = await screen.findByTestId('remote-error-banner');
  expect(banner.textContent).toContain(`${remote.drafts[0].message} · Ajustar x`);
  expect(field('X').value).toBe('120');
  expect(remote.drafts).toHaveLength(1);
  expect(leaves()).toBe(false);
  fireEvent.click(screen.getByRole('button', { name: 'Reintentar sincronización' }));
  await settled(3);
  expect(remote.drafts[1].key).toBe(remote.drafts[0].key);
  expect(remote.drafts).toHaveLength(3);
  expect(remote.visual()).toMatchObject({ geometry: { x: 120 }, title: 'Ventas' });
});

test.each([
  [400, { error: 'INVALID_AUTHORING_REQUEST', detail: 'presentation_ops[0]: unknown property' }, /rechazó el cambio por no ser válido/, 'presentation_ops[0]: unknown property', false],
  [413, { error: 'REQUEST_BODY_TOO_LARGE' }, /el límite es 2 MiB/, '', false],
  [429, { error: 'QUOTA_EXCEEDED' }, /demasiadas solicitudes/, '', true],
  [401, { error: 'OIDC_TOKEN_INVALID' }, /Inicia sesión de nuevo/, '', true],
] as const)('a save answered with %s explains the refusal without its code and offers a retry only when it can work', async (status, body, reason, detail, retry) => {
  const remote = await open();
  remote.failures.push(Response.json(body, { status }));
  edit('Título', 'Ventas');
  const banner = await screen.findByTestId('remote-error-banner');
  expect(banner.textContent).toMatch(reason);
  if (detail) {expect(banner.textContent).toContain(detail);}
  expect(banner.textContent).not.toMatch(/HTTP \d+|INVALID_AUTHORING_REQUEST|REQUEST_BODY_TOO_LARGE|QUOTA_EXCEEDED|OIDC_TOKEN_INVALID/);
  expect(banner.textContent).toContain('Sin guardar');
  expect(leaves()).toBe(false);
  expect(screen.queryByRole('button', { name: 'Reintentar sincronización' }) !== null).toBe(retry);
  expect(screen.getByRole('button', { name: 'Recargar desde el servicio' })).toBeTruthy();
});

test('a save that cannot reach the service names the connection instead of the browser error', async () => {
  const remote = await open();
  const config = { ...remote.config, fetchImpl: (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith('/drafts')) {throw new TypeError('Failed to fetch');}
    return remote.fetchImpl(input, init);
  }) as typeof fetch };
  await act(async () => { remote.view.rerender(<VisualAuthoringEditor initialDocument={remote.initial} remote={config} />); });
  await settled(1);
  fireEvent.click(screen.getByRole('button', { name: 'Editar Gráfico 1' }));
  await within(inspector()).findByLabelText('Título');
  edit('Título', 'Ventas');
  const banner = await screen.findByTestId('remote-error-banner');
  expect(banner.textContent).toContain('No se pudo contactar con el servicio. Comprueba tu conexión y reintenta.');
  expect(banner.textContent).not.toContain('Failed to fetch');
  expect(screen.getByRole('button', { name: 'Reintentar sincronización' })).toBeTruthy();
});

test('undo pressed during a save runs after every edit is saved', async () => {
  const remote = await open();
  remote.hold('draft');
  edit('Título', 'Ventas');
  edit('X', '120');
  fireEvent.click(undo());
  expect(undo().disabled).toBe(true);
  edit('Título', 'Tarde');
  remote.hold('rollback');
  await remote.release('draft');
  await remote.waiting('rollback');
  expect(refusal()).toContain('Espera a que el servicio confirme');
  await remote.release('rollback');
  await settled(4);
  expect(remote.drafts).toHaveLength(2);
  expect(remote.visual()).toMatchObject({ geometry: { x: start.pages[0].visuals[0].geometry.x }, title: 'Ventas' });
  expect(refusal()).toContain('Espera a que el servicio confirme');
  fireEvent.click(undo());
  await settled(5);
  expect(remote.visual().title).toBe('Gráfico 1');
});

test('a drag that is still going when the reload lands is kept', async () => {
  const remote = await open();
  remote.hold('reload');
  edit('Título', 'Ventas');
  await remote.waiting('reload');
  const { x } = remote.visual().geometry;
  fireEvent.pointerDown(screen.getByRole('button', { name: 'Editar Ventas' }), { button: 0, clientX: 0, clientY: 0, pointerId: 1 });
  fireEvent.pointerMove(window, { altKey: true, clientX: 40, clientY: 0, pointerId: 1 });
  await remote.release('reload');
  await settled(2);
  fireEvent.pointerUp(window, { altKey: true, clientX: 40, clientY: 0, pointerId: 1 });
  await settled(3);
  expect(remote.visual()).toMatchObject({ geometry: { x: x + 40 }, title: 'Ventas' });
});

test('a session that changes before the save is confirmed tells the author', async () => {
  const remote = await open();
  remote.hold('draft');
  edit('Título', 'Ventas');
  remote.view.rerender(<VisualAuthoringEditor initialDocument={remote.initial} remote={{ ...remote.config, sessionEpoch: 2 }} />);
  await waitFor(() => expect(refusal()).toContain('Revisa si se guardaron'));
  await settled(1);
  expect(refusal()).toContain('Revisa si se guardaron');
});
