import { readFileSync } from 'node:fs';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { App } from '../src/app';
import { createAuthoringDocument } from '../src/authoring/seed';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../src/runtime/types';
import { BookmarkManager, BookmarkStore } from '../src/visuals/advanced/BookmarkManager';
import { WorkspaceApi } from '../src/workspaces/api';
import { AccessPanel } from '../src/workspaces/AccessPanel';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.localStorage.clear();
});

function studio() {
  window.localStorage.setItem('dataviz-demo-lang', 'es');
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} defaultCollapsedPanes={['agent', 'filters']} />);
}

const button = (name: string | RegExp) => screen.getByRole('button', { name });

test('viewer skips controls, announces page and filter changes once, and restores focus from bookmarks', async () => {
  const query = { from_datasource: 'orders', select: [] };
  render(<App persistBookmarks={false} initialPayload={{
    plan: { schema_version: RENDER_PLAN_SCHEMA_VERSION, visuals: [
      { name: 'Intro', kind: 'text_box', page: 'Inicio' },
      { name: 'Zone', kind: 'slicer', page: 'Ventas', data_roles: { filter_target: 'field:Zone' }, query },
      { name: 'Total', kind: 'card', page: 'Ventas', data_roles: { value: 'measure:Sales' }, query },
    ] },
    results: { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: { Zone: { 'field:Zone': ['Sur', 'Norte'] }, Total: { 'measure:Sales': 42 } } },
  }} />);
  fireEvent.click(button('Saltar al informe'));
  expect(document.activeElement).toBe(screen.getByRole('region', { name: 'Inicio' }));
  const status = screen.getByRole('status');
  fireEvent.click(button('Ventas'));
  expect(status.textContent).toContain('Ventas');
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Sur' } });
  expect(status.textContent).toContain('Filtros 1');
  expect(status.textContent).toContain('Sur');
  expect(status.getAttribute('aria-busy')).toBe('false');
  const opener = button('Marcadores personales');
  fireEvent.click(opener);
  const dialog = screen.getByRole('dialog', { name: 'Marcadores personales' });
  expect(document.activeElement).toBe(dialog);
  expect(opener.getAttribute('aria-expanded')).toBe('true');
  const field = await within(dialog).findByRole('textbox');
  field.focus();
  fireEvent.keyDown(field, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(opener);
  expect(opener.getAttribute('aria-expanded')).toBe('false');
});

test('sharing fields accept Space and Enter without applying a bookmark and Escape closes only sharing', () => {
  const store = new BookmarkStore([]);
  const bookmark = store.capture('Ventas', 'Inicio', {}, {}, {});
  const apply = vi.fn();
  const outerKey = vi.fn();
  render(<div onKeyDown={outerKey}><BookmarkManager initialBookmarks={[bookmark]} remoteMode
    currentAppState={{ currentPageId: 'Inicio', activeFilters: {}, activeSelections: {}, parameterStates: {} }}
    onApplyBookmark={apply} onShareBookmark={async () => bookmark} /></div>);
  const opener = button('Compartir marcador Ventas');
  fireEvent.click(opener);
  const share = screen.getByRole('dialog', { name: 'Compartir Ventas' });
  const select = within(share).getByRole('combobox');
  expect(document.activeElement).toBe(select);
  fireEvent.change(select, { target: { value: 'shared' } });
  const input = within(share).getByRole('textbox');
  input.focus();
  for (const key of [' ', 'Enter']) {expect(fireEvent.keyDown(input, { key })).toBe(true);}
  expect(apply).not.toHaveBeenCalled();
  outerKey.mockClear();
  fireEvent.keyDown(input, { key: 'Escape' });
  expect(outerKey).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(opener);
});

test('Studio keyboard navigation preserves focus across pane, tab and menu changes', () => {
  studio();
  fireEvent.click(button('Saltar al área de trabajo'));
  expect(document.activeElement).toBe(screen.getByRole('region', { name: 'Área de trabajo' }));
  fireEvent.click(button('Minimizar datos'));
  const strip = button('Expandir datos');
  expect(document.activeElement).toBe(strip);
  expect(strip.getAttribute('aria-expanded')).toBe('false');
  fireEvent.click(strip);
  expect(document.activeElement).toBe(button('Minimizar datos'));
  fireEvent.click(button('Barras'));
  const frame = button(/Editar Ventas por región/);
  frame.focus();
  fireEvent.keyDown(frame, { key: 'F10', shiftKey: true });
  const menu = screen.getByRole('menu', { name: 'Acciones del visual' });
  const items = within(menu).getAllByRole('menuitem');
  expect(document.activeElement).toBe(items[0]);
  fireEvent.keyDown(items[0], { key: 'ArrowUp' });
  expect(document.activeElement).toBe(items.at(-1));
  fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
  expect(document.activeElement).toBe(frame);
  const page = screen.getByRole('tab', { name: 'Canvas' });
  fireEvent.keyDown(page, { key: 'F2' });
  const rename = screen.getByRole('textbox', { name: 'Nombre de la página' });
  fireEvent.keyDown(rename, { key: 'Escape' });
  const restored = screen.getByRole('tab', { name: 'Canvas' });
  expect(document.activeElement).toBe(restored);
  fireEvent.keyDown(restored, { key: 'ContextMenu' });
  fireEvent.keyDown(screen.getByRole('menuitem', { name: 'Duplicar página' }), { key: 'Escape' });
  expect(document.activeElement).toBe(restored);
  fireEvent.keyDown(restored, { key: 'z', ctrlKey: true });
  expect(screen.getByText(/Deshacer · v/).getAttribute('role')).toBe('status');
  fireEvent.keyDown(restored, { key: 'y', ctrlKey: true });
  expect(screen.getByText(/Rehacer · v/).getAttribute('role')).toBe('status');
});

test('access errors are announced and Escape restores the opener', async () => {
  const api = new WorkspaceApi({ apiBaseUrl: 'https://api.test', getAccessToken: () => '' });
  render(<button type="button">Share</button>);
  const opener = button('Share');
  opener.focus();
  const view = render(<AccessPanel api={api} locale="en" target={{ workspaceId: 'demo' }} title="Access" onClose={() => view.unmount()} />);
  const panel = screen.getByRole('dialog', { name: 'Access' });
  expect(document.activeElement).toBe(within(panel).getByRole('heading', { name: 'Access' }));
  const errors = await within(panel).findAllByRole('alert');
  expect(errors).toHaveLength(2);
  const retry = within(errors[0]).getByRole('button');
  retry.focus();
  fireEvent.keyDown(retry, { key: 'Escape' });
  expect(document.activeElement).toBe(opener);
});

test('mobile drawer contains keyboard focus and returns it on Escape', () => {
  vi.stubGlobal('innerWidth', 375);
  vi.stubGlobal('matchMedia', () => Object.assign(new EventTarget(), { matches: true }));
  studio();
  const trigger = button('Datos');
  fireEvent.click(trigger);
  const drawer = screen.getByRole('dialog', { name: 'Datos' });
  expect(drawer.getAttribute('aria-modal')).toBe('true');
  expect(document.activeElement).toBe(trigger);
  const first = within(drawer).getByRole('button', { name: 'Visualizaciones' });
  first.focus();
  expect(fireEvent.keyDown(first, { key: 'Tab', shiftKey: true })).toBe(false);
  expect(drawer.contains(document.activeElement)).toBe(true);
  expect(document.activeElement).not.toBe(first);
  fireEvent.keyDown(document.activeElement!, { key: 'Tab' });
  expect(document.activeElement).toBe(first);
  const field = within(drawer).getByRole('searchbox');
  field.focus();
  fireEvent.keyDown(field, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(trigger);
});

function luminance(hex: string) {
  const channels = hex.match(/[\da-f]{2}/gi)!.map((pair) => Number.parseInt(pair, 16) / 255)
    .map((v) => v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

test.each([
  ['Viewer', 'report/report.css', '.dv-runtime :focus-visible'],
  ['Studio', 'authoring/authoring.css', '.dv-authoring-shell :focus-visible'],
  ['Zoom', 'runtime/zoom.css', '.dv-viewer-zoom-controls :focus-visible'],
])('%s keyboard focus ring contrasts with white and pale blue surfaces', (_, file, selector) => {
  const css = readFileSync(`src/${file}`, 'utf8');
  const rule = css.split(selector)[1]?.split('}')[0];
  expect(rule).toMatch(/outline:\s*[2-9]px solid/);
  const resolved = rule.replace('var(--studio-focus)', css.match(/--studio-focus:\s*(#[\da-f]+)/i)?.[1] ?? '');
  const color = resolved.match(/solid\s+(#[\da-f]{6})/i)![1];
  for (const surface of ['#ffffff', '#e8f4fb']) {
    expect((luminance(surface) + 0.05) / (luminance(color) + 0.05)).toBeGreaterThanOrEqual(3);
  }
});
