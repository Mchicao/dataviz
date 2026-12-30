import React, { useEffect } from 'react';
import type { PagePictureSpec, PictureColors, PictureState } from './pagePicture';
import { useStoredImage } from './useStoredImage';

interface PagePictureLayerProps {
  onChange: (state: PictureState | null) => void;
  picture: PagePictureSpec;
  style?: React.CSSProperties;
}

const COLUMNS = 64;
const ROWS = 36;

function pictureColors(image: HTMLImageElement, { fit, height, opacity, width }: PagePictureSpec): PictureColors | undefined {
  const canvas = document.createElement('canvas');
  canvas.width = COLUMNS;
  canvas.height = ROWS;
  const context = canvas.getContext('2d', { willReadFrequently: true });
  const { naturalHeight, naturalWidth } = image;
  if (!context || !naturalHeight || !naturalWidth) {return undefined;}
  const ratios = [width / naturalWidth, height / naturalHeight];
  const ratio = fit === 'none' ? 1 : fit === 'cover' ? Math.max(...ratios) : Math.min(...ratios);
  const w = fit === 'fill' ? width : naturalWidth * ratio;
  const h = fit === 'fill' ? height : naturalHeight * ratio;
  context.scale(COLUMNS / width, ROWS / height);
  context.globalAlpha = opacity;
  context.drawImage(image, (width - w) / 2, (height - h) / 2, w, h);
  let pixels: Uint8ClampedArray;
  try {
    pixels = context.getImageData(0, 0, COLUMNS, ROWS).data;
  } catch {
    return undefined;
  }
  return (rect, page) => {
    const cell = (value: number, size: number, count: number) => Math.min(count - 1, Math.max(0, Math.floor(value / size * count)));
    const under = [1, 3, 5].map((start) => Number.parseInt(page.slice(start, start + 2), 16));
    const sum = [0, 0, 0];
    let cells = 0;
    for (let y = cell(rect.top, height, ROWS); y <= cell(rect.top + rect.height, height, ROWS); y++) {
      for (let x = cell(rect.left, width, COLUMNS); x <= cell(rect.left + rect.width, width, COLUMNS); x++) {
        const at = (y * COLUMNS + x) * 4;
        const alpha = pixels[at + 3] / 255;
        for (let i = 0; i < 3; i++) {sum[i] += pixels[at + i] * alpha + under[i] * (1 - alpha);}
        cells++;
      }
    }
    return `#${sum.map((value) => Math.round(value / cells).toString(16).padStart(2, '0')).join('')}`;
  };
}

export default function PagePictureLayer({ onChange, picture, style }: PagePictureLayerProps) {
  const { content_type: mime, fit, opacity, sha256 } = picture;
  const [source, fail] = useStoredImage(sha256, mime);
  useEffect(() => onChange(source === null ? { missing: true, sha256 } : null), [onChange, sha256, source]);
  return source ? <img alt="" aria-hidden="true" className="dv-page-picture" onError={fail} src={source}
    onLoad={({ currentTarget }) => onChange({ colors: pictureColors(currentTarget, picture), sha256 })} style={{
      height: '100%', left: 0, top: 0, width: '100%', ...style, objectFit: fit, opacity, pointerEvents: 'none', position: 'absolute',
    }} /> : null;
}
