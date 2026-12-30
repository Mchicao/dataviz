import { expect, test } from 'vitest';

import examples from '../../../rust/render-plan/tests/fixtures/visual_properties.json';
import { validateCanonicalVisual } from '../src/authoring/types';

test.each(examples)('the editor opens every property that the server accepts on a $intent', (example) => {
  expect(() => validateCanonicalVisual(example)).not.toThrow();
});
