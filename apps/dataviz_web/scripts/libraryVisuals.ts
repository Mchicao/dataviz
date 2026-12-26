import { basename, dirname, relative, resolve } from 'node:path';
import { build } from 'vite';
import type { Plugin } from 'vite';

export function libraryVisuals(): Plugin {
  return {
    name: 'dataviz-library-visuals',
    apply: 'build',
    enforce: 'pre',
    async transform(code, id) {
      const visuals = id.endsWith('/visuals/base/deferredVisuals.tsx');
      if (!visuals && !id.endsWith('/src/app.tsx')) {return;}
      const imports = [...code.matchAll(/import\('([^']+)'\)/g)]
        .filter(([, path]) => visuals || ['./report/bookmarks', './visuals/advanced/BookmarkManager', './visuals/advanced/HierarchyNavigatorVisual'].includes(path));
      const renderers = await Promise.all(imports.map(async ([expression, path]) => {
        const result = await build({
          configFile: false,
          logLevel: 'silent',
          oxc: { jsx: { runtime: 'classic' } },
          build: {
            write: false,
            copyPublicDir: false,
            lib: { entry: resolve(dirname(id), path), formats: ['iife'], name: 'renderer' },
            rolldownOptions: {
              external: ['react', './mapViewState'],
              output: {
                comments: false,
                exports: 'named',
                globals: (dependency) => {
                  if (dependency === 'react') {return 'React';}
                  if (basename(dependency) === 'mapViewState') {return 'mapState';}
                  throw new Error(`Unexpected renderer dependency: ${dependency}`);
                },
                entryFileNames: 'visuals/[name]-[hash].js',
              },
            },
          },
        });
        const compiled = Array.isArray(result) ? result[0] : result;
        const chunks = 'output' in compiled ? compiled.output.filter((item) => item.type === 'chunk') : [];
        const assets = 'output' in compiled ? compiled.output.filter((item) => item.type === 'asset') : [];
        if (chunks.length !== 1 || assets.some((asset) => !asset.fileName.endsWith('.css'))) {
          throw new Error(`Expected a single renderer for ${basename(path)}`);
        }
        const [chunk] = chunks;
        const styles = chunk.moduleIds.filter((moduleId) => moduleId.endsWith('.css'));
        if (assets.length > 0 && styles.length === 0) {
          throw new Error(`Expected stylesheet sources for ${basename(path)}`);
        }
        this.emitFile({ type: 'asset', fileName: chunk.fileName,
          source: `export default function(React,mapState){${chunk.code}\nreturn renderer}` });
        return { expression, file: chunk.fileName, styles };
      }));
      const source = renderers.reduce((text, { expression, file }) =>
        text.replace(expression, `loadRenderer('./${file}')`), code);
      const styles = [...new Set(renderers.flatMap((renderer) => renderer.styles))]
        .map((style) => `import ${JSON.stringify(`./${relative(dirname(id), style).replaceAll('\\', '/')}`)};`);
      return `${styles.join('')}${visuals ? "import * as mapState from '../advanced/mapViewState';" : ''}
        const loadRenderer = async (url) => (await import(url)).default(React${visuals ? ', mapState' : ''});
        ${source}`;
    },
  };
}
