import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';
import type { MigrationWarning } from './migrated';

function Notes({ title, items, locale }: { title: string; items: MigrationWarning[]; locale: ConnectionsLocale }) {
  const copy = connectionCopy(locale).migrated;
  if (items.length === 0) { return null; }
  const messages = new Map<string, string[]>();
  for (const item of items) { messages.set(item.code, [...messages.get(item.code) ?? [], item.message]); }
  return <section className="dv-migrated" aria-label={title}>
    <h4>{title}</h4>
    <ul>{[...messages].map(([code, details]) => {
      const list = <ul lang="en">{details.map((message) => <li key={message}>{message}</li>)}</ul>;
      return <li key={code}><strong>{copy.warningKinds[code] ?? copy.otherWarning}</strong>
        {locale === 'en' ? list : <details><summary>{copy.warningDetails}</summary>{list}</details>}</li>;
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
