// Live: the merged view + draw surface. The array view is always as large as the
// window allows; the controls flow into whatever space the aspect ratio leaves —
// side columns when wide, top/bottom bars when tall, and tucked into the corners
// (which the circle never reaches) when squarish. The empty ring center carries
// the title and live status. Tap anywhere = burst, or the selected shape stamped
// where it landed; drag = draw with the pen.
//
// v0.5.0 through v0.5.7 replaced this with a drag-and-resize "control deck" grid.
// It was more layout to maintain than it was worth, and the circle stopped being
// the largest thing the window could hold. The mode switch here is pure CSS
// (aspect-ratio media queries), so it is right at first paint with no resize
// observer to get wrong.

import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { EFFECTS, GROW_MODES, growValue, isShape, SHAPES, type GrowMode } from "./effects";
import EffectPad from "./EffectPad";
import GateCanvas from "./GateCanvas";
import LayerQuickEdit, { type QuickEditAnchor } from "./LayerQuickEdit";
import ShapeQuickEdit, { type ShapeEditAnchor } from "./ShapeQuickEdit";
import { loadShapeStyle, saveShapeStyle, type ShapeStyle } from "./shapeStyle";
import { useHoldMenu } from "./longPress";
import CustomColorPicker from "./CustomColorPicker";
import { installDragRouter } from "./dragRouter";
import { QuickSettingsEditor, QuickSettingsPanel } from "./LiveQuickSettings";
import {
  BUILTIN_LIVE_COLORS,
  hsvToHex,
  loadCustomLiveColors,
  loadSelectedLiveColor,
  saveCustomLiveColors,
  saveSelectedLiveColor,
  type LiveColor,
} from "./liveColors";
import { loadQuickSettings, saveQuickSettings } from "./quickSettings";
import { contenders } from "./sacnPeers";
import { MiniRing, MiniTap } from "./MiniViz";
import { tapsAsRing } from "@empyrean-gate/patch-web/editor";
import ClientRoster from "./ClientRoster";
import ShapeIcon from "./ShapeIcon";
import Sparkbars from "./Sparkbars";
import { HITCH_METER_MAX, HITCH_WARN_PER_SEC, hitchesNow } from "./frameTiming";
import { useGate, useThrottled } from "./state";
import ToolIcon, { type ToolKind } from "./ToolIcon";
import type { LayerCfg, RenderConfig, ShapeKind } from "./types";
import { guardRange, useGuardrail } from "./guardrails";

/** One layer in the Live cluster: tap toggles it, hold or right-click edits it. */
function LayerChip({
  layer,
  index,
  onToggle,
  onQuickEdit,
}: {
  layer: LayerCfg;
  index: number;
  onToggle: () => void;
  onQuickEdit: (x: number, y: number) => void;
}) {
  const hold = useHoldMenu({ onOpen: onQuickEdit, onClick: onToggle });
  // The thumbnail renders whether the layer is on or off — off-air layers
  // get a cell from the mini bus too — so the chip shows what a tap adds.
  return (
    <button className={layer.enabled ? "active" : ""} {...hold}>
      <MiniRing mini={`layer:${index}`} label={layer.name || `Layer ${index + 1}`} />
      <span className="live-layer-dot" />
      <span>{layer.name || `Layer ${index + 1}`}</span>
    </button>
  );
}

/** Always-visible level slider for one playing layer: the pattern's major knob
 *  with no hidden gesture. The ✎ opens the same quick editor the long-press
 *  does — a visible route to the rest of the knobs. */
function LayerLevelRow({
  layer,
  index,
  onEdit,
}: {
  layer: LayerCfg;
  index: number;
  onEdit: (x: number, y: number) => void;
}) {
  const { client } = useGate();
  const throttled = useThrottled((l: LayerCfg) => client.updateLayer(index, l), 100);
  // Local mirror + drag flag, same shape as LayerQuickEdit: instant thumb,
  // and a config echo cannot yank it mid-gesture.
  const [local, setLocal] = useState(layer.opacity);
  const dragging = useRef(false);
  useEffect(() => {
    if (!dragging.current) setLocal(layer.opacity);
  }, [layer.opacity]);
  return (
    <div className="layer-level-row">
      <MiniRing mini={`layer:${index}`} label={layer.name || `Layer ${index + 1}`} />
      <span className="layer-level-name">{layer.name || `Layer ${index + 1}`}</span>
      <input
        type="range"
        min={0}
        max={1}
        step={0.01}
        value={local}
        aria-label={`${layer.name || `Layer ${index + 1}`} level`}
        onPointerDown={() => (dragging.current = true)}
        onPointerUp={() => (dragging.current = false)}
        onChange={(event) => {
          const value = Number(event.target.value);
          setLocal(value);
          throttled({ ...layer, opacity: value });
        }}
      />
      <button
        className="layer-level-edit"
        aria-label={`Edit ${layer.name || `layer ${index + 1}`}`}
        onClick={(event) => onEdit(event.clientX, event.clientY)}
      >
        ✎
      </button>
    </div>
  );
}

/** A shape pad: tap arms the array with that figure, hold or right-click opens
 *  how figures are drawn. Same gesture as the layer chips, different subject. */
function ShapePad({
  shape,
  active,
  onSelect,
  onEditStyle,
}: {
  shape: { kind: ShapeKind; label: string; key: string };
  active: boolean;
  onSelect: () => void;
  onEditStyle: (x: number, y: number) => void;
}) {
  const hold = useHoldMenu({ onOpen: onEditStyle, onClick: onSelect });
  return (
    <button
      className={`shape-btn ${active ? "active" : ""}`}
      aria-pressed={active}
      data-drag-fire
      {...hold}
    >
      <ShapeIcon kind={shape.kind} />
      {shape.label}
      <span className="key-hint">{shape.key}</span>
    </button>
  );
}

/** What a press on the array does: fire a burst, draw with a pen, or stamp a
 *  shape. One tool at a time — the canvas has no gesture guessing. */
type LiveTool = ToolKind | ShapeKind;

const TOOLS: { kind: ToolKind; label: string }[] = [
  { kind: "tap", label: "Tap" },
  { kind: "glow", label: "Glow" },
  { kind: "ripple", label: "Ripple" },
  { kind: "sparkle", label: "Sparkle" },
  { kind: "comet", label: "Comet" },
  { kind: "ring", label: "Ring" },
  { kind: "beam", label: "Beam" },
  { kind: "ember", label: "Ember" },
];

export default function Live() {
  const { client, config, status, beatAt, admin } = useGate();
  const [speedMin, speedMax] = guardRange(useGuardrail(), "master_speed", 0, 4);
  const [tool, setTool] = useState<LiveTool>("tap");
  const [growMode, setGrowMode] = useState<GrowMode>("static");
  const [quickEdit, setQuickEdit] = useState<QuickEditAnchor | null>(null);
  const [shapeEdit, setShapeEdit] = useState<ShapeEditAnchor | null>(null);
  const [shapeStyle, setShapeStyle] = useState<ShapeStyle>(loadShapeStyle);
  const [color, setColor] = useState<LiveColor>(loadSelectedLiveColor);
  const [customColors, setCustomColors] = useState<LiveColor[]>(loadCustomLiveColors);
  const [showColorPicker, setShowColorPicker] = useState(false);
  const [size, setSize] = useState(0.12);
  const [queuePos, setQueuePos] = useState(0);
  const [brightness, setBrightnessLocal] = useState(1);
  const [masterSpeed, setMasterSpeedLocal] = useState(1);
  const [floorLevel, setFloorLevelLocal] = useState(1);
  const [masterHue, setMasterHueLocal] = useState(0);
  const [masterHueAmount, setMasterHueAmountLocal] = useState(1);
  const [masterHueLoose, setMasterHueLooseLocal] = useState(0);
  const [shortcuts, setShortcuts] = useState(loadQuickSettings);
  // The roster folds under the "clients" stat: who is on the floor, in
  // arrival order, what they last did, and a Block per device.
  const [rosterOpen, setRosterOpen] = useState(false);
  const [shortcutEditorId, setShortcutEditorId] = useState<string | null>(null);
  const [editingShortcuts, setEditingShortcuts] = useState(false);
  // Squarish windows have no leftover width for a column, so the controls that
  // do not fit a canvas corner live behind this toggle. It is display:none in
  // every other mode — there the side columns already show everything.
  const [showMore, setShowMore] = useState(false);
  const beatDotRef = useRef<HTMLDivElement>(null);
  const pageRef = useRef<HTMLDivElement>(null);

  // Drag-across triggering: every pad marked data-drag-fire also fires when a
  // pressed pointer slides onto it. See dragRouter.ts for the rules.
  useEffect(() => {
    const page = pageRef.current;
    if (!page) return;
    return installDragRouter(page);
  }, []);

  const setBrightness = useThrottled((value: number) =>
    client.setMaster({ brightness: value }),
  );
  const setMasterSpeed = useThrottled((value: number) => client.setMaster({ speed: value }));
  // Floor input: the crowd's taps, strokes and pads, as one level. 0 mutes
  // the play surface (glided, never a cut) without touching the layers.
  const setFloorLevel = useThrottled((value: number) => client.setMaster({ floor: value }));
  const setMasterHue = useThrottled((value: number) => client.setMasterHue({ hue: value }));
  // The Amount slider IS the on/off switch: 0 disables, anything above enables.
  // The backend keeps its enabled flag (old configs still work); the UI just
  // never shows a separate toggle for it.
  const setMasterHueAmount = useThrottled((value: number) =>
    client.setMasterHue({ enabled: value > 0, amount: value }),
  );
  // Flourishes is a plain 0..1 slider too: 0 = strict pull, up = far-off hues
  // keep their identity. (A bool through v0.10.15; the shader always scaled.)
  const setMasterHueLoose = useThrottled((value: number) =>
    client.setMasterHue({ loose: value }),
  );

  useEffect(() => {
    saveCustomLiveColors(customColors);
  }, [customColors]);

  useEffect(() => {
    saveSelectedLiveColor(color);
  }, [color]);

  useEffect(() => {
    saveQuickSettings(shortcuts);
  }, [shortcuts]);

  useEffect(() => {
    saveShapeStyle(shapeStyle);
  }, [shapeStyle]);

  // Config echoes must not yank a thumb out from under a finger: while a master
  // fader is mid-drag the local mirrors are the truth, and the echo of our own
  // throttled send re-syncs everything after release. Tracked per pointer, so
  // two fingers on two faders don't release each other.
  const masterDragging = useRef(new Set<number>());
  useEffect(() => {
    if (!config || masterDragging.current.size > 0) return;
    setBrightnessLocal(config.render.master_brightness);
    setMasterSpeedLocal(config.render.master_speed);
    setFloorLevelLocal(config.render.floor_level);
    setMasterHueLocal(config.render.master_hue);
    // Amount doubles as the on/off switch, so a disabled master hue reads 0
    // regardless of the amount the backend remembered.
    setMasterHueAmountLocal(
      config.render.master_hue_enabled ? config.render.master_hue_amount : 0,
    );
    setMasterHueLooseLocal(config.render.master_hue_loose);
  }, [
    config?.render.master_brightness,
    config?.render.master_speed,
    config?.render.floor_level,
    config?.render.master_hue,
    config?.render.master_hue_amount,
    config?.render.master_hue_enabled,
    config?.render.master_hue_loose,
  ]);

  // Viewer-slot queue: >0 means the preview is rationed and we're waiting.
  useEffect(() => {
    return client.onMessage((m) => {
      if (m.type === "preview_queue") setQueuePos(m.position);
    });
  }, [client]);

  useEffect(() => {
    let raf = 0;
    const tick = () => {
      const dot = beatDotRef.current;
      if (dot) {
        const age = performance.now() - Math.max(...beatAt.current);
        const a = Math.max(0, 1 - age / 300);
        dot.style.opacity = String(0.15 + a * 0.85);
        dot.style.transform = `scale(${1 + a * 0.6})`;
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [beatAt]);

  const activeSource = status?.audio.find((a) => a.active);
  // Status BPM is the true musical tempo. Half/Double changes how visuals
  // divide the beat (and the pulse dot shows it); the number never moves.
  const autoBpm = status?.rhythm?.bpm ?? activeSource?.bpm ?? 0;
  const manualBpm = config?.render.manual_bpm ?? null;
  const bpm = manualBpm ?? autoBpm;
  const externalClockTrusted = Boolean(
    status?.rhythm?.active &&
    !status.rhythm?.using_fallback &&
    (status.rhythm?.source === "midi_clock" || status.rhythm?.source === "pro_dj_link"),
  );
  // External clocks are authoritative. Audio-derived estimates still need enough
  // confidence to avoid presenting noise as a real tempo.
  const bpmTrusted = manualBpm !== null || externalClockTrusted || (activeSource?.bpm_confidence ?? 0) >= 0.35;

  const setTempo = (patch: Partial<Pick<RenderConfig, "beat_time" | "manual_bpm">>) => {
    if (!config) return;
    client.setConfig({ ...config, render: { ...config.render, ...patch } });
  };

  // The BPM fader mirrors locally and throttles its sends like the master
  // faders do: every nudge round-trips a full set_config, and a slider that
  // waits for that echo stutters under a finger.
  const [bpmLocal, setBpmLocal] = useState(120);
  const bpmDragging = useRef(false);
  useEffect(() => {
    if (manualBpm !== null && !bpmDragging.current) setBpmLocal(manualBpm);
  }, [manualBpm]);
  const sendManualBpm = useThrottled((value: number) => setTempo({ manual_bpm: value }));

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        e.metaKey ||
        e.ctrlKey ||
        e.altKey ||
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        e.target instanceof HTMLSelectElement ||
        (e.target instanceof HTMLElement && e.target.isContentEditable)
      ) {
        return;
      }
      // A shape key arms the array the same way its pad does, rather than firing
      // one somewhere arbitrary — where a figure lands is the whole point of it.
      const shape = SHAPES.find((s) => s.key === e.key.toLowerCase());
      if (shape) {
        e.preventDefault();
        setTool((current) => (current === shape.kind ? "tap" : shape.kind));
        return;
      }
      // Tempo is show control; guests keep the shape keys above.
      if (!admin) return;
      const beatTime =
        e.key === "-" || e.code === "NumpadSubtract"
          ? "half"
          : e.key === "+" || e.code === "NumpadAdd"
            ? "double"
            : e.key === "="
              ? "normal"
              : null;
      if (!beatTime) return;
      e.preventDefault();
      setTempo({ beat_time: beatTime });
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [config, client, admin]);

  const shapeTool: ShapeKind | null = isShape(tool) ? tool : null;
  const penTool = tool === "tap" || isShape(tool) ? null : tool;

  const pens = (
    <div className="cluster pens">
      {TOOLS.map((t) => (
        <button
          key={t.kind}
          className={`pen-btn ${tool === t.kind ? "active" : ""}`}
          data-drag-fire
          onClick={() => setTool(t.kind)}
        >
          <ToolIcon kind={t.kind} />
          {t.label}
        </button>
      ))}
    </div>
  );

  const effects = (
    <div className="cluster effects">
      {EFFECTS.map((e) => (
        <EffectPad key={e.kind} effect={e} trigger={(fx) => client.triggerEffect(fx)}
          color={{ hue: color.hue, saturation: color.saturation, brightness: color.brightness }} />
      ))}
    </div>
  );

  // Shapes are placed, not fired: picking one arms the array so every press
  // stamps that figure where it lands, at the Size slider's size.
  const shapes = (
    <div className="cluster shapes" aria-label="Shapes">
      <div className="shape-grid">
        {SHAPES.map((s) => (
          <ShapePad
            key={s.kind}
            shape={s}
            active={tool === s.kind}
            onSelect={() => setTool(s.kind)}
            onEditStyle={(x, y) => setShapeEdit({ kind: s.kind, x, y })}
          />
        ))}
      </div>
      <div className="shape-grow-row" role="group" aria-label="Stamp size over time">
        {GROW_MODES.map((m) => (
          <button
            key={m.mode}
            className={growMode === m.mode ? "active" : ""}
            data-drag-fire
            onClick={() => setGrowMode(m.mode)}
            aria-pressed={growMode === m.mode}
          >
            {m.label}
          </button>
        ))}
      </div>
      <p className="cluster-hint">
        {shapeTool ? "Tap the array to stamp" : "Pick a shape, then tap the array"}
        {" · hold a shape for edge/fill"}
      </p>
    </div>
  );

  const colors = (
    <div className="cluster swatches">
      {[...BUILTIN_LIVE_COLORS, ...customColors].map((entry) => (
        <button
          key={entry.id}
          className={`swatch ${color.id === entry.id ? "active" : ""}`}
          style={{ background: entry.hex }}
          data-drag-fire
          onClick={() => setColor(entry)}
          aria-label={entry.label}
        />
      ))}
      <button
        className="swatch custom-color-button"
        onClick={() => setShowColorPicker(true)}
        aria-label="Choose and save a custom color"
      >
        +
      </button>
    </div>
  );

  const sizeCtl = (
    <div className="cluster size-ctl">
      <label className="slider-row">
        <span>Size</span>
        <input
          type="range"
          min={0.03}
          max={0.4}
          step={0.01}
          value={size}
          onChange={(e) => setSize(Number(e.target.value))}
        />
      </label>
    </div>
  );

  // Tempo, masters, quick settings, and the layer stack are show control: the
  // backend refuses them from guest connections, so guests don't see them.
  // Drawing, shapes, effects, and colors below stay for everyone.
  const tempoCtl = admin && config ? (
    <div className="cluster tempo-menu" aria-label="Lighting tempo">
      <div className="tempo-time-grid">
        {([
          { time: "half", label: "Half", key: "−" },
          { time: "normal", label: "1×", key: "=" },
          { time: "double", label: "Double", key: "+" },
        ] as const).map(({ time, label, key }) => (
          <button
            key={time}
            className={`effect-btn ${config.render.beat_time === time ? "active" : ""}`}
            data-drag-fire
            onClick={() => setTempo({ beat_time: time })}
            aria-label={`${label} time`}
          >
            {label}
            <span className="key-hint">{key}</span>
          </button>
        ))}
      </div>
      <div className="tempo-mode-row">
        <button
          className={manualBpm === null ? "active" : ""}
          onClick={() => setTempo({ manual_bpm: null })}
        >
          Auto
        </button>
        <button
          className={manualBpm !== null ? "active" : ""}
          onClick={() =>
            setTempo({ manual_bpm: Math.round(Math.min(240, Math.max(10, autoBpm || 120))) })
          }
        >
          Manual
        </button>
      </div>
      {manualBpm !== null && (
        <label className="tempo-slider">
          <input
            type="range"
            min={10}
            max={240}
            step={1}
            value={bpmLocal}
            onPointerDown={() => (bpmDragging.current = true)}
            onPointerUp={() => (bpmDragging.current = false)}
            onPointerCancel={() => (bpmDragging.current = false)}
            onChange={(e) => {
              const value = Number(e.target.value);
              setBpmLocal(value);
              sendManualBpm(value);
            }}
          />
          <span>{bpmLocal.toFixed(0)}</span>
        </label>
      )}
    </div>
  ) : null;

  // Every master fader owns the pointer for its whole gesture (see
  // masterDragging above). Native range inputs already capture the pointer, so
  // this only has to mark the gesture's start and end.
  const masterDrag = {
    onPointerDown: (e: ReactPointerEvent) => masterDragging.current.add(e.pointerId),
    onPointerUp: (e: ReactPointerEvent) => masterDragging.current.delete(e.pointerId),
    onPointerCancel: (e: ReactPointerEvent) => masterDragging.current.delete(e.pointerId),
  };

  const master = admin && config ? (
    <div className="cluster master-ctl">
      <label className="slider-row">
        <span>Brightness</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={brightness}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setBrightnessLocal(value);
            setBrightness(value);
          }}
        />
        <span className="slider-val">{brightness.toFixed(2)}</span>
      </label>
      <label className="slider-row">
        <span>Speed</span>
        <input
          type="range"
          min={speedMin}
          max={speedMax}
          step={0.05}
          value={masterSpeed}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setMasterSpeedLocal(value);
            setMasterSpeed(value);
          }}
        />
        <span className="slider-val">{masterSpeed.toFixed(2)}×</span>
      </label>
      <label className="slider-row">
        <span>Floor input</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={floorLevel}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setFloorLevelLocal(value);
            setFloorLevel(value);
          }}
        />
        <span className="slider-val">{floorLevel <= 0 ? "muted" : floorLevel.toFixed(2)}</span>
      </label>
      {/* No on/off toggle for master hue: the Amount slider is the switch.
          Anything above 0 pulls the composite toward the hue; 0 is off. */}
      <label className="slider-row">
        <span>Hue</span>
        <input
          className="hue-slider"
          type="range"
          min={0}
          max={1}
          step={0.005}
          value={masterHue}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setMasterHueLocal(value);
            setMasterHue(value);
          }}
        />
        <span className="slider-val">
          <span className="hue-swatch" style={{ background: hsvToHex(masterHue, 0.9, 1) }} />
        </span>
      </label>
      <label className="slider-row">
        <span>Hue amount</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={masterHueAmount}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setMasterHueAmountLocal(value);
            setMasterHueAmount(value);
          }}
        />
        <span className="slider-val">
          {masterHueAmount > 0 ? masterHueAmount.toFixed(2) : "off"}
        </span>
      </label>
      <label className="slider-row">
        <span>Flourishes</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={masterHueLoose}
          {...masterDrag}
          onChange={(event) => {
            const value = Number(event.target.value);
            setMasterHueLooseLocal(value);
            setMasterHueLoose(value);
          }}
        />
        <span className="slider-val">
          {masterHueLoose > 0 ? masterHueLoose.toFixed(2) : "strict"}
        </span>
      </label>
    </div>
  ) : null;

  // The deck put the shortcut editor behind a widget handle that only existed in
  // deck-edit mode. With the deck gone the cluster carries its own toggle: a mode
  // switch rather than a long-press, because a "hold" shortcut already owns the
  // long press.
  const quick = admin ? (
    <div className={`cluster quick-ctl ${editingShortcuts ? "editing" : ""}`}>
      <QuickSettingsPanel
        shortcuts={shortcuts}
        editing={editingShortcuts}
        onEdit={(id) => setShortcutEditorId(id)}
      />
      {shortcuts.length > 0 && (
        <div className="quick-settings-actions">
          <button
            className={editingShortcuts ? "active" : ""}
            aria-pressed={editingShortcuts}
            onClick={() => setEditingShortcuts((current) => !current)}
          >
            {editingShortcuts ? "✓ Done" : "✎ Edit"}
          </button>
          <button onClick={() => setShortcutEditorId("")}>+ Add</button>
        </div>
      )}
    </div>
  ) : null;

  const layers = admin && config ? (
    <div className="cluster live-layer-list-wrap">
      <div className="live-layer-list">
        {config.layers.map((layer, index) => (
          <LayerChip
            key={`${layer.name}-${index}`}
            layer={layer}
            index={index}
            onToggle={() => client.updateLayer(index, { ...layer, enabled: !layer.enabled })}
            onQuickEdit={(x, y) => setQuickEdit({ index, x, y })}
          />
        ))}
      </div>
      {config.layers.some((l) => l.enabled) && (
        <div className="live-layer-levels">
          {config.layers.map((layer, index) =>
            layer.enabled ? (
              <LayerLevelRow
                key={`${layer.name}-${index}`}
                layer={layer}
                index={index}
                onEdit={(x, y) => setQuickEdit({ index, x, y })}
              />
            ) : null,
          )}
        </div>
      )}
      {/* The gesture is invisible without this, and a `title=` tooltip would be
          invisible on the touch screen this is mostly used from. */}
      <p className="cluster-hint">Tap a chip to toggle it · ✎ for every knob</p>
    </div>
  ) : null;

  // The patch on air's Debug nodes whose Show on Live is on (plans/debug-node.md):
  // what a patch's author marked as worth watching during a show. None flagged,
  // no cluster, and nothing subscribes to minis for them.
  const taps =
    admin && status && status.patch_taps.length > 0 ? (
      <div className="cluster live-taps" aria-label="Debug taps">
        {status.patch_taps.map((tap) => (
          <div key={tap.id} className="live-tap">
            <MiniTap id={tap.id} shape={tap.shape} label={tap.label} />
            {tapsAsRing(tap.shape) && <span>{tap.label}</span>}
          </div>
        ))}
        <p className="cluster-hint">Debug taps the patch on air shows on Live</p>
      </div>
    ) : null;

  const showStatus = (
    <div className="cluster live-status-grid">
      <div><strong>{bpm > 0 ? bpm.toFixed(0) : "—"}</strong><span>BPM</span></div>
      <div><strong>{status?.engine_fps.toFixed(0) ?? "—"}</strong><span>FPS</span></div>
      <div><strong>{status?.sacn_enabled ? status.sacn_pps : "off"}</strong><span>sACN pkt/s</span></div>
      <button
        className={`live-status-clients ${rosterOpen ? "open" : ""}`}
        aria-expanded={rosterOpen}
        onClick={() => setRosterOpen((v) => !v)}
      >
        <strong>{status?.clients ?? "—"}</strong>
        <span>clients {rosterOpen ? "▴" : "▾"}</span>
      </button>
      {rosterOpen && (
        <div className="live-status-roster">
          <ClientRoster compact />
        </div>
      )}
    </div>
  );

  // Ring chip state: contention outranks "enabled but nothing on the wire",
  // which outranks the ordinary healthy case.
  const contested = contenders(status?.sacn_peers ?? []);
  const outputLevel =
    contested.length > 0 ? "contended" : status?.sacn_pps === 0 ? "stalled" : "live";

  const canvas = (
    <div className="live-canvas-wrap">
      <GateCanvas
        rawTouch={
          status?.patch_touch
            ? { hue: color.hue, saturation: color.saturation, brightness: color.brightness }
            : undefined
        }
        drawPen={penTool === null ? undefined : {
          pen: penTool,
          hue: color.hue,
          saturation: color.saturation,
          brightness: color.brightness,
          size,
          intensity: 1,
        }}
        onTap={
          tool === "tap" || shapeTool
            ? (angle, radius) =>
                client.triggerEffect({
                  kind: shapeTool ?? "burst",
                  angle,
                  radius,
                  hue: color.hue,
                  saturation: color.saturation,
                  brightness: color.brightness,
                  // The slider is a pen radius; 0.12 is its default, so a
                  // centred slider means "1×" for everything triggered by a tap.
                  size: size / 0.12,
                  grow: shapeTool ? growValue(growMode) : 0,
                  ...(shapeTool ? shapeStyle : {}),
                })
            : undefined
        }
      />
      {queuePos > 0 && (
        <div className="queue-banner">
          Live view is full — you're #{queuePos} in line. Taps, drawing, and effects
          still reach the lights!
        </div>
      )}
      <div className="ring-center">
        <div className="ring-title">Empyrean Gate</div>
        <div className="ring-status">
          <div ref={beatDotRef} className="beat-dot" />
          <span>
            {bpm > 0 && bpmTrusted
              ? `${bpm.toFixed(0)} BPM${manualBpm !== null ? " manual" : status?.rhythm?.using_fallback ? " fallback" : status?.rhythm?.source === "midi_clock" ? " MIDI" : status?.rhythm?.source === "pro_dj_link" ? " LINK" : ""}`
              : bpm > 0
                ? "finding beat…"
                : "no beat"}
          </span>
        </div>
        {/* One grid for both meters, so the bars share a column and line up
            with each other instead of each row centring itself around its own
            label width ("60 fps" is a lot narrower than "11520 pkt/s"). */}
        {status && (
          <div className="ring-meters">
            <Sparkbars
              data={status.fps_history}
              color="#38d1c2"
              label="fps"
              value={String(status.fps_history.at(-1) ?? 0)}
            />
            <Sparkbars
              data={status.load_history}
              color="#ffb347"
              label="load"
              value={`${status.load_history.at(-1) ?? 0}%`}
              warn={status.load_warning}
            />
            <Sparkbars
              data={status.late_history}
              color="#ff5c7a"
              label="hitches"
              value={String(hitchesNow(status))}
              warn={hitchesNow(status) >= HITCH_WARN_PER_SEC}
              max={HITCH_METER_MAX}
            />
            {status.sacn_enabled && (
              <Sparkbars
                data={status.pps_history}
                color="#7c5cff"
                label="pkt/s"
                value={String(status.sacn_pps)}
                warn={status.sacn_pps === 0}
              />
            )}
          </div>
        )}
        {status?.sacn_enabled && (
          // Quiet when everything is fine, loud only when something else is
          // driving the rig. The detail lives in the app-wide banner; there is
          // room for a verdict here, not an explanation.
          <span className={`ring-output ${outputLevel}`}>
            <span className="ring-output-dot" />
            {outputLevel === "contended"
              ? contested.length === 1
                ? "1 rival source"
                : `${contested.length} rival sources`
              : outputLevel === "stalled"
                ? "sACN idle"
                : "sACN"}
          </span>
        )}
      </div>
      {/* Square-ish windows: controls float in the corners the circle never
          reaches. Visibility is pure CSS (aspect-ratio media queries), so the
          layout is right at first paint with no resize-observer fragility. */}
      <div className="corner-stack tl">
        <div className="corner-card">{pens}</div>
        <div className="corner-card">{shapes}</div>
      </div>
      <div className="corner-stack tr">
        <div className="corner-card">{effects}</div>
        {tempoCtl && <div className="corner-card">{tempoCtl}</div>}
      </div>
      <div className="corner bl">{colors}</div>
      <div className="corner br">{sizeCtl}</div>
      {/* Squarish only: four corners cannot hold ten clusters, so this reveals
          the side columns as an overlay sheet instead of duplicating them. */}
      <button
        className="live-more-toggle"
        aria-expanded={showMore}
        onClick={() => setShowMore((current) => !current)}
      >
        {showMore ? "× Close controls" : "⋯ All controls"}
      </button>
    </div>
  );

  return (
    <div ref={pageRef} className={`live-page ${showMore ? "more-open" : ""}`}>
      {/* Column A is the drawing hand: every cluster that shapes what the next
          touch on the array does — tool, figure, color, size — plus the effect
          pads. The palette lives HERE, beside the pens it feeds, not across the
          window from them. Tempo (the auto/manual beat-sync cluster) is show
          control and sits in column B with the other show-control clusters.
          The swap is span-neutral (A: 4+2+2+1+3, B: 2×5 — same totals as
          before), which is what keeps column B from overflowing on an iPad in
          landscape. */}
      <div className="live-side a">
        {pens}
        {shapes}
        {colors}
        {sizeCtl}
        {effects}
      </div>
      {canvas}
      <div className="live-side b">
        {tempoCtl}
        {/* `display: contents` wherever there is room, so these sit in the column
            grid like any other cluster. Where there isn't — a portrait tablet,
            a squarish window — they collapse into the "All controls" sheet
            instead of eating the height the array wants. */}
        <div className="live-extras">
          {master}
          {quick}
          {layers}
          {taps}
          {showStatus}
        </div>
      </div>
      {shapeEdit !== null && (
        <ShapeQuickEdit
          anchor={shapeEdit}
          style={shapeStyle}
          onChange={setShapeStyle}
          onClose={() => setShapeEdit(null)}
        />
      )}
      {quickEdit !== null && (
        <LayerQuickEdit
          anchor={quickEdit}
          onClose={() => setQuickEdit(null)}
          onOpenFullEditor={() => (location.hash = "control/layers")}
        />
      )}
      {shortcutEditorId !== null && (
        <QuickSettingsEditor
          shortcuts={shortcuts}
          initialId={shortcutEditorId}
          onClose={() => setShortcutEditorId(null)}
          onChange={setShortcuts}
        />
      )}
      {showColorPicker && (
        <CustomColorPicker
          colors={customColors}
          initialHex={color.hex}
          onClose={() => setShowColorPicker(false)}
          onRemove={(id) => {
            setCustomColors((current) => current.filter((entry) => entry.id !== id));
            if (color.id === id) setColor(BUILTIN_LIVE_COLORS[5]);
          }}
          onSave={(next) => {
            const existing = customColors.find((entry) => entry.hex === next.hex);
            const saved = existing ?? next;
            if (!existing) setCustomColors((current) => [...current, next].slice(-24));
            setColor(saved);
            setShowColorPicker(false);
          }}
        />
      )}
    </div>
  );
}
