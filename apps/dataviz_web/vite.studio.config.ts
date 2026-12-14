import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { resolve } from 'node:path';

export default defineConfig({
  base: '/',
  resolve: {
    alias: { './additionalVisuals': resolve(import.meta.dirname, 'src/visuals/base/deferredVisuals.tsx') },
  },
  build: {
    emptyOutDir: true,
    manifest: true,
    modulePreload: { polyfill: false },
    outDir: resolve(import.meta.dirname, 'dist/studio'),
    rolldownOptions: {
      output: {
        assetFileNames: 'assets/[name]-[hash][extname]',
        chunkFileNames: 'assets/[name]-[hash].js',
        comments: false,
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
