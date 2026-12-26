import { tr } from '../uiText';
import './navigator.css';

export interface PageNavigatorProps {
  readonly current: string;
  readonly geometry?: Readonly<Record<string, number | string>>;
  readonly onSelect: (page: string) => void;
  readonly pages: readonly string[];
  readonly titleOf: (page: string) => string;
}

export default function PageNavigator({ current, geometry, onSelect, pages, titleOf }: PageNavigatorProps) {
  const wide = Number(geometry?.width ?? 0) > Number(geometry?.height ?? 0);
  return (
    <nav aria-label={tr('Navegador de páginas', 'Page navigator')} className="dv-page-navigator" style={{ flexDirection: wide ? 'row' : 'column' }}>
      {pages.map((page) => (
        <button aria-current={page === current ? 'page' : undefined} key={page} onClick={() => onSelect(page)} title={titleOf(page)} type="button">
          {titleOf(page)}
        </button>
      ))}
    </nav>
  );
}
