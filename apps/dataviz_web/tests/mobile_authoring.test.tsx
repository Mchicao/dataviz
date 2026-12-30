import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { createAuthoringDocument } from '../src/authoring/seed';
import { getHeadVersion } from '../src/authoring/versioning';
import { loadDraft } from '../src/authoring/storage';
import { VisualAuthoringEditor } from '../src/authoring/VisualAuthoringEditor';

beforeEach(() => {
  window.localStorage.setItem('dataviz-demo-lang', 'es');
  vi.stubGlobal('innerWidth', 375);
  vi.stubGlobal('matchMedia', () => Object.assign(new EventTarget(), { matches: true }));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  window.localStorage.clear();
});

const button = (name: string | RegExp) => screen.getByRole('button', { name });
const head = () => getHeadVersion(loadDraft(window.localStorage, 'mobile')!);

function open(name: string) {
  fireEvent.click(button(name));
  const sheet = screen.getByRole('dialog', { name });
  expect(within(sheet).getByRole('button', { expanded: true })).toBe(button(name));
  return within(sheet);
}

test('narrow drawers switch exclusively, retain drafts and dismiss by close, backdrop or Escape', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} />);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(screen.queryByRole('complementary')).toBeNull();
  const prompt = await open('Asistente').findByRole('textbox', { name: 'Describe el dashboard' });
  fireEvent.change(prompt, { target: { value: 'Resumen de ventas' } });
  const field = open('Datos').getByRole('searchbox');
  expect(screen.queryByRole('textbox', { name: 'Describe el dashboard' })).toBeNull();
  fireEvent.change(field, { target: { value: 'Region' } });
  fireEvent.keyDown(field, { key: 'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(document.activeElement).toBe(button('Datos'));
  expect(open('Datos').getByRole('searchbox')).toHaveProperty('value', 'Region');
  const filter = await open('Filtros').findByLabelText('Valor del filtro');
  fireEvent.change(filter, { target: { value: 'Norte' } });
  expect(screen.queryByRole('searchbox')).toBeNull();
  fireEvent.click(document.querySelector('.dv-drawer-backdrop')!);
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(open('Filtros').getByLabelText('Valor del filtro')).toHaveProperty('value', 'Norte');
  expect(open('Asistente').getByRole('textbox')).toHaveProperty('value', 'Resumen de ventas');
  fireEvent.click(button('Cerrar panel'));
  expect(screen.queryByRole('dialog')).toBeNull();
});

test('adds and selects a visual, edits it, applies a scoped filter, undoes, redoes and switches pages', async () => {
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} storageKey="mobile" />);
  fireEvent.click(open('Visualizaciones').getByRole('button', { name: 'Barras' }));
  expect(screen.queryByRole('dialog')).toBeNull();
  const chart = button('Editar Ventas por región');
  fireEvent.click(document.querySelector('.dv-authoring-canvas')!);
  expect(chart.getAttribute('aria-pressed')).toBe('false');
  fireEvent.click(chart);
  const inspector = open('Visualizaciones');
  for (const [label, value] of [['Título', 'Ventas por zona'], ['Ancho', '510'], ['Alto', '220'], ['X', '54'], ['Y', '88']]) {
    const input = await inspector.findByLabelText(label);
    fireEvent.change(input, { target: { value } });
    fireEvent.blur(input);
  }
  fireEvent.change(inspector.getByLabelText('Tipo de gráfico'), { target: { value: 'column' } });
  fireEvent.change(inspector.getByLabelText('Color principal'), { target: { value: '#aa3322' } });
  expect(head().presentation.visuals[0]).toMatchObject({
    format_settings: { accent_color: '#aa3322' }, geometry: { width: 510, height: 220, x: 54, y: 88 },
    kind: 'column', title: 'Ventas por zona',
  });
  const filters = open('Filtros');
  fireEvent.change(await filters.findByLabelText('Valor del filtro'), { target: { value: 'Sur' } });
  const scope = filters.getByText('Filtros de este visual').closest('details')!;
  fireEvent.click(within(scope).getByRole('button', { name: 'Agregar campos de datos…' }));
  fireEvent.click(button(/Bloqueo del filtro/));
  expect(head().model.filters[0]).toMatchObject({ applies_to: ['visual:visual-1'], values: ['Sur'], viewer_locked: true });
  fireEvent.click(button('Cerrar panel'));
  fireEvent.click(button(/^Deshacer última/));
  expect(head().model.filters[0].viewer_locked).toBeFalsy();
  fireEvent.click(button(/^Rehacer acción/));
  expect(head().model.filters[0].viewer_locked).toBe(true);
  const first = screen.getByRole('tab', { selected: true });
  fireEvent.click(button('Agregar página'));
  expect(screen.getByRole('tab', { selected: true }).textContent).toBe('Página 2');
  expect(screen.queryByRole('button', { name: 'Editar Ventas por zona' })).toBeNull();
  fireEvent.click(button('Agregar un KPI'));
  expect(button('Editar Ventas totales').getAttribute('aria-pressed')).toBe('true');
  fireEvent.click(first);
  expect(button('Editar Ventas por zona')).toBeTruthy();
});

test('crossing 900px restores independent desktop panes and closes the mobile sheet', () => {
  const media = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal('matchMedia', (query: string) => {
    expect(query).toBe('(max-width: 900px)');
    return media;
  });
  render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} defaultCollapsedPanes={['agent', 'filters']} />);
  fireEvent.click(button('Minimizar datos'));
  expect(screen.getByRole('complementary')).toBeTruthy();
  media.matches = true;
  fireEvent(media, new Event('change'));
  open('Datos');
  media.matches = false;
  fireEvent(media, new Event('change'));
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(button('Expandir datos')).toBeTruthy();
  fireEvent.click(button('Expandir filtros'));
  expect(screen.getByRole('region', { name: 'Filtros' })).toBeTruthy();
  expect(screen.getByRole('complementary')).toBeTruthy();
});
