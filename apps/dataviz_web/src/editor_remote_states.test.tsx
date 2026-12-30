import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { createAuthoringDocument } from './authoring/seed';
import { getHeadVersion } from './authoring/versioning';
import { VisualAuthoringEditor } from './authoring/VisualAuthoringEditor';

beforeEach(() => { localStorage.setItem('dataviz-demo-lang', 'es'); document.title = 'DataVIZ Studio'; });
afterEach(() => { cleanup(); localStorage.clear(); });

const seed = getHeadVersion(createAuthoringDocument());
const metadata = { checksum: 'a'.repeat(64), created_at: '2026-11-01T00:00:00Z', created_by: 'synthetic', id: 'v1', message: 'First', parent_version_id: null, version_number: 1 };

function mount(runtime: () => Response, extra: { onImportDashboard?: () => void } = {}) {
  const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
    const { pathname } = new URL(String(input));
    if (pathname.endsWith('/runtime')) { return runtime(); }
    if (pathname.endsWith('/v1')) { return Response.json({ project_id: 'project', schema_version: '1.0', version: { ...metadata, interaction: seed.interaction_ir, presentation: seed.presentation_ir, semantic: seed.model } }); }
    return Response.json({ anchor: { id: 'v1', version_number: 1 }, has_more: false, next_cursor: null, project_id: 'project', published_version: null, published_version_id: null, schema_version: '1.0', versions: [metadata] });
  }) as unknown as typeof fetch;
  return render(<VisualAuthoringEditor initialDocument={createAuthoringDocument()} projectName="Ventas 2026" remote={{ authToken: 'synthetic', endpoint: 'https://synthetic.test', fetchImpl, projectId: 'project', viewerHref: (id: string) => `/app/view?version=${id}&project=project` }} {...extra} />);
}
const notMaterialized = () => Response.json({ error: 'RUNTIME_NOT_MATERIALIZED' }, { status: 409 });
const unavailable = () => Response.json({ error: 'UNAVAILABLE' }, { status: 503 });

test('a new project offers importing a dashboard instead of an error', async () => {
  const onImportDashboard = vi.fn();
  mount(notMaterialized, { onImportDashboard });
  await screen.findByRole('heading', { name: 'Empieza por importar un dashboard' });
  await screen.findByText('Guardado en el servicio');
  expect(screen.queryByTestId('remote-runtime-error')).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'Importar dashboard' }));
  expect(onImportDashboard).toHaveBeenCalledOnce();
});

test('the data notice can be dismissed and comes back after a new failed attempt', async () => {
  mount(unavailable);
  const banner = await screen.findByTestId('remote-runtime-error');
  fireEvent.click(banner.querySelector('.dv-dismiss')!);
  expect(screen.queryByTestId('remote-runtime-error')).toBeNull();
  cleanup();
  mount(unavailable);
  await screen.findByTestId('remote-runtime-error');
  fireEvent.click(screen.getByRole('button', { name: 'Reintentar datos' }));
  await expect(screen.findByTestId('remote-runtime-error')).resolves.toBeTruthy();
});

test('the preview link opens the viewer and the title follows the project only while it is open', async () => {
  const view = mount(notMaterialized);
  await waitFor(() => expect(screen.getByRole('link', { name: 'Vista' }).getAttribute('href')).toBe('/app/view?version=v1&project=project'));
  expect(document.title).toBe('Ventas 2026 · DataVIZ Studio');
  view.unmount();
  expect(document.title).toBe('DataVIZ Studio');
});
