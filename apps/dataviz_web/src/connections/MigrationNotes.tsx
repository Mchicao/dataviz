import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import type { MigrationWarning } from './migrated';

type Note = MigrationWarning & { localized?: string };

export function Notes({ title, items, locale }: { title: string; items: Note[]; locale: ConnectionsLocale }) {
  const copy = connectionCopy(locale).migrated;
  if (items.length === 0) { return null; }
  const messages = new Map<string, Note[]>();
  for (const item of items) { messages.set(item.code, [...messages.get(item.code) ?? [], item]); }
  return <section className="dv-migrated" aria-label={title}>
    <h4>{title}</h4>
    <ul>{[...messages].map(([code, details]) => {
      const translated = details.flatMap((item) => item.localized ? [item.localized] : []);
      const original = details.filter((item) => !item.localized);
      const list = <ul lang="en">{original.map(({ message }) => <li key={message}>{message}</li>)}</ul>;
      return <li key={code}><strong>{copy.warningKinds[code] ?? copy.otherWarning}</strong>
        {translated.length > 0 && <ul lang={locale}>{translated.map((message) => <li key={message}>{message}</li>)}</ul>}
        {original.length > 0 && (locale === 'en' ? list : <details><summary>{copy.warningDetails}</summary>{list}</details>)}</li>;
    })}</ul>
  </section>;
}

export function MigrationNotes({ warnings, advice = [], locale }: {
  warnings: MigrationWarning[]; advice?: MigrationWarning[]; locale: ConnectionsLocale;
}) {
  const copy = connectionCopy(locale).migrated;
  return <>
    <Notes title={copy.warnings} items={warnings} locale={locale} />
    <Notes title={copy.advice} items={advice} locale={locale} />
  </>;
}
