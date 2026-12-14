import React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';

import { App } from '../src/app';
import type { RuntimePayload } from '../src/app';
import {
  deriveBookmarkScopeKey,
  loadScopedBookmarks,
  saveScopedBookmarks,
  triggerNativeReportPrint,
} from '../src/report';
import { RENDER_PLAN_SCHEMA_VERSION } from '../src/runtime/types';

function createConsumptionPayload(sourceName = 'Executive Revenue Report'): RuntimePayload {
  return {
    plan: {
      interactions: [
        { kind: 'filter', name: 'slicer->chart', source: 'category_slicer', target: 'sales_chart' },
        { kind: 'filter', name: 'slicer->kpi', source: 'category_slicer', target: 'sales_kpi' },
        { kind: 'filter', name: 'chart->kpi', source: 'sales_chart', target: 'sales_kpi' },
        { kind: 'page_navigation', name: 'chart->audit', source: 'sales_chart', target: 'Audit' },
      ],
      metadata: {
        drill_paths: [{ datasource: 'orders', levels: ['Category', 'Subcategory'] }],
        interaction_ir: {
          doc_id: sourceName,
          pages: [
            {
              page_id: 'Details',
              tooltips: [
                {
                  fields: ['Category', 'Sales'],
                  kind: 'report_page',
                  source_visual_id: 'sales_chart',
                  target_page_id: 'TooltipPage',
                  tooltip_id: 'tt_sales_chart',
                },
              ],
            },
          ],
          schema_version: '1.1.0',
        },
        source: { artifact_name: sourceName },
        source_name: sourceName,
      },
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        {
          kind: 'text_box',
          name: 'summary_banner',
          page: 'Summary',
          title: `${sourceName} Overview`,
        },
        {
          data_roles: { filter_target: 'field:Category' },
          kind: 'slicer',
          name: 'category_slicer',
          page: 'Details',
          query: {
            from_datasource: 'orders',
            select: [{ alias: 'Category', expression: { kind: 'field_ref', name: 'Category' } }],
          },
          title: 'Category Slicer',
        },
        {
          data_roles: {
            x_axis: 'measure:Sales',
            y_axis: 'field:Category',
            y_axis_2: 'field:Subcategory',
          },
          kind: 'bar',
          name: 'sales_chart',
          page: 'Details',
          query: {
            from_datasource: 'orders',
            group_by: [
              { kind: 'field_ref', name: 'Category' },
              { kind: 'field_ref', name: 'Subcategory' },
            ],
            select: [
              { alias: 'Category', expression: { kind: 'field_ref', name: 'Category' } },
              { alias: 'Subcategory', expression: { kind: 'field_ref', name: 'Subcategory' } },
              { alias: 'Sales', expression: { agg: 'sum', arg: { kind: 'field_ref', name: 'Sales' }, kind: 'agg' } },
            ],
          },
          title: 'Sales Breakdown',
        },
        {
          data_roles: { value: 'measure:Sales' },
          kind: 'card',
          name: 'sales_kpi',
          page: 'Details',
          query: {
            from_datasource: 'orders',
            select: [{ alias: 'Sales', expression: { agg: 'sum', arg: { kind: 'field_ref', name: 'Sales' }, kind: 'agg' } }],
          },
          title: 'Total Revenue',
        },
        {
          data_roles: { value: 'measure:AuditCount' },
          kind: 'card',
          name: 'audit_card',
          page: 'Audit',
          query: {
            from_datasource: 'orders',
            select: [{ alias: 'AuditCount', expression: { agg: 'count', arg: { kind: 'field_ref', name: 'OrderId' }, kind: 'agg' } }],
          },
          title: 'Audited Transactions',
        },
        {
          data_roles: { value: 'measure:MarginPct' },
          kind: 'card',
          name: 'tooltip_margin_card',
          page: 'TooltipPage',
          title: 'Tooltip Margin Card',
        },
      ],
    },
    results: {
      schema_version: '2.0.0',
      visuals: {
        audit_card: { 'measure:AuditCount': 12 },
        category_slicer: { 'field:Category': ['Furniture', 'Technology', 'Office'] },
        sales_chart: {
          'field:Category': ['Furniture', 'Technology'],
          'field:Subcategory': ['Chairs', 'Phones'],
          'measure:Sales': [420, 880],
        },
        sales_kpi: { 'measure:Sales': 1300 },
        summary_banner: {},
        tooltip_margin_card: { 'measure:MarginPct': 34.5 },
      },
    },
  };
}

describe('Report Viewer Consumption Workflows (Bookmarks, Detail/Tooltips, Native Print)', () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it('captures and restores personal bookmarks across pages, filters, selections, and drills with real query refresh', async () => {
    const payload = createConsumptionPayload();
    const originalFetch = globalThis.fetch;
    const queryFetch = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
      const { queries } = JSON.parse(String(init?.body ?? '{}')) as { queries: {
        filters?: { expression?: { name?: string }; op?: string; values?: unknown[] }[];
        group_by?: { name?: string }[];
      }[] };
      const results = queries.map((body) => {
        const hasTechFilter = body.filters?.some(
          (f) => f.expression?.name === 'Category' && f.values?.includes('Technology'),
        );
        const isDrilledSubcategory = body.group_by?.some((g) => g.name === 'Subcategory')
          && !body.group_by?.some((g) => g.name === 'Category');
        return { dataset: { rows: [{
          Category: hasTechFilter ? 'Technology' : 'Furniture',
          Sales: hasTechFilter ? (isDrilledSubcategory ? 950 : 880) : 1300,
          Subcategory: isDrilledSubcategory ? 'Laptops' : 'Chairs',
        }] }, status: 200 };
      });

      return {
        json: async () => ({ results }),
        ok: true,
        status: 200,
      };
    });
    globalThis.fetch = queryFetch as typeof fetch;

    try {
      render(<App initialPayload={payload} versionId="v-101" authToken="secret-jwt-token" />);

      fireEvent.click(screen.getByRole('button', { name: 'Details' }));
      fireEvent.change(screen.getByRole('combobox'), { target: { value: 'Technology' } });
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Filtros 1'));

      fireEvent.click(screen.getByRole('button', { name: 'Bajar nivel Sales Breakdown' }));
      await waitFor(() => expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy());
      await waitFor(() => expect(screen.getByRole('figure', { name: 'Total Revenue: 880' })).toBeTruthy());

      fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
      const nameInput = await screen.findByLabelText('New bookmark name');
      fireEvent.change(nameInput, { target: { value: 'Tech Subcategory Focus' } });
      fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
      fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));
      expect(((await screen.findByLabelText('New bookmark name')) as HTMLInputElement).value).toBe('Tech Subcategory Focus');
      fireEvent.click(screen.getByRole('button', { name: 'Capture' }));

      expect(screen.getByText('Tech Subcategory Focus')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('Marcadores (1)');

      fireEvent.click(screen.getByRole('button', { name: 'Summary' }));
      expect(screen.getByRole('heading', { name: 'Summary' })).toBeTruthy();

      fireEvent.click(screen.getByRole('button', { name: 'Details' }));
      fireEvent.click(screen.getByRole('button', { name: 'Limpiar filtros' }));
      fireEvent.click(screen.getByRole('button', { name: 'Subir nivel Sales Breakdown' }));
      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Filtros 0'));
      expect(screen.getByText('Nivel actual: Category')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: 'Summary' }));

      const callCountBeforeRestore = queryFetch.mock.calls.length;

      fireEvent.click(await screen.findByRole('option', { name: /Tech Subcategory Focus/i }));

      await waitFor(() => expect(screen.getByRole('heading', { name: 'Details' })).toBeTruthy());
      expect((screen.getByRole('combobox') as HTMLSelectElement).value).toBe('Technology');
      expect(screen.getByText('Nivel actual: Subcategory')).toBeTruthy();
      expect(screen.getByRole('status').textContent).toContain('Filtros 1');

      await waitFor(() => expect(queryFetch.mock.calls.length).toBeGreaterThan(callCountBeforeRestore));
      const restoreBodies = queryFetch.mock.calls
        .slice(callCountBeforeRestore)
        .flatMap((call) => JSON.parse(String((call[1] as RequestInit).body)).queries);
      expect(
        restoreBodies.some((b: { filters?: { op?: string; values?: unknown[] }[]; group_by?: { name?: string }[] }) => (
          b.filters?.some((f) => f.op === 'eq' && f.values?.includes('Technology'))
          && b.group_by?.some((g) => g.name === 'Subcategory')
          && !b.group_by?.some((g) => g.name === 'Category')
        )),
      ).toBe(true);
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('scopes persisted bookmarks by project/version/plan and never persists auth tokens or secret keys', () => {
    const firstPayload = createConsumptionPayload('Scoped Report A');
    const secondPayload = createConsumptionPayload('Scoped Report B');

    const scopeA = deriveBookmarkScopeKey({
      endpoint: '/api/versions/v-1/runtime?access_token=DropMe',
      plan: firstPayload.plan,
      versionId: 'v-1',
    });
    const scopeB = deriveBookmarkScopeKey({
      endpoint: '/api/versions/v-2/runtime',
      plan: secondPayload.plan,
      versionId: 'v-2',
    });

    expect(scopeA).not.toBe(scopeB);
    expect(scopeA).not.toContain('DropMe');

    saveScopedBookmarks(scopeA, [
      {
        activeFilters: {
          f_safe: { filter_id: 'f_safe', operator: 'equals', target_field: 'Category', values: ['Furniture'] },
          secret_token: { filter_id: 'secret_token', operator: 'equals', target_field: 'api_key', values: ['leak'] },
        },
        activeSelections: {},
        createdAt: '2026-11-10T10:00:00Z',
        id: 'bm_scoped_1',
        name: 'Saved View A',
        parameterStates: {
          RegionParam: 'North',
          auth_token: 'never-store-this-jwt',
          client_secret: 'top-secret',
        },
        targetPageId: 'Details',
      },
    ]);

    const rawStored = window.localStorage.getItem(scopeA) ?? '';
    expect(rawStored).not.toContain('never-store-this-jwt');
    expect(rawStored).not.toContain('top-secret');
    expect(rawStored).not.toContain('leak');

    const loadedA = loadScopedBookmarks(scopeA);
    expect(loadedA).toHaveLength(1);
    expect(loadedA[0].parameterStates).toEqual({ RegionParam: 'North' });
    expect(Object.keys(loadedA[0].activeFilters)).toEqual(['f_safe']);

    expect(loadScopedBookmarks(scopeB)).toEqual([]);

    const { rerender } = render(<App initialPayload={firstPayload} versionId="v-1" authToken="live-bearer-secret" />);
    expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('Marcadores (0)');

    rerender(<App initialPayload={firstPayload} versionId="v-1" />);
    expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('Marcadores (1)');

    rerender(<App initialPayload={secondPayload} versionId="v-2" />);
    expect(screen.getByRole('button', { name: 'Marcadores personales' }).textContent).toContain('Marcadores (0)');
  });

  it('fences and aborts stale in-flight query responses when another bookmark or version replaces context', async () => {
    const payload = createConsumptionPayload('Fencing Report');
    const scopeKey = deriveBookmarkScopeKey({ plan: payload.plan, versionId: 'v-fence' });
    saveScopedBookmarks(scopeKey, [
      {
        activeFilters: {
          category_slicer: {
            filter_id: 'category_slicer',
            is_interactive_slicer: true,
            operator: 'equals',
            scope: 'page',
            target_field: 'Category',
            values: ['Furniture'],
          },
        },
        activeSelections: {},
        createdAt: '2026-11-10T10:00:00Z',
        id: 'bm_slow',
        name: 'Slow Furniture Bookmark',
        parameterStates: {},
        slicerValues: { category_slicer: 'Furniture' },
        targetPageId: 'Details',
      },
      {
        activeFilters: {
          category_slicer: {
            filter_id: 'category_slicer',
            is_interactive_slicer: true,
            operator: 'equals',
            scope: 'page',
            target_field: 'Category',
            values: ['Office'],
          },
        },
        activeSelections: {},
        createdAt: '2026-11-10T10:01:00Z',
        id: 'bm_fast',
        name: 'Fast Office Bookmark',
        parameterStates: {},
        slicerValues: { category_slicer: 'Office' },
        targetPageId: 'Details',
      },
    ]);

    const originalFetch = globalThis.fetch;
    const resolvers: ((rows: unknown[]) => void)[] = [];
    const signals: AbortSignal[] = [];

    const queryFetch = vi.fn().mockImplementation((_url: string, init?: RequestInit) => {
      if (init?.signal) {signals.push(init.signal);}
      const { queries } = JSON.parse(String(init?.body ?? '{}')) as { queries: unknown[] };
      return new Promise<Response>((resolve) => {
        resolvers.push((rows) => resolve(new Response(JSON.stringify({
          results: queries.map(() => ({ dataset: { rows }, status: 200 })),
        }), { status: 200 })));
      });
    });
    globalThis.fetch = queryFetch as typeof fetch;

    try {
      render(<App initialPayload={payload} versionId="v-fence" />);
      fireEvent.click(screen.getByRole('button', { name: 'Marcadores personales' }));

      fireEvent.click(await screen.findByRole('option', { name: /Slow Furniture Bookmark/i }));
      await waitFor(() => expect(signals.length).toBeGreaterThan(0));
      const firstBatchSignals = [...signals];

      fireEvent.click(await screen.findByRole('option', { name: /Fast Office Bookmark/i }));
      expect(firstBatchSignals.every((s) => s.aborted)).toBe(true);

      await waitFor(() => expect(resolvers.length).toBeGreaterThan(firstBatchSignals.length));

      await act(async () => {
        for (let i = 0; i < firstBatchSignals.length; i += 1) {
          resolvers[i]?.([{ Category: 'Furniture', Sales: 99999 }]);
        }
        for (let i = firstBatchSignals.length; i < resolvers.length; i += 1) {
          resolvers[i]?.([{ Category: 'Office', Sales: 777 }]);
        }
      });

      await waitFor(() => expect(screen.getByRole('status').textContent).toContain('Datos listos'));
      expect(screen.getByRole('figure', { name: 'Total Revenue: 777' })).toBeTruthy();
      expect(screen.queryByRole('figure', { name: 'Total Revenue: 99999' })).toBeNull();
    } finally {
      globalThis.fetch = originalFetch;
    }
  });

  it('supports contextual detail navigation with back history and report-page tooltip preview with Escape dismissal', async () => {
    const payload = createConsumptionPayload('Navigation Report');
    render(<App initialPayload={payload} />);

    fireEvent.click(screen.getByRole('button', { name: 'Details' }));
    expect(screen.getByRole('heading', { name: 'Details' })).toBeTruthy();

    const previewBtn = screen.getByRole('button', { name: 'Vista previa de detalle para Sales Breakdown' });
    fireEvent.click(previewBtn);

    const tooltip = await screen.findByRole('tooltip');
    expect(tooltip).toBeTruthy();
    expect(tooltip.textContent).toContain('Page Tooltip: TooltipPage');
    expect(tooltip.textContent).toContain('34.5');

    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByRole('tooltip')).toBeNull());

    const detailBtn = screen.getByRole('button', { name: 'Ir a detalle Audit desde Sales Breakdown' });
    fireEvent.click(detailBtn);

    expect(screen.getByRole('heading', { name: 'Audit' })).toBeTruthy();
    expect(screen.getByRole('figure', { name: 'Audited Transactions: 12' })).toBeTruthy();

    const backBtn = screen.getByRole('button', { name: 'Volver a la página anterior (Details)' });
    fireEvent.click(backBtn);
    expect(screen.getByRole('heading', { name: 'Details' })).toBeTruthy();
  });

  it('triggers native browser print dialog and explicitly distinguishes it from programmatic PDF export', () => {
    const payload = createConsumptionPayload('Print Report');
    const printSpy = vi.fn();
    const originalPrint = window.print;
    window.print = printSpy;

    try {
      const descriptor = triggerNativeReportPrint({
        pageTitle: 'Summary',
        reportTitle: 'Print Report',
      });
      expect(descriptor).toEqual({
        invoked: true,
        method: 'browser_print_dialog',
        pageTitle: 'Summary',
        programmaticPdfExport: false,
        reportTitle: 'Print Report',
      });
      expect(printSpy).toHaveBeenCalledOnce();

      render(<App initialPayload={payload} />);
      const printButton = screen.getByRole('button', { name: 'Imprimir o guardar como PDF del navegador' });
      fireEvent.click(printButton);
      expect(printSpy).toHaveBeenCalledTimes(2);
    } finally {
      window.print = originalPrint;
    }
  });
});
