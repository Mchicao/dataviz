import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { createClinicDemo } from '../src/authoring/clinicDemo';
import { compileLocalRuntimePayload } from '../src/authoring/localRuntime';
import { previewResultsFor } from '../src/authoring/preview';
import { SPECIALISTS } from '../src/demos/catalog';
import { clinicLabels } from '../src/demos/clinicData';
import { DEMO_TEXTS, setDemoLang } from '../src/demos/demoLang';
import Specialists from '../src/demos/Specialists';
import { compactCategoryLabel } from '../src/visuals/base/chartPrimitives';

const scrollToDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollTo');
afterEach(() => {
  cleanup(); localStorage.clear(); document.documentElement.lang = ''; vi.unstubAllGlobals();
  if (scrollToDescriptor) {Object.defineProperty(HTMLElement.prototype, 'scrollTo', scrollToDescriptor);}
  else {Reflect.deleteProperty(HTMLElement.prototype, 'scrollTo');}
});

test('localized clinic demos retain identical source counts and numerical results', () => {
  const en = createClinicDemo('en');
  const es = createClinicDemo('es');
  const english = clinicLabels('en').fields;
  const spanish = clinicLabels('es').fields;
  expect(en.dataset.rows).toHaveLength(1080);
  expect(es.dataset.rows).toHaveLength(1080);
  for (const field of ['capacity', 'scheduled', 'attended', 'cancelled', 'revenue', 'date'] as const) {
    expect(en.dataset.rows.map((row) => row[english[field]]))
      .toEqual(es.dataset.rows.map((row) => row[spanish[field]]));
  }
  expect(en.document.versions[0].presentation_ir.title).toBe('Demo Clinic');
  expect(es.document.versions[0].presentation_ir.title).toBe('Clínica Demo');
  const enRuntime = compileLocalRuntimePayload(en.document, undefined, { dataset: en.dataset, resultsFor: previewResultsFor });
  const esRuntime = compileLocalRuntimePayload(es.document, undefined, { dataset: es.dataset, resultsFor: previewResultsFor });
  expect(enRuntime.results.visuals.Visits['measure:Sum_Attended'])
    .toBe(esRuntime.results.visuals.Atenciones['measure:Sum_Atendidas']);
  expect(enRuntime.results.visuals.Revenue['measure:Sum_Revenue'])
    .toBe(esRuntime.results.visuals.Ingresos['measure:Sum_Ingresos']);
});

test('specialist welcome retains localized source names, metrics, and prompts', () => {
  setDemoLang('en');
  const fetch = vi.fn();
  vi.stubGlobal('fetch', fetch);
  Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: vi.fn() });
  render(<Specialists />);
  const finance = SPECIALISTS.find((agent) => agent.id === 'finance')!;
  expect(screen.getByRole('heading', { name: DEMO_TEXTS.en.knowledge_heading })).toBeTruthy();
  for (const source of finance.sources_summary) {
    expect(screen.getByText(source.names.en)).toBeTruthy();
    expect(screen.getByText(source.metric_labels.en.join(' · '))).toBeTruthy();
  }
  fireEvent.click(screen.getByRole('button', { name: 'ES' }));
  expect(document.documentElement.lang).toBe('es');
  for (const source of finance.sources_summary) {
    expect(screen.getByText(source.names.es)).toBeTruthy();
    expect(screen.getByText(source.metric_labels.es.join(' · '))).toBeTruthy();
  }
  expect(screen.getByRole('button', { name: finance.localized_prompts!.es[0] })).toBeTruthy();
  expect(fetch).not.toHaveBeenCalled();
});

test('specialist filters, conversation, navigation and errors follow the English demo', async () => {
  setDemoLang('en');
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({}, { status: 500 })));
  Object.defineProperty(HTMLElement.prototype, 'scrollTo', { configurable: true, value: vi.fn() });
  const { container } = render(<Specialists />);
  expect(screen.getByRole('navigation', { name: 'DataVIZ demos' })).toBeTruthy();
  expect(screen.getByRole('log', { name: /^Conversation with / })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: DEMO_TEXTS.en.filters_btn }));
  fireEvent.change(screen.getByLabelText(DEMO_TEXTS.en.branch_label), { target: { value: 'Norte' } });
  expect(container.querySelector('.specialist-active-filters')?.textContent).toBe('North');
  fireEvent.click(screen.getByRole('button', { name: SPECIALISTS.find((agent) => agent.id === 'finance')!.localized_prompts!.en[0] }));
  await expect(screen.findByText(/^The request could not be completed\./)).resolves.toBeTruthy();
});

test('chart month labels follow the selected demo language', () => {
  setDemoLang('en');
  expect(compactCategoryLabel('2026-01-15')).toBe('15 Jan');
  setDemoLang('es');
  expect(compactCategoryLabel('2026-01-15')).toBe('15 Ene');
});
