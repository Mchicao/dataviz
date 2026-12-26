import { useEffect, useState } from 'react';
import type { DemoLang } from './uiText';

export type { DemoLang } from './uiText';

const STORAGE_KEY = 'dataviz-demo-lang';
const EVENT_KEY = 'dataviz-demo-lang-change';

export function getDemoLang(): DemoLang {
  if (typeof window === 'undefined') {return 'en';}
  try {
    const urlLang = new URLSearchParams(window.location.search).get('lang');
    if (urlLang === 'es' || urlLang === 'en') {return urlLang;}
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === 'es' || stored === 'en') {return stored;}
  } catch {return 'en';}
  return 'en';
}

function persistDemoLang(lang: DemoLang): void {
  try {
    localStorage.setItem(STORAGE_KEY, lang);
  } catch {return;}
}

export function setDemoLang(lang: DemoLang): void {
  if (typeof window !== 'undefined') {
    document.documentElement.lang = lang;
    persistDemoLang(lang);
    window.dispatchEvent(new CustomEvent(EVENT_KEY, { detail: lang }));
  }
}

export function useDemoLang(): [DemoLang, (lang: DemoLang) => void] {
  const [lang, setLang] = useState<DemoLang>(() => getDemoLang());

  useEffect(() => {
    const handler = (e: Event) => {
      setLang((e as CustomEvent<DemoLang>).detail);
    };
    window.addEventListener(EVENT_KEY, handler);
    return () => window.removeEventListener(EVENT_KEY, handler);
  }, []);

  const update = (next: DemoLang) => {
    setDemoLang(next);
    setLang(next);
  };

  return [lang, update];
}

export const LOADING_TEXT = { en: 'Loading DataVIZ…', es: 'Cargando DataVIZ…' } as const;
