import { cleanup, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ReportActionButton } from '../../report/ReportActionButton';
import { FittedText } from './FittedText';

const GLYPH = 0.6;
const LINE = 1.15;

function layout(width: number, height: number) {
  const size = (node: HTMLElement) => Number((node.style.fontSize || getComputedStyle(node).fontSize).replace('px', ''));
  const words = (node: HTMLElement) => node.textContent.split(' ').map((word) => word.length * GLYPH * size(node));
  vi.spyOn(HTMLElement.prototype, 'clientWidth', 'get').mockReturnValue(width);
  vi.spyOn(HTMLElement.prototype, 'clientHeight', 'get').mockReturnValue(height);
  vi.spyOn(HTMLElement.prototype, 'scrollWidth', 'get').mockImplementation(function widest(this: HTMLElement) {
    return this.style.overflowWrap === 'anywhere' ? width : Math.max(width, ...words(this));
  });
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function tall(this: HTMLElement) {
    let lines = 1;
    let used = 0;
    for (const word of words(this)) {
      if (used > 0 && used + word > width) {lines += 1; used = 0;}
      used += word + GLYPH * size(this);
      lines += Math.max(0, Math.ceil(word / width) - 1);
    }
    return Math.round(lines * LINE * size(this));
  });
  vi.stubGlobal('ResizeObserver', class {
    private readonly callback: () => void;
    public constructor(callback: () => void) { this.callback = callback; }
    public observe() { this.callback(); }
    public disconnect = vi.fn();
  });
}

const fitted = (text: string, authored: number, width: number) => {
  const { container } = render(
    <div className="dv-canvas--geometry"><section className="dv-text-box"><div style={{ fontSize: authored }}><FittedText content={text}>{text}</FittedText></div></section></div>,
  );
  const span = container.querySelector('span')!;
  const share = /^min\(100%, ([\d.]+)cqw\)$/.exec(span.style.fontSize)?.[1];
  return { size: Math.min(authored, Number(share) * width / 100), span };
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('text that is larger than its box', () => {
  it('takes the largest size that keeps every line and every word whole', () => {
    layout(561, 38);
    const title = fitted('CORPORATE SPEND SAMPLE PBIX YTD IT Spend Trend Analysis', 24, 561).size;
    expect(title).toBeGreaterThan(15.5);
    expect(title).toBeLessThan(18);
    layout(64, 34);
    const country = fitted('Germany', 16, 64).size;
    expect(country).toBeGreaterThan(14.9);
    expect(country * GLYPH * 'Germany'.length).toBeLessThanOrEqual(64);
  });

  it('keeps the chosen size when it fits, with the room left as the limit on paper', () => {
    layout(300, 40);
    const { size, span } = fitted('Overview', 16, 300);
    expect(size).toBe(16);
    expect(span.style.overflowWrap).toBe('normal');
  });

  it('breaks a word only when it is too long at the smallest size', () => {
    layout(64, 200);
    const { size, span } = fitted('https://example.com/a/very/long/address', 16, 64);
    expect(span.style.overflowWrap).toBe('anywhere');
    expect(size).toBeGreaterThan(9);
  });

  it('leaves phones alone', () => {
    layout(64, 34);
    vi.stubGlobal('matchMedia', () => ({ matches: true }));
    expect(fitted('Germany', 16, 64).span.style.fontSize).toBe('');
  });

  it('fits the label of a report button', () => {
    layout(64, 34);
    const { container } = render(<div style={{ fontSize: 16 }}><ReportActionButton action={{ kind: 'back' }} label="Germany" onActivate={vi.fn()} /></div>);
    expect(container.querySelector<HTMLElement>('button > span')!.style.fontSize).toMatch(/cqw\)$/);
  });
});
