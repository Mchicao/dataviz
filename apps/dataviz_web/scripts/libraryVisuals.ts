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
      const runtime = id.endsWith('/src/runtime/deferred.ts');
      if (!runtime && !visuals && !id.endsWith('/src/app.tsx')) {return;}
      const imports = [...code.matchAll(/import\('([^']+)'\)/g)]
        .filter(([, path]) => visuals || (runtime ? ['./query', '../visuals/advanced/analysisClient'].includes(path) : [
          './interactions/markRules', './report/bookmarkSession', './report/toggledFocus', './report/ReportNavigator',
          './visuals/advanced/BookmarkManager', './visuals/advanced/HierarchyNavigatorVisual', './visuals/advanced/PageTooltip',
        ].includes(path)));
      const external = runtime ? ['./queryRuntime', '../../runtime/queryRuntime']
        : visuals ? ['react', './mapViewState', './imageClient'] : ['react', '../base/registry'];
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
              external,
              output: {
                comments: false,
                exports: 'named',
                globals: (dependency) => {
                  if (dependency === 'react') {return 'React';}
                  if (['mapViewState', 'imageClient', 'registry', 'queryRuntime'].includes(basename(dependency))) {return 'shared';}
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
          source: `export default function(React,shared){${chunk.code}\nreturn renderer}` });
        return { expression, file: chunk.fileName, styles };
      }));
      const source = renderers.reduce((text, { expression, file }) =>
        text.replace(expression, `loadRenderer('./${file}')`), code);
      const styles = [...new Set(renderers.flatMap((renderer) => renderer.styles))]
        .map((style) => `import ${JSON.stringify(`./${relative(dirname(id), style).replaceAll('\\', '/')}`)};`);
      if (runtime) {
        return `import * as shared from './queryRuntime';
          const loadRenderer = async (url) => (await import(url)).default(undefined, shared);
          ${source}`;
      }
      return `${styles.join('')}${visuals ? "import { MapViewStateContext } from '../advanced/mapViewState'; import { ImageClientContext } from './imageClient';" : ''}
        const loadRenderer = async (url) => (await import(url)).default(React, ${visuals ? '{ MapViewStateContext, ImageClientContext }' : '{ renderPlan: defaultRenderer.renderPlan }'});
        ${source}`;
    },
  };
}
