export function observeInteractions({ flows, workload, trustedOnly = true }) {
  if (!flows.length || flows.some((flow) => !flow.name || !flow.selector || typeof flow.acknowledged !== 'function' || typeof flow.dataReady !== 'function')) {
    throw new Error('Each flow needs a name, selector, acknowledgment and exact fresh-data predicate.');
  }
  const samples = [];
  const eventTimings = [];
  const MAX_SAMPLES = 60;
  const TIMEOUT_MS = 10_000;
  let pending = null;
  let frame = 0;
  let eventObserver;
  const finish = (status) => {
    if (!pending) { return; }
    samples.push({ ...pending.result, status });
    if (samples.filter((sample) => sample.name === pending.result.name).length > MAX_SAMPLES) {
      samples.splice(samples.findIndex((sample) => sample.name === pending.result.name), 1);
    }
    pending = null;
    cancelAnimationFrame(frame);
  };
  const tick = () => {
    if (!pending) { return; }
    if (document.visibilityState !== 'visible') { finish('invalid-hidden-tab'); return; }
    const now = performance.now();
    if (now - pending.result.startTime > TIMEOUT_MS) { finish('timeout'); return; }
    try {
      for (const [predicate, field] of [['acknowledged', 'ackPaintOpportunityMs'], ['dataReady', 'dataReadyPaintOpportunityMs']]) {
        if (!pending.flow[predicate]()) { pending.observed[field] = false; continue; }
        if (pending.observed[field] && pending.result[field] === undefined) { pending.result[field] = now - pending.result.startTime; }
        pending.observed[field] = true;
      }
    } catch (error) {
      pending.result.error = String(error);
      finish('predicate-error');
      return;
    }
    if (pending.result.ackPaintOpportunityMs !== undefined && pending.result.dataReadyPaintOpportunityMs !== undefined) { finish('ready'); return; }
    frame = requestAnimationFrame(tick);
  };
  const events = [...new Set(flows.map((flow) => flow.event ?? 'click'))];
  const onInput = (event) => {
    if (trustedOnly && !event.isTrusted) { return; }
    const flow = flows.find((candidate) => (candidate.event ?? 'click') === event.type && event.target instanceof Element && event.target.closest(candidate.selector));
    if (!flow) { return; }
    if (pending) { finish('superseded'); }
    const now = performance.now();
    const timestampValid = event.timeStamp <= now && event.timeStamp >= now - TIMEOUT_MS;
    pending = { flow, observed: {}, result: {
      name: flow.name, trusted: event.isTrusted,
      startTime: timestampValid ? event.timeStamp : now,
      startClock: timestampValid ? 'event.timeStamp' : 'handler-performance.now (input delay unavailable)',
    } };
    frame = requestAnimationFrame(tick);
  };
  for (const type of events) { document.addEventListener(type, onInput, true); }
  if (globalThis.PerformanceObserver?.supportedEntryTypes.includes('event')) {
    eventObserver = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        eventTimings.push({ name: entry.name, startTime: entry.startTime, durationMs: entry.duration,
          inputDelayMs: entry.processingStart - entry.startTime, processingMs: entry.processingEnd - entry.processingStart, interactionId: entry.interactionId });
        if (eventTimings.length > 256) { eventTimings.shift(); }
      }
    });
    eventObserver.observe({ type: 'event', durationThreshold: 16 });
  }
  const onVisibility = () => { if (document.visibilityState !== 'visible') { finish('invalid-hidden-tab'); } };
  document.addEventListener('visibilitychange', onVisibility);
  const p95 = (values) => {
    const sorted = [...values].sort((a, b) => a - b);
    return sorted.length ? sorted[Math.ceil(sorted.length * 0.95) - 1] : null;
  };
  return {
    report: () => ({
      schemaVersion: '1.0', timestamp: new Date().toISOString(), workload,
      environment: { userAgent: navigator.userAgent, devicePixelRatio, viewport: [innerWidth, innerHeight], visibility: document.visibilityState },
      limits: { maxSamples: MAX_SAMPLES, timeoutMs: TIMEOUT_MS, warmup: 5, requiredMeasuredRepeats: 30, ackBudgetMs: 100, dataReadyBudgetMs: 200 },
      measurement: 'Visible browser input-to-paint-opportunity; Event Timing separately. Includes any data-ready network wait. NOT jsdom, physical paint proof, INP certification or hosted acceptance.',
      flows: flows.map((flow) => {
        const all = samples.filter((sample) => sample.name === flow.name);
        const measured = all.slice(5);
        const ready = measured.filter((sample) => sample.status === 'ready');
        const ackP95Ms = p95(ready.map((sample) => sample.ackPaintOpportunityMs));
        const dataReadyP95Ms = p95(ready.map((sample) => sample.dataReadyPaintOpportunityMs));
        return { name: flow.name, samples: all, measuredRepeats: measured.length, ackP95Ms, dataReadyP95Ms,
          accepted: measured.length >= 30 && measured.every((sample) => sample.status === 'ready' && sample.trusted && sample.startClock === 'event.timeStamp') && ackP95Ms < 100 && dataReadyP95Ms < 200 };
      }),
      eventTimingSupported: Boolean(eventObserver), eventTimings: [...eventTimings],
    }),
    stop: () => {
      finish('stopped');
      for (const type of events) { document.removeEventListener(type, onInput, true); }
      document.removeEventListener('visibilitychange', onVisibility);
      eventObserver?.disconnect();
    },
  };
}
