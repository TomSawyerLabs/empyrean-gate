// Shared numeric controls for the Settings sections and the layer stack editor.

import { useEffect, useState } from "react";

export function Slider({
  label,
  value,
  min = 0,
  max = 1,
  step = 0.01,
  onChange,
}: {
  label: string;
  value: number;
  min?: number;
  max?: number;
  step?: number;
  onChange: (v: number) => void;
}) {
  return (
    <label className="slider-row">
      <span>{label}</span>
      <input
        type="range"
        min={min}
        max={max}
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
      />
      <span className="slider-val">{value.toFixed(2)}</span>
    </label>
  );
}

export function NumberField({
  label,
  value,
  onCommit,
  step = 1,
  min,
  max,
}: {
  label: string;
  value: number;
  onCommit: (v: number) => void;
  step?: number;
  min?: number;
  max?: number;
}) {
  const [text, setText] = useState(String(value));
  useEffect(() => setText(String(value)), [value]);
  const commit = () => {
    const v = Number(text);
    if (!Number.isNaN(v) && v !== value) onCommit(v);
  };
  const hasRange = min !== undefined && max !== undefined;
  const slider = Number(text);
  return (
    <label className={hasRange ? "field-row with-slider" : "field-row"}>
      <span>{label}</span>
      {hasRange && (
        <input
          type="range"
          min={min}
          max={max}
          step={step}
          value={Number.isNaN(slider) ? value : slider}
          onChange={(e) => setText(e.target.value)}
          onPointerUp={commit}
          onKeyUp={commit}
          onBlur={commit}
        />
      )}
      {/* No min/max here on purpose: the slider covers the common range, typing
          stays unrestricted for the rig that exceeds it. */}
      <input
        type="number"
        value={text}
        step={step}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
      />
    </label>
  );
}
