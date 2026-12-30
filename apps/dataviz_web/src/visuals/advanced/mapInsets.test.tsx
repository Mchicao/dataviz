import { cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InterpretedVisual } from '../../runtime/types';
import { MapVisualAdvanced } from './MapVisualAdvanced';

afterEach(cleanup);

const state = (west: number, south: number, east: number, north: number, level: 'country' | 'us_state' = 'us_state') => ({
  b: [west, south, east, north] as [number, number, number, number], d: `M${west},${-south} L${east},${-south} L${east},${-north} Z`, l: level,
});
const atlas = {
  regions: {
    CAN: state(-141, 42, -52, 83, 'country'),
    'US-AK': state(-179, 51, -130, 71), 'US-CA': state(-124, 32, -114, 42), 'US-FL': state(-87, 25, -80, 31), 'US-HI': state(-160, 19, -155, 22),
  },
};
const map = (names: string[]): InterpretedVisual => ({
  geometry: {}, kind: 'map', name: 'map', supported: true, title: 'Orders',
  roles: { location: { data: names, ref: 'field:State' }, value: { data: names.map((_, index) => index + 1), ref: 'measure:Orders' } },
});
const mainWidth = (container: HTMLElement) => Number(container.querySelector('svg:not([data-map-inset]) [data-region-id], svg:not([data-map-inset]) path')
  ?.closest('svg')?.getAttribute('viewBox')?.split(' ')[2]);

describe('maps of the United States', () => {
  it('frames the contiguous states and keeps Alaska and Hawaii selectable beside them', () => {
    const select = vi.fn();
    const { container } = render(<MapVisualAdvanced initialAtlas={atlas} onDataSelect={select} visual={map(['California', 'Florida', 'Alaska', 'Hawaii'])} />);
    expect(mainWidth(container)).toBeLessThan(60);
    expect([...container.querySelectorAll<SVGElement>('[data-map-inset]')].map((node) => node.dataset.mapInset)).toEqual(['US-AK', 'US-HI']);
    const california = container.querySelector<SVGElement>('[data-region-id="US-CA"]');
    const alaska = container.querySelector<SVGElement>('[data-map-inset="US-AK"] [data-region-id="US-AK"]');
    expect(california?.getAttribute('tabindex')).toBe('0');
    expect(alaska?.getAttribute('aria-label')).toBe('Alaska: 3');
    expect(alaska?.getAttribute('tabindex')).toBe('-1');
    if (california) {
      california.focus();
      fireEvent.focusIn(california);
      fireEvent.keyDown(california, { key: 'ArrowRight' });
      fireEvent.keyDown(document.activeElement!, { key: 'ArrowRight' });
    }
    expect(document.activeElement).toBe(alaska);
    if (alaska) {fireEvent.keyDown(alaska, { key: 'Enter' });}
    expect(select.mock.calls[0].slice(1, 3)).toEqual(['field:State', 'Alaska']);
    expect(container.querySelectorAll('[data-region-id="US-AK"]')).toHaveLength(1);
  });

  it('uses one map when every state shown is outside the contiguous ones', () => {
    const { container } = render(<MapVisualAdvanced initialAtlas={atlas} visual={map(['Alaska', 'Hawaii'])} />);
    expect(container.querySelector('[data-map-inset]')).toBeNull();
    expect(container.querySelectorAll('[data-region-id]')).toHaveLength(2);
  });
});
