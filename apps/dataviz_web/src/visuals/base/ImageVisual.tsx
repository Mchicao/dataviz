import React, { useContext, useEffect, useState } from 'react';
import { loadRuntimeClient } from '../../runtime/deferred';
import { tr } from '../../uiText';
import { ImageClientContext } from './imageClient';
import type { VisualProps } from './types';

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
  const { endpoint, authToken, baseUrl, fetchImpl } = useContext(ImageClientContext);
  const { sha256, content_type: mime, fit = 'contain', alt, href } = visual.image ?? {};
  const link = externalLink(href);
  const label = alt?.trim() || link || (visual.title !== 'image' && visual.title !== visual.name && visual.title)
    || tr('Imagen', 'Image');
  const [source, setSource] = useState<string | null>();
  useEffect(() => {
    setSource(undefined);
    if (!sha256 || !mime) {return;}
    const controller = new AbortController();
    const { signal } = controller;
    let objectUrl: string | undefined;
    void loadRuntimeClient().then((client) => client.fetchDashboardImage({
      endpoint, authToken, baseUrl, fetchImpl, signal,
    }, sha256, mime)).then((blob) => {
      if (signal.aborted) {return;}
      objectUrl = URL.createObjectURL(blob);
      setSource(objectUrl);
    }).catch(() => {
      if (!signal.aborted) {setSource(null);}
    });
    return () => {
      controller.abort();
      if (objectUrl) {URL.revokeObjectURL(objectUrl);}
    };
  }, [authToken, baseUrl, endpoint, fetchImpl, mime, sha256]);

  const unavailable = <span role="note">{tr('Imagen no disponible.', 'Image unavailable.')}</span>;
  let content: React.ReactNode = link ? label : null;
  if (source) {
    content = <img alt={label} src={source} onError={() => setSource(null)}
      style={{ width: '100%', height: '100%', minWidth: 0, minHeight: 0, objectFit: fit }} />;
  } else if (source === null || ((!sha256 || !mime) && !link)) {
    content = link ? <span>{label} · {unavailable}</span> : unavailable;
  }
  return link
    ? <a href={link} title={link} target="_blank" rel="noopener noreferrer" style={frame}>{content}</a>
    : <div style={frame}>{content}</div>;
}
