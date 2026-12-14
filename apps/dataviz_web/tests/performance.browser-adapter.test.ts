import { afterEach, expect, test, vi } from 'vitest';
import { observeInteractions } from '../scripts/performance/browser.mjs';

afterEach(() => { document.body.replaceChildren(); vi.unstubAllGlobals(); });

test('does not confuse acknowledgment with fresh-data paint opportunities or synthetic with trusted input', () => {
  const callbacks = new Map<number, FrameRequestCallback>();
  let id = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => { callbacks.set(++id, callback); return id; });
  vi.stubGlobal('cancelAnimationFrame', (key: number) => { callbacks.delete(key); });
  vi.stubGlobal('PerformanceObserver', undefined);
  const frame = () => {
    const current = [...callbacks.values()];
    callbacks.clear();
    current.forEach((callback) => callback(performance.now()));
  };
  document.body.innerHTML = '<button>Filter</button>';
  let freshData = false;
  const flows = [{ name: 'filter', selector: 'button', acknowledged: () => true, dataReady: () => freshData }];
  const trusted = observeInteractions({ flows, workload: { synthetic: true } });
  document.querySelector('button')!.click();
  expect(trusted.report().flows[0].samples).toEqual([]);
  expect(callbacks.size).toBe(0);
  trusted.stop();

  const probe = observeInteractions({ flows, workload: { synthetic: true }, trustedOnly: false });
  document.querySelector('button')!.click();
  frame(); frame();
  expect(probe.report().flows[0].samples).toEqual([]);
  freshData = true;
  frame(); frame();
  const report = probe.report();
  expect(report.flows[0].samples).toHaveLength(1);
  expect(report.flows[0].samples[0].status).toBe('ready');
  expect(report.flows[0].samples[0].trusted).toBe(false);
  expect(report.flows[0].samples[0].dataReadyPaintOpportunityMs).toBeGreaterThanOrEqual(report.flows[0].samples[0].ackPaintOpportunityMs);
  expect(report.flows[0].accepted).toBe(false);
  expect(report.eventTimingSupported).toBe(false);
  probe.stop();
});
