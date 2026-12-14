import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { resolve } from 'node:path';
import { libraryVisuals } from './scripts/libraryVisuals.ts';

const domTests = [
  'tests/agent_connection.test.tsx',
  'tests/analysis_proposal_ui.test.tsx',
  'tests/analysis_ui.test.tsx',
  'tests/app.test.tsx',
  'tests/assistant_collapse.test.tsx',
  'tests/auth_bfcache.test.ts',
  'tests/auth_ui.test.tsx',
  'tests/authoring_connections_runtime.test.tsx',
  'tests/authoring_context_menu.test.tsx',
  'tests/authoring_csv_ui.test.tsx',
  'tests/authoring_data_search.test.tsx',
  'tests/authoring_entry_layout.test.tsx',
  'tests/authoring_filters_panes.test.tsx',
  'tests/authoring_inspector_wells.test.tsx',
  'tests/authoring_interaction.test.tsx',
  'tests/authoring_keyboard.test.tsx',
  'tests/authoring_move.test.tsx',
  'tests/authoring_permissions.test.tsx',
  'tests/authoring_remote_history.test.tsx',
  'tests/authoring_resize.test.tsx',
  'tests/authoring_shell_pbi.test.tsx',
  'tests/authoring_studio.test.tsx',
  'tests/bundle_assistant_boundary.test.tsx',
  'tests/calculated_column_dependencies.test.tsx',
  'tests/calculated_columns.test.tsx',
  'tests/cartesian-density.test.tsx',
  'tests/cartesian_null_category.test.tsx',
  'tests/clinic_studio.test.tsx',
  'tests/connections.test.tsx',
  'tests/credential_warning.test.tsx',
  'tests/custom_visual_render.test.tsx',
  'tests/dashboard_zoom.test.tsx',
  'tests/dataset_storage.test.ts',
  'tests/demo_preservation.test.tsx',
  'tests/filters_typed_operands.test.tsx',
  'tests/hierarchy-navigator.test.tsx',
  'tests/migration_showcase_entry.test.tsx',
  'tests/migration_showcase_interaction.test.tsx',
  'tests/modeling_authoring.test.tsx',
  'tests/modeling_pending.test.tsx',
  'tests/motion_ui.test.tsx',
  'tests/navigation.test.tsx',
  'tests/performance.browser-adapter.test.ts',
  'tests/performance.viewer.test.tsx',
  'tests/postgres_connections.test.tsx',
  'tests/publication_actions.test.tsx',
  'tests/publication_review.test.tsx',
  'tests/refresh_schedules.test.tsx',
  'tests/report_consumption.test.tsx',
  'tests/saas_shell.test.tsx',
  'tests/studio_recovery.test.tsx',
  'tests/undo_labels.test.tsx',
  'tests/viewer_page_switch_efficiency.test.tsx',
  'tests/visual_kinds_extended.test.tsx',
  'tests/workspaces.test.tsx',
  'src/**/*.test.{ts,tsx}',
];

export default defineConfig(({ command }) => ({
  resolve: command === 'build' ? {
    alias: { './additionalVisuals': resolve(import.meta.dirname, 'src/visuals/base/deferredVisuals.tsx') },
  } : undefined,
  plugins: [react({ jsxRuntime: command === 'build' ? 'classic' : 'automatic' }), libraryVisuals()],
  build: {
    lib: {
      entry: resolve(import.meta.dirname, 'src/viewer-main.tsx'),
      fileName: (format) => `dataviz-web.${format}.js`,
      name: 'DataVIZWeb',
    },
    rolldownOptions: {
      external: ['react', 'react-dom', 'react-dom/client'],
      output: {
        comments: false,
        globals: {
          react: 'React',
          'react-dom': 'ReactDOM',
          'react-dom/client': 'ReactDOM',
        },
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
  server: {
    host: true,
    port: 3000,
    proxy: {
      '/api/assistant': 'http://127.0.0.1:8766',
      '/api': 'http://127.0.0.1:8765',
    },
  },
  test: {
    projects: [
      {
        test: {
          name: 'dom',
          environment: 'jsdom',
          globals: true,
          include: domTests,
        },
      },
      {
        test: {
          name: 'node',
          environment: 'node',
          globals: true,
          include: ['tests/**/*.test.{ts,tsx}', '../../tests/e2e/web/**/*.test.{ts,tsx}'],
          exclude: domTests,
        },
      },
    ],
  },
}));
