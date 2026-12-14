import { resolve } from 'node:path';

import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react()],
  base: './',
  build: {
    outDir: 'dist-pages',
    rollupOptions: {
      input: resolve(import.meta.dirname, 'pages.html'),
    },
  },
});
