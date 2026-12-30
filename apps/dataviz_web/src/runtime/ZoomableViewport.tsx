import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { CSSProperties, ReactNode } from 'react';
import './zoom.css';

const clampZoom = (value: number) => Math.min(200, Math.max(30, value));
interface ScaledStyle extends CSSProperties { '--dv-canvas-scale': number }
const TALL_PAGE_RATIO = 0.6;
const COPY = {
  en: { canvas: 'Dashboard canvas', zoom: 'Dashboard zoom', fit: 'Fit to available space', less: 'Zoom out', more: 'Zoom in', range: 'Canvas zoom' },
  es: { canvas: 'Lienzo del dashboard', zoom: 'Zoom del dashboard', fit: 'Ajustar al espacio disponible', less: 'Reducir zoom', more: 'Aumentar zoom', range: 'Zoom del lienzo' },
};

export function ZoomableViewport({ children, width, height, locale = 'es', footer }: {
  children: ReactNode;
  footer?: ReactNode;
  width: number;
  height: number;
  locale?: 'en' | 'es';
}) {
  const copy = COPY[locale];
  const viewport = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [stackWidth, setStackWidth] = useState(0);
  const [contentHeight, setContentHeight] = useState(0);
  const [zoom, setZoom] = useState(80);
  const fit = useRef(true);
  const changeZoom = (value: number) => {
    fit.current = false;
    setZoom(clampZoom(value));
  };
  const adjustZoom = useCallback((delta: number) => {
    fit.current = false;
    setZoom((previous) => clampZoom(previous + delta));
  }, []);
  const measure = useCallback(() => {
    const node = viewport.current;
    const canvas = content.current;
    if (!node || !canvas) {return;}
    const { clientWidth, clientHeight } = node;
    if (clientWidth <= 32 || clientHeight <= 32) {return;}
    const narrow = (node.offsetWidth || clientWidth) < 560;
    const measuredHeight = Math.max(canvas.offsetHeight, canvas.scrollHeight);
    setStackWidth(narrow ? clientWidth - 32 : 0);
    setContentHeight(measuredHeight);
    if (fit.current) {
      const widthScale = (clientWidth - 32) / width;
      const pageScale = Math.min(widthScale, (clientHeight - 32) / Math.max(height, measuredHeight));
      setZoom(narrow ? 100 : clampZoom(Math.floor((pageScale < widthScale * TALL_PAGE_RATIO ? widthScale : pageScale) * 100)));
    }
  }, [width, height]);

  const fitToSpace = () => {
    fit.current = true;
    measure();
    if (viewport.current) {
      viewport.current.scrollLeft = 0;
      viewport.current.scrollTop = 0;
    }
  };

  useLayoutEffect(() => {
    measure();
  }, [measure, stackWidth]);

  useEffect(() => {
    const node = viewport.current;
    const canvas = content.current;
    if (!node || !canvas) {return;}
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', measure);
      return () => window.removeEventListener('resize', measure);
    }
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    observer.observe(canvas);
    return () => observer.disconnect();
  }, [measure]);

  useEffect(() => {
    const node = viewport.current;
    if (!node) {return;}
    const onWheel = (event: WheelEvent) => {
      if ((!event.ctrlKey && !event.metaKey) || event.deltaY === 0) {return;}
      event.preventDefault();
      adjustZoom(event.deltaY < 0 ? 10 : -10);
    };
    node.addEventListener('wheel', onWheel, { passive: false });
    return () => node.removeEventListener('wheel', onWheel);
  }, [adjustZoom]);

  const scale = zoom / 100;
  const contentStyle: ScaledStyle = { '--dv-canvas-scale': scale, minHeight: stackWidth ? undefined : height, transform: `scale(${scale})`, width: stackWidth || width };
  const naturalHeight = stackWidth ? contentHeight : Math.max(height, contentHeight);
  return <div className="dv-viewer-zoom" data-stacked={stackWidth > 0}>
    <div aria-label={copy.canvas} className="dv-viewer-zoom-viewport" ref={viewport} role="region" tabIndex={0}>
      <div className="dv-viewer-zoom-size" style={{ width: (stackWidth || width) * scale, height: (naturalHeight || height) * scale }}>
        <div ref={content} className="dv-viewer-zoom-content" style={contentStyle}>
          {children}
        </div>
      </div>
    </div>
    <div className="dv-viewer-zoom-bar">{footer}<div aria-label={copy.zoom} className="dv-viewer-zoom-controls" role="group">
      <button aria-label={copy.fit} onClick={fitToSpace} title={copy.fit} type="button">⤢</button>
      <button aria-label={copy.less} disabled={zoom === 30} onClick={() => adjustZoom(-10)} type="button">−</button>
      <input aria-label={copy.range} aria-valuetext={`${zoom}%`} min="30" max="200" onChange={(event) => changeZoom(Number(event.target.value))} type="range" value={zoom} />
      <button aria-label={copy.more} disabled={zoom === 200} onClick={() => adjustZoom(10)} type="button">+</button>
      <output aria-live="polite">{zoom}%</output>
    </div></div>
  </div>;
}
