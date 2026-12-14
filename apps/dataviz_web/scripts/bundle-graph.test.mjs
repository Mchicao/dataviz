import assert from 'node:assert/strict';
import { bundleFiles } from './bundle-graph.mjs';

{
  const manifest = {
    entry: { file: 'entry.js', imports: ['shared'], dynamicImports: ['optional'] },
    route: { file: 'route.js', imports: ['registry', 'shared'] },
    registry: { file: 'chunks/renamed.js', imports: ['shared'] },
    shared: { file: 'chunks/common.js', imports: ['entry'] },
    mount: { file: 'chunks/history.js', imports: ['registry'] },
    optional: { file: 'chunks/on-click.js' },
  };
  assert.deepEqual(bundleFiles(manifest, ['entry', 'route', 'mount']), [
    'chunks/common.js', 'chunks/history.js', 'chunks/renamed.js', 'entry.js', 'route.js',
  ]);
}

assert.throws(() => bundleFiles({}, ['entry']), /no chunk for entry/);
assert.throws(() => bundleFiles({ entry: { file: 'entry.js', imports: ['missing'] } }, ['entry']), /missing/);
