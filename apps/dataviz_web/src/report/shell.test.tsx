import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, test } from 'vitest';
import App from '../app';
import type { RuntimePayload } from '../runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION } from '../runtime/types';
import { textFontSize } from '../visuals/base/TextVisual';

afterEach(cleanup);

const payload = {
  plan: {
    metadata: { source: { artifact_name: 'Ventas.twbx' } },
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: ['Resumen', 'Detalle'].map((page) => ({
      geometry: { height: 400, width: 900, x: 0, y: 0 }, kind: 'text_box', name: `nota ${page}`, page, title: `Nota ${page}`,
    })),
  },
  results: { visuals: {} },
} as unknown as RuntimePayload;

test('the viewer shell scales the page at its natural size and keeps page tabs beside the zoom', () => {
  const { container } = render(<App initialPayload={payload} locale="es" shell />);
  expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Resumen');
  expect(screen.getByText('Ventas')).toBeTruthy();
  expect(container.querySelector<HTMLElement>('.dv-viewer-zoom-content')!.style.width).toBe('900px');
  const bar = container.querySelector('.dv-viewer-zoom-bar')!;
  expect(bar.contains(screen.getByRole('button', { name: 'Detalle' }))).toBe(true);
  expect(bar.contains(screen.getByRole('slider'))).toBe(true);
});

test('text shrinks to fit its zone instead of being cut', () => {
  expect(textFontSize('Ventas por categoría', 400, 40)).toBe(16);
  expect(textFontSize('Los datos de abajo no cambian en este ejemplo', 300, 14)).toBeLessThan(13);
});
