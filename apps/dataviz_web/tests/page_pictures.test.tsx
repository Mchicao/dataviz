import React from 'react';
import { cleanup, fireEvent, render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { App } from '../src/app';
import { AuthoringCanvas } from '../src/authoring/AuthoringCanvas';
import { presentationFromIR, presentationToIR, updatePresentationIRFromSnapshot } from '../src/authoring/presentationBridge';
import { createSeedModel, createVisual } from '../src/authoring/seed';
import { createPresentation } from '../src/authoring/versioning';
import { backdrops } from '../src/visuals/base/surfaceContrast';
import { pagePicture, pictureSurface } from '../src/visuals/base/pagePicture';

const digest = 'b'.repeat(64);
const mime = 'image/png';
const endpoint = '/api/versions/v1/runtime';
const image = { alt: '', content_type: mime, fit: 'cover', opacity: 0.4, sha256: digest };
const heading = {
  geometry: { height: 72, width: 640, x: 320, y: 36 }, kind: 'text_box', name: 'heading', page: 'p', title: 'Heading',
  properties: { background_color: 'transparent', text_color: '#FFFFFF' },
};
const plan = (metadata: object) => ({ schema_version: '2.1.0', metadata: { pbi_backgrounds: true, page_backgrounds: { p: '#FFFFFF' }, ...metadata }, visuals: [heading] });
const pictured = { page_images: { p: { ...image, height: 720, width: 1280 } } };

const serve = (metadata: object, hasPicture = true) => vi.fn(async (url: string) => (url.includes('/images/')
  ? { ok: hasPicture, status: hasPicture ? 200 : 404, statusText: '', json: async () => ({}), blob: async () => new Blob(['png'], { type: mime }) }
  : { ok: true, status: 200, statusText: 'OK', json: async () => ({ plan: plan(metadata), results: { schema_version: '2.0.0', visuals: {} } }), blob: async () => new Blob() }));

async function view(fetchImpl: ReturnType<typeof serve>) {
  const { container } = render(<App endpoint={endpoint} fetchImpl={fetchImpl} />);
  const article = await waitFor(() => {
    const found = container.querySelector<HTMLElement>('[data-visual="heading"]');
    expect(found).not.toBeNull();
    return found!;
  });
  return { article, canvas: container.querySelector<HTMLElement>('.dv-canvas')!, picture: () => container.querySelector<HTMLImageElement>('.dv-page-picture') };
}

beforeEach(() => {
  const OriginalURL = URL;
  vi.stubGlobal('URL', class extends OriginalURL {
    static createObjectURL = () => 'blob:page';
    static revokeObjectURL = vi.fn();
  });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test('draws the page picture behind the visuals over the whole page and keeps the color of the author', async () => {
  const fetchImpl = serve(pictured);
  const { article, canvas, picture } = await view(fetchImpl);
  await waitFor(() => expect(picture()).not.toBeNull());
  expect(fetchImpl).toHaveBeenCalledWith(`/api/versions/v1/images/${digest}`, expect.anything());
  expect(canvas.firstElementChild).toBe(picture());
  expect(picture()!.style).toMatchObject({ height: '100%', left: '0%', objectFit: 'cover', opacity: '0.4', top: '0%', width: '100%' });
  expect(canvas.style.aspectRatio).toBe('1280 / 720');
  expect(article.style).toMatchObject({ height: '10%', left: '25%', top: '5%', width: '50%' });
  expect(article.style.getPropertyValue('--pbi-color')).toBe('#FFFFFF');

  fireEvent.error(picture()!);
  await waitFor(() => expect(article.style.getPropertyValue('--pbi-color')).toBe(''));
  expect(picture()).toBeNull();
  expect(canvas.style.aspectRatio).toBe('640 / 72');
});

test('a page without a readable picture stays as it was', async () => {
  const plain = await view(serve({}));
  const before = plain.canvas.outerHTML;
  expect(plain.article.style.getPropertyValue('--pbi-color')).toBe('');
  cleanup();
  const broken = await view(serve(pictured, false));
  await waitFor(() => expect(broken.canvas.outerHTML).toBe(before));
  cleanup();
  const unmarked = serve({ ...pictured, pbi_backgrounds: undefined });
  await view(unmarked);
  expect(unmarked.mock.calls.some(([url]) => url.includes('/images/'))).toBe(false);
});

test('a page picture is an unknown surface until an opaque visual covers it', () => {
  const rect = { height: 100, left: 0, top: 0, width: 100 };
  const page = pictureSurface(pagePicture({ ...image, height: 720, width: 1280 })!);
  const known = (...surfaces: Parameters<typeof backdrops>[0]) => backdrops(surfaces).get('text')?.known;
  const text = { background: 'transparent', id: 'text', rect };
  expect(known(page, text)).toBe(false);
  expect(known(page, { background: '#123456', id: 'panel', rect }, text)).toBe(true);
  expect(known(text)).toBe(true);
});

test('automatic text follows the picture under it, not the page behind the picture', () => {
  const rect = { height: 100, left: 0, top: 0, width: 100 };
  const spec = pagePicture({ ...image, height: 720, width: 1280 })!;
  const color = (state: Parameters<typeof pictureSurface>[1]) => backdrops(
    [pictureSurface(spec, state), { background: 'transparent', id: 'text', rect }], '#3b3a39',
  ).get('text');
  const colors = vi.fn(() => '#ffffff');
  expect(color({ colors, sha256: digest })).toEqual({ color: '#ffffff', known: false });
  expect(colors).toHaveBeenCalledWith(rect, '#3b3a39');
  expect(color({ colors, sha256: 'other' })).toEqual({ color: '#3b3a39', known: false });
});

function importedPage() {
  const visual = { ...createVisual('text_box', 0), id: 'heading' };
  const ir = presentationToIR(createPresentation([visual]), 'doc');
  ir.metadata = { pbi_backgrounds: true };
  ir.pages[0].properties = { image, page_id: 'canvas' };
  return ir;
}

test('the editor draws the picture and keeps it when the page is saved', async () => {
  const ir = importedPage();
  const presentation = presentationFromIR(ir);
  expect(presentation.canvas.picture).toEqual(image);
  const noop = vi.fn();
  const { container } = render(<AuthoringCanvas canEdit dataset={null} images={{ endpoint, fetchImpl: serve({}) }} model={createSeedModel()}
    onAdd={noop} onDeselect={noop} onMove={noop} onResize={noop} onSelect={noop} onToggleVisualMenu={noop} onVisualContextMenu={noop} onZoomChange={noop}
    pageId="canvas" presentation={presentation} proposalPreview={false} selectedId={null} viewportRef={React.createRef()} zoom={100} />);
  await waitFor(() => expect(container.querySelector('.dv-page-picture')).not.toBeNull());
  expect(container.querySelector('.dv-authoring-canvas')!.firstElementChild).toBe(container.querySelector('.dv-page-picture'));
  expect(container.querySelector<HTMLElement>('.dv-page-picture')!.style).toMatchObject({ objectFit: 'cover', opacity: '0.4' });

  const moved = { ...presentation, visuals: presentation.visuals.map((item) => ({ ...item, geometry: { ...item.geometry, x: 40 } })) };
  const saved = updatePresentationIRFromSnapshot(ir, moved, 'doc');
  expect(saved.pages[0].properties).toEqual({ image, page_id: 'canvas' });
  expect(saved.pages[0].visuals[0].geometry.x).toBe(40);
  delete ir.metadata;
  expect(presentationFromIR(ir).canvas).not.toHaveProperty('picture');
});
