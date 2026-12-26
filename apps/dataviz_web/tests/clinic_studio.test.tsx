import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import ClinicStudio from '../src/demos/ClinicStudio';
import { CLINIC_STORAGE_KEY, clinicStorageKey, createClinicDemo } from '../src/authoring/clinicDemo';
import { setDemoLang } from '../src/demos/demoLang';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';
import { updateVisual } from '../src/authoring/visualOperations';
import { materializeVisuals } from '../src/authoring/visualOperations';
import { saveDraft } from '../src/authoring/storage';
import { saveLocalDataset } from '../src/authoring/datasetStorage';
import LocalViewerEntry from '../src/authoring/LocalViewerEntry';

afterEach(() => {cleanup(); localStorage.clear(); vi.unstubAllGlobals(); vi.restoreAllMocks();});

test('reopens the existing public demo draft with its edits and matching dataset', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ configured: true, models: ['glm-5.3-flash'],
    thinking_levels: ['high'], default_model: 'glm-5.3-flash', default_thinking: 'high' })));
  setDemoLang('es');
  const { document, dataset } = createClinicDemo('es');
  const head = getHeadVersion(document);
  const visual = { ...head.presentation.visuals[0], title: 'My saved dashboard' };
  const draft = applyOps(document, [], { message: 'Rename card',
    presentation: materializeVisuals(head.presentation, [updateVisual(visual)]) });
  saveDraft(localStorage, CLINIC_STORAGE_KEY, draft);
  saveLocalDataset(localStorage, `${CLINIC_STORAGE_KEY}.dataset`, dataset);
  const studio = render(<ClinicStudio />);
  expect((await screen.findByRole('button', { name: 'Editar My saved dashboard' })).textContent).toContain('My saved dashboard');
  expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  expect(screen.getByRole('button', { name: /^Cambios / })).toBeTruthy();
  expect(screen.getByRole('button', { name: 'ES' }).className).toBe('is-active');
  fireEvent.click(screen.getByRole('button', { name: 'EN' }));
  expect(screen.getByRole('button', { name: /^Changes / })).toBeTruthy();
  expect(screen.queryByRole('button', { name: /My saved dashboard/ })).toBeNull();
  expect(screen.getByText(/Working version v1/)).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Edit Attended' })).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'ES' }));
  expect(screen.getByRole('button', { name: /^Cambios / })).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Editar My saved dashboard' })).toBeTruthy();
  expect(screen.getByText(/Versión de trabajo v2/)).toBeTruthy();
  expect(screen.queryByText(/dataset local no está disponible/)).toBeNull();
  expect(screen.getByRole('link', { name: 'Vista' }).getAttribute('href')).toContain(`localDraft=${CLINIC_STORAGE_KEY}`);
  studio.unmount();
  render(<LocalViewerEntry localVersion="2" storageKey={CLINIC_STORAGE_KEY} />);
  await expect(screen.findByText('My saved dashboard')).resolves.toBeTruthy();
});

test('undo and redo create new immutable versions', async () => {
  setDemoLang('en');
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ configured: false, models: [],
    thinking_levels: ['high'], default_model: 'glm-5.3-flash', default_thinking: 'high' })));
  const { document } = createClinicDemo('en');
  const studio = render(<ClinicStudio />);
  fireEvent.click(await screen.findByRole('button', { name: 'Expand visualizations' }));
  fireEvent.click(screen.getByRole('button', { name: 'KPI' }));
  expect(screen.getByText(/Working version v2/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Undo last action (Ctrl + Z)' }));
  expect(screen.getByText(/Working version v3/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button', { name: 'Redo action (Ctrl + Y)' }));
  expect(screen.getByText(/Working version v4/)).toBeTruthy();
  const saved = JSON.parse(localStorage.getItem(clinicStorageKey('en'))!);
  expect(saved.versions.map((version: { number: number }) => version.number)).toEqual([1, 2, 3, 4]);
  expect(saved.versions[2].presentation.visuals).toHaveLength(document.versions[0].presentation.visuals.length);
  expect(saved.versions[3].presentation.visuals).toHaveLength(document.versions[0].presentation.visuals.length + 1);
  studio.unmount();
});

test('refits on resize until manual zoom and resumes fitting on request', async () => {
  setDemoLang('en');
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ configured: false, models: [],
    thinking_levels: ['high'], default_model: 'glm-5.3-flash', default_thinking: 'high' })));
  let width = 1000;
  let resize = () => {};
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockImplementation(() => width);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(700);
  vi.stubGlobal('ResizeObserver', class implements ResizeObserver {
    active = true;
    callback: ResizeObserverCallback;
    constructor(callback: ResizeObserverCallback) { this.callback = callback; }
    observe(target: Element) {
      if (target.classList.contains('dv-authoring-canvas-viewport')) {
        resize = () => { if (this.active) {this.callback([], this);} };
      }
    }
    unobserve() { this.active = false; }
    disconnect() { this.active = false; }
  });
  render(<ClinicStudio />);
  const zoom = await screen.findByRole('slider', { name: 'Canvas zoom' }) as HTMLInputElement;
  expect(zoom.value).toBe('81');
  width = 700;
  act(() => resize());
  expect(zoom.value).toBe('56');
  fireEvent.click(screen.getByRole('button', { name: 'Zoom in' }));
  expect(zoom.value).toBe('66');
  width = 1000;
  act(() => resize());
  expect(zoom.value).toBe('66');
  fireEvent.click(screen.getByRole('button', { name: 'Fit to available space' }));
  expect(zoom.value).toBe('81');
});
