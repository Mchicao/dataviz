import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { resolve } from 'node:path';

export default defineConfig({
  base: '/',
  resolve: {
    alias: {
      './additionalVisuals': resolve(import.meta.dirname, 'src/visuals/base/deferredVisuals.tsx'),
      './report/rendererSource': resolve(import.meta.dirname, 'src/report/deferredRenderer.ts'),
    },
  },
  build: {
    emptyOutDir: true,
    manifest: true,
    modulePreload: { polyfill: false },
    outDir: resolve(import.meta.dirname, 'dist/studio'),
    rolldownOptions: {
      output: {
        assetFileNames: 'assets/[name]-[hash][extname]',
        chunkFileNames: 'assets/c-[hash].js',
        comments: false,
        codeSplitting: {
          groups: [
            { name: 'guards', test: /src[\\/]visuals[\\/]base[\\/]guards\.ts$/, priority: 4 },
            { name: 'shared', test: /node_modules[\\/](?:react|react-dom|scheduler)[\\/]|uiText\.ts$|vite\/preload-helper/, priority: 3 },
            { name: 'skeleton', test: /src[\\/]skeleton[\\/](?:ViewerSkeleton\.tsx|base\.css)$/, priority: 2 },
            { name: 'model', test: /src[\\/](?:runtime|interactions)[\\/]types/, priority: 2 },
            { name: 'viewer', test: /src[\\/]app\.tsx$/, priority: 1 },
            { name: 'renderer', test: /src[\\/]report[\\/]renderer\.ts$/, priority: 0 },
          ],
        },
        entryFileNames: 'assets/dataviz-studio-[hash].js',
        minify: {
          codegen: true,
          compress: true,
          mangle: {
            toplevel: true,
          },
        },
      },
    },
  },
  plugins: [react()],
});
