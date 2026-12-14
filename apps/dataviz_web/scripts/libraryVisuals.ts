import { basename, dirname, resolve } from 'node:path';
import { build } from 'vite';
import type { Plugin } from 'vite';

export function libraryVisuals(): Plugin {
  return {
    name: 'dataviz-library-visuals',
    apply: 'build',
    enforce: 'pre',
    async transform(code, id) {
      if (!id.endsWith('/visuals/base/deferredVisuals.tsx')) {return;}
      const imports = [...code.matchAll(/import\('([^']+)'\)/g)];
      const renderers = await Promise.all(imports.map(async ([expression, path]) => {
        const result = await build({
          configFile: false,
          logLevel: 'silent',
          oxc: { jsx: { runtime: 'classic' } },
          build: {
            write: false,
            copyPublicDir: false,
            lib: { entry: resolve(dirname(id), `${path}.tsx`), formats: ['iife'], name: 'renderer' },
            rolldownOptions: {
              external: ['react', './mapViewState'],
              output: {
                comments: false,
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
        if (!('output' in compiled) || compiled.output.length !== 1 || compiled.output[0].type !== 'chunk') {
          throw new Error(`Expected a single renderer for ${basename(path)}`);
        }
        const chunk = compiled.output[0];
        this.emitFile({ type: 'asset', fileName: chunk.fileName,
          source: `export default function(React,mapState){${chunk.code}\nreturn renderer}` });
        return { expression, file: chunk.fileName };
      }));
      const source = renderers.reduce((text, { expression, file }) =>
        text.replace(expression, `loadRenderer('./${file}')`), code);
      return `import * as mapState from '../advanced/mapViewState';
        const loadRenderer = async (url) => (await import(url)).default(React, mapState);
        ${source}`;
    },
  };
}
