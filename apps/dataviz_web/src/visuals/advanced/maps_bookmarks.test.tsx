import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../../app';
import {
  AUTHORED_BOOKMARK_ID_PREFIX,
  authoredBookmarksFromPlan,
  sanitizeAnalysisMap,
} from '../../report/bookmarks';
import type { RemoteBookmark, RuntimeFetch, RuntimePayload } from '../../runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION } from '../../runtime/types';
import type { InterpretedVisual } from '../../runtime/types';
import { inferGeographicScope, resolveGeographicLocation } from './geography';
import type { GeographicPolygonAtlas } from './geography';
import {
  MapVisualAdvanced,
  clusterMapPoints,
  detectMapCapability,
} from './MapVisualAdvanced';

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

const response = (body: unknown, status = 200): Response => Response.json(body, { status });

const SAMPLE_ATLAS: GeographicPolygonAtlas = {
  regions: {
    BRA: { b: [-73.99, -33.75, -34.73, 5.27], d: 'M-50,12 L-45,12 L-45,18 Z', l: 'country' },
    FRA: { b: [-5.14, 41.33, 9.56, 51.09], d: 'M0,-48 L5,-48 L5,-44 Z', l: 'country' },
    USA: { b: [-125, 24, -66, 49], d: 'M-120,-45 L-80,-45 L-80,-30 Z', l: 'country' },
    'US-CA': { b: [-124.4, 32.5, -114.1, 42], d: 'M-123,-41 L-115,-41 L-115,-33 Z', l: 'us_state' },
    'US-GA': { b: [-85.6, 30.3, -80.8, 35], d: 'M-85,-34 L-81,-34 L-81,-31 Z', l: 'us_state' },
    'US-TX': { b: [-106.6, 25.8, -93.5, 36.5], d: 'M-104,-35 L-94,-35 L-94,-27 Z', l: 'us_state' },
  },
};

describe('offline geographic resolution', () => {
  it('resolves countries, ISO codes, Spanish names, US states, and composite strings', () => {
    expect(resolveGeographicLocation('United States')).toMatchObject({ regionId: 'USA', regionLevel: 'country', resolved: true });
    expect(resolveGeographicLocation('España')).toMatchObject({ regionId: 'ESP', regionLevel: 'country', resolved: true });
    expect(resolveGeographicLocation('FRA')).toMatchObject({ regionId: 'FRA', regionLevel: 'country', resolved: true });
    expect(resolveGeographicLocation('NOR')).toMatchObject({ regionId: 'NOR', regionLevel: 'country', resolved: true });
    expect(resolveGeographicLocation('California')).toMatchObject({ regionId: 'US-CA', regionLevel: 'us_state', resolved: true });
    expect(resolveGeographicLocation('Georgia, USA')).toMatchObject({ regionId: 'US-GA', regionLevel: 'us_state', resolved: true });
  });

  it('disambiguates Georgia with sibling context and flags ambiguous or unsupported regions explicitly', () => {
    const usScope = inferGeographicScope(['California', 'Texas', 'Georgia']);
    expect(usScope).toBe('us_state');
    expect(resolveGeographicLocation('Georgia', { inferredScope: usScope })).toMatchObject({
      regionId: 'US-GA',
      regionLevel: 'us_state',
      resolved: true,
    });

    const countryScope = inferGeographicScope(['France', 'Spain', 'Georgia']);
    expect(countryScope).toBe('country');
    expect(resolveGeographicLocation('Georgia', { inferredScope: countryScope })).toMatchObject({
      regionId: 'GEO',
      regionLevel: 'country',
      resolved: true,
    });

    expect(resolveGeographicLocation('Georgia')).toMatchObject({
      reason: 'ambiguous',
      resolved: false,
    });
    expect(resolveGeographicLocation('Springfield', { field: 'field:City' })).toMatchObject({
      reason: 'unsupported_granularity',
      resolved: false,
    });
    expect(resolveGeographicLocation('Atlantis')).toMatchObject({
      reason: 'unknown_region',
      resolved: false,
    });
  });
});

describe('MapVisualAdvanced polygons, heatmap, clustering, zoom, and unresolved regions', () => {
  it('opens a density map as heat and follows a style change', () => {
    const select = vi.fn();
    const visual: InterpretedVisual = {
      geometry: {}, kind: 'map', name: 'orders', supported: true, title: 'Orders',
      roles: { location: { data: ['California', 'Texas'], ref: 'field:State' }, value: { data: [5, 3], ref: 'measure:Orders' } },
    };
    const { container, rerender } = render(<MapVisualAdvanced initialAtlas={SAMPLE_ATLAS} visual={visual} onDataSelect={select} />);
    expect(container.querySelector('[data-map-layer="heatmap"]')).toBeNull();
    rerender(<MapVisualAdvanced initialAtlas={SAMPLE_ATLAS} visual={{ ...visual, map_style: 'density' }} onDataSelect={select} />);
    const heat = container.querySelector('[data-map-layer="heatmap"]');
    expect(heat).not.toBeNull();
    fireEvent.click(heat!.querySelector('[role="button"]')!);
    expect(select.mock.calls[0].slice(1, 3)).toEqual(['field:State', 'California']);
  });

  it('renders choropleth polygons, cross-filters on click, switches to heatmap, zooms, and exposes unresolved regions', () => {
    const onDataSelect = vi.fn();
    const visual: InterpretedVisual = {
      geometry: {},
      kind: 'map',
      name: 'sales_map',
      roles: {
        location: { data: ['California', 'Texas', 'Georgia', 'Atlantis'], ref: 'field:State' },
        value: { data: [500, 350, 220, 99], ref: 'measure:Sales' },
      },
      supported: true,
      title: 'Sales by State',
    };

    const { container, rerender } = render(
      <MapVisualAdvanced visual={visual} initialAtlas={SAMPLE_ATLAS} onDataSelect={onDataSelect} />,
    );

    const polygonLayer = container.querySelector('[data-map-layer="polygons"]');
    expect(polygonLayer).not.toBeNull();
    const caPath = screen.getByRole('button', { name: /^California:/ });
    expect(caPath.tabIndex).toBe(0);
    expect(caPath.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(caPath);
    expect(onDataSelect).toHaveBeenCalledWith(visual, 'field:State', 'California');
    fireEvent.keyDown(caPath, { key: 'Enter' });
    expect(onDataSelect).toHaveBeenCalledTimes(2);
    rerender(<MapVisualAdvanced visual={visual} initialAtlas={SAMPLE_ATLAS} onDataSelect={onDataSelect}
      selectedFieldRef="field:State" selectedValue="California" />);
    expect(caPath.getAttribute('aria-pressed')).toBe('true');

    const notes = container.querySelector('.dataviz-map-notes')!;
    expect(notes.nextElementSibling?.className).toBe('dataviz-map-view');
    expect(notes.querySelector('[aria-label="Escala de regiones"]')).not.toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Ver sin ubicar (1)' }));
    expect(screen.getByRole('list', { name: 'Regiones sin ubicar' }).textContent).toContain('Atlantis');

    fireEvent.click(screen.getByRole('button', { name: 'Calor' }));
    expect(container.querySelector('[data-map-layer="heatmap"]')).not.toBeNull();

    const svg = container.querySelector('svg');
    const beforeViewBox = svg?.getAttribute('viewBox');
    fireEvent.click(screen.getByRole('button', { name: 'Acercar mapa' }));
    expect(screen.getByText('1.5×')).toBeTruthy();
    expect(svg?.getAttribute('viewBox')).not.toBe(beforeViewBox);

    fireEvent.click(screen.getByRole('button', { name: 'Restablecer vista del mapa' }));
    expect(screen.getByText('1.0×')).toBeTruthy();
  });

  it('clusters dense coordinates and zooms into clicked clusters', () => {
    const latitudes: number[] = [];
    const longitudes: number[] = [];
    const locations: string[] = [];
    const values: number[] = [];
    for (let i = 0; i < 14; i += 1) {
      latitudes.push(37.5 + (i % 2) * 0.1 + (i >= 7 ? 10 : 0));
      longitudes.push(-122 + (i % 2) * 0.1 + (i >= 7 ? 30 : 0));
      locations.push(`Store ${i + 1}`);
      values.push((i + 1) * 10);
    }
    const visual: InterpretedVisual = {
      geometry: {},
      kind: 'map',
      name: 'store_map',
      roles: {
        latitude: { data: latitudes, ref: 'field:Latitude' },
        location: { data: locations, ref: 'field:Store' },
        longitude: { data: longitudes, ref: 'field:Longitude' },
        value: { data: values, ref: 'measure:Sales' },
      },
      supported: true,
      title: 'Store Locations',
    };

    const report = detectMapCapability(visual);
    expect(report.validPointCount).toBe(14);
    expect(clusterMapPoints(report.points, 5).length).toBeLessThan(14);

    const { container } = render(<MapVisualAdvanced visual={visual} initialAtlas={SAMPLE_ATLAS} />);
    const clusterNode = container.querySelector('[data-map-cluster]');
    expect(clusterNode).not.toBeNull();
    fireEvent.click(clusterNode as Element);
    expect(screen.queryByText('1.0×')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Agrupar' }));
    expect(container.querySelector('[data-map-layer="points"]')).not.toBeNull();
  });
});

describe('bookmark tree sanitization and authored read-only plan bookmarks', () => {
  it('validates acyclic analysis trees and rejects cycles, unknown parents, and oversized trees', () => {
    const valid = sanitizeAnalysisMap({
      tree_1: {
        context: {
          filters: [{ entity: 'Orders', name: 'Region', values: ['West'] }],
          group_by: [{ entity: 'Orders', grain: null, name: 'State' }],
          measure: { entity: 'Orders', name: 'Sales' },
          top: { count: 10, direction: 'desc' },
        },
        mode: 'high',
        tree: [
          { alias: 'Region', key: 'r1', value: 'West' },
          { alias: 'State', key: 'r2', parent: 'r1', value: 'California' },
        ],
      },
    });
    expect(valid.tree_1?.tree).toHaveLength(2);
    expect(valid.tree_1?.mode).toBe('high');
    expect(valid.tree_1?.context?.measure.name).toBe('Sales');
    expect(sanitizeAnalysisMap({
      tree_1: {
        tree: [
          { alias: 'Region', key: 'a', parent: 'b' },
          { alias: 'State', key: 'b', parent: 'a' },
        ],
      },
    })).toEqual({});
    expect(sanitizeAnalysisMap({
      tree_1: { tree: [{ alias: 'Region', key: 'a', parent: 'missing' }] },
    })).toEqual({});
    const tooLarge = Array.from({ length: 129 }, (_, idx) => ({ alias: 'Field', key: `k${idx}` }));
    expect(sanitizeAnalysisMap({ tree_1: { tree: tooLarge } })).toEqual({});
  });

  it('namespaces authored plan.bookmarks distinctly and marks them read-only', () => {
    const plan = {
      bookmarks: [
        { id: 'exec-summary', name: 'Executive Summary', target_page_id: 'Overview' },
      ],
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [{ kind: 'card', name: 'kpi', page: 'Overview' }],
    };
    const authored = authoredBookmarksFromPlan(plan);
    expect(authored).toHaveLength(1);
    expect(authored[0].id).toBe(`${AUTHORED_BOOKMARK_ID_PREFIX}exec-summary`);
    expect(authored[0].authored).toBe(true);
    expect(authored[0].isOwner).toBe(false);
  });
});

describe('SaaS remoteBookmarks wiring without localStorage fallback', () => {
  function samplePayload(): RuntimePayload {
    return {
      plan: {
        bookmarks: [{ id: 'authored-1', name: 'Authored Baseline', target_page_id: 'Overview' }],
        interactions: [],
        metadata: { page_titles: { Overview: 'Sales overview' } },
        schema_version: RENDER_PLAN_SCHEMA_VERSION,
        visuals: [
          {
            data_roles: { filter_target: 'field:Region' },
            role_labels: { 'field:Region': 'Zona comercial' },
            kind: 'slicer',
            name: 'region',
            page: 'Overview',
            query: { from_datasource: 'orders', select: [{ alias: 'region' }] },
          },
          {
            data_roles: { value: 'measure:Total' },
            kind: 'card',
            name: 'total',
            page: 'Overview',
            query: { from_datasource: 'orders', select: [{ alias: 'total' }] },
          },
        ],
      },
      results: {
        schema_version: '2.0.0',
        visuals: {
          region: { 'field:Region': ['North', 'South'] },
          total: { 'measure:Total': 42 },
        },
      },
    };
  }

  it('loads, creates, shares, and deletes remote bookmarks via runtime endpoint with zero localStorage writes', async () => {
    const sharedFromColleague: RemoteBookmark = {
      created_at: '2026-12-12T10:00:00Z',
      description: null,
      id: 'bm_11111111111111111111111111111111',
      is_owner: false,
      name: 'Colleague View',
      owner_principal_id: 'alice',
      project_id: 'proj-1',
      shared_with: [],
      state: { target_page_id: 'Overview' },
      updated_at: '2026-12-12T10:00:00Z',
      values_withheld: false,
      version_id: 'ver_1',
      visibility: 'shared',
    };
    const createdRemote: RemoteBookmark = {
      created_at: '2026-12-12T11:00:00Z',
      description: null,
      id: 'bm_22222222222222222222222222222222',
      is_owner: true,
      name: 'My Cloud View',
      owner_principal_id: 'bob',
      project_id: 'proj-1',
      shared_with: [],
      state: { target_page_id: 'Overview' },
      updated_at: '2026-12-12T11:00:00Z',
      values_withheld: false,
      version_id: 'ver_1',
      visibility: 'private',
    };

    const calls: { url: string; method: string }[] = [];
    const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
      const method = init.method ?? 'GET';
      calls.push({ method, url });
      if (url === 'https://api.example.test/api/versions/ver_1/bookmarks' && method === 'GET') {
        return response({ items: [sharedFromColleague] });
      }
      if (url === 'https://api.example.test/api/versions/ver_1/bookmarks' && method === 'POST') {
        return response(createdRemote, 201);
      }
      if (url === `https://api.example.test/api/versions/ver_1/bookmarks/${createdRemote.id}/share` && method === 'POST') {
        return response({ ...createdRemote, shared_with: ['carol'], visibility: 'shared' });
      }
      if (url === `https://api.example.test/api/versions/ver_1/bookmarks/${createdRemote.id}` && method === 'DELETE') {
        return response({ deleted: true, id: createdRemote.id });
      }
      return response({ error: 'UNEXPECTED' }, 404);
    });

    render(
      <App
        initialPayload={samplePayload()}
        endpoint="https://api.example.test/api/versions/ver_1/runtime"
        fetchImpl={fetchImpl}
        persistBookmarks={false}
        remoteBookmarks
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('(2)');
    });
    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    await expect(screen.findByText('Authored Baseline')).resolves.toBeTruthy();
    expect(screen.getByText('Colleague View')).toBeTruthy();
    expect(screen.getAllByText(/Página: Sales overview \| Filtros: 0/)).toHaveLength(2);
    expect(screen.queryByRole('button', { name: 'Eliminar marcador Authored Baseline' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Eliminar marcador Colleague View' })).toBeNull();

    fireEvent.change(screen.getByLabelText('Nombre del marcador nuevo'), { target: { value: 'My Cloud View' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
    await screen.findByText('My Cloud View');

    fireEvent.click(screen.getByRole('button', { name: 'Compartir marcador My Cloud View' }));
    fireEvent.change(screen.getByLabelText('Visibilidad del marcador'), { target: { value: 'shared' } });
    fireEvent.change(screen.getByLabelText('Usuarios autorizados'), { target: { value: 'carol' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar uso compartido' }));
    await waitFor(() => expect(calls.some((call) => call.url.endsWith('/share'))).toBe(true));
    const share = fetchImpl.mock.calls.find(([url]) => url.endsWith('/share'));
    expect(JSON.parse(String(share?.[1].body))).toMatchObject({ expected_updated_at: createdRemote.updated_at });

    fireEvent.click(screen.getByRole('button', { name: 'Eliminar marcador My Cloud View' }));
    await waitFor(() => expect(screen.queryByText('My Cloud View')).toBeNull());

    expect(window.localStorage).toHaveLength(0);
    expect(calls.every((call) => !call.url.endsWith('/queries'))).toBe(true);
  });

  it('surfaces remote bookmark errors and never falls back to localStorage', async () => {
    const fetchImpl = vi.fn<RuntimeFetch>(async () => response({ error: 'SERVICE_UNAVAILABLE' }, 503));

    render(
      <App
        initialPayload={samplePayload()}
        endpoint="https://api.example.test/api/versions/ver_1/runtime"
        fetchImpl={fetchImpl}
        persistBookmarks={false}
        remoteBookmarks
      />,
    );

    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    await expect(screen.findByRole('alert')).resolves.toBeTruthy();
    expect(window.localStorage).toHaveLength(0);
  });

  it('reports removed filters and typed values from a remote bookmark before querying', async () => {
    const bookmark: RemoteBookmark = {
      created_at: '2026-12-12T10:00:00Z', description: null, id: 'bm_33333333333333333333333333333333',
      is_owner: true, name: 'Old selection', owner_principal_id: 'alice', project_id: 'proj-1', shared_with: [],
      state: { target_page_id: 'Overview', active_filters: {
        region: { filter_id: 'region', is_interactive_slicer: true, operator: 'equals', target_field: 'Region', values: [15], target_visual_ids: ['total'] },
        removed: { filter_id: 'removed', is_interactive_slicer: true, operator: 'equals', target_field: 'Region', values: ['North'] },
      } },
      updated_at: '2026-12-12T10:00:00Z', values_withheld: false, version_id: 'ver_1', visibility: 'private',
    };
    const sent: unknown[] = [];
    const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
      if (String(url).endsWith('/bookmarks')) {return response({ items: [bookmark] });}
      const { queries } = JSON.parse(String(init.body)) as { queries: { filters: unknown[] }[] };
      sent.push(...queries.map(({ filters }) => filters));
      return response({ results: queries.map(() => ({ dataset: { rows: [{ total: 42 }] }, status: 200 })) });
    });
    render(<App initialPayload={samplePayload()} endpoint="https://api.example.test/api/versions/ver_1/runtime" fetchImpl={fetchImpl} remoteBookmarks />);
    fireEvent.click(await screen.findByRole('button', { name: 'Marcadores personales' }));
    fireEvent.click(await screen.findByRole('option', { name: /Old selection/ }));
    expect(screen.getByText(/Zona comercial \(15\)/).textContent).toContain('un filtro que ya no existe');
    await waitFor(() => expect(sent).toEqual([[]]));
  });

  it.each(['Overview', 'Removed'])('keeps the row-security notice when restoring a withheld remote bookmark on %s', async (page) => {
    const withheldBookmark: RemoteBookmark = {
      created_at: '2026-12-12T10:00:00Z',
      description: null,
      id: 'bm_33333333333333333333333333333333',
      is_owner: false,
      name: 'Secured Colleague View',
      owner_principal_id: 'alice',
      project_id: 'proj-1',
      shared_with: [],
      state: {
        schema_version: '1.1.0',
        target_page_id: page,
      },
      updated_at: '2026-12-12T10:00:00Z',
      values_withheld: true,
      version_id: 'ver_1',
      visibility: 'shared',
    };
    const sentFilters: unknown[][] = [];
    const fetchImpl = vi.fn<RuntimeFetch>(async (url, init) => {
      if (url === 'https://api.example.test/api/versions/ver_1/bookmarks' && (init.method ?? 'GET') === 'GET') {
        return response({ items: [withheldBookmark] });
      }
      if (url === 'https://api.example.test/api/versions/ver_1/queries' && init.method === 'POST') {
        const body = JSON.parse(String(init.body)) as { queries: { filters?: unknown[] }[] };
        for (const query of body.queries) {
          sentFilters.push(query.filters ?? []);
        }
        return response({
          results: body.queries.map(() => ({ dataset: { rows: [{ total: 42 }] }, status: 200 })),
        });
      }
      return response({ error: 'UNEXPECTED' }, 404);
    });

    render(
      <App
        initialPayload={samplePayload()}
        endpoint="https://api.example.test/api/versions/ver_1/runtime"
        fetchImpl={fetchImpl}
        persistBookmarks={false}
        remoteBookmarks
      />,
    );

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('(2)');
    });
    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    const option = await screen.findByText('Secured Colleague View');
    expect(screen.getByText(/Filtros no incluidos/)).toBeTruthy();

    fireEvent.click(option);
    await waitFor(() => {
      expect(
        screen.getByText(/Los filtros de este marcador no se incluyen porque el informe tiene seguridad a nivel de fila/),
      ).toBeTruthy();
    });
    if (page === 'Removed') {expect(screen.getByText(/seguridad a nivel de fila/).textContent).toContain('una página que ya no existe');}
    expect(sentFilters.every((filters) => filters.length === 0)).toBe(true);
    expect(screen.queryByRole('alert')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: 'Cerrar aviso' }));
    expect(
      screen.queryByText('Los filtros de este marcador no se incluyen porque el informe tiene seguridad a nivel de fila.'),
    ).toBeNull();
  });

  it('updates remote bookmarks optimistically and undoes only the mutation that fails', async () => {
    const kept: RemoteBookmark = {
      created_at: '2026-12-12T10:00:00Z',
      description: null,
      id: 'bm_11111111111111111111111111111111',
      is_owner: true,
      name: 'Kept View',
      owner_principal_id: 'bob',
      project_id: 'proj-1',
      shared_with: [],
      state: { target_page_id: 'Overview' },
      updated_at: '2026-12-12T10:00:00Z',
      values_withheld: false,
      version_id: 'ver_1',
      visibility: 'private',
    };
    const other: RemoteBookmark = {
      ...kept,
      id: 'bm_22222222222222222222222222222222',
      name: 'Other View',
    };
    const pending: { method: string; resolve: (value: Response) => void; url: string }[] = [];
    const fetchImpl = vi.fn<RuntimeFetch>((url, init) => {
      const method = init.method ?? 'GET';
      if (url === 'https://api.example.test/api/versions/ver_1/bookmarks' && method === 'GET') {
        return Promise.resolve(response({ items: [kept, other] }));
      }
      return new Promise<Response>((resolve) => { pending.push({ method, resolve, url }); });
    });

    render(
      <App
        initialPayload={samplePayload()}
        endpoint="https://api.example.test/api/versions/ver_1/runtime"
        fetchImpl={fetchImpl}
        persistBookmarks={false}
        remoteBookmarks
      />,
    );

    await waitFor(() => expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('(3)'));
    fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
    await screen.findByText('Kept View');

    fireEvent.change(screen.getByLabelText('Nombre del marcador nuevo'), { target: { value: 'Failed Draft' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar vista' }));
    expect(screen.getByText('Failed Draft')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Compartir marcador Other View' }));
    fireEvent.change(screen.getByLabelText('Visibilidad del marcador'), { target: { value: 'version' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar uso compartido' }));
    expect(screen.getByRole('option', { name: /Other View/ }).textContent).toContain('Compartido con lectores');

    await waitFor(() => expect(pending).toHaveLength(2));
    await act(async () => {
      pending.find((item) => item.method === 'POST' && item.url.endsWith('/bookmarks'))?.resolve(response({ error: 'SERVICE_UNAVAILABLE' }, 503));
      pending.find((item) => item.url.endsWith('/share'))?.resolve(response({ ...other, visibility: 'version' }));
    });
    await waitFor(() => expect(screen.queryByText('Failed Draft')).toBeNull());
    expect(screen.getByRole('option', { name: /Other View/ }).textContent).toContain('Compartido con lectores');
    expect(screen.getByRole('alert')).toBeTruthy();

    pending.length = 0;
    fireEvent.click(screen.getByRole('button', { name: 'Compartir marcador Kept View' }));
    fireEvent.change(screen.getByLabelText('Visibilidad del marcador'), { target: { value: 'version' } });
    fireEvent.click(screen.getByRole('button', { name: 'Guardar uso compartido' }));
    expect(screen.getByRole('option', { name: /Kept View/ }).textContent).toContain('Compartido con lectores');
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => {
      pending.shift()?.resolve(response({ error: 'SERVICE_UNAVAILABLE' }, 503));
    });
    await waitFor(() => expect(screen.getByRole('option', { name: /Kept View/ }).textContent).toContain('Privado'));
    expect(screen.getByRole('option', { name: /Other View/ }).textContent).toContain('Compartido con lectores');

    fireEvent.click(screen.getByRole('button', { name: 'Eliminar marcador Kept View' }));
    expect(screen.queryByText('Kept View')).toBeNull();
    expect(screen.getByText('Other View')).toBeTruthy();
    await waitFor(() => expect(pending).toHaveLength(1));
    await act(async () => {
      pending.shift()?.resolve(response({ error: 'SERVICE_UNAVAILABLE' }, 503));
    });
    await screen.findByText('Kept View');
    expect(screen.getByText('Other View')).toBeTruthy();
  });
});
