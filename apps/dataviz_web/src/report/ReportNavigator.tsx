import React from 'react';
import { tr } from '../uiText';
import './navigator.css';

export interface NavigatorChoice {
  readonly active: boolean;
  readonly key: string;
  readonly label: string;
  readonly onSelect: () => void;
}

export default function ReportNavigator({ bookmarks, choices, geometry }: {
  readonly bookmarks: boolean; readonly choices: readonly NavigatorChoice[]; readonly geometry?: Readonly<Record<string, number | string>>;
}): React.JSX.Element {
  if (bookmarks && choices.length === 0) {
    const message = tr('Los marcadores del original no se convirtieron.', 'The original bookmarks were not converted.');
    return <section className="dv-visual-data-unavailable" role="note"><p title={message}><span>{message}</span></p></section>;
  }
  const wide = Number(geometry?.width ?? 0) > Number(geometry?.height ?? 0);
  return (
    <nav aria-label={bookmarks ? tr('Navegador de marcadores', 'Bookmark navigator') : tr('Navegador de páginas', 'Page navigator')} className="dv-page-navigator" style={{ flexDirection: wide ? 'row' : 'column' }}>
      {choices.map(({ active, key, label, onSelect }) => (
        <button aria-current={!bookmarks && active ? 'page' : undefined} aria-pressed={bookmarks ? active : undefined} key={key} onClick={onSelect} title={label} type="button">{label}</button>
      ))}
    </nav>
  );
}
