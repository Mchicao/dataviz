import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { reloadStaleBuild } from './staleBuild';

const page = (entry: string) => `<!doctype html><html><head><script type="module" crossorigin src="/assets/${entry}.js"></script></head></html>`;
let stop = () => {};
const reload = vi.fn();

beforeEach(() => {
  reload.mockReset();
  document.head.innerHTML = '<script type="module" src="/assets/old.js"></script>';
  stop = reloadStaleBuild(reload);
});
afterEach(() => { stop(); document.head.innerHTML = ''; vi.unstubAllGlobals(); });

async function failImport(answer: () => Promise<Response>) {
  const fetchPage = vi.fn(answer);
  vi.stubGlobal('fetch', fetchPage);
  window.dispatchEvent(new Event('vite:preloadError', { cancelable: true }));
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  return fetchPage;
}

test('a missing file of a replaced build reloads the page', async () => {
  await failImport(async () => new Response(page('new')));
  expect(reload).toHaveBeenCalledOnce();
});

test.each<[string, () => Promise<Response>]>([
  ['the build is still the deployed one', async () => new Response(page('old'))],
  ['the server fails', async () => new Response(page('new'), { status: 503 })],
  ['the network is down', async () => { throw new TypeError('Failed to fetch'); }],
  ['the answer is not the app', async () => new Response('maintenance')],
])('the page stays when %s', async (_, answer) => {
  const fetchPage = await failImport(answer);
  expect(fetchPage).toHaveBeenCalledOnce();
  expect(reload).not.toHaveBeenCalled();
});

test('unsaved edits are never discarded', async () => {
  const warn = (event: Event) => event.preventDefault();
  window.addEventListener('beforeunload', warn);
  try {
    const fetchPage = await failImport(async () => new Response(page('new')));
    expect(fetchPage).not.toHaveBeenCalled();
    expect(reload).not.toHaveBeenCalled();
  } finally {
    window.removeEventListener('beforeunload', warn);
  }
});
