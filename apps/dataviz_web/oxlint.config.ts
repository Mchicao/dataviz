import gdp from '@gdp-ts/core/lint/oxlint';
import { defineConfig } from 'oxlint';
import antiSlop from 'ultracite/oxlint/anti-slop';
import core from 'ultracite/oxlint/core';
import react from 'ultracite/oxlint/react';
import vitest from 'ultracite/oxlint/vitest';

const gdpRules = gdp();

const baselineExceptions = {
  'func-style': 'off',
  'react/function-component-definition': 'off',
  'unicorn/filename-case': 'off',
  'sort-keys': 'off',
  'no-nested-ternary': 'off',
  'unicorn/no-array-for-each': 'off',
  'unicorn/numeric-separators-style': 'off',
  'prefer-destructuring': 'off',
  'unicorn/no-array-sort': 'off',
  'unicorn/prefer-structured-clone': 'off',
  'unicorn/prefer-type-error': 'off',
  'no-inline-comments': 'off',
  'jsdoc/check-tag-names': 'off',
  'no-plusplus': 'off',
  'require-unicode-regexp': 'off',
  'prefer-named-capture-group': 'off',
  'unicorn/prefer-at': 'off',
  'unicorn/prefer-set-has': 'off',
  'no-use-before-define': 'off',
  'complexity': 'off',
  'require-await': 'off',
  'typescript/no-non-null-assertion': 'off',
  'vitest/prefer-strict-equal': 'off',
  'vitest/prefer-to-be-truthy': 'off',
  'vitest/prefer-to-be-falsy': 'off',
  'vitest/max-expects': 'off',
  'vitest/require-top-level-describe': 'off',
  'vitest/require-mock-type-parameters': 'off',
  'jsx-a11y/prefer-tag-over-role': 'off',
  'jsx-a11y/no-redundant-roles': 'off',
};

const pendingReadoption = {
  'anti-slop/require-readable-spacing': 'off',
  'vitest/padding-around-after-each-blocks': 'off',
  'vitest/padding-around-before-each-blocks': 'off',
  'vitest/padding-around-describe-blocks': 'off',
  'vitest/padding-around-expect-groups': 'off',
  'promise/always-return': 'off',
  'unicorn/text-encoding-identifier-case': 'off',
  'vitest/prefer-describe-function-title': 'off',
  'unicorn/prefer-string-replace-all': 'off',
  'import/no-duplicates': 'off',
  'no-duplicate-imports': 'off',
  'no-shadow': 'off',
  'typescript/no-explicit-any': 'off',
  'promise/prefer-await-to-then': 'off',
  'no-unused-vars': 'off',
  'unicorn/no-array-reduce': 'off',
  'unicorn/consistent-function-scoping': 'off',
  'react/refs': 'off',
  'promise/avoid-new': 'off',
  'jsx-a11y/no-noninteractive-element-to-interactive-role': 'off',
  'react-hooks/exhaustive-deps': 'off',
  'no-control-regex': 'off',
  'no-bitwise': 'off',
  'react/no-unescaped-entities': 'off',
  'react/no-object-type-as-default-prop': 'off',
  'react/hook-use-state': 'off',
  'jsx-a11y/no-noninteractive-tabindex': 'off',
  'react/immutability': 'off',
  'import/no-named-as-default': 'off',
  'react/set-state-in-effect': 'off',
  'unicorn/import-style': 'off',
  'promise/prefer-await-to-callbacks': 'off',
  'unicorn/prefer-query-selector': 'off',
  'unicorn/no-await-expression-member': 'off',
  'jsx-a11y/no-noninteractive-element-interactions': 'off',
  'jsx-a11y/control-has-associated-label': 'off',
  'no-useless-return': 'off',
  'unicorn/prefer-response-static-json': 'off',
  'react/exhaustive-effect-dependencies': 'off',
  'import/no-cycle': 'off',
  'unicorn/no-array-reverse': 'off',
  'no-await-in-loop': 'off',
  'unicorn/prefer-code-point': 'off',
  'react/jsx-no-useless-fragment': 'off',
  'no-script-url': 'off',
  'react/memo-dependencies': 'off',
  'unicorn/prefer-spread': 'off',
  'unicorn/prefer-number-properties': 'off',
  'typescript/no-inferrable-types': 'off',
  'react/preserve-manual-memoization': 'off',
  'jsx-a11y/no-static-element-interactions': 'off',
  'jsx-a11y/click-events-have-key-events': 'off',
  'unicorn/prefer-logical-operator-over-ternary': 'off',
  'react/rule-suppression': 'off',
  'vitest/require-to-throw-message': 'off',
  'no-unreachable-loop': 'off',
  'typescript/no-dynamic-delete': 'off',
  'node/callback-return': 'off',
  'unicorn/no-object-as-default-parameter': 'off',
  'unicorn/no-lonely-if': 'off',
  'unicorn/prefer-export-from': 'off',
  'oxc/branches-sharing-code': 'off',
  'react/state-in-constructor': 'off',
  'no-unused-expressions': 'off',
  'vitest/no-conditional-expect': 'off',
} as const;

const antiSlopRules = Object.keys(antiSlop.rules ?? {}).map((rule) => [rule, 'error'] as const);

export default defineConfig({
  extends: [core, react, antiSlop],
  ignorePatterns: [...(core.ignorePatterns ?? [])],
  plugins: [...(core.plugins ?? []), 'vitest'],
  jsPlugins: [...antiSlop.jsPlugins, ...gdpRules.jsPlugins],
  overrides: [
    ...(vitest.overrides ?? []),
    { files: ['**'], rules: { ...baselineExceptions, ...pendingReadoption, ...Object.fromEntries(antiSlopRules.map(([r]) => [r, 'off'])) } },
    {
      files: ['src/runtime/**', 'src/proofs/**', 'src/security/**'],
      rules: {
        ...Object.fromEntries(antiSlopRules),
        'anti-slop/require-readable-spacing': 'off',
        'typescript/no-non-null-assertion': 'error',
        'eslint/no-redeclare': 'off',
        'typescript/no-empty-interface': 'off',
        'typescript/no-empty-object-type': 'off',
        'unicorn/throw-new-error': 'off',
      },
    },

    {
      files: ['src/authoring/types.ts', 'src/runtime/types.ts'],
      rules: {
        'anti-slop/no-unsafe-dictionary-type': 'off',
        'no-empty': 'off',
        'no-lone-blocks': 'off',
      },
    },
    {
      files: ['src/runtime/http.ts'],
      rules: {
        'anti-slop/no-unknown-returns': 'off',
        'anti-slop/no-runtime-typeof': 'off',
        'anti-slop/require-safety-comment-for-type-assertion': 'off',
        'no-empty-function': 'off',
      },
    },
    {
      files: ['src/runtime/client.ts'],
      rules: {
        'max-classes-per-file': 'off',
        'anti-slop/no-unknown-parameters': 'off',
      },
    },
    {
      files: ['src/runtime/interpreter.ts'],
      rules: {
        'anti-slop/no-unknown-parameters': 'off',
        'anti-slop/no-known-value-widening': 'off',
      },
    },
    {
      files: ['src/visuals/base/PackedBubblesVisual.tsx'],
      rules: { 'unicorn/prefer-math-trunc': 'off' },
    },
    {
      files: ['src/authoring/VisualAuthoringEditor.tsx'],
      rules: {
        'react/todo': 'off',
        'no-empty-function': 'off',
      },
    },
    {
      files: ['src/app.tsx'],
      rules: {
        'react/static-components': 'off',
        'react/use-memo': 'off',
      },
    },
    {
      files: ['tests/runtime_decoder_efficiency.test.ts'],
      rules: {
        'max-classes-per-file': 'off',
        'unicorn/throw-new-error': 'off',
      },
    },
    {
      files: ['tests/auth_bfcache.test.ts'],
      rules: {
        'no-empty-function': 'off',
      },
    },
    {
      files: ['src/demos/demoLang.ts', 'src/authoring/storage.ts', 'src/authoring/datasetStorage.ts', 'src/authoring/AgentPanel.tsx', 'src/report/bookmarks.ts', 'src/auth/controller.ts', 'src/saas/InvitationPage.tsx', 'src/demos/ClinicStudio.tsx'],
      rules: { 'no-empty': ['error', { allowEmptyCatch: true }] },
    },
    ...gdpRules.overrides,
  ],
});
