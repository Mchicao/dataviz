import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import type { ImageClientContext } from '../visuals/base/imageClient';
import type { LocalDataset } from './dataset';
import type { PresentationSnapshot, SemanticModel, VisualLayoutSpec } from './types';
import type { RequestAnalysis } from '../visuals/advanced/analysisClient';
import type { CanvasRuntime } from './CanvasVisuals';
import './canvasVisuals.css';
import { DARK_SURFACE_TOKENS, backdrops, importedText, isAlphaHex, isDarkSurface, surfaceAccent } from '../visuals/base/surfaceContrast';
import { chosenAccent } from './presentationBridge';
import { pagePicture, pictureSurface } from '../visuals/base/pagePicture';
import type { PictureState } from '../visuals/base/pagePicture';
import type { Backdrop } from '../visuals/base/surfaceContrast';
import { coversSlicerTop } from '../visuals/base/slicerCaption';
import { VisualKindSkeleton } from '../skeleton/ViewerSkeleton';
import { tr, uiLang } from '../uiText';

export type { CanvasRuntime } from './CanvasVisuals';

interface ScaledCanvasStyle extends React.CSSProperties { '--dv-canvas-scale': number }

const loadRenderer = () => import('./CanvasVisuals');
const INNER_CONTROLS = 'input, select, textarea, button, a[href], [contenteditable]:not([contenteditable="false"])';

function fromInnerControl(event: React.SyntheticEvent<HTMLElement>): boolean {
  const control = event.target instanceof Element ? event.target.closest(INNER_CONTROLS) : null;
  return control !== null && control !== event.currentTarget && event.currentTarget.contains(control);
}

interface AuthoringCanvasProps {
  presentation: PresentationSnapshot;
  selectedId: string | null;
  proposalPreview: boolean;
  canEdit: boolean;
  zoom: number;
  onZoomChange: (zoom: number) => void;
  viewportRef: React.RefObject<HTMLDivElement | null>;
  onSelect: (id: string) => void;
  onAdd: (kind: string) => void;
  onImportDashboard?: () => void;
  onResize: (visual: VisualLayoutSpec, message: string) => void;
  onMove: (visual: VisualLayoutSpec, message: string) => void;
  onDeselect: () => void;
  onVisualContextMenu: (x: number, y: number, visualId: string) => void;
  onToggleVisualMenu: (event: React.MouseEvent<HTMLButtonElement>, visualId: string) => void;
  openMenuId?: string;
  dataset?: LocalDataset | null;
  model: SemanticModel;
  pageId?: string;
  runtime?: CanvasRuntime;
  analyze?: RequestAnalysis;
  images?: React.ContextType<typeof ImageClientContext>;
}

interface SnapResult {
  x: number;
  y: number;
  guidesX: number[];
  guidesY: number[];
}

function computeSnap(
  target: { x: number; y: number; width: number; height: number },
  others: { geometry: { x: number; y: number; width: number; height: number } }[],
  canvas: { width: number; height: number },
  options: { disabled?: boolean; threshold?: number; gridSize?: number } = {},
): SnapResult {
  const { disabled = false, threshold = 6, gridSize = 10 } = options;
  if (disabled) {
    return { x: target.x, y: target.y, guidesX: [], guidesY: [] };
  }

  let snappedX = target.x;
  let snappedY = target.y;
  let minDiffX = threshold + 1;
  let minDiffY = threshold + 1;
  let guideX: number | null = null;
  let guideY: number | null = null;

  const xTargets: number[] = [0, Math.round(canvas.width / 2), canvas.width];
  const yTargets: number[] = [0, Math.round(canvas.height / 2), canvas.height];

  for (const other of others) {
    const og = other.geometry;
    xTargets.push(og.x, Math.round(og.x + og.width / 2), og.x + og.width);
    yTargets.push(og.y, Math.round(og.y + og.height / 2), og.y + og.height);
  }

  const testPointsX = [
    { offset: 0 },
    { offset: Math.round(target.width / 2) },
    { offset: target.width },
  ];

  for (const t of xTargets) {
    for (const p of testPointsX) {
      const cur = target.x + p.offset;
      const diff = Math.abs(cur - t);
      if (diff <= threshold && diff < minDiffX) {
        minDiffX = diff;
        snappedX = t - p.offset;
        guideX = t;
      }
    }
  }

  if (guideX === null && gridSize > 0) {
    const gridX = Math.round(target.x / gridSize) * gridSize;
    if (Math.abs(gridX - target.x) <= threshold) {
      snappedX = gridX;
    }
  }

  const testPointsY = [
    { offset: 0 },
    { offset: Math.round(target.height / 2) },
    { offset: target.height },
  ];

  for (const t of yTargets) {
    for (const p of testPointsY) {
      const cur = target.y + p.offset;
      const diff = Math.abs(cur - t);
      if (diff <= threshold && diff < minDiffY) {
        minDiffY = diff;
        snappedY = t - p.offset;
        guideY = t;
      }
    }
  }

  if (guideY === null && gridSize > 0) {
    const gridY = Math.round(target.y / gridSize) * gridSize;
    if (Math.abs(gridY - target.y) <= threshold) {
      snappedY = gridY;
    }
  }

  return {
    x: Math.round(snappedX),
    y: Math.round(snappedY),
    guidesX: guideX === null ? [] : [guideX],
    guidesY: guideY === null ? [] : [guideY],
  };
}

function snapEdge(
  pos: number,
  targets: readonly number[],
  minPos: number,
  maxPos: number,
  threshold = 6,
  gridSize = 10,
): { guide: number | null; pos: number } {
  let bestDiff = threshold + 1;
  let bestTarget: number | null = null;
  for (const target of targets) {
    const diff = Math.abs(pos - target);
    if (diff <= threshold && diff < bestDiff && target >= minPos && target <= maxPos) {
      bestDiff = diff;
      bestTarget = target;
    }
  }
  if (bestTarget !== null) {
    return { guide: bestTarget, pos: bestTarget };
  }
  if (gridSize > 0) {
    const gridPos = Math.round(pos / gridSize) * gridSize;
    if (Math.abs(gridPos - pos) <= threshold && gridPos >= minPos && gridPos <= maxPos) {
      return { guide: null, pos: gridPos };
    }
  }
  return { guide: null, pos };
}

const PLAIN_KINDS = new Set(['image', 'shape', 'text_box']);
const isPlain = (visual: VisualLayoutSpec) => (PLAIN_KINDS.has(visual.kind) || visual.title === 'visualGroup')
  && /^#fff(?:fff)?$/i.test(visual.format_settings.background_color);
const canvasLayer = (visual: VisualLayoutSpec) => (visual.title === 'visualGroup' ? -1 : visual.layer ?? 0);

export const AuthoringCanvas: React.FC<AuthoringCanvasProps> = ({
  presentation,
  selectedId,
  proposalPreview,
  canEdit,
  zoom,
  onZoomChange,
  viewportRef,
  onSelect,
  onAdd,
  onImportDashboard,
  onResize,
  onMove,
  onDeselect,
  onVisualContextMenu,
  onToggleVisualMenu,
  openMenuId,
  dataset,
  model,
  pageId,
  runtime,
  analyze,
  images,
}) => {
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const [guides, setGuides] = useState<{ x?: number[]; y?: number[] }>({});
  const [renderer, setRenderer] = useState<Awaited<ReturnType<typeof loadRenderer>> | null>(null);
  const hasVisuals = presentation.visuals.length > 0;
  const picture = pagePicture(presentation.canvas.picture, presentation.canvas);
  const isDrawable = hasVisuals || picture !== undefined;
  const [pictureState, setPictureState] = useState<PictureState | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!isDrawable || renderer || failed) {return;}
    let active = true;
    void loadRenderer().then((module) => {
      if (active) {setRenderer(module);}
    }).catch(() => {if (active) {setFailed(true);}});
    return () => {active = false;};
  }, [isDrawable, renderer, failed]);
  const language = uiLang();
  const rendered = useMemo(() => hasVisuals && renderer
    ? renderer.renderCanvasVisuals({ analyze, images, dataset, model, pageId, presentation, runtime })
    : [], [analyze, images, dataset, hasVisuals, language, model, pageId, presentation, renderer, runtime]);

  const [showHidden, setShowHidden] = useState(false);
  const hiddenCount = presentation.visuals.filter((visual) => visual.hidden).length;
  const drawn = presentation.visuals
    .map((visual, index) => ({ element: rendered[index], visual }))
    .filter(({ visual }) => showHidden || !visual.hidden || visual.id === selectedId)
    .sort((left, right) => presentation.pbi_backgrounds
      ? (left.visual.layer ?? 0) - (right.visual.layer ?? 0)
      : canvasLayer(left.visual) - canvasLayer(right.visual));
  const behind = backdrops([...(picture && !(pictureState?.missing && pictureState.sha256 === picture.sha256) ? [pictureSurface(picture, pictureState)] : []), ...drawn.map(({ visual }) => ({
    background: presentation.pbi_backgrounds || !isPlain(visual) ? visual.format_settings.background_color : 'transparent', figure: visual.figure, id: visual.id, picture: visual.kind === 'image',
    rect: { ...visual.geometry, left: visual.geometry.x, top: visual.geometry.y },
  }))], presentation.canvas.background_color);
  useEffect(() => {
    const node = viewportRef.current;
    if (!node) {return;}
    const onWheel = (event: WheelEvent) => {
      if (!event.ctrlKey && !event.metaKey) {return;}
      event.preventDefault();
      onZoomChange(Math.min(200, Math.max(30, zoom + (event.deltaY < 0 ? 8 : -8))));
    };
    node.addEventListener('wheel', onWheel, { passive: false });
    return () => node.removeEventListener('wheel', onWheel);
  }, [zoom, onZoomChange]);

  const canvasStyle: ScaledCanvasStyle = {
    '--dv-canvas-scale': zoom / 100,
    backgroundColor: presentation.canvas.background_color,
    height: presentation.canvas.height,
    transform: `scale(${zoom / 100})`,
    transformOrigin: 'top left',
    width: presentation.canvas.width,
  };

  return (
    <section className="dv-authoring-workspace" aria-label={tr('Canvas de autoría', 'Authoring canvas')}>
      {failed && hasVisuals && <div role="alert">{tr('No se pudieron cargar los visuales.', 'The visuals could not be loaded.')} <button type="button" onClick={() => setFailed(false)}>{tr('Reintentar', 'Retry')}</button></div>}
      {proposalPreview && (
        <div className="dv-canvas-toolbar dv-canvas-toolbar--proposal-preview" role="region" aria-label={tr('Aviso de vista previa', 'Preview notice')}>
          <div className="dv-proposal-preview-banner">
            <span className="dv-preview-title">{tr('Vista previa de propuesta (sin aplicar)', 'Proposal preview (not applied)')}</span>
            <span className="dv-preview-subtitle">{tr('Revisa los cambios en el lienzo antes de aplicar o descartar en el asistente.', 'Review the changes on the canvas before applying or discarding them in the assistant.')}</span>
          </div>
        </div>
      )}

      {hiddenCount > 0 && (
        <div className="dv-canvas-toolbar">
          <label className="dv-hidden-toggle">
            <input checked={showHidden} onChange={(event) => setShowHidden(event.target.checked)} type="checkbox" />
            {tr(`Mostrar visuales ocultos (${hiddenCount})`, `Show hidden visuals (${hiddenCount})`)}
          </label>
        </div>
      )}
      <div className="dv-authoring-canvas-viewport" ref={viewportRef}>
        <div
          className="dv-authoring-canvas-scale"
          style={{
            height: presentation.canvas.height * zoom / 100,
            width: presentation.canvas.width * zoom / 100,
          }}
        >
          <div
            className="dv-authoring-canvas"
            data-pbi-backgrounds={presentation.pbi_backgrounds}
            data-proposal-preview={proposalPreview || undefined}
            ref={canvasRef}
            onClick={(event) => { if (!fromInnerControl(event)) {onDeselect();} }}
            style={canvasStyle}
          >
            {picture && renderer && <renderer.CanvasPicture images={images} key={pageId} onChange={setPictureState} picture={picture} />}
            {presentation.visuals.length === 0 && (
              <div className="dv-canvas-empty" style={{ '--dv-empty-scale': 100 / zoom } as React.CSSProperties}>
                <div className="dv-empty-illustration" aria-hidden="true"><span /><span /><span /></div>
                <h2>{canEdit ? onImportDashboard ? tr('Empieza por importar un dashboard', 'Start by importing a dashboard') : tr('Construye tu primera vista', 'Build your first view') : tr('Esta página no contiene visuales', 'This page has no visuals')}</h2>
                {canEdit && <p>{onImportDashboard ? tr('Sube un archivo de Tableau o Power BI. También puedes agregar un visual manualmente.', 'Upload a Tableau or Power BI file. You can also add a visual manually.') : tr('Agrega un visual manualmente o prueba una instrucción del asistente local.', 'Add a visual manually or try an instruction in the local assistant.')}</p>}
                {canEdit && <div>{onImportDashboard && <button onClick={onImportDashboard} type="button">{tr('Importar dashboard', 'Import dashboard')}</button>}<button onClick={() => onAdd('card')} type="button">{tr('Agregar un KPI', 'Add a KPI')}</button><button onClick={() => onAdd('bar')} type="button">{tr('Agregar barras', 'Add bars')}</button></div>}
              </div>
            )}
            {guides.x?.map((gx) => (
              <div aria-hidden="true" className="dv-canvas-guide dv-canvas-guide--x" key={`guide-x-${gx}`} style={{ left: `${gx}px` }} />
            ))}
            {guides.y?.map((gy) => (
              <div aria-hidden="true" className="dv-canvas-guide dv-canvas-guide--y" key={`guide-y-${gy}`} style={{ top: `${gy}px` }} />
            ))}
            {drawn.map(({ element, visual }) => (
              <VisualFrame
                behind={behind.get(visual.id)}
                captioned={Boolean(presentation.pbi_backgrounds) && visual.kind === 'slicer' && drawn.some((item) => coversSlicerTop(visual, item.visual))}
                canEdit={canEdit}
                canvasRef={canvasRef}
                element={element ?? (
                  failed
                    ? <span>{visual.format_settings.show_title && visual.title}</span>
                    : <VisualKindSkeleton kind={visual.kind} showTitle={visual.format_settings.show_title} title={visual.title} />
                )}
                key={visual.id}
                onMove={onMove}
                onResize={onResize}
                onVisualContextMenu={onVisualContextMenu}
                onGuidesChange={setGuides}
                onToggleMenu={(event) => onToggleVisualMenu(event, visual.id)}
                isMenuOpen={openMenuId === visual.id}
                zoom={zoom}
                onSelect={() => onSelect(visual.id)}
                presentation={presentation}
                selected={visual.id === selectedId}
                visual={visual}
              />
            ))}
          </div>
        </div>
      </div>
    </section>
  );
};

type ResizeHandleId = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw';

const resizeHandles = (): readonly { id: ResizeHandleId; label: string }[] => [
  { id: 'nw', label: tr('Redimensionar: esquina superior izquierda', 'Resize: top left corner') },
  { id: 'n', label: tr('Redimensionar: borde superior', 'Resize: top edge') },
  { id: 'ne', label: tr('Redimensionar: esquina superior derecha', 'Resize: top right corner') },
  { id: 'e', label: tr('Redimensionar: borde derecho', 'Resize: right edge') },
  { id: 'se', label: tr('Redimensionar: esquina inferior derecha', 'Resize: bottom right corner') },
  { id: 's', label: tr('Redimensionar: borde inferior', 'Resize: bottom edge') },
  { id: 'sw', label: tr('Redimensionar: esquina inferior izquierda', 'Resize: bottom left corner') },
  { id: 'w', label: tr('Redimensionar: borde izquierdo', 'Resize: left edge') },
];

export const MIN_VISUAL_WIDTH = 80;
export const MIN_VISUAL_HEIGHT = 52;

export const MoreIcon = () => (
  <svg aria-hidden="true" fill="currentColor" height="16" viewBox="0 0 20 20" width="16"><circle cx="4" cy="10" r="1.6" /><circle cx="10" cy="10" r="1.6" /><circle cx="16" cy="10" r="1.6" /></svg>
);

const VisualFrame: React.FC<{
  behind?: Backdrop;
  captioned: boolean;
  canEdit: boolean;
  canvasRef: React.RefObject<HTMLDivElement | null>;
  element: React.ReactElement;
  onMove: (visual: VisualLayoutSpec, message: string) => void;
  onResize: (visual: VisualLayoutSpec, message: string) => void;
  onVisualContextMenu: (x: number, y: number, visualId: string) => void;
  onGuidesChange: (guides: { x?: number[]; y?: number[] }) => void;
  onToggleMenu: (event: React.MouseEvent<HTMLButtonElement>) => void;
  isMenuOpen: boolean;
  zoom: number;
  onSelect: () => void;
  presentation: PresentationSnapshot;
  selected: boolean;
  visual: VisualLayoutSpec;
}> = ({ behind, captioned, canEdit, canvasRef, element, onMove, onResize, onVisualContextMenu, onGuidesChange, onToggleMenu, isMenuOpen, zoom, onSelect, presentation, selected, visual }) => {
  const { width: canvasWidth, height: canvasHeight } = presentation.canvas;
  const [draftGeometry, setDraftGeometry] = useState<VisualLayoutSpec['geometry'] | null>(null);
  const movedRecently = useRef(false);
  const cancelGesture = useRef<(() => void) | null>(null);
  useLayoutEffect(() => () => {
    cancelGesture.current?.();
  }, [visual, selected, canEdit, canvasWidth, canvasHeight]);
  const geometry = draftGeometry ?? visual.geometry;
  const bg = visual.format_settings.background_color;
  const plain = presentation.pbi_backgrounds ? bg === 'transparent' : isPlain(visual);
  const transparentBg = plain || bg === 'transparent' || isAlphaHex(bg);
  const backdrop = behind?.color ?? presentation.canvas.background_color;
  const dark = !(plain && !presentation.pbi_backgrounds) && isDarkSurface(bg, backdrop);
  const text = importedText(visual.display_style, plain ? 'transparent' : bg, behind, visual.look);
  const ink = visual.display_style?.text_color ? '#1F2937' : visual.format_settings.text_color;
  const defaultInk = /^#1f2937$/i.test(ink);
  const style = {
    '--dv-accent': surfaceAccent(chosenAccent(visual), Boolean(dark)),
    '--dv-card-bg': presentation.pbi_backgrounds ? transparentBg ? 'transparent' : bg : undefined,
    '--dv-ink': presentation.pbi_backgrounds && defaultInk ? undefined : ink,
    '--dv-surface': presentation.pbi_backgrounds ? transparentBg ? backdrop : bg : undefined,
    backgroundColor: plain ? undefined : bg,
    color: ink,
    ...(dark && defaultInk ? DARK_SURFACE_TOKENS : {}),
    ...text,
    height: `${(geometry.height / canvasHeight) * 100}%`,
    left: `${(geometry.x / canvasWidth) * 100}%`,
    top: `${(geometry.y / canvasHeight) * 100}%`,
    width: `${(geometry.width / canvasWidth) * 100}%`,
  } as React.CSSProperties;

  const canvasScale = () => {
    const bounds = canvasRef.current?.getBoundingClientRect();
    return {
      scaleX: bounds && bounds.width > 0 ? canvasWidth / bounds.width : 1,
      scaleY: bounds && bounds.height > 0 ? canvasHeight / bounds.height : 1,
    };
  };

  const trackGesture = (pointerId: number, onMove: (event: PointerEvent) => void, onFinish: (commit: boolean) => void) => {
    let active = true;
    const finish = (commit: boolean) => {
      if (!active) {return;}
      active = false;
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('blur', cancel);
      cancelGesture.current = null;
      onFinish(commit);
    };
    const onPointerMove = (event: PointerEvent) => {
      if (event.pointerId === pointerId) {onMove(event);}
    };
    const onUp = (event: PointerEvent) => {
      if (event.pointerId !== pointerId) {return;}
      onMove(event);
      finish(true);
    };
    const cancel = () => finish(false);
    const onCancel = (event: PointerEvent) => {
      if (event.pointerId === pointerId) {cancel();}
    };
    const onKey = (keyEvent: KeyboardEvent) => {
      if (keyEvent.key === 'Escape') {
        keyEvent.preventDefault();
        cancel();
      }
    };
    cancelGesture.current = cancel;
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('keydown', onKey);
    window.addEventListener('blur', cancel);
  };

  const beginResize = (event: React.PointerEvent<HTMLElement>, handle: ResizeHandleId) => {
    if (!canEdit || cancelGesture.current || event.button !== 0) {return;}
    event.stopPropagation();
    event.preventDefault();
    const canvasEl = canvasRef.current;
    if (!canvasEl) {return;}
    const { scaleX, scaleY } = canvasScale();
    const start = { geometry: visual.geometry, x: event.clientX, y: event.clientY };
    const west = handle.includes('w');
    const east = handle.includes('e');
    const north = handle.includes('n');
    const south = handle.includes('s');
    let latest: VisualLayoutSpec['geometry'] | null = null;
    const apply = (clientX: number, clientY: number, altKey = false) => {
      if (!latest && event.pointerType === 'touch' && Math.hypot(clientX - start.x, clientY - start.y) < 4) {return;}
      const dx = (clientX - start.x) * scaleX;
      const dy = (clientY - start.y) * scaleY;
      const right = start.geometry.x + start.geometry.width;
      const bottom = start.geometry.y + start.geometry.height;
      let { x, y, width, height } = start.geometry;
      if (east) {width = Math.min(Math.max(width + dx, MIN_VISUAL_WIDTH), canvasWidth - x);}
      if (south) {height = Math.min(Math.max(height + dy, MIN_VISUAL_HEIGHT), canvasHeight - y);}
      if (west) { x = Math.min(Math.max(start.geometry.x + dx, 0), right - MIN_VISUAL_WIDTH); width = right - x; }
      if (north) { y = Math.min(Math.max(start.geometry.y + dy, 0), bottom - MIN_VISUAL_HEIGHT); height = bottom - y; }

      const guidesX: number[] = [];
      const guidesY: number[] = [];

      if (altKey) {
        onGuidesChange({});
      } else {
        const others = presentation.visuals.filter((v) => v.id !== visual.id);
        const xTargets = [0, Math.round(canvasWidth / 2), canvasWidth, ...others.flatMap((o) => [o.geometry.x, Math.round(o.geometry.x + o.geometry.width / 2), o.geometry.x + o.geometry.width])];
        const yTargets = [0, Math.round(canvasHeight / 2), canvasHeight, ...others.flatMap((o) => [o.geometry.y, Math.round(o.geometry.y + o.geometry.height / 2), o.geometry.y + o.geometry.height])];

        if (east) {
          const snapped = snapEdge(x + width, xTargets, x + MIN_VISUAL_WIDTH, canvasWidth);
          width = snapped.pos - x;
          if (snapped.guide !== null) {guidesX.push(snapped.guide);}
        } else if (west) {
          const snapped = snapEdge(x, xTargets, 0, right - MIN_VISUAL_WIDTH);
          x = snapped.pos;
          width = right - x;
          if (snapped.guide !== null) {guidesX.push(snapped.guide);}
        }

        if (south) {
          const snapped = snapEdge(y + height, yTargets, y + MIN_VISUAL_HEIGHT, canvasHeight);
          height = snapped.pos - y;
          if (snapped.guide !== null) {guidesY.push(snapped.guide);}
        } else if (north) {
          const snapped = snapEdge(y, yTargets, 0, bottom - MIN_VISUAL_HEIGHT);
          y = snapped.pos;
          height = bottom - y;
          if (snapped.guide !== null) {guidesY.push(snapped.guide);}
        }
        onGuidesChange({ x: guidesX, y: guidesY });
      }

      latest = {
        height: Math.round(height),
        width: Math.round(width),
        x: Math.round(x),
        y: Math.round(y),
      };
      setDraftGeometry(latest);
    };
    const onMovePointer = (moveEvent: PointerEvent) => apply(moveEvent.clientX, moveEvent.clientY, moveEvent.altKey);
    const finish = (commitChange: boolean) => {
      setDraftGeometry(null);
      onGuidesChange({});
      const next = latest;
      const changed = next && (
        next.x !== start.geometry.x || next.y !== start.geometry.y
        || next.width !== start.geometry.width || next.height !== start.geometry.height
      );
      if (commitChange && next && changed) {
        onResize({ ...visual, geometry: next }, tr(`Redimensionar ${visual.title}`, `Resize ${visual.title}`));
      }
    };
    trackGesture(event.pointerId, onMovePointer, finish);
  };

  const beginMove = (event: React.PointerEvent<HTMLElement>) => {
    if (!canEdit || !selected || cancelGesture.current || event.button !== 0 || fromInnerControl(event)) {return;}
    const { scaleX, scaleY } = canvasScale();
    const start = { geometry: visual.geometry, x: event.clientX, y: event.clientY };
    let moved = false;
    let latest: VisualLayoutSpec['geometry'] | null = null;
    const apply = (clientX: number, clientY: number, altKey = false) => {
      if (!moved && Math.hypot(clientX - start.x, clientY - start.y) < 4) {return;}
      moved = true;
      let rawX = Math.min(Math.max(start.geometry.x + (clientX - start.x) * scaleX, 0), canvasWidth - start.geometry.width);
      let rawY = Math.min(Math.max(start.geometry.y + (clientY - start.y) * scaleY, 0), canvasHeight - start.geometry.height);

      if (altKey) {
        onGuidesChange({});
      } else {
        const snap = computeSnap(
          { x: rawX, y: rawY, width: start.geometry.width, height: start.geometry.height },
          presentation.visuals.filter((v) => v.id !== visual.id),
          { width: canvasWidth, height: canvasHeight }
        );
        rawX = snap.x;
        rawY = snap.y;
        onGuidesChange({ x: snap.guidesX, y: snap.guidesY });
      }

      latest = { ...start.geometry, x: Math.round(rawX), y: Math.round(rawY) };
      setDraftGeometry(latest);
    };
    const finish = (commitChange: boolean) => {
      setDraftGeometry(null);
      onGuidesChange({});
      movedRecently.current = commitChange && moved;
      const next = latest;
      if (commitChange && moved && next
        && (next.x !== start.geometry.x || next.y !== start.geometry.y)) {
        onMove({ ...visual, geometry: next }, tr(`Mover ${visual.title}`, `Move ${visual.title}`));
      }
    };
    const onMovePointer = (moveEvent: PointerEvent) => apply(moveEvent.clientX, moveEvent.clientY, moveEvent.altKey);
    event.preventDefault();
    trackGesture(event.pointerId, onMovePointer, finish);
  };

  const openContextMenu = (event: React.MouseEvent<HTMLElement>) => {
    event.preventDefault();
    event.stopPropagation();
    onSelect();
    onVisualContextMenu(event.clientX, event.clientY, visual.id);
  };

  const isTight = visual.geometry.y * zoom / 100 < 52;

  return (<>
    <article
      aria-label={tr(`Editar ${visual.title}`, `Edit ${visual.title}`)}
      aria-haspopup="menu"
      aria-pressed={selected}
      className="dv-editable-visual"
      id={`dv-visual-${visual.id}`}
      data-plain={plain || undefined}
      data-captioned={captioned || undefined}
      data-pbi-text={Object.keys(text).join(' ') || undefined}
      data-selected={selected || undefined}
      data-show-title={String(visual.format_settings.show_title)}
      data-resizing={draftGeometry ? 'true' : undefined}
      data-can-move={selected && canEdit ? 'true' : undefined}
      data-moving={draftGeometry ? 'true' : undefined}
      onClickCapture={(event) => {
        if (movedRecently.current) {
          event.stopPropagation();
          event.preventDefault();
          movedRecently.current = false;
        }
      }}
      onClick={(event) => { event.stopPropagation(); onSelect(); }}
      onContextMenu={openContextMenu}
      onPointerDown={beginMove}
      onKeyDown={(event) => {
        if (event.target !== event.currentTarget) {return;}
        if (event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey)) {
          event.preventDefault();
          const rect = event.currentTarget.getBoundingClientRect();
          onSelect();
          onVisualContextMenu(rect.left, rect.top, visual.id);
          return;
        }
        if (event.key === 'Enter' || event.key === ' ') {
          if (event.key === ' ') {event.preventDefault();}
          onSelect();
        }
      }}
      role="button"
      style={style}
      tabIndex={0}
    >
      {!visual.format_settings.show_title && <span aria-hidden="true" className="dv-hidden-title">{tr('Título oculto', 'Hidden title')}</span>}
      <div className="dv-editable-content" data-visual-kind={visual.kind}>{element}</div>
      {selected && canEdit && resizeHandles().map((handle) => (
        <button
          aria-label={handle.label}
          className={`dv-resize-handle dv-resize-handle--${handle.id}`}
          data-resize-handle={handle.id}
          key={handle.id}
          onPointerDown={(event) => beginResize(event, handle.id)}
          tabIndex={-1}
          type="button"
        />
      ))}
    </article>
    {selected && canEdit && !draftGeometry && <button
      aria-expanded={isMenuOpen}
      aria-haspopup="menu"
      aria-label={tr(`Acciones de ${visual.title}`, `Actions for ${visual.title}`)}
      className="dv-visual-actions"
      id={`dv-visual-actions-${visual.id}`}
      onClick={onToggleMenu}
      style={{
        right: `${100 - ((geometry.x + geometry.width) / canvasWidth) * 100}%`,
        top: style.top,
        transform: `scale(${100 / zoom}) translate(-14px, ${isTight ? '6px' : 'calc(-100% - 6px)'})`,
      }}
      title={tr('Acciones del visual', 'Visual actions')}
      type="button"
    ><MoreIcon /></button>}
  </>);
};
