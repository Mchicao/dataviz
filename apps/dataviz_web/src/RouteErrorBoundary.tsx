import React from 'react';
import { tr } from './uiText';

interface RouteErrorBoundaryState {
  error: string;
}

interface RouteErrorBoundaryProps {
  children?: React.ReactNode;
}

export class RouteErrorBoundary extends React.Component<RouteErrorBoundaryProps, RouteErrorBoundaryState> {
  state: RouteErrorBoundaryState = { error: '' };

  static getDerivedStateFromError(error: unknown): RouteErrorBoundaryState {
    return { error: error instanceof Error ? error.message : tr('No se pudo cargar la vista.', 'The view could not be loaded.') };
  }

  render(): React.ReactNode {
    if (!this.state.error) {return this.props.children;}
    return (
      <main className="dv-route-error" role="alert">
        <h1>{tr('No se pudo cargar DataVIZ', 'DataVIZ could not be loaded')}</h1>
        <p>{this.state.error}</p>
        <button onClick={() => window.location.reload()} type="button">{tr('Reintentar', 'Retry')}</button>
      </main>
    );
  }
}
