const CONTROL = 'button, a[href], input, select, textarea, summary, [tabindex]';
const REGION = '[role="group"], [role="toolbar"], nav, section, article, [role="dialog"], main';

function park(region: HTMLElement): boolean {
  if (!region.hasAttribute('tabindex')) {
    region.tabIndex = -1;
    region.addEventListener('blur', () => region.removeAttribute('tabindex'), { once: true });
  }
  region.focus({ preventScroll: true });
  return document.activeElement === region;
}

export function keepFocusInside(root: HTMLElement): () => void {
  let last: HTMLElement | null = null;
  let regions: HTMLElement[] = [];
  let parked: HTMLElement | undefined;
  const track = (event: Event) => {
    const control = event.target instanceof Element ? event.target.closest<HTMLElement>(CONTROL) : null;
    if (control && control === parked) {return;}
    parked = undefined;
    last = control && root.contains(control) ? control : null;
    regions = [];
    for (let node = last?.parentElement; node && root.contains(node); node = node.parentElement) {
      if (node === root || node.matches(REGION)) {regions.push(node);}
    }
  };
  const restore = () => {
    if (!last) {return;}
    const usable = last.isConnected && !last.matches(':disabled');
    const { activeElement } = document;
    if (!usable && (activeElement === last || activeElement === document.body)) {
      parked = regions.find((region) => {
        if (!region.isConnected) {return false;}
        parked = region;
        return park(region);
      });
    } else if (usable && parked && activeElement === parked) {
      last.focus({ preventScroll: true });
    }
  };
  const observer = new MutationObserver(restore);
  observer.observe(root, { attributeFilter: ['disabled'], childList: true, subtree: true });
  document.addEventListener('focusin', track);
  document.addEventListener('pointerdown', track);
  return () => {
    observer.disconnect();
    document.removeEventListener('focusin', track);
    document.removeEventListener('pointerdown', track);
  };
}
