interface LayeredVisual {
  kind: string;
  geometry?: Partial<Record<'x' | 'y' | 'width' | 'height' | 'z_index', number | string>>;
  layer?: number;
}

const ALIGNMENT_TOLERANCE = 4;
const MIN_CAPTION_HEIGHT = 20;
const MIN_CONTROL_HEIGHT = 24;

export function coversSlicerTop(slicer: LayeredVisual, caption: LayeredVisual): boolean {
  const box = slicer.geometry;
  const text = caption.geometry;
  if (!box || !text || caption.kind !== 'text_box') {return false;}
  const offset = Number(text.y) - Number(box.y);
  const left = Number(text.x) - Number(box.x);
  const covered = offset + Number(text.height);
  return Number(caption.layer ?? text.z_index) > Number(slicer.layer ?? box.z_index)
    && Math.abs(offset) <= ALIGNMENT_TOLERANCE && left <= ALIGNMENT_TOLERANCE
    && left + Number(text.width) >= Number(box.width) - ALIGNMENT_TOLERANCE
    && covered >= MIN_CAPTION_HEIGHT && Number(box.height) - covered >= MIN_CONTROL_HEIGHT;
}
