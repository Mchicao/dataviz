import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import { expect, test } from 'vitest';

import { libraryVisuals } from '../scripts/libraryVisuals';

test('library renderers keep their stylesheets in the host bundle and stay single-file renderers', async () => {
  const id = resolve(import.meta.dirname, '../src/app.tsx').replaceAll('\\', '/');
  const emitted: string[] = [];
  const transform = libraryVisuals().transform as (this: unknown, code: string, id: string) => Promise<string>;
  const code = await transform.call(
    { emitFile: ({ fileName }: { fileName: string }) => { emitted.push(fileName); } },
    await readFile(id, 'utf8'),
    id,
  );

  expect(code.startsWith('import "./visuals/advanced/bookmarks.css";import "./visuals/advanced/hierarchy.css";')).toBe(true);
  expect(emitted.map((file) => file.replace(/-[\w-]+\.js$/, '')).sort()).toEqual(['visuals/BookmarkManager', 'visuals/HierarchyNavigatorVisual', 'visuals/bookmarks']);
  expect(code).not.toContain("import('./report/bookmarks')");
  expect(code).not.toContain("import('./visuals/advanced/BookmarkManager')");
  expect(code).not.toContain("import('./visuals/advanced/HierarchyNavigatorVisual')");
  expect(code).toContain("import('./visuals/advanced/PageTooltip')");
});
