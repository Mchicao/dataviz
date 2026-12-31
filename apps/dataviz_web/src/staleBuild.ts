import { hasUnsavedEdits } from './saas/unsavedEdits';

const entryOf = (page: Document): string | null | undefined => page.querySelector('script[type="module"][src]')?.getAttribute('src');

export function reloadStaleBuild(reload: () => void): () => void {
  let checking = false;
  const check = async () => {
    if (checking || hasUnsavedEdits()) {return;}
    checking = true;
    try {
      const response = await fetch('/index.html', { cache: 'no-store' });
      const deployed = response.ok ? entryOf(new DOMParser().parseFromString(await response.text(), 'text/html')) : undefined;
      if (deployed && deployed !== entryOf(document) && !hasUnsavedEdits()) {reload();}
    } catch {
      return;
    } finally {
      checking = false;
    }
  };
  const failed = () => { void check(); };
  window.addEventListener('vite:preloadError', failed);
  return () => window.removeEventListener('vite:preloadError', failed);
}
