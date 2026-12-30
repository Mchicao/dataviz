import React from 'react';
import { tr } from '../../uiText';
import type { VisualProps } from './types';
import { useStoredImage } from './useStoredImage';

export { default as PagePictureLayer } from './PagePictureLayer';

function externalLink(value?: string): string | undefined {
  if (!value || value.length > 2048) {return undefined;}
  try {
    const url = new URL(value);
    if (['https:', 'http:'].includes(url.protocol) && !url.username && !url.password) {return url.href;}
  } catch {return undefined;}
  return undefined;
}

const frame: React.CSSProperties = {
  display: 'grid', width: '100%', height: '100%', minHeight: 0, minWidth: 0,
  gridTemplate: 'minmax(0, 1fr) / minmax(0, 1fr)',
  placeItems: 'center', overflow: 'hidden', overflowWrap: 'anywhere', fontSize: 13,
};

export function ImageVisual({ visual }: VisualProps) {
  const { sha256, content_type: mime, fit = 'contain', alt, href } = visual.image ?? {};
  const link = externalLink(href);
  const label = alt?.trim() || link || (visual.title !== 'image' && visual.title !== visual.name && visual.title)
    || tr('Imagen', 'Image');
  const [source, fail] = useStoredImage(sha256, mime);

  const unavailable = <span role="note">{tr('Imagen no disponible.', 'Image unavailable.')}</span>;
  let content: React.ReactNode = link ? label : null;
  if (source) {
    content = <img alt={label} src={source} onError={fail}
      style={{ width: '100%', height: '100%', minWidth: 0, minHeight: 0, objectFit: fit }} />;
  } else if (source === null || ((!sha256 || !mime) && !link)) {
    content = link ? <span>{label} · {unavailable}</span> : unavailable;
  }
  return link
    ? <a href={link} title={link} target="_blank" rel="noopener noreferrer" style={frame}>{content}</a>
    : <div style={frame}>{content}</div>;
}
