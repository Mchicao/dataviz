import React from 'react';
import { CanConnectData, missingTable } from '../../connections/missingData';
import type { QueryResults } from '../../runtime/types';
import { tr } from '../../uiText';
import { displayTitle, visualTypeName } from '../base/title';
import type { VisualProps } from '../base/types';

const CAUSES: readonly (readonly [RegExp, string, string])[] = [
  [/measure_influencer_target/, 'El análisis de influencias requiere una columna como objetivo. Este visual usa una medida.', 'Key influencers requires a column as its target. This visual uses a measure.'],
  [/unsupported_visual_filter/, 'No se pudo reproducir un filtro de este visual.', 'A filter on this visual could not be reproduced.'],
  [/unsupported_sort/, 'No se pudo reproducir su orden original.', 'Its original order could not be reproduced.'],
  [/unsupported_fields/, 'Usa campos o cálculos que no se pudieron convertir.', 'It uses fields or calculations that could not be converted.'],
  [/missing_relationship/, 'No se pudo determinar cómo combinar las tablas para esta agrupación.', 'The table relationships do not provide a supported join for this grouping.'],
  [/quick table calculation/, 'Usa un cálculo rápido de tabla que no se convirtió.', 'It uses a quick table calculation that was not converted.'],
  [/calculation that cannot be read/, 'Usa un cálculo que no se pudo convertir con exactitud.', 'It uses a calculation that could not be converted exactly.'],
  [/filters cannot be applied to their blended/, 'Sus filtros no se pueden aplicar a las fuentes combinadas.', 'Its filters cannot be applied to the blended sources.'],
  [/blended source/, 'Muestra un campo de una fuente combinada sin agregarlo.', 'It shows a field of a blended source without aggregating it.'],
  [/every row without adding/, 'Muestra cada fila sin agregarla, y eso no se convirtió.', 'It shows every row without aggregating it, which was not converted.'],
  [/aggregate a value in a way/, 'Usa una agregación que no está disponible.', 'It uses an aggregation that is not available.'],
  [/weekday, hour, minute/, 'Agrupa fechas por día de la semana u hora, y eso no se convirtió.', 'It groups dates by weekday or time, which was not converted.'],
  [/active many-to-one path|unambiguous entity/, 'Falta una relación única entre las tablas que usa.', 'The tables it uses lack a single clear relationship.'],
  [/opaque expression|opaque_dax/, 'Usa una fórmula DAX que no se convirtió.', 'It uses a DAX formula that was not converted.'],
];

function causeOf(visual: string, reason: string, diagnostics: unknown): readonly [RegExp, string, string] | undefined {
  const notes = Array.isArray(diagnostics) ? diagnostics.filter((note) => note?.name === visual).map((note) => String(note.reason)) : [];
  return CAUSES.find(([pattern]) => [...notes, reason].some((text) => pattern.test(text)));
}

export function UnavailableVisualData({ visual, data, diagnostics }: VisualProps & { data?: QueryResults; diagnostics?: unknown }) {
  const canConnect = React.useContext(CanConnectData);
  const reason = String(data?.reason);
  const unconverted = reason.endsWith('query_unavailable') || reason === 'opaque_dax_execution_unavailable';
  const cause = unconverted ? causeOf(visual.name, reason, diagnostics) : undefined;
  const message = missingTable(data) ? (canConnect
    ? tr('Faltan datos. Abre Conexiones en el editor para cargar las tablas.', 'Missing data. Open Connections in the editor to load tables.')
    : tr('Faltan datos de las tablas de este visual.', 'Table data is missing for this visual.'))
    : reason === 'data_role_required' ? tr(
      'No tienes un rol de datos en este tablero, por eso sus filas están ocultas. Pide al dueño del proyecto que te agregue a uno.',
      'You have no data role in this dashboard, so its rows are hidden. Ask the project owner to add you to one.',
    )
    : reason === 'data_model_absent' ? tr('El archivo no incluye un modelo de datos.', 'The file contains no data model.')
      : reason === 'query_execution_unavailable' ? tr('La consulta falló.', 'The query failed.')
        : cause ? tr(cause[1], cause[2])
          : unconverted ? tr('No se pudo convertir la consulta original.', 'The original query could not be converted.')
            : tr('Faltan los resultados de este visual.', 'The results of this visual are missing.');
  const name = visualTypeName(displayTitle(visual.title, visual.name));
  return (
    <section className="dv-visual-data-unavailable" role="note">
      <p title={`${name}: ${message}`}><strong>{name}</strong> <span>{message}</span></p>
    </section>
  );
}
