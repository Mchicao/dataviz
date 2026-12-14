import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';

import {
  LANDING_CONCEPTS,
  LandingGallery,
  resolveLandingSelection,
} from '../src/landing/LandingPage';

describe('DataVIZ landing concept lab', () => {

  it('keeps the runtime as default, resolves direct concepts and sends invalid landing values to the gallery', () => {
    expect(resolveLandingSelection(null)).toBeNull();
    expect(resolveLandingSelection('sales')).toBe('sales');
    expect(resolveLandingSelection('steep')).toBe('steep');
    expect(resolveLandingSelection('journal')).toBe('journal');
    expect(resolveLandingSelection('1')).toBe(1);
    expect(resolveLandingSelection('10')).toBe(10);
    expect(resolveLandingSelection('gallery')).toBe('gallery');
    expect(resolveLandingSelection('0')).toBe('gallery');
    expect(resolveLandingSelection('11')).toBe('gallery');
    expect(resolveLandingSelection('not-a-concept')).toBe('gallery');
  });

  it('renders a gallery with a direct link to every concept', () => {
    const markup = renderToStaticMarkup(<LandingGallery />);
    for (const { id, name } of LANDING_CONCEPTS) {
      expect(markup).toContain(`href="?landing=${id}"`);
      expect(markup).toContain(`>${name}<`);
    }
  });
});
