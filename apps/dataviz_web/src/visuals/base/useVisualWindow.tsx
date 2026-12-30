import { useLayoutEffect, useRef, useState } from 'react';
import type { InterpretedVisual } from '../../runtime/types';
import { columnForRef } from './data';
import { tr } from '../../uiText';
import type { VisualWindow } from './types';

export function useVisualWindow(first: InterpretedVisual, paging?: VisualWindow) {
  const [merged, setMerged] = useState<InterpretedVisual>();
  const [state, setState] = useState<'idle' | 'loading' | 'error' | 'done'>('idle');
  const pending = useRef<AbortController | null>(null);
  const container = useRef<HTMLElement | null>(null);
  const visual = merged ?? first;
  const count = Object.values(visual.roles).find((role) => Array.isArray(role.data))?.data;
  const length = Array.isArray(count) ? count.length : 0;
  const more = paging && state !== 'done' && (merged ? true : paging.hasMore ?? length === paging.limit);

  const firstColumn = Object.values(first.roles)[0]?.data;
  const shownColumn = useRef(firstColumn);
  useLayoutEffect(() => {
    setMerged(undefined);
    setState('idle');
    const sameRows = Array.isArray(firstColumn) && Array.isArray(shownColumn.current)
      && firstColumn.length === shownColumn.current.length
      && firstColumn.every((value, index) => value === (shownColumn.current as unknown[])[index]);
    shownColumn.current = firstColumn;
    if (container.current && !sameRows) {container.current.scrollTop = 0;}
    return () => {
      pending.current?.abort();
      pending.current = null;
    };
  }, [paging?.first, firstColumn]);

  async function next() {
    if (!paging || !more || pending.current) {return;}
    const controller = new AbortController();
    pending.current = controller;
    setState('loading');
    try {
      const { data, hasMore } = await paging.load(paging.spec, length, controller.signal);
      if (controller.signal.aborted) {return;}
      const roles = Object.fromEntries(Object.entries(visual.roles).map(([key, role]) => {
        const values = columnForRef(role.ref, data[role.ref]);
        if (values.length > paging.limit || (hasMore && !values.length)) {throw new Error('Invalid window size');}
        return [key, { ref: role.ref, data: columnForRef(role.ref, role.data).concat(values) }];
      }));
      setMerged({ ...visual, roles });
      setState(hasMore ? 'idle' : 'done');
    } catch {
      if (!controller.signal.aborted) {setState('error');}
    }
    if (pending.current === controller) {pending.current = null;}
  }

  const onScroll = (element: HTMLElement) => {
    container.current = element;
    if (more && state === 'idle' && element.scrollHeight - element.scrollTop - element.clientHeight < 120) {
      void next();
    }
  };
  const footer = more && <div role="status" style={{ paddingBlock: '0.35rem' }}>
    {state === 'loading' ? tr('Cargando filas…', 'Loading rows…') : <button type="button" onClick={() => {void next();}}>
      {state === 'error' ? tr('Reintentar carga de filas', 'Retry loading rows') : tr('Cargar más filas', 'Load more rows')}
    </button>}
  </div>;
  return { footer, loadMore: more ? () => {void next();} : undefined, onScroll, visual };
}
