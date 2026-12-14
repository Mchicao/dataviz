import React from 'react';
import type { ParameterSpec } from './types';
import type { FilterCondition } from '../../interactions/types';

export interface ParameterControlProps {
  parameter: ParameterSpec;
  value?: unknown;
  onChange: (parameterId: string, newValue: unknown) => void;
  className?: string;
}

export function deriveParameterFilter(
  param: ParameterSpec,
  val: unknown,
): FilterCondition {
  return {
    filter_id: `param_filter_${param.id}`,
    is_interactive_slicer: true,
    name: param.name,
    operator: 'equals',
    scope: 'workbook',
    target_field: param.targetField || param.id,
    values: [val],
  };
}

export const ParameterControl: React.FC<ParameterControlProps> = ({
  parameter,
  value,
  onChange,
  className = '',
}) => {
  const currentValue = value ?? parameter.currentValue ?? parameter.defaultValue;
  const inputId = `param_ctrl_${parameter.id}`;

  const handleChange = (e: React.ChangeEvent<HTMLInputElement | HTMLSelectElement>) => {
    let newVal: unknown = e.target.value;
    if (parameter.type === 'number' || parameter.type === 'range') {
      newVal = Number(e.target.value);
    } else if (parameter.type === 'boolean') {
      newVal = (e.target as HTMLInputElement).checked;
    }
    onChange(parameter.id, newVal);
  };

  return (
    <div
      className={`dataviz-parameter-control ${className}`}
      role="group"
      aria-label={`Parameter control for ${parameter.name}`}
    >
      <label htmlFor={inputId}>{parameter.name}</label>

      {parameter.type === 'choice' && parameter.allowedValues && (
        <select
          id={inputId}
          value={String(currentValue)}
          onChange={handleChange}
          aria-label={parameter.name}
        >
          {parameter.allowedValues.map((val, idx) => (
            <option key={idx} value={String(val)}>
              {String(val)}
            </option>
          ))}
        </select>
      )}

      {parameter.type === 'range' && (
        <div>
          <input
            id={inputId}
            type="range"
            min={parameter.min ?? 0}
            max={parameter.max ?? 100}
            step={parameter.step ?? 1}
            value={Number(currentValue)}
            onChange={handleChange}
            aria-label={parameter.name}
            aria-valuemin={parameter.min ?? 0}
            aria-valuemax={parameter.max ?? 100}
            aria-valuenow={Number(currentValue)}
          />
          <span>{String(currentValue)}</span>
        </div>
      )}

      {parameter.type === 'number' && (
        <input
          id={inputId}
          type="number"
          min={parameter.min}
          max={parameter.max}
          step={parameter.step ?? 1}
          value={Number(currentValue)}
          onChange={handleChange}
          aria-label={parameter.name}
        />
      )}

      {parameter.type === 'text' && (
        <input
          id={inputId}
          type="text"
          value={String(currentValue)}
          onChange={handleChange}
          aria-label={parameter.name}
        />
      )}

      {parameter.type === 'boolean' && (
        <div>
          <input
            id={inputId}
            type="checkbox"
            checked={Boolean(currentValue)}
            onChange={handleChange}
            aria-label={parameter.name}
          />
          <span>{currentValue ? 'Enabled' : 'Disabled'}</span>
        </div>
      )}
    </div>
  );
};
