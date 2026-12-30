import { build } from 'vite';
import React from 'react';
import { expect, test } from 'vitest';
import { bundleFiles } from '../scripts/bundle-graph.mjs';
import { CANONICAL_CONTRACT_FIXTURE, runCanonicalContractSelfCheck } from '../src/authoring/types';

async function buildStudio() {
  const result = await build({ configFile: 'vite.studio.config.ts', logLevel: 'silent', build: { write: false } });
  if (Array.isArray(result) || !('output' in result)) {throw new Error('Expected one Studio build');}
  const manifestAsset = result.output.find((item) => item.fileName === '.vite/manifest.json');
  if (!manifestAsset || manifestAsset.type !== 'asset') {throw new Error('Studio build did not emit its manifest');}
  return { output: result.output, manifest: JSON.parse(String(manifestAsset.source)) };
}

let studioBuild: ReturnType<typeof buildStudio> | undefined;
const studio = () => (studioBuild ??= buildStudio());

test('route budgets include each startup stylesheet once, including styles in shared imports', () => {
  const manifest = {
    entry: { file: 'entry.js', css: ['entry.css'] },
    shell: { file: 'shell.js', css: ['shell.css', 'shared.css'], imports: ['shared'], dynamicImports: ['optional'] },
    viewer: { file: 'viewer.js', imports: ['shared'] },
    shared: { file: 'shared.js', css: ['shared.css'] },
    optional: { file: 'optional.js', css: ['optional.css'] },
  };

  expect(bundleFiles(manifest, ['entry', 'shell', 'viewer'])).toEqual([
    'entry.css', 'entry.js', 'shared.css', 'shared.js', 'shell.css', 'shell.js', 'viewer.js',
  ]);
});

test('the Studio production document links to hashed assets and every emitted JS and CSS is hashed', async () => {
  const { output } = await studio();
  const html = output.find((item) => item.fileName === 'index.html');
  if (!html || html.type !== 'asset') {throw new Error('Studio build did not emit its HTML document');}
  const references = [...String(html.source).matchAll(/(?:src|href)="\/([^"\s]+\.(?:js|css))"/g)].map((match) => match[1]);
  const assets = output.map((item) => item.fileName).filter((file) => /\.(?:js|css)$/.test(file));

  expect(references.some((file) => file.endsWith('.js'))).toBe(true);
  expect(references.some((file) => file.endsWith('.css'))).toBe(true);
  expect(assets).toEqual(expect.arrayContaining(references));
  for (const file of assets) {expect(file).toMatch(/^assets\/[^/]+-[A-Za-z0-9_-]{8}\.(?:js|css)$/);}
}, 20_000);

test('the canonical validation fixture runs in tests and stays out of the Studio build', async () => {
  runCanonicalContractSelfCheck();
  const { output } = await studio();
  for (const item of output) {
    if (item.type === 'chunk') {expect(item.code).not.toContain(CANONICAL_CONTRACT_FIXTURE.name);}
  }
}, 20_000);

test('the mounted production editor defers chart rendering, properties, CSV parsing, history views and the assistant', async () => {
  const { output, manifest } = await studio();
  const roots = ['index.html', 'src/authoring/AuthoringEntry.tsx', 'src/authoring/remoteHistory.tsx',
    'src/authoring/VisualAuthoringEditor.tsx', 'src/authoring/LocalProject.tsx'];
  const eagerFiles = new Set(bundleFiles(manifest, roots));
  const eagerModules = output.filter((item) => item.type === 'chunk' && eagerFiles.has(item.fileName))
    .flatMap((chunk) => Object.keys(chunk.modules).map((id) => id.replaceAll('\\', '/')));
  expect(eagerModules.filter((id) => /\/authoring\/(CanvasVisuals|VisualProperties|CustomVisualEditor|HistoryViews|FiltersPanel)\.tsx$|\/authoring\/(csv|preview|modeling\/evaluate)\.ts$/.test(id))).toEqual([]);
  expect(eagerModules.filter((id) => /\/(AgentPanel\.tsx|agent\.ts|DeferredAssistant\.tsx)$/.test(id))).toEqual([]);

  const assistantFile = manifest['src/authoring/DeferredAssistant.tsx']?.file;
  const assistantChunk = output.find((item) => item.type === 'chunk' && item.fileName === assistantFile);
  if (!assistantChunk || assistantChunk.type !== 'chunk') {throw new Error('Assistant must remain a supported deferred entry');}
  expect(Object.keys(assistantChunk.modules).some((id) => id.endsWith('/AgentPanel.tsx'))).toBe(true);
  expect(Object.keys(assistantChunk.modules).some((id) => id.endsWith('/agent.ts'))).toBe(true);
}, 20_000);

test('Studio consumption routes do not eagerly load identity, catalog or SaaS UI modules', async () => {
  const { output, manifest } = await studio();
  const remoteFiles = new Set(bundleFiles(manifest, ['index.html', 'src/ViewerEntry.tsx', 'src/saas/SaaSEntry.tsx']));
  const renderer = output.find((item) => item.type === 'chunk' && Object.keys(item.modules).some((id) => id.endsWith('/visuals/base/registry.tsx')));
  expect(renderer).toBeDefined();
  expect(remoteFiles.has(renderer!.fileName)).toBe(false);
  const viewerFiles = new Set(bundleFiles(manifest, [
    'index.html', 'src/ViewerEntry.tsx', 'src/authoring/LocalViewerEntry.tsx',
  ]));
  const viewerModules = output.filter((item) => item.type === 'chunk' && viewerFiles.has(item.fileName))
    .flatMap((chunk) => Object.keys(chunk.modules).map((id) => id.replaceAll('\\', '/')));
  expect(viewerModules.filter((id) => /\/src\/(auth|saas|workspaces)\//.test(id)
    && !id.endsWith('/saas/routes.ts'))).toEqual([]);
  expect(viewerModules.filter((id) => /\/node_modules\/(oidc-client-ts|jwt-decode)\//.test(id))).toEqual([]);
  expect(viewerModules.filter((id) => /\/(MapVisualAdvanced|AnalysisVisual|BookmarkManager|PageTooltip)\.tsx$|\/runtime\/(client|query|http)\.ts$/.test(id))).toEqual([]);
  const local = manifest['src/authoring/LocalViewerEntry.tsx'];
  const readers = local.dynamicImports.filter((key: string) => manifest[key].name !== 'presentationBridge');
  expect(readers).toContain('src/authoring/localRuntime.ts');
  const readFiles = new Set(bundleFiles(manifest, [
    ...readers, 'src/authoring/AuthoringEntry.tsx', 'src/authoring/remoteHistory.tsx',
  ]));
  const readModules = output.filter((item) => item.type === 'chunk' && readFiles.has(item.fileName))
    .flatMap((chunk) => Object.keys(chunk.modules).map((id) => id.replaceAll('\\', '/')));
  expect([...viewerModules, ...readModules].filter((id) => /\/(operations|presentationBridge|versioning|queryBody|slicedQuery)\.ts$/.test(id))).toEqual([]);
  expect(manifest['src/saas/SaaSEntry.tsx']?.isDynamicEntry).toBe(true);
}, 20_000);

test('the actual ES and UMD viewer libraries remain independent of identity and authoring UI', async () => {
  const result = await build({ configFile: 'vite.config.ts', logLevel: 'silent', build: { write: false } });
  const outputs = (Array.isArray(result) ? result : [result]).flatMap((build) => build.output);
  expect(outputs.some((output) => output.fileName === 'dataviz-web.es.js')).toBe(true);
  expect(outputs.some((output) => output.fileName === 'dataviz-web.umd.js')).toBe(true);
  const umd = outputs.find((output) => output.fileName === 'dataviz-web.umd.js');
  if (umd?.type !== 'chunk') {throw new Error('Missing UMD viewer');}
  const map = outputs.find((output) => output.fileName.startsWith('visuals/MapVisualAdvanced-'));
  if (map?.type !== 'asset') {throw new Error('Missing deferred map renderer');}
  expect(umd.code).toContain(`./${map.fileName}`);
  const factory = await import(`data:text/javascript;base64,${Buffer.from(map.source).toString('base64')}`);
  const MapViewStateContext = React.createContext(null);
  const renderer = factory.default(React, { MapViewStateContext });
  expect(renderer.MapViewStateContext).toBe(MapViewStateContext);
  expect(renderer.MapVisualAdvanced).toBeTypeOf('function');
  const images = outputs.find((output) => output.fileName.startsWith('visuals/ImageVisual-'));
  if (images?.type !== 'asset') {throw new Error('Missing deferred image renderer');}
  const imageFactory = await import(`data:text/javascript;base64,${Buffer.from(images.source).toString('base64')}`);
  const imageRenderer = imageFactory.default(React, { ImageClientContext: React.createContext({}) });
  expect(imageRenderer.ImageVisual).toBeTypeOf('function');
  expect(imageRenderer.PagePictureLayer).toBeTypeOf('function');
  const modules = outputs.filter((output) => output.type === 'chunk')
    .flatMap((chunk) => Object.keys(chunk.modules).map((id) => id.replaceAll('\\', '/')));
  expect(modules.filter((id) => /\/src\/(auth|saas|workspaces|authoring)\//.test(id))).toEqual([]);
  expect(modules.filter((id) => /\/node_modules\/(oidc-client-ts|jwt-decode)\//.test(id))).toEqual([]);
}, 20_000);
