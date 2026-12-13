// The full editor for the live layer stack (Control tab): every layer's kind,
// blend, audio source and parameters.

import { useEffect, useRef, useState } from "react";
import { MiniRing } from "./MiniViz";
import { useGate, useThrottled } from "./state";
import {
  BLEND_MODES,
  LAYER_KINDS,
  LAYER_LABELS,
  PARAM_LABELS,
  defaultLayer,
  type AppConfig,
  type LayerCfg,
  type LayerKind,
} from "./types";
import LayerColorControls from "./LayerColor";
import { guardRange, useGuardrail } from "./guardrails";
import { Slider } from "./settings/fields";

function LayerEditor({ layer, index }: { layer: LayerCfg; index: number }) {
  const { client, config } = useGate();
  const guard = useGuardrail();
  const [speedMin, speedMax] = guardRange(guard, "layer_speed", -4, 4);
  const [scaleMin, scaleMax] = guardRange(guard, "layer_scale", 0.05, 5);
  const [, brightMax] = guardRange(guard, "layer_brightness", 0, 2);
  const throttledUpdate = useThrottled(
    (l: LayerCfg) => client.updateLayer(index, l),
    100,
  );
  // Local mirror so sliders feel instant while updates stream out.
  const [local, setLocal] = useState(layer);
  const dragging = useRef(false);
  useEffect(() => {
    if (!dragging.current) setLocal(layer);
  }, [layer]);

  const up = (patch: Partial<LayerCfg>) => {
    const next = { ...local, ...patch };
    setLocal(next);
    throttledUpdate(next);
  };

  const params = PARAM_LABELS[local.kind] ?? [];
  const sourceCount = config?.audio.sources.length ?? 1;

  return (
    <div
      className={`layer-card ${local.enabled ? "" : "disabled"}`}
      onPointerDown={() => (dragging.current = true)}
      onPointerUp={() => (dragging.current = false)}
    >
      <div className="layer-head">
        <MiniRing mini={`layer:${index}`} label={local.name || `Layer ${index + 1}`} />
        <input
          type="checkbox"
          checked={local.enabled}
          onChange={(e) => up({ enabled: e.target.checked })}
        />
        <select
          value={local.kind}
          onChange={(e) => up({ kind: e.target.value as LayerKind })}
        >
          {LAYER_KINDS.map((k) => (
            <option key={k} value={k}>
              {LAYER_LABELS[k]}
            </option>
          ))}
        </select>
        <select
          value={local.blend}
          onChange={(e) => up({ blend: e.target.value as LayerCfg["blend"] })}
        >
          {BLEND_MODES.map((b) => (
            <option key={b} value={b}>
              {b}
            </option>
          ))}
        </select>
        <select
          value={local.audio_source}
          onChange={(e) => up({ audio_source: Number(e.target.value) })}
        >
          {Array.from({ length: Math.max(sourceCount, 1) }, (_, i) => (
            <option key={i} value={i}>
              {config?.audio.sources[i]?.id ?? `src ${i}`}
            </option>
          ))}
        </select>
        <span className="spacer" />
        <button onClick={() => client.moveLayer(index, Math.max(0, index - 1))}>↑</button>
        <button onClick={() => client.moveLayer(index, index + 1)}>↓</button>
        <button className="danger" onClick={() => client.removeLayer(index)}>
          ✕
        </button>
      </div>
      <div className="layer-sliders">
        <Slider label="Opacity" value={local.opacity} onChange={(v) => up({ opacity: v })} />
        <Slider label="Speed" value={local.speed} min={speedMin} max={speedMax} onChange={(v) => up({ speed: v })} />
        <Slider label="Scale" value={local.scale} min={scaleMin} max={scaleMax} onChange={(v) => up({ scale: v })} />
        <Slider label="Audio" value={local.audio_amount} onChange={(v) => up({ audio_amount: v })} />
        <LayerColorControls
          hue={local.hue}
          hueRange={local.hue_range}
          saturation={local.saturation}
          brightness={local.brightness}
          onPatch={up}
        />
        <Slider label="Brightness" value={local.brightness} max={brightMax} onChange={(v) => up({ brightness: v })} />
        <Slider label="Tilt (IMU)" value={local.tilt_amount} onChange={(v) => up({ tilt_amount: v })} />
        <Slider label="Walk" value={local.walk_amount} onChange={(v) => up({ walk_amount: v })} />
        <Slider label={params[0] ?? "Param A"} value={local.param_a} onChange={(v) => up({ param_a: v })} />
        <Slider label={params[1] ?? "Param B"} value={local.param_b} onChange={(v) => up({ param_b: v })} />
        <Slider label={params[2] ?? "Param C"} value={local.param_c} onChange={(v) => up({ param_c: v })} />
        <Slider label={params[3] ?? "Param D"} value={local.param_d} onChange={(v) => up({ param_d: v })} />
      </div>
    </div>
  );
}

/** Collapsed by default: the faders above cover a show; this is for building
 *  the stack. `#control/layers` (the quick editors' "Full editor →") opens it. */
export function LayersPanel({
  config,
  open,
  onOpenChange,
}: {
  config: AppConfig;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { client } = useGate();
  const [kind, setKind] = useState<LayerKind>("noise_field");
  return (
    <details
      className="panel settings-disclosure layer-stack-editor"
      id="layer-stack-editor"
      open={open}
      onToggle={(e) => onOpenChange(e.currentTarget.open)}
    >
      <summary className="settings-disclosure-summary">
        <div>
          <h2>Layer stack editor</h2>
          <p className="hint">Every layer's pattern, blend, audio source, and parameters. Rendered bottom to top.</p>
        </div>
        <span className="settings-disclosure-meta">
          {config.layers.length} {config.layers.length === 1 ? "layer" : "layers"}
        </span>
      </summary>
      <div className="layer-stack-editor-body">
        {config.layers.map((l, i) => (
          <LayerEditor key={i} layer={l} index={i} />
        ))}
        <div className="add-row">
          <select value={kind} onChange={(e) => setKind(e.target.value as LayerKind)}>
            {LAYER_KINDS.map((k) => (
              <option key={k} value={k}>
                {LAYER_LABELS[k]}
              </option>
            ))}
          </select>
          <button onClick={() => client.addLayer(defaultLayer(kind))}>Add layer</button>
          <button
            onClick={() => {
              const have = new Set(config.layers.map((l) => l.kind));
              for (const k of LAYER_KINDS) {
                if (!have.has(k)) client.addLayer(defaultLayer(k));
              }
            }}
          >
            Add missing kinds
          </button>
        </div>
        <p className="hint">
          "Add missing kinds" gives the stack one layer of every pattern — pair it with
          Autopilot's "walk which layers play" above to tour them all hands-free.
        </p>
      </div>
    </details>
  );
}
