import React from 'react';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { App, interactionIRFromPlan } from '../src/app';
import type { RuntimePayload } from '../src/app';
import { highlightedMarks, markActions } from '../src/interactions/markRules';
import { RENDER_PLAN_SCHEMA_VERSION } from '../src/runtime/types';
import type { InterpretedVisual } from '../src/runtime/types';

type Rule = NonNullable<RuntimePayload['plan']['interactions']>[number];

const field = (name: string) => ({ kind: 'field_ref', name });
const query = { from_datasource: 'orders', group_by: [field('City')], select: [{ alias: 'City', expression: field('City') }] };

function payloadWith(...interactions: Rule[]): RuntimePayload {
  return {
    plan: {
      interactions,
      schema_version: RENDER_PLAN_SCHEMA_VERSION,
      visuals: [
        { data_roles: { row: 'field:City', row_2: 'field:Store' }, kind: 'table', name: 'cities', page: 'Main', query, title: 'Cities' },
        { data_roles: { x_axis: 'measure:Sales', y_axis: 'field:City' }, kind: 'bar', name: 'sales', page: 'Main', query: { ...query, parameters: { Zone: 'North' } }, title: 'Sales' },
        { data_roles: { filter_target: 'parameter:Zone' }, kind: 'slicer', name: 'zone', page: 'Main', title: 'Zone' },
        { kind: 'text_box', name: 'note', page: 'Detail', title: 'Detail note' },
      ],
    },
    results: {
      schema_version: '2.0.0',
      visuals: {
        cities: { 'field:City': ['São Paulo', 'Lima', 'Lima'], 'field:Store': [1, 2, 3] },
        sales: { 'field:City': ['São Paulo', 'Lima'], 'measure:Sales': [10, 20] },
        zone: { 'parameter:Zone': 'North' },
      },
    },
  } as RuntimePayload;
}

const rule = (kind: string, values: unknown[], extra: Partial<Rule> = {}): Rule => (
  { data_role: '', kind, name: `${kind}-rule`, source: 'cities', target: 'cities', values, ...extra }
);
const visual = {
  kind: 'table',
  name: 'cities',
  roles: {
    label: { data: ['12.5', '12.50'], ref: 'measure:Rate' },
    row: { data: ['A&B', 'A&B'], ref: 'field:City' },
    row_2: { data: [1, 2], ref: 'field:Store' },
  },
} as unknown as InterpretedVisual;
const picked = { fieldRef: 'field:City', rowIndex: 1, value: 'A&B' };
const effects = (item: Rule, selection: Parameters<typeof markActions>[2] = picked) => (
  markActions({ interactions: [item], schema_version: '', visuals: [] }, visual, selection).map((action) => action.effect)
);

beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('mark actions', () => {
  it('fills the link from the selected row and refuses what it cannot read', () => {
    const link = (...parts: string[]) => rule('open_url', ['Open', 'select', ...parts]);
    expect(effects(link('https://example.test/?q=', 'encoded:field:City', '&s=', 'field:Store', '')))
      .toEqual([{ kind: 'url', url: 'https://example.test/?q=A%26B&s=2' }]);
    expect(effects(link('https://example.test/', 'field:Missing', ''))).toEqual([]);
    expect(effects(link('javascript:alert(1)'))).toEqual([]);
    expect(effects(link('https://example.test/', 'field:Store', ''), { fieldRef: 'field:City', value: 'A&B' })).toEqual([]);
  });

  it('only sets values the parameter accepts and keeps numbers exact', () => {
    const change = (...values: unknown[]) => rule('set_parameter', ['Set', 'select', ...values], { data_role: 'parameter:Zone' });
    expect(effects(change('field:City', null, 'A&B', 'C'))).toEqual([{ kind: 'parameter', name: 'Zone', value: 'A&B' }]);
    expect(effects(change('field:City', null, 'C'))).toEqual([]);
    expect(effects(change('measure:Rate', null), { ...picked, rowIndex: 0 })).toEqual([{ kind: 'parameter', name: 'Zone', value: 12.5 }]);
    expect(effects(change('measure:Rate', null))).toEqual([]);
  });

  it.each([['assign', [2]], ['add', [1, 2]], ['remove', [1]]])('changes the members of a set with %s', (mode, expected) => {
    const [effect] = effects(rule('set_members', ['Set', 'select', 'field:Store', mode, 'do-nothing'], { data_role: 'parameter:Chosen' }));
    expect(effect.kind === 'set' && effect.change(mode === 'remove' ? [1, 2] : [1])).toEqual(expected);
  });

  it('highlights the shared field in the source and the target', () => {
    const plan = { interactions: [rule('highlight', [], { data_role: 'field:Store', target: 'sales' })], schema_version: '', visuals: [] };
    const mark = { fieldRef: 'field:Store', value: 2 };
    expect(highlightedMarks(plan, visual, picked)).toEqual({ cities: mark, sales: mark });
  });

  it('opens a safe link when a row is selected and nothing when it is deselected', async () => {
    const open = vi.fn();
    vi.stubGlobal('open', open);
    render(<App initialPayload={payloadWith(rule('open_url', ['Open', 'select', 'https://example.test/', 'encoded:field:City', '']))} />);
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    await waitFor(() => expect(open).toHaveBeenCalledOnce());
    expect(open).toHaveBeenCalledExactlyOnceWith('https://example.test/S%C3%A3o%20Paulo', '_blank', 'noopener,noreferrer');
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    expect(open).toHaveBeenCalledOnce();
  });

  it('shows menu actions only while a mark is selected', () => {
    render(<App initialPayload={payloadWith(rule('open_url', ['Search it', 'menu', 'https://example.test/', 'field:Store', '']))} />);
    expect(screen.queryByRole('link', { name: 'Search it' })).toBeNull();
    fireEvent.click(screen.getByRole('row', { name: /Lima 3/ }));
    const link = screen.getByRole('link', { name: 'Search it' });
    expect(link.getAttribute('href')).toBe('https://example.test/3');
    expect(link.getAttribute('rel')).toBe('noopener noreferrer');
    fireEvent.click(screen.getByRole('row', { name: /Lima 3/ }));
    expect(screen.queryByRole('link', { name: 'Search it' })).toBeNull();
  });

  it('navigates from a mark without a permanent detail button', () => {
    const payload = payloadWith(rule('page_navigation', ['Go', 'select'], { target: 'Detail' }));
    expect(interactionIRFromPlan(payload.plan).pages?.[0].navigations).toBeUndefined();
    render(<App initialPayload={payload} />);
    expect(screen.queryByRole('button', { name: /Ir a detalle/ })).toBeNull();
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    expect(screen.getByRole('button', { name: 'Detail' }).getAttribute('aria-current')).toBe('page');
  });

  it('sends the new parameter to the visuals that read it and restores the saved one on deselect', async () => {
    const fetchImpl = vi.fn().mockResolvedValue({ ok: false, status: 500, statusText: '', json: async () => ({}) });
    render(<App
      fetchImpl={fetchImpl}
      initialPayload={payloadWith(rule('set_parameter', ['Set', 'select', 'field:City', 'North'], { data_role: 'parameter:Zone' }))}
      versionId="v1"
    />);
    const sent = () => fetchImpl.mock.calls.map(([, init]) => String(init?.body)).filter((body) => body.includes('"Zone"'));
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    await waitFor(() => expect(sent().at(-1)).toContain('"Zone":"São Paulo"'));
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    await waitFor(() => expect(sent().at(-1)).toContain('"Zone":"North"'));
  });

  it('dims the bars outside the highlighted value until it is deselected', () => {
    const { container } = render(<App initialPayload={payloadWith(rule('highlight', [], { data_role: 'field:City', target: 'sales' }))} />);
    const opacities = () => [...container.querySelectorAll('.dv-bar')].map((bar) => bar.getAttribute('opacity'));
    expect(opacities()).toEqual([null, null]);
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    expect(opacities().toSorted()).toEqual(['0.3', null]);
    expect(screen.getByRole('row', { name: /São Paulo/ }).getAttribute('aria-selected')).toBe('true');
    fireEvent.click(screen.getByRole('row', { name: /São Paulo/ }));
    expect(opacities()).toEqual([null, null]);
  });
});
