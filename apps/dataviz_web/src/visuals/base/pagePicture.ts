import type { SurfaceRect } from './surfaceContrast';

export type PictureColors = (rect: SurfaceRect, page: string) => string;

export interface PictureState {
  colors?: PictureColors;
  missing?: boolean;
  sha256: string;
}

export interface PagePictureSpec {
  content_type: string;
  fit: 'contain' | 'cover' | 'fill' | 'none';
  height: number;
  opacity: number;
  sha256: string;
  width: number;
}

export function pagePicture(image: unknown, size: unknown = image): PagePictureSpec | undefined {
  if (!image || typeof image !== 'object') {return undefined;}
  const { content_type, fit, opacity, sha256 } = image as PagePictureSpec;
  const { height, width } = size as PagePictureSpec;
  return typeof sha256 === 'string' && typeof content_type === 'string'
    && ['contain', 'cover', 'fill', 'none'].includes(fit) && opacity > 0 && opacity <= 1 && width > 0 && height > 0
    ? { content_type, fit, height, opacity, sha256, width } : undefined;
}

export const pictureSurface = ({ height, sha256, width }: PagePictureSpec, state?: PictureState | null) => (
  { background: undefined, colors: state?.sha256 === sha256 ? state.colors : undefined, id: '', picture: true, rect: { height, left: 0, top: 0, width } }
);
