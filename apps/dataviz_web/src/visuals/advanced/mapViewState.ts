import { createContext } from 'react';
import type { MapViewState } from './types';

export interface MapViewStateContextValue {
  readonly views: Readonly<Record<string, MapViewState>>;
  readonly onChange: (visualName: string, state: MapViewState) => void;
}

export const MapViewStateContext = createContext<MapViewStateContextValue | null>(null);
