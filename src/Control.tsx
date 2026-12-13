// Control tab: performance surface — effect pads, master faders, and per-layer
// quick faders (or the active patch's exposed params). Built for touch (big
// targets), works everywhere.

import { useEffect, useRef, useState } from "react";
import { CENTERED_SHAPE, EFFECTS, GROW_MODES, growValue, SHAPES, type GrowMode } from "./effects";
import { cloneDjLinkEffects, defaultDjLinkEffects } from "./djLinkEffects";
import EffectPad from "./EffectPad";
import LayerQuickEdit, { type QuickEditAnchor } from "./LayerQuickEdit";
import { LayersPanel } from "./LayerStackEditor";
import { MiniRing } from "./MiniViz";
import ShapeQuickEdit, { type ShapeEditAnchor } from "./ShapeQuickEdit";
import { loadShapeStyle, saveShapeStyle, type ShapeStyle } from "./shapeStyle";
import { useHoldMenu } from "./longPress";
import { SCENE_PRESETS, type ScenePreset } from "./scenes";
import ShapeIcon from "./ShapeIcon";
import ClientRoster from "./ClientRoster";
import Sparkbars from "./Sparkbars";
import {
  HITCH_METER_MAX,
  HITCH_WARN_PER_SEC,
  describeSlowFrame,
  hitchesNow,
  slowFrame,
} from "./frameTiming";
import { useGate, useThrottled } from "./state";
import {
  codeParams,
  LAYER_LABELS,
  nodeParams,
  type GameKind,
  type ShapeKind,
  type PatchDoc,
  type PatchNodeType,
  type PatchParamDef,
  type ShowPlaylistEntry,
  type SavedPlaylist,
  type SavedStack,
  type SavedPerformance,
} from "./types";
import { guardRange, useGuardrail } from "./guardrails";

const newId = (prefix: string) =>
  `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
const PERFORMANCE_SCENE_PLAYLIST_ID = "__performance_scene_player";

function stackFromScene(scene: ScenePreset): SavedStack {
  return {
    id: `built-in-${scene.id}`,
    name: scene.name,
    layers: scene.layers.map((layer) => ({ ...layer })),
    master_brightness: 1,
    master_speed: scene.masterSpeed,
    walk_enabled: true,
    walk_layers: false,
    walk_min_layers: 1,
    walk_speed: scene.walkSpeed,
    walk_depth: scene.walkDepth,
    dj_link_effects: defaultDjLinkEffects(),
  };
}

function playlistEntry(stack: SavedStack): ShowPlaylistEntry {
  return {
    id: newId("cue"),
    name: stack.name,
    stack: { ...stack, layers: stack.layers.map((layer) => ({ ...layer })) },
    duration_secs: 35 * 60,
    transition_secs: 20,
    performance: null,
  };
}

function performancePlaylistEntry(performance: SavedPerformance): ShowPlaylistEntry {
  return {
    id: newId("cue"),
    name: performance.name,
    stack: { ...performance.initial_stack, layers: performance.initial_stack.layers.map((layer) => ({ ...layer })) },
    duration_secs: performance.duration_secs,
    transition_secs: 0,
    performance: structuredClone(performance),
  };
}

const GAME_CUES: { kind: GameKind; name: string; species: number }[] = [
  { kind: "rps", name: "Ecosystem", species: 5 },
  { kind: "life", name: "Primordial", species: 6 },
  { kind: "spokewar", name: "Spokewar", species: 5 },
  { kind: "flak", name: "Flak", species: 5 },
  { kind: "radial_tetris", name: "Ringfall", species: 6 },
  { kind: "rimfire", name: "Rimfire", species: 4 },
  { kind: "echo", name: "Echo", species: 4 },
  { kind: "spacewar", name: "Spacewar", species: 4 },
  { kind: "trails", name: "Trails", species: 4 },
  { kind: "rally", name: "Rally", species: 4 },
];

/// A cue that runs a game world (plans/game-mode.md). The underlying stack is
/// empty — black under the game while it runs, and what the array fades to for
/// a beat when the next cue takes over.
function gameCueEntry(kind: GameKind, name: string, species: number): ShowPlaylistEntry {
  return {
    id: newId("cue"),
    name,
    stack: {
      id: newId("stack"),
      name,
      layers: [],
      master_brightness: 1,
      master_speed: 1,
      walk_enabled: false,
      walk_layers: false,
      walk_min_layers: 1,
      walk_speed: 1,
      walk_depth: 0,
    },
    duration_secs: 20 * 60,
    transition_secs: 20,
    game: { game: kind, species },
  };
}

function choose(n: number, k: number): number {
  if (k < 0 || k > n) return 0;
  let r = 1;
  for (let i = 0; i < k; i++) r = (r * (n - i)) / (i + 1);
  return Math.round(r);
}

function humanize(seconds: number): string {
  if (seconds < 90) return `${Math.round(seconds)} s`;
  if (seconds < 5400) return `${Math.round(seconds / 60)} min`;
  if (seconds < 172800) return `${(seconds / 3600).toFixed(1)} h`;
  return `${(seconds / 86400).toFixed(1)} days`;
}

/** Pointer-gesture props for a mirrored slider (see useMirrored). Spread onto
 *  the range input so the mirror knows a finger owns the thumb. */
type MirrorDragProps = {
  onPointerDown: () => void;
  onPointerUp: () => void;
  onPointerCancel: () => void;
};

/** Local mirror of a server-owned slider value: the thumb moves the instant
 *  the finger does instead of waiting for the set_config round trip, and the
 *  mirror re-syncs whenever the backend's value changes (a remote client, a
 *  scene load, the autopilot). While a drag is in flight the mirror is the
 *  truth — the echo of our own throttled send cannot yank the thumb back to a
 *  100ms-old position mid-gesture. Same pattern as Live's LayerLevelRow. */
function useMirrored(remote: number): [number, (value: number) => void, MirrorDragProps] {
  const [local, setLocal] = useState(remote);
  const dragging = useRef(false);
  useEffect(() => {
    if (!dragging.current) setLocal(remote);
  }, [remote]);
  return [local, setLocal, {
    onPointerDown: () => (dragging.current = true),
    onPointerUp: () => (dragging.current = false),
    onPointerCancel: () => (dragging.current = false),
  }];
}

/** The autopilot's time horizons, computed from the current config. */
function autopilotForecast(
  enabledLayers: number,
  minOn: number,
  walkSpeed: number,
  walkLayers: boolean,
): { stepS: number; combos: number; tourS: number | null } {
  const stepS = 45 / Math.max(0.05, walkSpeed);
  if (!walkLayers || enabledLayers === 0) return { stepS, combos: 0, tourS: null };
  const m = Math.min(minOn, enabledLayers);
  let combos = 0;
  for (let k = m; k <= enabledLayers; k++) combos += choose(enabledLayers, k);
  // Expected cover time of the one-flip random walk over those states:
  // coupon-collector core S·(ln S + γ) with a ~1.3 walk-vs-sampling factor.
  const tourSteps = combos <= 1 ? 0 : combos * (Math.log(combos) + 0.577) * 1.3;
  return { stepS, combos, tourS: tourSteps * stepS };
}

export default function Control() {
  const { client, config, status } = useGate();
  const guard = useGuardrail();
  const [speedMin, speedMax] = guardRange(guard, "master_speed", 0, 4);
  const [walkSpeedMin, walkSpeedMax] = guardRange(guard, "walk_speed", 0.1, 5);
  const [walkDepthMin, walkDepthMax] = guardRange(guard, "walk_depth", 0, 3);
  const setBrightness = useThrottled((v: number) => client.setMaster({ brightness: v }));
  const setSpeed = useThrottled((v: number) => client.setMaster({ speed: v }));
  const setFloor = useThrottled((v: number) => client.setMaster({ floor: v }));
  const setRender = useThrottled((patch: Partial<NonNullable<typeof config>["render"]>) => {
    if (config) {
      client.setConfig({ ...config, render: { ...config.render, ...patch } });
    }
  });

  // Local mirrors of the sliders so they track remote changes when idle but
  // answer only to the finger mid-drag.
  const [brightness, setBrightnessLocal, brightnessDrag] = useMirrored(
    config?.render.master_brightness ?? 1,
  );
  const [speed, setSpeedLocal, speedDrag] = useMirrored(config?.render.master_speed ?? 1);
  const [floor, setFloorLocal, floorDrag] = useMirrored(config?.render.floor_level ?? 1);
  const [walkSpeed, setWalkSpeedLocal, walkSpeedDrag] = useMirrored(
    config?.render.walk_speed ?? 1,
  );
  const [walkDepth, setWalkDepthLocal, walkDepthDrag] = useMirrored(
    config?.render.walk_depth ?? 1,
  );
  const [growMode, setGrowMode] = useState<GrowMode>("static");
  const [quickEdit, setQuickEdit] = useState<QuickEditAnchor | null>(null);
  const [shapeEdit, setShapeEdit] = useState<ShapeEditAnchor | null>(null);
  const [shapeStyle, setShapeStyle] = useState<ShapeStyle>(loadShapeStyle);
  const [stackEditorOpen, setStackEditorOpen] = useState(false);
  const [revealStackEditor, setRevealStackEditor] = useState(() => location.hash === "#control/layers");

  // #control/layers (a quick editor's "Full editor →") opens the stack editor
  // and brings it into view, whether or not this tab was already showing.
  useEffect(() => {
    const onHash = () => setRevealStackEditor(location.hash === "#control/layers");
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  const stackEditorReady = config !== null;
  useEffect(() => {
    if (!revealStackEditor || !stackEditorReady) return;
    setStackEditorOpen(true);
    setRevealStackEditor(false);
    // Drop the sub-route so the next "Full editor →" is a fresh hashchange.
    history.replaceState(null, "", `${location.pathname}${location.search}#control`);
    requestAnimationFrame(() =>
      document.getElementById("layer-stack-editor")?.scrollIntoView({ behavior: "smooth", block: "start" }),
    );
  }, [revealStackEditor, stackEditorReady]);

  return (
    <div className="control-page">
      <section className="panel">
        <h2>Effects</h2>
        <div className="effect-row big">
          {EFFECTS.map((e) => (
            <EffectPad key={e.kind} effect={e} trigger={(fx) => client.triggerEffect(fx)} />
          ))}
        </div>
      </section>

      <section className="panel">
        <h2>Shapes</h2>
        {/* No array to aim at on this tab, so a shape lands in the middle at a
            size that fills the ring. Placing one is the Live tab's job. */}
        <div className="shape-grid big">
          {SHAPES.map((s) => (
            <ControlShapePad
              key={s.kind}
              shape={s}
              onFire={() =>
                client.triggerEffect({
                  kind: s.kind,
                  ...CENTERED_SHAPE,
                  grow: growValue(growMode),
                  ...shapeStyle,
                })
              }
              onEditStyle={(x, y) => setShapeEdit({ kind: s.kind, x, y })}
            />
          ))}
        </div>
        <div className="shape-grow-row" role="group" aria-label="Stamp size over time">
          {GROW_MODES.map((m) => (
            <button
              key={m.mode}
              className={growMode === m.mode ? "active" : ""}
              onClick={() => setGrowMode(m.mode)}
              aria-pressed={growMode === m.mode}
            >
              {m.label}
            </button>
          ))}
        </div>
      </section>

      <section className="panel">
        <h2>Master</h2>
        <label className="slider-row">
          <span>Brightness</span>
          <input
            type="range"
            min={0}
            max={1}
            step={0.01}
            value={brightness}
            {...brightnessDrag}
            onChange={(e) => {
              const v = Number(e.target.value);
              setBrightnessLocal(v);
              setBrightness(v);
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
            value={speed}
            {...speedDrag}
            onChange={(e) => {
              const v = Number(e.target.value);
              setSpeedLocal(v);
              setSpeed(v);
            }}
          />
          <span className="slider-val">{speed.toFixed(2)}</span>
        </label>
        <label className="slider-row">
          <span>Floor input</span>
          <input
            type="range"
            min={0}
            max={1}
            step={0.01}
            value={floor}
            {...floorDrag}
            onChange={(e) => {
              const v = Number(e.target.value);
              setFloorLocal(v);
              setFloor(v);
            }}
          />
          <span className="slider-val">{floor <= 0 ? "muted" : floor.toFixed(2)}</span>
        </label>
        <p className="hint">
          Floor input is every tap, stroke and pad from every phone. Turn it down to
          take the crowd out of the picture; the layers are untouched.
        </p>
        {status?.sacn_enabled && <p className="warn">sACN output is LIVE</p>}
        {status && (
          // Siblings in one stack so the two charts share a column — one of
          // them living inline inside the paragraph above put its bars at a
          // completely different x offset (and font size) than the other.
          <div className="meter-stack">
            {status.sacn_enabled && (
              <Sparkbars
                data={status.pps_history}
                color="#7c5cff"
                label="pkt/s"
                value={String(status.sacn_pps)}
                warn={status.sacn_pps === 0}
              />
            )}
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
          </div>
        )}
        {status && slowFrame(status) && (
          // The worst recent frame and the stage that ate it: the first thing
          // to know when the rig stutters (plans/frame-spikes.md).
          <p className="hint slow-frame">Slowest: {describeSlowFrame(slowFrame(status)!)}</p>
        )}
      </section>

      <section className="panel">
        <h2>Clients</h2>
        <p className="hint">
          Everyone on the floor, in the order they arrived, with what each phone last
          did. Block kicks a device at once and keeps it out until you unblock it.
        </p>
        <ClientRoster />
      </section>

      <BeatTapsPanel />

      <ScenesPanel />

      <section className="panel">
        <h2>Autopilot</h2>
        <p className="hint">
          Slow random walk across layer parameters so the show evolves for hours
          unattended. Each layer's "Walk" slider (layer stack editor, below) limits how far its
          parameters may wander from where you set them.
        </p>
        <label className="toggle-row">
          <input
            type="checkbox"
            checked={config?.render.walk_enabled ?? true}
            onChange={(e) => setRender({ walk_enabled: e.target.checked })}
          />
          Enabled
        </label>
        <label className="slider-row">
          <span>Walk speed</span>
          <input
            type="range"
            min={walkSpeedMin}
            max={walkSpeedMax}
            step={0.1}
            value={walkSpeed}
            {...walkSpeedDrag}
            onChange={(e) => {
              const v = Number(e.target.value);
              setWalkSpeedLocal(v);
              setRender({ walk_speed: v });
            }}
          />
        </label>
        <label className="slider-row">
          <span>Walk depth</span>
          <input
            type="range"
            min={walkDepthMin}
            max={walkDepthMax}
            step={0.1}
            value={walkDepth}
            {...walkDepthDrag}
            onChange={(e) => {
              const v = Number(e.target.value);
              setWalkDepthLocal(v);
              setRender({ walk_depth: v });
            }}
          />
        </label>
        <p className="hint">
          Depth is how far parameters wander from your sliders (1 = subtle, 3 = wild);
          speed is how fast. The wander is mean-reverting, so it always comes home.
        </p>
        <label className="toggle-row">
          <input
            type="checkbox"
            checked={config?.render.walk_layers ?? false}
            onChange={(e) => setRender({ walk_layers: e.target.checked })}
          />
          Walk which layers play (one fades in or out per step)
        </label>
        {config?.render.walk_layers && (
          <label className="field-row" style={{ maxWidth: 280 }}>
            <span>Minimum layers on</span>
            <input
              type="number"
              min={1}
              max={24}
              value={config.render.walk_min_layers}
              onChange={(e) =>
                setRender({ walk_min_layers: Math.max(1, Number(e.target.value) || 1) })
              }
            />
          </label>
        )}
        {config && <AutopilotForecast />}
      </section>

      <PatchParamsPanel />

      {!status?.patch_active && (
        <section className="panel">
          <div className="panel-head">
            <h2>Layers</h2>
            <div className="panel-head-actions">
              <button
                className="ghost"
                disabled={!config || config.layers.every((l) => !l.enabled)}
                onClick={() =>
                  config &&
                  client.setConfig({
                    ...config,
                    layers: config.layers.map((l) => ({ ...l, enabled: false })),
                  })
                }
              >
                All off
              </button>
              <button
                className="ghost"
                disabled={!config || config.layers.every((l) => l.enabled)}
                onClick={() =>
                  config &&
                  client.setConfig({
                    ...config,
                    layers: config.layers.map((l) => ({ ...l, enabled: true })),
                  })
                }
              >
                All on
              </button>
            </div>
          </div>
          <p className="hint">
            Hold or right-click a layer for the rest of its parameters, without leaving
            this tab. All off leaves the floor's taps showing — the Floor input fader
            above takes those down too.
          </p>
          {config?.layers.map((l, i) => (
            <LayerFader
              key={i}
              index={i}
              name={l.name || LAYER_LABELS[l.kind]}
              onQuickEdit={(x, y) => setQuickEdit({ index: i, x, y })}
            />
          ))}
        </section>
      )}
      {config && (
        <LayersPanel config={config} open={stackEditorOpen} onOpenChange={setStackEditorOpen} />
      )}
      {shapeEdit !== null && (
        <ShapeQuickEdit
          anchor={shapeEdit}
          style={shapeStyle}
          onChange={(next) => {
            setShapeStyle(next);
            saveShapeStyle(next);
          }}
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
    </div>
  );
}

/** The active patch's exposed params — the phone-facing play surface. Any
 * client may move these (the backend enforces exposed-only); everyone stays
 * in sync via patch_param_changed broadcasts. */
function PatchParamsPanel() {
  const { client, config, connected } = useGate();
  const activeId = config?.active_patch ?? null;
  const [doc, setDoc] = useState<PatchDoc | null>(null);
  const [registry, setRegistry] = useState<Map<string, PatchNodeType> | null>(null);

  useEffect(() => {
    if (!activeId || !connected) {
      if (!activeId) setDoc(null);
      return;
    }
    client.patchGet(activeId);
    return client.onMessage((msg) => {
      if (msg.type === "patch" && msg.patch.id === activeId) {
        setDoc(msg.patch);
      } else if (msg.type === "patch_param_changed") {
        setDoc((d) => {
          if (!d) return d;
          const n = d.nodes.find((x) => x.id === msg.node);
          if (!n || n.params[msg.param] === msg.value) return d;
          const next = structuredClone(d);
          next.nodes.find((x) => x.id === msg.node)!.params[msg.param] = msg.value;
          return next;
        });
      }
    });
  }, [client, activeId, connected]);

  useEffect(() => {
    if (!activeId || !connected || registry) return;
    let stale = false;
    void fetch(`${client.httpBase}/patch/registry`)
      .then((r) => r.json())
      .then((types: PatchNodeType[]) => {
        if (!stale) setRegistry(new Map(types.map((t) => [t.id, t])));
      })
      .catch(() => {});
    return () => {
      stale = true;
    };
  }, [client, activeId, connected, registry]);

  if (!activeId || !doc) return null;
  return (
    <section className="panel">
      <h2>Patch — {doc.name}</h2>
      {doc.exposed.length === 0 && (
        <p className="hint">
          No exposed params. In the Patch editor, tick "expose" on the knobs you
          want playable from here.
        </p>
      )}
      {doc.exposed.map((x) => {
        const node = doc.nodes.find((n) => n.id === x.node);
        const def = node && registry?.get(node.kind);
        // A Code node's knobs are its own Scalar inputs; a Blend's layers
        // have their own (`opacity2` …).
        const p = (def && nodeParams(def, node).find((q) => q.name === x.param)) ?? codeParams(node).find((q) => q.name === x.param);
        if (!node || !p) return null;
        return (
          <PatchParamFader
            key={`${x.node}.${x.param}`}
            node={x.node}
            param={x.param}
            label={x.label || `${def?.label} · ${p.label}`}
            def={p}
            value={node.params[x.param] ?? p.default}
          />
        );
      })}
    </section>
  );
}

function ShowSchedulerPanel() {
  const { client, config, status } = useGate();
  if (!config) return null;

  const allPlaylists = config.saved_playlists ?? [];
  const hiddenPlaylists = allPlaylists.filter((playlist) => playlist.id === PERFORMANCE_SCENE_PLAYLIST_ID);
  const playlists = allPlaylists.filter((playlist) => playlist.id !== PERFORMANCE_SCENE_PLAYLIST_ID);
  const scheduler = config.show_scheduler ?? {
    enabled: false,
    active_playlist_id: "",
    current_index: 0,
  };
  const active = playlists.find((playlist) => playlist.id === scheduler.active_playlist_id)
    ?? playlists[0];
  const activeIndex = active
    ? Math.min(scheduler.current_index, Math.max(0, active.entries.length - 1))
    : 0;

  const commit = (
    nextPlaylists: SavedPlaylist[],
    schedulerPatch: Partial<typeof scheduler> = {},
  ) => client.setConfig({
    ...config,
    saved_playlists: [...hiddenPlaylists, ...nextPlaylists],
    show_scheduler: { ...scheduler, ...schedulerPatch },
  });

  const updateActive = (update: (playlist: SavedPlaylist) => SavedPlaylist) => {
    if (!active) return;
    commit(playlists.map((playlist) => playlist.id === active.id ? update(playlist) : playlist));
  };

  const createShow = () => {
    const id = newId("show");
    const playlist: SavedPlaylist = {
      id,
      name: `All-night journey ${playlists.length + 1}`,
      entries: SCENE_PRESETS.map((scene) => playlistEntry(stackFromScene(scene))),
      repeat: true,
    };
    commit([...playlists, playlist], { active_playlist_id: id, current_index: 0 });
  };

  const stop = () => {
    const entry = active?.entries[activeIndex];
    if (!entry) {
      commit(playlists, { enabled: false });
      return;
    }
    const stack = entry.stack;
    client.setConfig({
      ...config,
      layers: stack.layers.map((layer) => ({ ...layer })),
      render: {
        ...config.render,
        master_speed: stack.master_speed,
        walk_enabled: stack.walk_enabled,
        walk_layers: stack.walk_layers,
        walk_min_layers: stack.walk_min_layers,
        walk_speed: stack.walk_speed,
        walk_depth: stack.walk_depth,
      },
      show_scheduler: { ...scheduler, enabled: false },
    });
  };

  const move = (index: number, direction: -1 | 1) => {
    updateActive((playlist) => {
      const entries = [...playlist.entries];
      const destination = index + direction;
      if (destination < 0 || destination >= entries.length) return playlist;
      [entries[index], entries[destination]] = [entries[destination], entries[index]];
      return { ...playlist, entries };
    });
  };

  const show = status?.show;
  const runningHere = Boolean(show?.enabled && show.playlist_id === active?.id);
  const progress = show?.transition_progress ?? 0;

  return (
    <div className={`show-scheduler ${scheduler.enabled ? "running" : ""}`}>
      <div className="show-scheduler-head">
        <div>
          <p className="eyebrow">Set and forget</p>
          <h3>Unattended show</h3>
          <p>Gate advances and crossfades in the backend—even with every controller closed.</p>
        </div>
        {scheduler.enabled ? (
          <button className="danger" onClick={stop}>Stop &amp; hold scene</button>
        ) : (
          <button className="primary" disabled={!active?.entries.length}
            onClick={() => commit(playlists, {
              enabled: true,
              active_playlist_id: active?.id ?? "",
              current_index: activeIndex,
            })}
          >▶ Start show</button>
        )}
      </div>

      {playlists.length === 0 ? (
        <button className="show-create" onClick={createShow}>
          <strong>Create an all-night journey</strong>
          <span>Preload every built-in scene · 35 min each · 20 s crossfades · repeat forever</span>
        </button>
      ) : (
        <>
          <div className="show-toolbar">
            <select value={active?.id ?? ""} onChange={(event) => commit(playlists, {
              active_playlist_id: event.target.value,
              current_index: 0,
              enabled: false,
            })}>
              {playlists.map((playlist) => <option key={playlist.id} value={playlist.id}>{playlist.name}</option>)}
            </select>
            <button onClick={createShow}>＋ New all-night show</button>
            <button className="danger" onClick={() => {
              if (!active || !window.confirm(`Delete show “${active.name}”?`)) return;
              const next = playlists.filter((playlist) => playlist.id !== active.id);
              commit(next, {
                enabled: false,
                active_playlist_id: next[0]?.id ?? "",
                current_index: 0,
              });
            }}>Delete</button>
          </div>

          {active && (
            <>
              <div className="show-name-row">
                <input defaultValue={active.name} maxLength={80} aria-label="Show name"
                  onBlur={(event) => updateActive((playlist) => ({
                    ...playlist,
                    name: event.target.value.trim() || playlist.name,
                  }))}
                />
                <label><input type="checkbox" checked={active.repeat}
                  onChange={(event) => updateActive((playlist) => ({ ...playlist, repeat: event.target.checked }))}
                /> Repeat forever</label>
              </div>

              {runningHere && show && (
                <div className="show-now">
                  <div><strong>Now: {show.scene_name}</strong><span>{show.index + 1} of {show.total} · next in {humanize(show.remaining_secs)}</span></div>
                  <div className="show-transport">
                    <button onClick={() => commit(playlists, { current_index: (activeIndex - 1 + active.entries.length) % active.entries.length })}>←</button>
                    <button onClick={() => commit(playlists, { current_index: (activeIndex + 1) % active.entries.length })}>Next →</button>
                  </div>
                  {progress > 0 && <i style={{ width: `${progress * 100}%` }} />}
                </div>
              )}

              <div className="show-cues">
                {active.entries.map((entry, index) => (
                  <div key={entry.id} className={`show-cue ${runningHere && show?.index === index ? "active" : ""}`}>
                    <span className="show-cue-number">{index + 1}</span>
                    <strong>{entry.name}</strong>
                    {entry.game && <span className="show-cue-game">game</span>}
                    <label><span>minutes</span><input type="number" min={1} max={1440} step={1}
                      value={Math.round(entry.duration_secs / 60)}
                      onChange={(event) => updateActive((playlist) => ({ ...playlist, entries: playlist.entries.map((item) =>
                        item.id === entry.id ? { ...item, duration_secs: Math.max(60, Number(event.target.value) * 60) } : item) }))}
                    /></label>
                    <label><span>fade seconds</span><input type="number" min={0} max={300} step={1}
                      value={entry.transition_secs}
                      onChange={(event) => updateActive((playlist) => ({ ...playlist, entries: playlist.entries.map((item) =>
                        item.id === entry.id ? { ...item, transition_secs: Math.max(0, Number(event.target.value)) } : item) }))}
                    /></label>
                    <div className="show-cue-actions">
                      <button disabled={index === 0} onClick={() => move(index, -1)}>↑</button>
                      <button disabled={index === active.entries.length - 1} onClick={() => move(index, 1)}>↓</button>
                      <button className="danger" onClick={() => updateActive((playlist) => ({
                        ...playlist,
                        entries: playlist.entries.filter((item) => item.id !== entry.id),
                      }))}>×</button>
                    </div>
                  </div>
                ))}
              </div>

              <select className="show-add-scene" defaultValue="" onChange={(event) => {
                const value = event.target.value;
                const builtIn = SCENE_PRESETS.find((scene) => `built:${scene.id}` === value);
                const saved = config.saved_stacks.find((stack) => `saved:${stack.id}` === value);
                const game = GAME_CUES.find((cue) => `game:${cue.kind}` === value);
                const performance = config.saved_performances.find((item) => `performance:${item.id}` === value);
                const stack = builtIn ? stackFromScene(builtIn) : saved;
                if (stack) updateActive((playlist) => ({ ...playlist, entries: [...playlist.entries, playlistEntry(stack)] }));
                else if (game) updateActive((playlist) => ({
                  ...playlist,
                  entries: [...playlist.entries, gameCueEntry(game.kind, game.name, game.species)],
                }));
                if (performance) updateActive((playlist) => ({ ...playlist, entries: [...playlist.entries, performancePlaylistEntry(performance)] }));
                event.target.value = "";
              }}>
                <option value="">＋ Add a scene…</option>
                <optgroup label="Built-in scenes">
                  {SCENE_PRESETS.map((scene) => <option key={scene.id} value={`built:${scene.id}`}>{scene.name}</option>)}
                </optgroup>
                {config.saved_stacks.length > 0 && <optgroup label="Your saved stacks">
                  {config.saved_stacks.map((stack) => <option key={stack.id} value={`saved:${stack.id}`}>{stack.name}</option>)}
                </optgroup>}
                <optgroup label="Games (the world runs itself — see the Games tab)">
                  {GAME_CUES.map((game) => <option key={game.kind} value={`game:${game.kind}`}>{game.name}</option>)}
                </optgroup>
                {config.saved_performances.length > 0 && <optgroup label="Recorded performances">
                  {config.saved_performances.map((item) => <option key={item.id} value={`performance:${item.id}`}>{item.name}</option>)}
                </optgroup>}
              </select>
            </>
          )}
        </>
      )}
    </div>
  );
}

function ScenesPanel() {
  const { client, config, status } = useGate();
  const [capturing, setCapturing] = useState(false);
  const [stackName, setStackName] = useState("");
  const [sceneSpeed, setSceneSpeedLocal, sceneSpeedDrag] = useMirrored(
    config?.render.master_speed ?? 1,
  );
  const setSceneSpeed = useThrottled((speed: number) => client.setMaster({ speed }));
  // Mirrored + throttled: this used to send a full set_config for every pixel
  // of drag, and the thumb waited for each echo.
  const [transitionSecs, setTransitionSecsLocal, transitionDrag] = useMirrored(
    config?.render.manual_transition_secs ?? 0,
  );
  const setTransitionSecs = useThrottled((secs: number) => {
    if (config) {
      client.setConfig({
        ...config,
        render: { ...config.render, manual_transition_secs: secs },
      });
    }
  });

  if (!config) return null;

  const savedStacks = config.saved_stacks ?? [];
  const signature = JSON.stringify(config.layers);
  const active = SCENE_PRESETS.find(
    (scene) => JSON.stringify(scene.layers) === signature,
  );
  const activeSaved = savedStacks.find((stack) => JSON.stringify(stack.layers) === signature);

  const capture = (id: string, name: string): SavedStack => ({
    id,
    name,
    layers: config.layers.map((item) => ({ ...item })),
    master_brightness: config.render.master_brightness,
    master_speed: config.render.master_speed,
    walk_enabled: config.render.walk_enabled,
    walk_layers: config.render.walk_layers,
    walk_min_layers: config.render.walk_min_layers,
    walk_speed: config.render.walk_speed,
    walk_depth: config.render.walk_depth,
    dj_link_effects: cloneDjLinkEffects(config.rhythm.pro_dj_link_effects),
  });

  const saveCurrent = () => {
    const name = stackName.trim();
    if (!name) return;
    const id = `stack-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
    client.setConfig({ ...config, saved_stacks: [...savedStacks, capture(id, name)] });
    setStackName("");
    setCapturing(false);
  };

  const loadSaved = (stack: SavedStack) => {
    client.activateStack({ ...stack, layers: stack.layers.map((item) => ({ ...item })) });
  };

  const updateSaved = (stack: SavedStack) => {
    client.setConfig({
      ...config,
      saved_stacks: savedStacks.map((item) =>
        item.id === stack.id ? capture(stack.id, stack.name) : item,
      ),
    });
  };

  const deleteSaved = (stack: SavedStack) => {
    if (!window.confirm(`Delete saved stack “${stack.name}”?`)) return;
    client.setConfig({
      ...config,
      saved_stacks: savedStacks.filter((item) => item.id !== stack.id),
    });
  };

  const load = (scene: ScenePreset) => {
    client.activateStack(stackFromScene(scene));
  };

  return (
    <section className="panel scene-library">
      <div className="scene-library-head">
        <div>
          <p className="eyebrow">Uprising studies</p>
          <h2>Saved scenes</h2>
        </div>
        <button
          className="primary"
          onClick={() => {
            const baseName = activeSaved?.name ?? active?.name;
            setStackName(baseName ? `${baseName} study` : `Stack ${savedStacks.length + 1}`);
            setCapturing(true);
          }}
        >
          ＋ Save current stack
        </button>
      </div>
      <p className="scene-library-lede">
        Authored compositions translated from saved Uprising pieces. Loading one hands
        over smoothly to the new renderer; then every layer remains editable below.
        DJ LINK event effects configured in Settings → Sound are captured and restored with the scene.
      </p>
      <div className="manual-transition-control">
        <div>
          <strong>{status?.render_transition_active ? "Crossfading to the new look…" : "Default scene crossfade"}</strong>
          <span>Used for manual scene, stack, and patch switches.</span>
        </div>
        <input type="range" min={0} max={10} step={0.25}
          value={transitionSecs}
          {...transitionDrag}
          onChange={(event) => {
            const secs = Number(event.target.value);
            setTransitionSecsLocal(secs);
            setTransitionSecs(secs);
          }}
        />
        <output>{transitionSecs.toFixed(2)} s</output>
      </div>
      {config.saved_performances.length > 0 && (
        <div className="saved-stack-section">
          <div className="scene-section-title"><h3>Your performance scenes</h3><span>{config.saved_performances.length} playable metadata scenes</span></div>
          <div className="saved-stack-list">
            {config.saved_performances.map((item) => {
              const playing = Boolean(config.show_scheduler.enabled
                && config.show_scheduler.active_playlist_id === PERFORMANCE_SCENE_PLAYLIST_ID
                && config.saved_playlists
                  .find((playlist) => playlist.id === PERFORMANCE_SCENE_PLAYLIST_ID)
                  ?.entries[0]?.performance?.id === item.id);
              return <article key={item.id} className={`saved-stack-row ${playing ? "active" : ""}`}>
                <div><strong>{item.name}</strong><span>{humanize(item.duration_secs)} · {item.events.length} events · no pixels</span></div>
                <div className="saved-stack-actions">
                  {playing ? (
                    <button className="active" onClick={() => client.setConfig({
                      ...config,
                      show_scheduler: { ...config.show_scheduler, enabled: false },
                    })}>■ Hold</button>
                  ) : <button onClick={() => client.playPerformance(item.id)}>▶ Play scene</button>}
                  <button className="danger" onClick={() => {
                    if (window.confirm(`Delete recorded performance “${item.name}”?`)) client.setConfig({ ...config, saved_performances: config.saved_performances.filter((p) => p.id !== item.id) });
                  }}>×</button>
                </div>
              </article>;
            })}
          </div>
        </div>
      )}
      <div className="scene-speed-control">
        <div className="scene-speed-copy">
          <strong>Scene speed</strong>
          <span>Scale every layer&apos;s motion without changing the composition.</span>
        </div>
        <div className="scene-speed-presets" aria-label="Scene speed presets">
          {([
            { value: 0.1, label: "Glacial" },
            { value: 0.25, label: "Slow" },
            { value: 0.5, label: "Drift" },
            { value: 1, label: "Normal" },
          ] as const).map((preset) => (
            <button
              key={preset.value}
              className={Math.abs(sceneSpeed - preset.value) < 0.01 ? "active" : ""}
              onClick={() => {
                setSceneSpeedLocal(preset.value);
                setSceneSpeed(preset.value);
              }}
            >
              {preset.label}<span>{preset.value}×</span>
            </button>
          ))}
        </div>
        <label className="scene-speed-slider">
          <input
            type="range"
            min={0.05}
            max={2}
            step={0.05}
            value={sceneSpeed}
            {...sceneSpeedDrag}
            onChange={(event) => {
              const value = Number(event.target.value);
              setSceneSpeedLocal(value);
              setSceneSpeed(value);
            }}
          />
          <output>{sceneSpeed.toFixed(2)}×</output>
        </label>
      </div>
      {capturing && (
        <div className="stack-capture">
          <label>
            <span>Name this stack</span>
            <input
              autoFocus
              type="text"
              maxLength={80}
              value={stackName}
              onChange={(e) => setStackName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") saveCurrent();
                if (e.key === "Escape") setCapturing(false);
              }}
            />
          </label>
          <button className="primary" disabled={!stackName.trim()} onClick={saveCurrent}>Save</button>
          <button onClick={() => setCapturing(false)}>Cancel</button>
        </div>
      )}
      {savedStacks.length > 0 && (
        <div className="saved-stack-section">
          <div className="scene-section-title">
            <h3>Your stacks</h3>
            <span>{savedStacks.length} saved on Gate</span>
          </div>
          <div className="saved-stack-list">
            {savedStacks.map((stack) => {
              const selected = activeSaved?.id === stack.id;
              return (
                <article key={stack.id} className={`saved-stack-row ${selected ? "active" : ""}`}>
                  <div>
                    <strong>{stack.name}</strong>
                    <span>{stack.layers.length} layers · {stack.master_speed.toFixed(2)}× speed</span>
                  </div>
                  <div className="saved-stack-actions">
                    <button onClick={() => loadSaved(stack)}>{selected ? "Reload" : "Load"}</button>
                    <button onClick={() => updateSaved(stack)}>Update</button>
                    <button className="danger" onClick={() => deleteSaved(stack)} aria-label={`Delete ${stack.name}`}>×</button>
                  </div>
                </article>
              );
            })}
          </div>
        </div>
      )}
      <div className="scene-section-title built-ins">
        <h3>Starting points</h3>
        <span>{SCENE_PRESETS.length} built in</span>
      </div>
      <div className="scene-grid">
        {SCENE_PRESETS.map((scene) => {
          const selected = active?.id === scene.id;
          return (
            <article key={scene.id} className={`scene-card ${selected ? "active" : ""}`}>
              <div className="scene-palette" aria-label={`${scene.name} palette`}>
                {scene.palette.map((color) => <i key={color} style={{ background: color }} />)}
              </div>
              <p className="scene-source">{scene.source}</p>
              <h3>{scene.name}</h3>
              <p>{scene.description}</p>
              <div className="scene-card-foot">
                <span>{scene.layers.length} layers</span>
                <button
                  className={selected ? "active" : ""}
                  onClick={() => load(scene)}
                >
                  {selected ? "Reload scene" : "Load scene"}
                </button>
              </div>
            </article>
          );
        })}
      </div>
      <ShowSchedulerPanel />
    </section>
  );
}

function PatchParamFader({
  node,
  param,
  label,
  def,
  value,
}: {
  node: string;
  param: string;
  label: string;
  def: PatchParamDef;
  value: number;
}) {
  const { client } = useGate();
  const [local, setLocal] = useState(value);
  useEffect(() => setLocal(value), [value]);
  const send = useThrottled((v: number) => client.patchParam(node, param, v));

  if (def.kind !== "number") {
    return (
      <label className="slider-row">
        <span>{label}</span>
        <select
          value={Math.round(local)}
          onChange={(e) => {
            const v = Number(e.target.value);
            setLocal(v);
            send(v);
          }}
        >
          {def.kind.select.map((opt, i) => (
            <option key={opt} value={i}>
              {opt}
            </option>
          ))}
        </select>
      </label>
    );
  }
  return (
    <label className="slider-row">
      <span>{label}</span>
      <input
        type="range"
        min={def.min}
        max={def.max}
        step={(def.max - def.min) / 200}
        value={local}
        onChange={(e) => {
          const v = Number(e.target.value);
          setLocal(v);
          send(v);
        }}
      />
      <span className="slider-val">{local.toFixed(2)}</span>
    </label>
  );
}

function BeatTapsPanel() {
  const { client, config } = useGate();
  const bt = config?.beat_taps;
  const commit = useThrottled((patch: Partial<NonNullable<typeof bt>>) => {
    if (config && bt) client.setConfig({ ...config, beat_taps: { ...bt, ...patch } });
  });
  // Mirrors so the sliders track the finger, not the config round trip.
  const [spin, setSpinLocal, spinDrag] = useMirrored(bt?.spin ?? 0);
  const [radius, setRadiusLocal, radiusDrag] = useMirrored(bt?.radius ?? 0);
  const [intensity, setIntensityLocal, intensityDrag] = useMirrored(bt?.intensity ?? 1);
  if (!config || !bt) return null;
  return (
    <section className="panel">
      <h2>Beat taps</h2>
      <p className="hint">
        Fires a burst on every beat at a point that orbits the ring — like tapping the
        array in a circle on the beat. Spin sets how far it advances per beat; Drift
        slowly varies the spin so the spiral keeps changing character.
      </p>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={bt.enabled}
          onChange={(e) => commit({ enabled: e.target.checked })}
        />
        Enabled
        <span className="spacer" />
        <select
          value={bt.audio_source}
          onChange={(e) => commit({ audio_source: Number(e.target.value) })}
        >
          {config.audio.sources.map((s, i) => (
            <option key={i} value={i}>
              beat from: {s.id}
            </option>
          ))}
        </select>
      </label>
      <label className="slider-row">
        <span>Spin / beat</span>
        <input
          type="range"
          min={-0.25}
          max={0.25}
          step={0.005}
          value={spin}
          {...spinDrag}
          onChange={(e) => {
            const v = Number(e.target.value);
            setSpinLocal(v);
            commit({ spin: v });
          }}
        />
        <span className="slider-val">
          {spin === 0 ? "0" : `${(1 / Math.abs(spin)).toFixed(0)} beats/lap${spin < 0 ? " ↺" : " ↻"}`}
        </span>
      </label>
      <label className="slider-row">
        <span>Radius</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.02}
          value={radius}
          {...radiusDrag}
          onChange={(e) => {
            const v = Number(e.target.value);
            setRadiusLocal(v);
            commit({ radius: v });
          }}
        />
        <span className="slider-val">{radius.toFixed(2)}</span>
      </label>
      <label className="slider-row">
        <span>Intensity</span>
        <input
          type="range"
          min={0.1}
          max={1.5}
          step={0.05}
          value={intensity}
          {...intensityDrag}
          onChange={(e) => {
            const v = Number(e.target.value);
            setIntensityLocal(v);
            commit({ intensity: v });
          }}
        />
        <span className="slider-val">{intensity.toFixed(2)}</span>
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={bt.vary}
          onChange={(e) => commit({ vary: e.target.checked })}
        />
        Drift the spin speed over time
      </label>
      <label className="field-row" style={{ maxWidth: 260 }}>
        <span>Every Nth beat</span>
        <input
          type="number"
          min={1}
          max={16}
          value={bt.every}
          onChange={(e) => commit({ every: Math.max(1, Number(e.target.value) || 1) })}
        />
      </label>
    </section>
  );
}

function AutopilotForecast() {
  const { config } = useGate();
  if (!config) return null;
  const enabled = config.layers.filter((l) => l.enabled).length;
  const f = autopilotForecast(
    enabled,
    config.render.walk_min_layers,
    config.render.walk_speed,
    config.render.walk_layers,
  );
  return (
    <div className="forecast">
      <p className="hint">
        One walk step every ~{humanize(f.stepS)}.{" "}
        {f.tourS !== null && f.combos > 1 ? (
          <>
            {f.combos} combinations of your {enabled} enabled layers (min{" "}
            {Math.min(config.render.walk_min_layers, enabled)} on) — expect to tour them all in
            roughly <strong>{humanize(f.tourS)}</strong>.{" "}
          </>
        ) : null}
        The parameter walk itself never repeats — it drifts continuously with a ~
        {humanize(f.stepS)} memory, so the show is different every night.
      </p>
    </div>
  );
}

function LayerFader({
  index,
  name,
  onQuickEdit,
}: {
  index: number;
  name: string;
  onQuickEdit: (x: number, y: number) => void;
}) {
  const { client, config } = useGate();
  const layer = config?.layers[index];
  const [value, setValue] = useState(layer?.opacity ?? 1);
  const [enabled, setEnabled] = useState(layer?.enabled ?? true);
  useEffect(() => {
    if (layer) {
      setValue(layer.opacity);
      setEnabled(layer.enabled);
    }
    // Only resync when the backend's values change.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [layer?.opacity, layer?.enabled]);
  const send = useThrottled((patch: { opacity?: number; enabled?: boolean }) => {
    if (layer) client.updateLayer(index, { ...layer, ...patch });
  });
  if (!layer) return null;
  return (
    <label
      className="slider-row layer-fader"
      // Right-click anywhere on the row, including the fader. The hold gesture
      // is on the name alone: a careful slider nudge can sit inside the movement
      // slop for longer than the hold, and a popover opening mid-drag is worse
      // than a gesture nobody finds.
      onContextMenu={(e) => {
        e.preventDefault();
        onQuickEdit(e.clientX, e.clientY);
      }}
    >
      <input
        type="checkbox"
        checked={enabled}
        onChange={(e) => {
          setEnabled(e.target.checked);
          send({ enabled: e.target.checked, opacity: value });
        }}
      />
      <MiniRing mini={`layer:${index}`} label={name} />
      <LayerFaderName name={name} onQuickEdit={onQuickEdit} />
      <input
        type="range"
        min={0}
        max={1}
        step={0.01}
        value={value}
        onChange={(e) => {
          const v = Number(e.target.value);
          setValue(v);
          send({ opacity: v, enabled });
        }}
      />
      <span className="slider-val">{value.toFixed(2)}</span>
    </label>
  );
}

/** A shape pad on Control: tap plants one centre-array, hold or right-click
 *  opens how figures are drawn. */
function ControlShapePad({
  shape,
  onFire,
  onEditStyle,
}: {
  shape: { kind: ShapeKind; label: string };
  onFire: () => void;
  onEditStyle: (x: number, y: number) => void;
}) {
  const hold = useHoldMenu({ onOpen: onEditStyle, onClick: onFire });
  return (
    <button className="shape-btn" {...hold}>
      <ShapeIcon kind={shape.kind} />
      {shape.label}
    </button>
  );
}

/** The layer's name, as the handle for its parameters. A plain tap opens them
 *  here — on this tab the name has no other job, and a touch surface should not
 *  make you discover a hold to reach the thing the row is named after. */
function LayerFaderName({
  name,
  onQuickEdit,
}: {
  name: string;
  onQuickEdit: (x: number, y: number) => void;
}) {
  const hold = useHoldMenu({ onOpen: onQuickEdit, openOnClick: true });
  return (
    <button type="button" className="layer-fader-name" {...hold}>
      {name}
    </button>
  );
}
