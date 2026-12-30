import React from 'react';
import type { AxisRangeLook, InterpretedRole, InterpretedVisual, Scalar } from '../../runtime/types';
import { columnForRef, dateText, formatAxisValue, formatScalar } from './data';
import { FALLBACK_PLOT, useMeasuredSize } from './measuredSize';
import { markTooltip } from './markTooltip';
import { displayTitle } from './title';
import { tr, uiLang } from '../../uiText';

export { FALLBACK_PLOT, tr, uiLang, useMeasuredSize };

export const AXIS_TEXT = 'var(--dv-axis-text, #6b7784)';
export const GRID_COLOR = 'var(--dv-grid, #e2e7ec)';
export const ACCENT_COLOR = 'var(--dv-accent, #4e79a7)';

export function typeScaleFor(width: number, height: number): number {
  return Math.min(1.25, Math.max(0.9, Math.min(width / FALLBACK_PLOT.width, height / FALLBACK_PLOT.height)));
}

const HEADING_LINE = 1.35;
const headingFont = (typeScale: number): number => Math.max(11, 13 * typeScale);
const frameGap = (typeScale: number): number => Math.max(4, Math.round(5 * typeScale));

export function visualSid(name: string): string {
  return `dv-${name.replaceAll(/[^a-zA-Z0-9_-]/g, '_')}`;
}

export function useVisualMeta(visual: { name: string; title: string | null }) {
  const frame = useMeasuredSize();
  const focusCarry = React.useRef<{ hadFocus: boolean; node: HTMLElement | null }>({ hadFocus: false, node: null });
  const ref = React.useCallback((node: HTMLElement | null) => {
    const previous = focusCarry.current.node;
    if (node === null && previous?.contains(document.activeElement)) {
      focusCarry.current.hadFocus = true;
    } else if (node && focusCarry.current.hadFocus) {
      focusCarry.current.hadFocus = false;
      if (document.activeElement === document.body) {
        parkContainer(node.querySelector('svg, [role="group"], [role="grid"], table') ?? node);
      }
    }
    focusCarry.current.node = node;
    frame.ref(node);
  }, [frame.ref]);
  const typeScale = typeScaleFor(frame.width, frame.height);
  const heading = frame.measured ? headingFont(typeScale) * HEADING_LINE + frameGap(typeScale) : 0;
  return {
    height: Math.max(24, frame.height - heading),
    ref,
    sid: visualSid(visual.name),
    title: displayTitle(visual.title ?? '', visual.name),
    typeScale,
    width: frame.width,
  };
}

export function roleByNames(
  roles: Record<string, InterpretedRole>,
  names: readonly string[],
  prefix?: string,
): InterpretedRole | undefined {
  for (const name of names) {
    const role = roles[name];
    if (role && (!prefix || role.ref.startsWith(prefix))) {return role;}
  }
  return undefined;
}

export function roleColumn(role: InterpretedRole | undefined): Scalar[] {
  return role ? columnForRef(role.ref, role.data) : [];
}

export interface SelectAttrsOptions {
  readonly key?: string;
  readonly pressed?: boolean;
  readonly rawLabel?: boolean;
  readonly selected?: boolean;
  readonly x?: number;
  readonly y?: number;
}

export function selectAttrs(
  onSelect: (() => void) | undefined,
  label: Scalar,
  options?: SelectAttrsOptions,
): Record<string, unknown> {
  if (!onSelect) {return {};}
  const text = String(label);
  return {
    'aria-label': options?.rawLabel ? text : `${tr('Seleccionar', 'Select')} ${text}`,
    ...(options?.pressed !== undefined && { 'aria-pressed': options.pressed }),
    'data-dv-mark': options?.key ?? text,
    ...(options?.selected && { 'data-dv-selected': 'true' }),
    ...(options?.x !== undefined && { 'data-dv-x': options.x }),
    ...(options?.y !== undefined && { 'data-dv-y': options.y }),
    onClick: onSelect,
    onKeyDown: (e: React.KeyboardEvent) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        if (!e.repeat) {onSelect();}
      }
    },
    role: 'button',
    style: { cursor: 'pointer' },
    tabIndex: 0,
  };
}

type MarkElement = HTMLElement | SVGElement;

const SVG_NS = 'http://www.w3.org/2000/svg';
const NAV_KEYS = new Set(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End']);

function markList(container: Element): MarkElement[] {
  return [...container.querySelectorAll<MarkElement>('[data-dv-mark]')];
}

function markIdentity(marks: readonly MarkElement[], mark: MarkElement): [string, number] {
  const key = mark.dataset.dvMark ?? '';
  let occ = 0;
  for (const item of marks) {
    if (item === mark) {break;}
    if (item.dataset.dvMark === key) {occ += 1;}
  }
  return [key, occ];
}

function findByIdentity(marks: readonly MarkElement[], key: string | null, occ: number): MarkElement | undefined {
  if (key === null) {return undefined;}
  const matches = marks.filter((mark) => mark.dataset.dvMark === key);
  return matches[occ] ?? matches[0];
}

function preferredMark(marks: readonly MarkElement[], lastKey: string | null, lastOcc: number): MarkElement | undefined {
  const last = findByIdentity(marks, lastKey, lastOcc);
  return (last?.dataset.dvSelected === 'true' ? last : undefined)
    ?? marks.find((mark) => mark.dataset.dvSelected === 'true')
    ?? last
    ?? marks[0];
}

function setRovingTabIndex(marks: readonly MarkElement[], active: MarkElement | undefined): void {
  for (const mark of marks) {
    const next = mark === active ? '0' : '-1';
    if (mark.getAttribute('tabindex') !== next) {
      mark.setAttribute('tabindex', next);
    }
  }
}

function focusElement(element: Element): void {
  (element as HTMLElement).focus({ preventScroll: true });
}

function stickyHeaderBottom(container: Element, target: Element, frameTop: number): number {
  const thead = container.querySelector('thead');
  if (!thead || thead.contains(target)) {return frameTop;}
  let bottom = frameTop;
  const measure = (element: Element) => {
    if (getComputedStyle(element).position === 'sticky') {
      bottom = Math.max(bottom, element.getBoundingClientRect().bottom);
    }
  };
  measure(thead);
  for (const cell of thead.querySelectorAll('th')) {measure(cell);}
  return bottom;
}

function revealInScrollFrame(target: Element, container: Element, scroller: HTMLElement): void {
  const frameRect = scroller.getBoundingClientRect();
  const targetRect = target.getBoundingClientRect();
  if (frameRect.height > 0 && targetRect.height > 0) {
    const scaleY = scroller.offsetHeight > 0 ? frameRect.height / scroller.offsetHeight : 1;
    const viewTop = frameRect.top + scroller.clientTop * scaleY;
    const viewBottom = scroller.clientHeight > 0 ? viewTop + scroller.clientHeight * scaleY : frameRect.bottom;
    const topLimit = stickyHeaderBottom(container, target, viewTop);
    if (targetRect.top < topLimit) {
      scroller.scrollTop = Math.max(0, scroller.scrollTop - Math.ceil((topLimit - targetRect.top) / scaleY - 1e-6));
    } else if (targetRect.bottom > viewBottom) {
      scroller.scrollTop += Math.ceil((targetRect.bottom - viewBottom) / scaleY - 1e-6);
    }
  } else if (typeof (target as HTMLElement).scrollIntoView === 'function') {
    (target as HTMLElement).scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }
  if (frameRect.width > 0 && targetRect.width > 0) {
    const scaleX = scroller.offsetWidth > 0 ? frameRect.width / scroller.offsetWidth : 1;
    const viewLeft = frameRect.left + scroller.clientLeft * scaleX;
    const viewRight = scroller.clientWidth > 0 ? viewLeft + scroller.clientWidth * scaleX : frameRect.right;
    if (targetRect.left < viewLeft) {
      scroller.scrollLeft = Math.max(0, scroller.scrollLeft - Math.ceil((viewLeft - targetRect.left) / scaleX - 1e-6));
    } else if (targetRect.right > viewRight) {
      scroller.scrollLeft += Math.ceil((targetRect.right - viewRight) / scaleX - 1e-6);
    }
  }
}

function parkContainer(container: Element): void {
  if (!container.hasAttribute('tabindex')) {
    container.setAttribute('tabindex', '-1');
    container.addEventListener('blur', () => container.removeAttribute('tabindex'), { once: true });
  }
  focusElement(container);
}

interface GridCoord {
  readonly mark: MarkElement;
  readonly x: number;
  readonly xEnd: number;
  readonly y: number;
}

function gridCoords(marks: readonly MarkElement[]): GridCoord[] | null {
  const coords: GridCoord[] = [];
  for (const mark of marks) {
    const x = mark.dataset.dvX;
    const y = mark.dataset.dvY;
    if (x === undefined || y === undefined) {return null;}
    const start = Number(x);
    const span = Math.max(1, (mark as HTMLTableCellElement).colSpan || 1);
    coords.push({ mark, x: start, xEnd: start + span - 1, y: Number(y) });
  }
  return coords;
}

function spanGap(a: { x: number; xEnd: number }, b: { x: number; xEnd: number }): number {
  return a.xEnd < b.x ? b.x - a.xEnd : b.xEnd < a.x ? a.x - b.xEnd : 0;
}

function nearestMark(
  marks: readonly MarkElement[],
  lastIndex: number,
  lastCoord: { x: number; xEnd: number; y: number } | null,
  lastY: number | null,
): MarkElement | undefined {
  if (marks.length === 0) {return undefined;}
  if (lastCoord) {
    const coords = gridCoords(marks);
    if (coords) {
      return [...coords].sort((a, b) => (
        Math.abs(a.y - lastCoord.y) - Math.abs(b.y - lastCoord.y)
        || spanGap(a, lastCoord) - spanGap(b, lastCoord)
        || Math.abs(a.x - lastCoord.x) - Math.abs(b.x - lastCoord.x)
      ))[0]?.mark;
    }
  }
  if (lastY !== null) {
    let best: MarkElement | undefined;
    let bestDist = Number.POSITIVE_INFINITY;
    for (const mark of marks) {
      const y = mark.dataset.dvY;
      if (y === undefined) {best = undefined; break;}
      const dist = Math.abs(Number(y) - lastY);
      if (dist < bestDist) {
        bestDist = dist;
        best = mark;
      }
    }
    if (best) {return best;}
  }
  return marks[Math.max(0, Math.min(marks.length - 1, lastIndex))];
}

function nextInGrid(
  grid: readonly GridCoord[],
  here: { x: number; xEnd: number; y: number },
  key: string,
  ctrlKey: boolean,
  rowHomeEnd: boolean,
): MarkElement | undefined {
  if (key === 'Home') {
    if (ctrlKey || !rowHomeEnd) {return grid[0]?.mark;}
    return grid.filter((item) => item.y === here.y).sort((a, b) => a.x - b.x)[0]?.mark;
  }
  if (key === 'End') {
    if (ctrlKey || !rowHomeEnd) {return grid[grid.length - 1]?.mark;}
    return grid.filter((item) => item.y === here.y).sort((a, b) => b.x - a.x)[0]?.mark;
  }
  if (key === 'ArrowLeft' || key === 'ArrowRight') {
    const dir = key === 'ArrowRight' ? 1 : -1;
    return grid
      .filter((item) => item.y === here.y && (item.x - here.x) * dir > 0)
      .sort((a, b) => (a.x - b.x) * dir)[0]?.mark;
  }
  if (key === 'ArrowUp' || key === 'ArrowDown') {
    const dir = key === 'ArrowDown' ? 1 : -1;
    return grid
      .filter((item) => spanGap(item, here) === 0 && (item.y - here.y) * dir > 0)
      .sort((a, b) => (a.y - b.y) * dir || Math.abs(a.x - here.x) - Math.abs(b.x - here.x))[0]?.mark
      ?? grid
        .filter((item) => (item.y - here.y) * dir > 0)
        .sort((a, b) => (a.y - b.y) * dir || spanGap(a, here) - spanGap(b, here) || Math.abs(a.x - here.x) - Math.abs(b.x - here.x))[0]?.mark;
  }
  return undefined;
}

function nextMark(
  marks: readonly MarkElement[],
  current: MarkElement,
  key: string,
  ctrlKey: boolean,
  isTable: boolean,
): MarkElement | undefined {
  const index = marks.indexOf(current);
  if (index === -1 || marks.length === 0) {return undefined;}
  const coords = gridCoords(marks);
  const is2d = coords !== null && (isTable || (
    new Set(coords.map((coord) => coord.x)).size > 1
    && new Set(coords.map((coord) => coord.y)).size > 1
  ));
  if (is2d) {
    return nextInGrid(coords, coords[index], key, ctrlKey, isTable);
  }
  if (key === 'Home') {return marks[0];}
  if (key === 'End') {return marks[marks.length - 1];}
  const delta = key === 'ArrowRight' || key === 'ArrowDown' ? 1 : -1;
  return marks[Math.max(0, Math.min(marks.length - 1, index + delta))];
}

export interface ChartMarksOptions {
  readonly defaultRole?: string;
  readonly descId?: string;
  readonly hint?: string;
  readonly hintId: string;
  readonly label?: string;
  readonly labelId?: string;
  readonly onEdge?: (direction: 'up' | 'down' | 'home' | 'end') => boolean;
  readonly scrollRef?: React.RefObject<HTMLElement | null>;
}

export function useChartMarks(ref: React.RefObject<Element | null>, options: ChartMarksOptions): void {
  const { defaultRole, descId, hint, hintId, label, labelId, onEdge, scrollRef } = options;
  const latest = React.useRef<{ onEdge?: ChartMarksOptions['onEdge']; scrollRef?: ChartMarksOptions['scrollRef'] }>({});
  latest.current = { onEdge, scrollRef };
  const state = React.useRef<{
    activeMark: MarkElement | null;
    hadFocus: boolean;
    hintNode: Element | null;
    lastCoord: { x: number; xEnd: number; y: number } | null;
    lastIndex: number;
    lastKey: string | null;
    lastOcc: number;
    lastY: number | null;
    lostMark: MarkElement | null;
    pending: { ctrlKey: boolean; from?: { x: number; xEnd: number; y: number }; key: string } | null;
  }>({ activeMark: null, hadFocus: false, hintNode: null, lastCoord: null, lastIndex: 0, lastKey: null, lastOcc: 0, lastY: null, lostMark: null, pending: null });
  const bound = React.useRef<{ cleanup: () => void; listen: Element; node: Element } | null>(null);

  React.useLayoutEffect(() => {
    const container = ref.current;
    const listenNode = (scrollRef?.current && container && scrollRef.current.contains(container) ? scrollRef.current : container) ?? null;
    if (bound.current && (bound.current.node !== container || bound.current.listen !== listenNode)) {
      bound.current.cleanup();
      bound.current = null;
      if (state.current.hintNode && (!container || !container.parentElement?.contains(state.current.hintNode))) {
        state.current.hintNode.remove();
        state.current.hintNode = null;
      }
    }
    if (!container || !listenNode) {return;}
    const isTable = container.tagName === 'TABLE';
    const recordFocus = (marks: readonly MarkElement[], mark: MarkElement) => {
      const [key, occ] = markIdentity(marks, mark);
      const index = marks.indexOf(mark);
      const x = mark.dataset.dvX;
      const y = mark.dataset.dvY;
      const lastCoord = x !== undefined && y !== undefined
        ? { x: Number(x), xEnd: Number(x) + Math.max(1, (mark as HTMLTableCellElement).colSpan || 1) - 1, y: Number(y) }
        : null;
      state.current = {
        ...state.current,
        activeMark: mark,
        hadFocus: true,
        lastCoord,
        lastIndex: index === -1 ? state.current.lastIndex : index,
        lastKey: key,
        lastOcc: occ,
        lastY: y === undefined ? null : Number(y),
        lostMark: null,
        pending: null,
      };
    };

    if (!bound.current) {
      const onFocusIn = (event: Event) => {
        const raw = event.target instanceof Element ? event.target : null;
        const closest = raw?.closest<MarkElement>('[data-dv-mark]') ?? null;
        if (closest && container.contains(closest) && (raw === closest || !raw?.closest('a,button,input,select,textarea'))) {
          const marks = markList(container);
          recordFocus(marks, closest);
          setRovingTabIndex(marks, closest);
        } else if (event.target === container) {
          state.current.hadFocus = true;
          state.current.lostMark = null;
        }
      };

      const onFocusOut = (event: Event) => {
        const next = (event as FocusEvent).relatedTarget as Node | null;
        if (next && container.contains(next)) {return;}
        if (!next && (state.current.pending || (state.current.activeMark && !state.current.activeMark.isConnected))) {return;}
        const departing = next ? null : state.current.activeMark;
        state.current.hadFocus = false;
        state.current.activeMark = null;
        state.current.lostMark = departing;
        if (next) {state.current.pending = null;}
        if (departing) {
          queueMicrotask(() => {
            if (state.current.lostMark === departing && departing.isConnected) {
              state.current.lostMark = null;
              state.current.pending = null;
            }
          });
        }
        const marks = markList(container);
        setRovingTabIndex(marks, preferredMark(marks, state.current.lastKey, state.current.lastOcc));
      };

      const onKeyDown = (event: Event) => {
        const keyboard = event as KeyboardEvent;
        if (!NAV_KEYS.has(keyboard.key) || keyboard.altKey || keyboard.metaKey) {return;}
        if (keyboard.ctrlKey && keyboard.key !== 'Home' && keyboard.key !== 'End') {return;}
        const marks = markList(container);
        if (marks.length === 0) {return;}
        const raw = keyboard.target instanceof Element ? keyboard.target : null;
        const closest = raw?.closest<MarkElement>('[data-dv-mark]') ?? null;
        const mark = closest && container.contains(closest)
          && (raw === closest || !raw?.closest('a,button,input,select,textarea'))
          ? closest
          : null;
        const scroller = latest.current.scrollRef?.current ?? null;
        const edge = latest.current.onEdge;
        if (mark) {
          const has2d = mark.dataset.dvX !== undefined && mark.dataset.dvY !== undefined;
          if (isTable && !has2d && (keyboard.key === 'ArrowLeft' || keyboard.key === 'ArrowRight')) {return;}
          keyboard.preventDefault();
          const hereCoord = has2d
            ? { x: Number(mark.dataset.dvX), xEnd: Number(mark.dataset.dvX) + Math.max(1, (mark as HTMLTableCellElement).colSpan || 1) - 1, y: Number(mark.dataset.dvY) }
            : undefined;
          if (keyboard.key === 'Home' && (keyboard.ctrlKey || !has2d) && edge?.('home')) {
            state.current.pending = { ctrlKey: true, from: hereCoord, key: 'Home' };
            return;
          }
          if (keyboard.key === 'End' && (keyboard.ctrlKey || !has2d) && edge?.('end')) {
            state.current.pending = { ctrlKey: true, from: hereCoord, key: 'End' };
            return;
          }
          const target = nextMark(marks, mark, keyboard.key, keyboard.ctrlKey, isTable);
          const thead = isTable ? container.querySelector('thead') : null;
          if (keyboard.key === 'ArrowUp' && !thead?.contains(mark) && (!target || Boolean(thead?.contains(target))) && edge?.('up')) {
            state.current.pending = { ctrlKey: false, from: hereCoord, key: 'ArrowUp' };
            return;
          }
          if (keyboard.key === 'ArrowDown' && (!target || target === mark) && edge?.('down')) {
            state.current.pending = { ctrlKey: false, from: hereCoord, key: 'ArrowDown' };
            return;
          }
          if (target && target !== mark) {
            recordFocus(marks, target);
            setRovingTabIndex(marks, target);
            focusElement(target);
            if (scroller) {revealInScrollFrame(target, container, scroller);}
          }
        } else if (keyboard.target === container || keyboard.target === scroller) {
          keyboard.preventDefault();
          if (keyboard.key === 'Home' && edge?.('home')) {
            state.current.pending = { ctrlKey: true, key: 'Home' };
            return;
          }
          if (keyboard.key === 'End' && edge?.('end')) {
            state.current.pending = { ctrlKey: true, key: 'End' };
            return;
          }
          const target = keyboard.key === 'End' || keyboard.key === 'ArrowLeft' || keyboard.key === 'ArrowUp'
            ? marks[marks.length - 1]
            : preferredMark(marks, state.current.lastKey, state.current.lastOcc);
          if (target) {
            recordFocus(marks, target);
            setRovingTabIndex(marks, target);
            focusElement(target);
            if (scroller) {revealInScrollFrame(target, container, scroller);}
          }
        }
      };

      if (container.namespaceURI === SVG_NS) {container.setAttribute('tabindex', '-1');}
      container.addEventListener('focusin', onFocusIn);
      container.addEventListener('focusout', onFocusOut);
      listenNode.addEventListener('keydown', onKeyDown);
      bound.current = {
        cleanup: () => {
          container.removeEventListener('focusin', onFocusIn);
          container.removeEventListener('focusout', onFocusOut);
          listenNode.removeEventListener('keydown', onKeyDown);
        },
        listen: listenNode,
        node: container,
      };
    }

    const marks = markList(container);
    const isSvg = container.namespaceURI === SVG_NS;
    const hintText = hint ?? (isTable
      ? tr('Usa las flechas para moverte entre celdas.', 'Use arrow keys to move between cells.')
      : tr('Usa las flechas para moverte entre puntos.', 'Use arrow keys to move between points.'));
    let hintNode = state.current.hintNode?.isConnected ? state.current.hintNode
      : container.querySelector(`:scope > [data-dv-nav-hint="true"]`);
    if (!hintNode && isTable && container.previousElementSibling?.matches('[data-dv-nav-hint="true"]')) {
      hintNode = container.previousElementSibling;
    }

    if (marks.length > 0) {
      if (!isTable) {container.setAttribute('role', 'group');}
      if (labelId) {
        container.setAttribute('aria-labelledby', labelId);
      } else if (label) {
        container.setAttribute('aria-label', label);
      }
      if (!hintNode) {
        if (isSvg) {
          const created = document.createElementNS(SVG_NS, 'desc');
          created.dataset.dvNavHint = 'true';
          container.prepend(created);
          hintNode = created;
        } else {
          const created = document.createElement('span');
          created.dataset.dvNavHint = 'true';
          created.className = 'sr-only';
          if (isTable) {container.before(created);} else {container.prepend(created);}
          hintNode = created;
        }
      }
      state.current.hintNode = hintNode;
      hintNode.id = hintId;
      if (hintNode.textContent !== hintText) {hintNode.textContent = hintText;}
      container.setAttribute('aria-describedby', descId ? `${descId} ${hintId}` : hintId);
    } else {
      if (!isTable) {
        if (defaultRole) {container.setAttribute('role', defaultRole);}
        else {container.removeAttribute('role');}
      }
      if (labelId) {
        container.setAttribute('aria-labelledby', descId ? `${labelId} ${descId}` : labelId);
      }
      if (hintNode) {
        hintNode.remove();
        state.current.hintNode = null;
      }
      container.removeAttribute('aria-describedby');
    }

    const active = document.activeElement;
    const liveMark = active instanceof Element && container.contains(active) && active.matches('[data-dv-mark]')
      ? active as MarkElement
      : null;
    const recycled = liveMark !== null
      && liveMark === state.current.activeMark
      && state.current.lastKey !== null
      && liveMark.dataset.dvMark !== state.current.lastKey;
    const removed = Boolean(state.current.lostMark && !state.current.lostMark.isConnected);
    if (removed) {state.current.lostMark = null;}

    if (state.current.pending && marks.length > 0) {
      const { ctrlKey, from, key } = state.current.pending;
      state.current.pending = null;
      let target: MarkElement | undefined;
      if (key === 'Home' && ctrlKey) {
        target = marks[0];
      } else if (key === 'End' && ctrlKey) {
        target = marks[marks.length - 1];
      } else {
        const origin = (liveMark && !recycled ? liveMark : findByIdentity(marks, state.current.lastKey, state.current.lastOcc)) ?? null;
        if (origin) {
          target = nextMark(marks, origin, key, ctrlKey, isTable);
        } else if (from) {
          const coords = gridCoords(marks);
          if (coords) {target = nextInGrid(coords, from, key, ctrlKey, isTable);}
        }
      }
      target ??= isTable ? nearestMark(marks, state.current.lastIndex, state.current.lastCoord, state.current.lastY) : undefined;
      if (target) {
        recordFocus(marks, target);
        setRovingTabIndex(marks, target);
        focusElement(target);
        const scroller = latest.current.scrollRef?.current ?? null;
        if (scroller) {revealInScrollFrame(target, container, scroller);}
        return;
      }
    }

    if (liveMark && !recycled) {
      recordFocus(marks, liveMark);
      setRovingTabIndex(marks, liveMark);
    } else if (recycled || removed || (state.current.hadFocus && (!state.current.activeMark?.isConnected || active === document.body || active === container))) {
      const equiv = findByIdentity(marks, state.current.lastKey, state.current.lastOcc)
        ?? (isTable ? nearestMark(marks, state.current.lastIndex, state.current.lastCoord, state.current.lastY) : undefined);
      if (equiv) {
        recordFocus(marks, equiv);
        setRovingTabIndex(marks, equiv);
        focusElement(equiv);
      } else {
        setRovingTabIndex(marks, preferredMark(marks, null, 0));
        state.current.activeMark = null;
        parkContainer(container);
      }
    } else {
      setRovingTabIndex(marks, preferredMark(marks, state.current.lastKey, state.current.lastOcc));
    }
  });

  React.useEffect(() => () => {
    bound.current?.cleanup();
    bound.current = null;
    state.current.hintNode?.remove();
    state.current.hintNode = null;
  }, []);
}

function frameStyle(typeScale: number): React.CSSProperties {
  return {
    backgroundColor: 'var(--dv-card-bg, #ffffff)',
    border: '1px solid var(--dv-card-border, #d8e0e7)',
    borderRadius: 6,
    boxShadow: 'var(--dv-card-shadow, 0 1px 2px rgba(0,0,0,0.04))',
    boxSizing: 'border-box',
    display: 'flex',
    flexDirection: 'column',
    gap: `${frameGap(typeScale)}px`,
    height: '100%',
    minHeight: 0,
    minWidth: 0,
    overflow: 'hidden',
    padding: `${Math.max(8, Math.round(10 * typeScale))}px`,
    width: '100%',
  };
}

function headingStyle(typeScale: number): React.CSSProperties {
  return {
    alignItems: 'center',
    display: 'flex',
    flex: '0 0 auto',
    fontSize: `${headingFont(typeScale)}px`,
    fontWeight: 600,
    gap: '0.5rem',
    justifyContent: 'space-between',
    lineHeight: HEADING_LINE,
    margin: 0,
    minWidth: 0,
    overflow: 'hidden',
    whiteSpace: 'nowrap',
  };
}

const headingTitleStyle: React.CSSProperties = {
  minWidth: 0,
  overflow: 'hidden',
  textOverflow: 'ellipsis',
};

const chartStyle: React.CSSProperties = {
  display: 'block',
  flex: '1 1 auto',
  minHeight: 0,
  minWidth: 0,
};

interface ChartFrameProps {
  sid: string;
  title: string;
  className: string;
  typeScale: number;
  width: number;
  height: number;
  desc: string;
  svgTitle?: string;
  note?: string;
  sectionProps?: Record<string, string | number>;
  children: React.ReactNode;
  ref: React.Ref<HTMLElement>;
}

export function ChartFrame({
  sid,
  title,
  className,
  typeScale,
  width,
  height,
  desc,
  note,
  sectionProps,
  children,
  ref,
}: ChartFrameProps): React.ReactElement {
  const svgRef = React.useRef<SVGSVGElement>(null);
  useChartMarks(svgRef, { defaultRole: 'img', descId: `${sid}-desc`, hintId: `${sid}-hint`, labelId: `${sid}-title` });
  return (
    <section className={className} ref={ref} style={frameStyle(typeScale)} {...sectionProps}>
      <h3 id={`${sid}-heading`} style={headingStyle(typeScale)}>
        <span style={headingTitleStyle} title={title}>{title}</span>
        {note ? <span className="dv-density-note">{note}</span> : null}
      </h3>
      <svg
        ref={svgRef}
        width="100%"
        height="100%"
        viewBox={`0 0 ${width} ${height}`}
        style={chartStyle}
        {...markTooltip}
      >
        <title id={`${sid}-title`}>{title}</title>
        <desc id={`${sid}-desc`}>{desc}</desc>
        {children}
      </svg>
    </section>
  );
}

export function refNames(refs: string): string {
  return refs.replaceAll(/\b(?:field|measure|parameter):/g, '').replaceAll(/\bCalculation_\d{6,}\w*/g, '').trim();
}

export function roleLabel(visual: InterpretedVisual, ref: string | undefined): string {
  return visual.role_labels?.[ref ?? ''] ?? refNames(ref ?? '');
}

export function chartSummary(kind: string, ref: string, count: number, range: string): string {
  return `${[kind, refNames(ref)].filter(Boolean).join(': ')}, ${count} ${tr('elementos', 'items')}, ${range}`;
}

export function EmptyVisual({
  sid,
  title,
  className,
  reason = tr('la consulta no devolvió valores', 'the query returned no values'),
  detail = '',
  ref,
  typeScale,
}: {
  sid: string;
  title: string;
  className: string;
  reason?: string;
  detail?: string;
  typeScale: number;
  ref: React.Ref<HTMLElement>;
}): React.ReactElement {
  return (
    <section
      className={`${className} ${className}--empty`}
      ref={ref}
      role="img"
      aria-labelledby={`${sid}-title ${sid}-desc`}
      style={{
        ...frameStyle(typeScale),
        alignItems: 'center',
        justifyContent: 'center',
        textAlign: 'center',
      }}
    >
      <span id={`${sid}-title`} style={{ color: 'var(--dv-card-title, #64748b)', fontSize: `${Math.max(10, 12 * typeScale)}px`, fontWeight: 500 }}>
        {title}: {reason}
      </span>
      <span id={`${sid}-desc`} style={{ color: '#94a3b8', fontSize: `${Math.max(9, 10 * typeScale)}px` }}>
        {detail}
      </span>
    </section>
  );
}

export function niceStep(value: number): number {
  if (!(value > 0)) {return 1;}
  const power = 10 ** Math.floor(Math.log10(value));
  const fraction = value / power;
  return (fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10) * power;
}

export function niceMax(value: number): number {
  if (!Number.isFinite(value) || value <= 0) {return 1;}
  const step = niceStep(value / 5);
  return Math.ceil(value / step) * step;
}

const isFiniteNumber = (value: number | undefined): value is number => typeof value === 'number' && Number.isFinite(value);

export function axisScale(
  top: number,
  bottom: number,
  tickCount: number,
  legacyMax?: number,
  range?: AxisRangeLook,
): { max: number; min: number; ticks: number[] } {
  const start = isFiniteNumber(range?.start) ? range.start : undefined;
  const end = isFiniteNumber(range?.end) && (start === undefined || range.end > start) ? range.end : undefined;
  const slots = Math.max(1, tickCount - 1);
  const zero = range?.include_zero !== false;
  if (zero && start === undefined && end === undefined && bottom >= 0 && legacyMax !== undefined) {
    return { max: legacyMax, min: 0, ticks: Array.from({ length: tickCount }, (_, i) => (legacyMax * i) / slots) };
  }
  const low = start ?? Math.min(bottom, zero ? 0 : bottom, end ?? Infinity);
  const high = end ?? Math.max(top, zero ? 0 : top, low);
  const step = niceStep((high - low) / slots || Math.abs(low) / slots || 1);
  let min = start ?? Math.floor(low / step + 1e-6) * step;
  let max = end ?? (Math.ceil(high / step - 1e-6) * step || 0);
  if (max <= min) {
    if (end === undefined) {max = min + step;} else {min = max - step;}
  }
  const first = Math.ceil(min / step - 1e-6);
  const count = Math.floor(max / step + 1e-6) - first + 1;
  const ticks = Array.from({ length: count < 2 ? tickCount : count }, (_, i) =>
    Number((count < 2 ? min + ((max - min) * i) / slots : (first + i) * step).toPrecision(15)));
  return { max, min, ticks };
}

export function isRatioRef(ref: string): boolean {
  return /(discount|percent|percentage|share|ratio|margin|%)/i.test(ref);
}

export function formatAxis(value: number, ref: string, fmt?: string | null): string {
  if (!fmt && isRatioRef(ref)) {return `${Math.round(value * 100)}%`;}
  if (fmt || (/(sales|revenue|amount|cost)/i.test(ref) && !/\brank\b/i.test(ref))) {return formatAxisValue(value, fmt ?? '$#,##0');}
  if (Math.abs(value) >= 100_000) {return formatAxisValue(value, '#,##0');}
  return formatScalar(Math.abs(value) >= 100 ? Math.round(value) : value);
}

export function formatDetail(value: number, ref: string, fmt?: string | null): string {
  return fmt ? formatScalar(value, undefined, fmt) : formatAxis(value, ref);
}

const MONTH_LABELS_EN = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const MONTH_LABELS_ES = ['Ene', 'Feb', 'Mar', 'Abr', 'May', 'Jun', 'Jul', 'Ago', 'Sep', 'Oct', 'Nov', 'Dic'];
const monthLabels = () => uiLang() === 'en' ? MONTH_LABELS_EN : MONTH_LABELS_ES;

const DATE_LABEL = /^\d{4}-(?:Q[1-4]|\d{2}(?:-\d{2}(?:[T ][\d:.]+Z?)?)?)$/;

export const withoutMidnight = (label: string): string => dateText(label);

const monthNumbers = (() => {
  let numbers: Map<string, number> | undefined;
  return () => {
    numbers ??= new Map(['en', 'es'].flatMap((language) => {
      const long = new Intl.DateTimeFormat(language, { month: 'long', timeZone: 'UTC' });
      return (language === 'en' ? MONTH_LABELS_EN : MONTH_LABELS_ES).flatMap((label, month): [string, number][] => (
        [[label.toLowerCase(), month], [long.format(Date.UTC(2000, month)).toLowerCase(), month]]
      ));
    }));
    return numbers;
  };
})();

export function monthOrdinal(value: Scalar): number | null {
  const [, before, name, after] = typeof value === 'string' ? /^(\d{4})?[ -]?([a-z]{3,})\.?[ -]?(\d{4})?$/i.exec(value.trim()) ?? [] : [];
  const year = before ?? after;
  if (!name || (before && after)) {return null;}
  const month = monthNumbers().get(name.toLowerCase());
  return month === undefined ? null : Number(year ?? 0) * 12 + month;
}

function inCalendarCycle(months: readonly (number | null)[]): boolean {
  const runs = [...new Set(months)].filter((month) => month !== null);
  const descents = runs.filter((month, index) => index > 0 && month < runs[index - 1]).length;
  return descents === 0 || (descents === 1 && runs[runs.length - 1] < runs[0]);
}

export function dateOrder(values: readonly Scalar[]): number[] {
  const indexes = values.map((_, index) => index);
  const known = values.filter((value) => value !== null);
  if (known.length > 0 && known.every((value) => monthOrdinal(value) !== null)) {
    const months = values.map(monthOrdinal);
    return months.every((month) => (month ?? 0) < 12) && inCalendarCycle(months) ? indexes
      : indexes.sort((left, right) => (months[left] ?? Infinity) - (months[right] ?? Infinity) || left - right);
  }
  if (known.length === 0 || !known.every((value) => typeof value === 'string' && DATE_LABEL.test(value))) {return indexes;}
  return indexes.sort((left, right) => {
    const a = values[left];
    const b = values[right];
    if (a === b) {return left - right;}
    if (a === null || b === null) {return a === null ? 1 : -1;}
    return a < b ? -1 : 1;
  });
}

export function dateValue(value: Scalar): number | null {
  if (typeof value !== 'string' || !/^\d{4}-\d{2}-\d{2}/.test(value) || !DATE_LABEL.test(value)) {return null;}
  const time = Date.parse(value.length > 10 && !value.endsWith('Z') ? `${value.replace(' ', 'T')}Z` : value);
  return Number.isFinite(time) ? time : null;
}

export function compactCategoryLabels(labels: readonly Scalar[]): Scalar[] {
  const days = labels.map((label) => (typeof label === 'string' ? /^(\d{4})-(\d{2})-(\d{2})$/.exec(withoutMidnight(label)) : null));
  if (new Set(days.map((day) => day?.[1])).size < 2 || days.some((day) => !day)) {return labels.map(compactCategoryLabel);}
  const monthly = days.every((day) => day?.[3] === '01');
  return days.map((day, index) => {
    const month = compactCategoryLabel(`${day?.[1]}-${day?.[2]}`);
    return monthly || !month ? month ?? labels[index] : `${Number(day?.[3])} ${String(month)}`;
  });
}

export function compactCategoryLabel(value: Scalar): Scalar {
  if (typeof value !== 'string') {return value;}
  const label = withoutMidnight(value);
  const quarter = label.match(/^(\d{4})-Q([1-4])$/);
  if (quarter) {return `Q${quarter[2]} '${quarter[1].slice(-2)}`;}
  const fullDate = label.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (fullDate) {
    const month = monthLabels()[Number(fullDate[2]) - 1];
    const day = Number(fullDate[3]);
    return month ? `${day} ${month}` : label;
  }
  const yearMonth = label.match(/^(\d{4})-(\d{2})$/);
  if (yearMonth) {
    const month = monthLabels()[Number(yearMonth[2]) - 1];
    return month ? `${month} '${yearMonth[1].slice(-2)}` : label;
  }
  return label;
}

const BAR_COLORS = ['#4e79a7', '#f28e2b', '#e15759', '#76b7b2', '#59a14f', '#edc949'];

export function seriesColor(index: number): string {
  return index === 0 ? ACCENT_COLOR : BAR_COLORS[index % BAR_COLORS.length];
}

export function numericOf(value: Scalar): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}

export function maxOf(values: readonly number[], floor = Number.NEGATIVE_INFINITY): number {
  return values.reduce((max, value) => Math.max(max, value), floor);
}

export function minOf(values: readonly number[], ceiling = Number.POSITIVE_INFINITY): number {
  return values.reduce((min, value) => Math.min(min, value), ceiling);
}

export function interpolateColor(ratio: number, from: string, to: string): string {
  const clamp = Math.min(1, Math.max(0, Number.isFinite(ratio) ? ratio : 0));
  const parse = (hex: string) => {
    const v = hex.replaceAll('#', '');
    return [Number.parseInt(v.slice(0, 2), 16), Number.parseInt(v.slice(2, 4), 16), Number.parseInt(v.slice(4, 6), 16)];
  };
  const [r1, g1, b1] = parse(from);
  const [r2, g2, b2] = parse(to);
  const mix = (a: number, b: number) => Math.round(a + (b - a) * clamp);
  return `rgb(${mix(r1, r2)}, ${mix(g1, g2)}, ${mix(b1, b2)})`;
}
