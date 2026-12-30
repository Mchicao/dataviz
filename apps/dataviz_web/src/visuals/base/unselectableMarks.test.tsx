import { cleanup, fireEvent, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CartesianVisual } from './CartesianVisual';
import type { CartesianVariant } from './CartesianVisual';
import type { InterpretedVisual } from '../../runtime/types';

afterEach(cleanup);

function cartesianVisual(variant: CartesianVariant): InterpretedVisual {
  if (variant === 'scatter') {
    return {
      geometry: {},
      kind: 'scatter',
      name: 'scatter_null',
      roles: {
        detail: { data: ['East', null], ref: 'field:Region' },
        value: { data: [10, 20], ref: 'measure:Profit' },
        x_axis: { data: [100, 200], ref: 'measure:Sales' },
      },
      supported: true,
      title: 'Scatter',
    };
  }
  const stacked = variant.includes('stacked') || variant === 'ribbon';
  return {
    geometry: {},
    kind: variant,
    name: `${variant}_null`,
    roles: {
      category: { data: ['East', null], ref: 'field:Region' },
      ...(stacked ? { series: { data: ['A', 'A'], ref: 'field:Group' } } : {}),
      value: { data: [40, 25], ref: 'measure:Sales' },
    },
    supported: true,
    title: 'Sales',
  };
}

describe('marks without a selectable value', () => {
  it.each<CartesianVariant>([
    'bar',
    'stacked_bar',
    'column',
    'stacked_column',
    'line',
    'area',
    'stacked_area',
    'scatter',
    'lollipop',
    'waterfall',
    'ribbon',
  ])('leaves null %s marks non-focusable and non-interactive while keeping valid marks keyboard-selectable', (variant) => {
    const onDataSelect = vi.fn();
    const { container } = render(
      <CartesianVisual onDataSelect={onDataSelect} variant={variant} visual={cartesianVisual(variant)} />,
    );
    const buttons = [...container.querySelectorAll<Element>('[role="button"]')];
    expect(buttons).toHaveLength(1);
    expect(buttons[0].getAttribute('aria-label')).toContain('East');
    expect(container.querySelector('[aria-label*="null"], [aria-label*="En blanco"], [aria-label*="Blank"]')).toBeNull();
    expect(container.querySelectorAll('[tabindex="0"]')).toHaveLength(1);

    fireEvent.keyDown(buttons[0], { key: 'Enter' });
    fireEvent.keyDown(buttons[0], { key: ' ' });
    expect(onDataSelect).toHaveBeenCalledTimes(2);
    expect(onDataSelect).toHaveBeenCalledWith(expect.anything(), 'field:Region', 'East', 0);
  });
});
