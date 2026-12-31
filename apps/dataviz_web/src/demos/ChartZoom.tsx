import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { CSSProperties } from 'react';
import App from '../app';
import renderer from '../report/renderer';
import type { RuntimePayload } from '../runtime/client';
import type { ClinicLang } from './clinicData';
import { DEMO_TEXTS } from './demoLang';

export interface ZoomTarget { across: number; down: number; name: string }
interface StageStyle extends CSSProperties { '--zoom-height': string }

const READABLE_WIDTH = 600;
const NOT_CHARTS = new Set(['card', 'text_box']);

export const canZoom = (kind: string | undefined) => kind !== undefined && !NOT_CHARTS.has(kind);

export function ChartZoom({ lang, onClose, payload, target }: { lang: ClinicLang; onClose: () => void; payload: RuntimePayload; target: ZoomTarget }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ height: 0, width: 0 });
  const spec = payload.plan.visuals.find(({ name }) => name === target.name);

  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node) {return;}
    if (!dialog.current?.open) {dialog.current?.showModal?.();}
    const measure = () => {
      const width = Math.max(READABLE_WIDTH, node.clientWidth);
      setSize({ height: Math.max(320, Math.min(node.clientHeight, width)), width });
    };
    measure();
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, []);

  useLayoutEffect(() => {
    const node = scroller.current;
    if (!node) {return;}
    node.scrollLeft = target.across * size.width - node.clientWidth / 2;
    node.scrollTop = target.down * size.height - node.clientHeight / 2;
  }, [size, target]);

  const single = useMemo((): RuntimePayload | undefined => spec && size.width > 0 ? {
    ...payload,
    plan: { ...payload.plan, visuals: [{ ...spec, geometry: { height: size.height, width: size.width, x: 0, y: 0 }, properties: { ...spec.properties, show_title: false } }] },
    results: { ...payload.results, visuals: { [spec.name]: payload.results.visuals[spec.name] } },
  } : undefined, [payload, size, spec]);
  const stage: StageStyle = { '--zoom-height': `${size.height}px`, height: size.height, width: size.width };

  return (
    <dialog aria-label={spec?.title} className="report-zoom" onClick={(event) => { if (event.target === event.currentTarget) {onClose();} }} onClose={onClose} ref={dialog}>
      <header>
        <h2>{spec?.title}</h2>
        <button aria-label={DEMO_TEXTS[lang].close_zoom} onClick={onClose} type="button">×</button>
      </header>
      <div className="report-zoom-scroll" ref={scroller} role="region" aria-label={spec?.title} tabIndex={0}>
        <div style={stage}>
          {single && <App initialPayload={single} key={`${size.width}x${size.height}`} locale={lang} renderer={renderer} />}
        </div>
      </div>
    </dialog>
  );
}
