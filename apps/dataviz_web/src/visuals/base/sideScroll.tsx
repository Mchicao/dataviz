import React from 'react';
import { tr } from '../../uiText';
import './sideScroll.css';

interface SideRoom {
  readonly before: boolean;
  readonly after: boolean;
  readonly width: number;
}

const pixels = (value: string): number => Number(value.replace('px', '')) || 0;

export function useSideRoom(frame: React.RefObject<HTMLElement | null>): SideRoom | null {
  const [room, setRoom] = React.useState<SideRoom | null>(null);
  const measure = React.useCallback(() => {
    const element = frame.current;
    const hidden = element ? element.scrollWidth - element.clientWidth : 0;
    setRoom((current) => {
      if (!element || hidden <= 1) {return null;}
      const { paddingLeft, paddingRight } = getComputedStyle(element);
      const next = {
        after: element.scrollLeft < hidden - 1,
        before: element.scrollLeft > 1,
        width: element.clientWidth - pixels(paddingLeft) - pixels(paddingRight),
      };
      return current?.after === next.after && current.before === next.before && current.width === next.width ? current : next;
    });
  }, [frame]);
  React.useLayoutEffect(measure);
  React.useLayoutEffect(() => {
    const element = frame.current;
    if (!element) {return;}
    element.addEventListener('scroll', measure, { passive: true });
    const observer = typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(measure);
    observer?.observe(element);
    return () => {
      element.removeEventListener('scroll', measure);
      observer?.disconnect();
    };
  }, [frame, measure]);
  return room;
}

export function SideScroll({ children, frame, room }: {
  readonly children?: React.ReactNode; readonly frame: React.RefObject<HTMLElement | null>; readonly room: SideRoom;
}) {
  const move = (direction: number) => {
    const element = frame.current;
    if (element) {element.scrollLeft += direction * element.clientWidth * 0.8;}
  };
  return (
    <div className="dv-side-scroll" style={{ width: room.width }}>
      <span title={typeof children === 'string' ? children : undefined}>{children}</span>
      <button aria-disabled={!room.before} aria-label={tr('Ver columnas anteriores', 'Show previous columns')} onClick={() => move(-1)} type="button">‹</button>
      <button aria-disabled={!room.after} aria-label={tr('Ver más columnas', 'Show more columns')} onClick={() => move(1)} type="button">›</button>
    </div>
  );
}
