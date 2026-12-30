import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { expect, test } from 'vitest';

import { libraryVisuals } from '../scripts/libraryVisuals';

async function transformLibraryModule(path: string) {
  const id = resolve(import.meta.dirname, path).replaceAll('\\', '/');
  const emitted: string[] = [];
  const transform = libraryVisuals().transform as (this: unknown, code: string, id: string) => Promise<string>;
  const code = await transform.call(
    { emitFile: ({ fileName }: { fileName: string }) => { emitted.push(fileName); } },
    await readFile(id, 'utf8'),
    id,
  );

  return { code, files: emitted.map((file) => file.replace(/-[\w-]+\.js$/, '')).sort() };
}

test('library renderers keep their stylesheets in the host bundle and stay single-file renderers', async () => {
  const { code, files } = await transformLibraryModule('../src/app.tsx');
  expect(code.startsWith('import "./visuals/advanced/bookmarks.css";import "./visuals/advanced/hierarchy.css";')).toBe(true);
  expect(code).toContain('import "./visuals/advanced/pageTooltip.css";');
  expect(code).toContain('import "./report/navigator.css";');
  expect(files).toEqual([
    'visuals/BookmarkManager', 'visuals/HierarchyNavigatorVisual', 'visuals/PageTooltip',
    'visuals/ReportNavigator', 'visuals/bookmarkSession', 'visuals/markRules', 'visuals/toggledFocus',
  ]);
  expect(code).toContain('.default(React, { renderPlan: defaultRenderer.renderPlan })');
  expect(code).not.toContain("import('./report/ReportNavigator')");
  expect(code).not.toContain("import('./report/bookmarkSession')");
  expect(code).not.toContain("import('./visuals/advanced/BookmarkManager')");
  expect(code).not.toContain("import('./visuals/advanced/HierarchyNavigatorVisual')");
  expect(code).not.toContain("import('./visuals/advanced/PageTooltip')");
});

test('the library keeps the initial runtime client and defers query and analysis operations', async () => {
  const { code, files } = await transformLibraryModule('../src/runtime/deferred.ts');
  expect(files).toEqual(['visuals/analysisClient', 'visuals/query']);
  expect(code).toContain("import('./client')");
  expect(code).not.toContain("import('./query')");
  expect(code).not.toContain("import('../visuals/advanced/analysisClient')");
});
