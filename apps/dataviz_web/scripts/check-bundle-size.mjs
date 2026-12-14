import { readFile } from 'node:fs/promises';
import { gzipSync } from 'node:zlib';
import { bundleFiles } from './bundle-graph.mjs';

const studioDir = new URL('../dist/studio/', import.meta.url);
const manifest = JSON.parse(await readFile(new URL('.vite/manifest.json', studioDir), 'utf8'));

const budgets = [
  { file: 'dist/dataviz-web.es.js', gzip: 77 * 1024, raw: 290 * 1024 },
  { file: 'dist/dataviz-web.umd.js', gzip: 69 * 1024, raw: 224 * 1024 },
  { file: `dist/studio/${manifest['index.html'].file}`, gzip: 70 * 1024, raw: 260 * 1024 },
];

const routeBudgets = [
  {
    roots: ['index.html', 'src/authoring/AuthoringEntry.tsx', 'src/authoring/remoteHistory.tsx'],
    gzip: 100 * 1024,
    label: 'DataVIZ Studio authoring route',
    raw: 320 * 1024,
  },
  {
    roots: ['index.html', 'src/ViewerEntry.tsx'],
    gzip: 125 * 1024,
    label: 'DataVIZ Studio viewer route',
    raw: 380 * 1024,
  },
  {
    roots: ['index.html', 'src/ViewerEntry.tsx', 'src/authoring/LocalViewerEntry.tsx'],
    gzip: 125 * 1024,
    label: 'DataVIZ Studio local viewer route',
    raw: 380 * 1024,
  },
  {
    roots: ['index.html', 'src/saas/SaaSEntry.tsx'],
    gzip: 125 * 1024,
    label: 'DataVIZ SaaS shell',
    raw: 380 * 1024,
  },
  {
    roots: ['index.html', 'src/saas/SaaSEntry.tsx', 'src/ViewerEntry.tsx'],
    gzip: 125 * 1024,
    label: 'DataVIZ SaaS viewer route',
    raw: 380 * 1024,
  },
];

const kib = (bytes) => `${(bytes / 1024).toFixed(2)} KiB`;
let exceeded = false;

for (const budget of budgets) {
  const content = await readFile(new URL(`../${budget.file}`, import.meta.url));
  const sizes = { gzip: gzipSync(content).byteLength, raw: content.byteLength };
  const failures = Object.entries(sizes)
    .filter(([kind, size]) => size > budget[kind])
    .map(([kind, size]) => `${kind} ${kib(size)} > ${kib(budget[kind])}`);

  console.log(
    `${budget.file}: raw ${kib(sizes.raw)} / ${kib(budget.raw)}, `
      + `gzip ${kib(sizes.gzip)} / ${kib(budget.gzip)}`,
  );
  if (failures.length > 0) {
    exceeded = true;
    console.error(`Bundle budget exceeded: ${failures.join(', ')}`);
  }
}

for (const budget of routeBudgets) {
  const routeFiles = ['index.html', ...bundleFiles(manifest, budget.roots)]
    .map((file) => new URL(file, studioDir));
  const contents = await Promise.all(routeFiles.map((file) => readFile(file)));
  const sizes = {
    gzip: contents.reduce((total, content) => total + gzipSync(content).byteLength, 0),
    raw: contents.reduce((total, content) => total + content.byteLength, 0),
  };
  const failures = Object.entries(sizes)
    .filter(([kind, size]) => size > budget[kind])
    .map(([kind, size]) => `${kind} ${kib(size)} > ${kib(budget[kind])}`);

  console.log(
    `${budget.label}: raw ${kib(sizes.raw)} / ${kib(budget.raw)}, `
      + `gzip ${kib(sizes.gzip)} / ${kib(budget.gzip)}`,
  );
  if (failures.length > 0) {
    exceeded = true;
    console.error(`Route budget exceeded: ${failures.join(', ')}`);
  }
}

if (exceeded) {process.exitCode = 1;}
