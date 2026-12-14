import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { cpus, platform, release } from 'node:os';
import { resolve } from 'node:path';
import { performance } from 'node:perf_hooks';

const records: Record<string, unknown>[] = [];
export const WARMUP = 5;
export const REPEATS = 30;

export function measure(name: string, workload: Record<string, unknown>, action: () => void, budgetMs = 100) {
  for (let i = 0; i < WARMUP; i++) { action(); }
  const durations = Array.from({ length: REPEATS }, () => {
    const start = performance.now();
    action();
    return performance.now() - start;
  }).sort((a, b) => a - b);
  const p95Ms = durations[Math.ceil(REPEATS * 0.95) - 1];
  const record = { name, workload, budgetMs, warmup: WARMUP, repeats: REPEATS, p50Ms: durations[Math.ceil(REPEATS * 0.5) - 1], p95Ms, maxMs: durations.at(-1), durationsMs: durations };
  records.push(record);
  console.info(`PERFORMANCE ${JSON.stringify(record)}`);
  return p95Ms;
}

export function saveMeasurements(scope: string) {
  if (!process.env.PERFORMANCE_OUTPUT_DIR) { return; }
  const sources = ['package.json', 'package-lock.json', 'vite.config.ts', 'src/app.tsx', 'src/interactions/engine.ts', 'src/authoring/preview.ts', 'src/authoring/modeling/evaluate.ts', 'src/authoring/versioning.ts', 'scripts/performance/workloads.ts', 'scripts/performance/measure.ts', 'scripts/performance/browser.mjs', 'tests/performance.compute.test.ts', 'tests/performance.viewer.test.tsx', 'tests/performance.browser-adapter.test.ts'];
  const report = {
    schemaVersion: '1.0', timestamp: new Date().toISOString(), scope,
    measurement: 'Warm synchronous CPU-path wall-clock or jsdom event-to-commit; NOT browser input-to-paint, network, load or hosted acceptance.',
    machine: { node: process.version, os: `${platform()} ${release()}`, cpu: cpus()[0]?.model, logicalCpus: cpus().length },
    sources: Object.fromEntries(sources.map((path) => [path, createHash('sha256').update(readFileSync(path)).digest('hex')])),
    records,
  };
  const directory = resolve(process.env.PERFORMANCE_OUTPUT_DIR);
  mkdirSync(directory, { recursive: true });
  writeFileSync(resolve(directory, `${scope}.json`), `${JSON.stringify(report, null, 2)}\n`);
}
