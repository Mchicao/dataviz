import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { resolve } from 'node:path';
import { libraryVisuals } from './scripts/libraryVisuals.ts';

const domTests = [
  'tests/a11y_keyboard_aria.test.tsx',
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
  'tests/authoring_interaction_rules.test.tsx',
  'tests/authoring_keyboard.test.tsx',
  'tests/authoring_move.test.tsx',
  'tests/authoring_permissions.test.tsx',
  'tests/authoring_remote_history.test.tsx',
  'tests/authoring_remote_pages.test.tsx',
  'tests/authoring_resize.test.tsx',
  'tests/authoring_save_queue.test.tsx',
  'tests/authoring_shell_pbi.test.tsx',
  'tests/authoring_studio.test.tsx',
  'tests/bar_label_room.test.tsx',
  'tests/bundle_assistant_boundary.test.tsx',
  'tests/bundle_and_lazy_visuals.test.tsx',
  'tests/calculated_column_dependencies.test.tsx',
  'tests/calculated_columns.test.tsx',
  'tests/cartesian-density.test.tsx',
  'tests/cartesian_null_category.test.tsx',
  'tests/clinic_studio.test.tsx',
  'tests/connections.test.tsx',
  'tests/data_preparation.test.tsx',
  'tests/custom_visual_render.test.tsx',
  'tests/dashboard_images.test.tsx',
  'tests/dashboard_embed.test.tsx',
  'tests/dashboard_zoom.test.tsx',
  'tests/dataset_storage.test.ts',
  'tests/demo_preservation.test.tsx',
  'tests/filters_typed_operands.test.tsx',
  'tests/hierarchy-navigator.test.tsx',
  'tests/import_dashboard.test.tsx',
  'tests/knowledge_panel.test.tsx',
  'tests/mark_actions.test.tsx',
  'tests/migrated_sources.test.tsx',
  'tests/migration_showcase_entry.test.tsx',
  'tests/migration_showcase_interaction.test.tsx',
  'tests/mobile_authoring.test.tsx',
  'tests/modeling_authoring.test.tsx',
  'tests/modeling_pending.test.tsx',
  'tests/motion_ui.test.tsx',
  'tests/navigation.test.tsx',
  'tests/page_pictures.test.tsx',
  'tests/performance.browser-adapter.test.ts',
  'tests/performance.viewer.test.tsx',
  'tests/postgres_connections.test.tsx',
  'tests/power_bi_download.test.tsx',
  'tests/convert_tableau.test.tsx',
  'tests/publication_actions.test.tsx',
  'tests/publication_review.test.tsx',
  'tests/refresh_schedules.test.tsx',
  'tests/report_consumption.test.tsx',
  'tests/saas_shell.test.tsx',
  'tests/skeleton_progressive_loading.test.tsx',
  'tests/slicer_exclusive_range.test.tsx',
  'tests/staged_uploads.test.tsx',
  'tests/studio_recovery.test.tsx',
  'tests/undo_labels.test.tsx',
  'tests/upload_link.test.tsx',
  'tests/viewer_page_switch_efficiency.test.tsx',
  'tests/new_visual_kinds.test.tsx',
  'tests/visual_review_fixes.test.tsx',
  'tests/visual_kinds_extended.test.tsx',
  'tests/workspaces.test.tsx',
  'src/**/*.test.{ts,tsx}',
];

const isolatedDomTests = [
  'tests/auth_bfcache.test.ts',
  'tests/saas_shell.test.tsx',
];

const performanceTests = [
  'tests/performance.compute.test.ts',
  'tests/performance.viewer.test.tsx',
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
          setupFiles: ['tests/fixtures/domSetup.ts'],
          pool: 'vmThreads',
          vmMemoryLimit: '1GB',
          globals: true,
          include: domTests,
          exclude: [...isolatedDomTests, ...performanceTests],
        },
      },
      {
        test: {
          name: 'dom-isolated',
          environment: 'jsdom',
          setupFiles: ['tests/fixtures/domSetup.ts'],
          pool: 'threads',
          globals: true,
          include: isolatedDomTests,
        },
      },
      {
        test: {
          name: 'node',
          environment: 'node',
          pool: 'threads',
          globals: true,
          include: ['tests/**/*.test.{ts,tsx}', '../../tests/e2e/web/**/*.test.{ts,tsx}'],
          exclude: [...domTests, ...performanceTests],
        },
      },
      {
        test: {
          name: 'performance',
          environment: 'jsdom',
          setupFiles: ['tests/fixtures/domSetup.ts'],
          pool: 'threads',
          fileParallelism: false,
          sequence: { groupOrder: 1 },
          globals: true,
          include: performanceTests,
        },
      },
    ],
  },
}));
