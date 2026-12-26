import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';

import App from './app';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

test('sends a filter of a blended source with its own entity', async () => {
  const query = vi.fn().mockResolvedValue({
    json: async () => ({ results: [{ dataset: { rows: [{ Goal: 5, Region: 'North' }] }, status: 200 }] }),
    ok: true,
    status: 200,
  });
  vi.stubGlobal('fetch', query);
  const chart = (name: string, source: string, blended?: string[]) => ({
    ...(blended && { blended_sources: blended }),
    data_roles: { category: 'field:Region', value: 'measure:Goal' },
    kind: 'bar', name, page: 'Overview', query: { from_datasource: source, select: [] }, title: name,
  });
  render(
    <App
      versionId="v-1"
      initialPayload={{
        plan: {
          interactions: [],
          schema_version: RENDER_PLAN_SCHEMA_VERSION,
          visuals: [
            { data_roles: { filter_target: 'field:Type' }, kind: 'slicer', name: 'type', page: 'Overview', query: { from_datasource: 'Targets', select: [] } },
            chart('blended', 'Sales', ['Targets']),
            chart('plain', 'Sales'),
          ],
        },
        results: {
          schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
          visuals: {
            blended: { 'field:Region': ['North'], 'measure:Goal': [9] },
            plain: { 'field:Region': ['North'], 'measure:Goal': [9] },
            type: { 'field:Type': ['Base', 'Stretch'] },
          },
        },
      }}
    />,
  );
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Base' } });
  await waitFor(() => expect(query).toHaveBeenCalledOnce());
  const sent = query.mock.calls.map(([, options]) => String((options as RequestInit | undefined)?.body ?? '')).join('\n');
  expect(sent).toContain('"entity":"Targets"');
  expect(sent).toContain('"Type"');
  expect(sent.match(/"from_datasource":"Sales"/g)).toHaveLength(1);
});
