import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { ZoomableViewport } from '../src/runtime/ZoomableViewport';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

test('scales the entire stacked chart column at narrow widths, including without ResizeObserver', () => {
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(375);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(520);
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function chartHeight(this: HTMLElement) {
    return this.closest('[data-stacked="true"]') ? 1385 : 760;
  });
  const { container } = render(<ZoomableViewport width={1200} height={760}><div>Charts</div></ZoomableViewport>);
  const slider = screen.getByRole<HTMLInputElement>('slider');
  const size = container.querySelector<HTMLElement>('.dv-viewer-zoom-size')!;
  const content = container.querySelector<HTMLElement>('.dv-viewer-zoom-content')!;
  expect(slider.value).toBe('100');
  expect(size.style.height).toBe('1385px');
  fireEvent.click(screen.getByRole('button', { name: 'Reducir zoom' }));
  expect(slider.value).toBe('90');
  fireEvent.change(slider, { target: { value: '30' } });
  expect(Number(size.style.width.replace('px', ''))).toBeCloseTo(102.9);
  expect(size.style.height).toBe('415.5px');
  fireEvent.change(slider, { target: { value: '190' } });
  fireEvent.click(screen.getByRole('button', { name: 'Aumentar zoom' }));
  expect(content.style.width).toBe('343px');
  expect(content.style.transform).toBe('scale(2)');
  expect(content.style.getPropertyValue('--dv-canvas-scale')).toBe('2');
  expect(size.style.width).toBe('686px');
  expect(size.style.height).toBe('2770px');
  fireEvent.click(screen.getByRole('button', { name: 'Ajustar al espacio disponible' }));
  expect(slider.value).toBe('100');
  expect(content.style.getPropertyValue('--dv-canvas-scale')).toBe('1');
  expect(size.style.width).toBe('343px');
  expect(size.style.height).toBe('1385px');
});

test('Fit remeasures a resized viewport even when already fitting', () => {
  const width = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(375);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(700);
  const { container } = render(<ZoomableViewport width={1200} height={760}><div>Charts</div></ZoomableViewport>);
  const slider = screen.getByRole<HTMLInputElement>('slider');
  const fit = screen.getByRole('button', { name: 'Ajustar al espacio disponible' });
  expect(slider.value).toBe('100');
  width.mockReturnValue(1000);
  fireEvent.click(fit);
  expect(slider.value).toBe('80');
  width.mockReturnValue(420);
  fireEvent.click(fit);
  expect(slider.value).toBe('100');
  expect(container.querySelector<HTMLElement>('.dv-viewer-zoom-size')!.style.width).toBe('388px');
});

test('resizing keeps manual zoom and a scrollbar cannot switch the layout at the breakpoint', () => {
  const outer = vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(375);
  const usable = vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(360);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(500);
  const { container } = render(<ZoomableViewport width={1200} height={760}><div>Charts</div></ZoomableViewport>);
  const slider = screen.getByRole<HTMLInputElement>('slider');
  const content = container.querySelector<HTMLElement>('.dv-viewer-zoom-content')!;
  expect(content.style.width).toBe('328px');
  fireEvent.click(screen.getByRole('button', { name: 'Aumentar zoom' }));
  outer.mockReturnValue(560);
  usable.mockReturnValue(545);
  fireEvent(window, new Event('resize'));
  expect(slider.value).toBe('110');
  expect(content.style.width).toBe('1200px');
});

test('fits the natural canvas, supports the Studio zoom range, and refits after manual zoom', () => {
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(1000);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(700);
  render(<ZoomableViewport width={1200} height={760}><div>Report</div></ZoomableViewport>);
  const slider = screen.getByRole('slider', { name: 'Zoom del lienzo' }) as HTMLInputElement;
  expect(slider.value).toBe('80');
  fireEvent.click(screen.getByRole('button', { name: 'Aumentar zoom' }));
  expect(slider.value).toBe('90');
  fireEvent.click(screen.getByRole('button', { name: 'Reducir zoom' }));
  expect(slider.value).toBe('80');
  fireEvent.change(slider, { target: { value: '200' } });
  expect((screen.getByRole('button', { name: 'Aumentar zoom' }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.wheel(screen.getByLabelText('Lienzo del dashboard'), { ctrlKey: true, deltaY: -100 });
  expect(slider.value).toBe('200');
  fireEvent.change(slider, { target: { value: '30' } });
  expect((screen.getByRole('button', { name: 'Reducir zoom' }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.wheel(screen.getByLabelText('Lienzo del dashboard'), { metaKey: true, deltaY: 100 });
  expect(slider.value).toBe('30');
  fireEvent.wheel(screen.getByLabelText('Lienzo del dashboard'), { ctrlKey: true, deltaY: -100 });
  expect(slider.value).toBe('40');
  fireEvent.wheel(screen.getByLabelText('Lienzo del dashboard'), { deltaY: -100 });
  expect(slider.value).toBe('40');
  fireEvent.click(screen.getByRole('button', { name: 'Ajustar al espacio disponible' }));
  expect(slider.value).toBe('80');
  const content = document.querySelector<HTMLElement>('.dv-viewer-zoom-content')!;
  expect(content.style.transform).toBe('scale(0.8)');
  expect(content.style.getPropertyValue('--dv-canvas-scale')).toBe('0.8');
});
