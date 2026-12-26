import { createContext } from 'react';
import type { FetchRuntimeOptions } from '../../runtime/client';

export const ImageClientContext = createContext<FetchRuntimeOptions>({});
