export type DemoLang = 'en' | 'es';

export function uiLang(): DemoLang {
  return typeof document !== 'undefined' && document.documentElement.lang.toLowerCase().startsWith('en') ? 'en' : 'es';
}

export function tr(es: string, en: string): string {
  return uiLang() === 'en' ? en : es;
}

export function counted(n: number, es: readonly [string, string], en: readonly [string, string]): string {
  return `${n} ${(uiLang() === 'en' ? en : es)[n === 1 ? 0 : 1]}`;
}

export function pageLabel(name: string): string {
  const number = /^(?:Page|Página) (\d+)$/.exec(name)?.[1];
  return number ? tr(`Página ${number}`, `Page ${number}`) : name;
}
