// Settings: layer stack editor, geometry, audio sources, sACN output, and
// this-device remote inputs (mic / IMU).

import { useEffect, useRef, useState } from "react";
import { MiniRing } from "./MiniViz";
import { useGate, useThrottled } from "./state";
import { startImu, startMic } from "./sensors";
import {
  cloneDjLinkEffects,
  defaultDjLinkEffects,
  DJ_EFFECT_OPTIONS,
  DJ_LINK_EVENTS,
  djEffect,
} from "./djLinkEffects";
import {
  BLEND_MODES,
  LAYER_KINDS,
  LAYER_LABELS,
  PARAM_LABELS,
  defaultLayer,
  type AppConfig,
  type AudioSourceConfig,
  type LayerCfg,
  type LayerKind,
  type DjLinkEffectsConfig,
  type DjLinkEventKind,
  type EffectKind,
  type PublicConfig,
  type SubmissionsConfig,
  type UnlockKey,
} from "./types";
import { hsvToHex, liveColor } from "./liveColors";
import { generateCodeWord } from "./deviceNames";
import { HIDDEN_GAMES } from "./gameCatalog";
import { BRC_EVENT_CATEGORIES } from "./ambientScenes";
import LayerColorControls from "./LayerColor";
import GuardrailPicker from "./GuardrailPicker";
import { DEFAULT_GUARDRAIL, LEVELS, guardRange, useGuardrail } from "./guardrails";
import type { GuardrailLevel } from "./types";
import { entryKind, parseControllerList } from "./controllerAddress";

export default function Settings() {
  const { config } = useGate();
  if (!config) return <p className="hint">Waiting for backend…</p>;
  return (
    <div className="settings-page">
      <LayersPanel config={config} />
      <AudioPanel config={config} />
      <RhythmPanel config={config} />
      {config.rhythm.source === "pro_dj_link" && <DjLinkTracksPanel />}
      {config.rhythm.source === "pro_dj_link" && <DjLinkDebugPanel />}
      <OutputPanel config={config} />
      <GeometryPanel config={config} />
      <RedundancyPanel config={config} />
      <ClientsPanel />
      <PublicFloorPanel config={config} />
      <SubmissionsPanel config={config} />
      <BrcEventsPanel />
      <DiagnosticsPanel />
      <UpdatesPanel config={config} />
      <ThisDevicePanel />
    </div>
  );
}

function BrcEventsPanel() {
  const {
    brcApiKey,
    setBrcApiKey,
    brcEvents,
    brcEventState,
    brcEventError,
    brcEventLog,
    refreshBrcEvents,
    clearBrcEventLog,
  } = useGate();
  const [copyLabel, setCopyLabel] = useState("Copy log");

  const copyLog = async () => {
    const text = brcEventLog.map((entry) => JSON.stringify(entry)).join("\n");
    try {
      await navigator.clipboard.writeText(text);
      setCopyLabel(`Copied ${brcEventLog.length}`);
    } catch {
      setCopyLabel("Copy failed");
    }
    window.setTimeout(() => setCopyLabel("Copy log"), 1800);
  };

  return (
    <details className="panel settings-disclosure brc-events-panel">
      <summary className="settings-disclosure-summary">
        <div>
          <h2>Black Rock City event dots</h2>
          <p className="hint">Official 2026 schedule · live look-ahead / next scheduled window · color key and diagnostics</p>
        </div>
        <span className="settings-disclosure-meta">
          {brcEventState === "loading" ? "checking…" : `${brcEvents.length} dots`}
        </span>
      </summary>
      <div className="brc-events-settings">
        <div className="brc-event-legend" aria-label="Black Rock City event dot color key">
          {BRC_EVENT_CATEGORIES.map((category) => (
            <span key={category.id}>
              <i style={{ backgroundColor: category.color }} aria-hidden="true" />
              {category.label}
            </span>
          ))}
        </div>
        <div className="brc-event-key-row">
          <label>
            Browser API-key override
            <input
              type="password"
              autoComplete="off"
              placeholder="Gate key is configured"
              value={brcApiKey}
              onChange={(event) => setBrcApiKey(event.target.value)}
            />
          </label>
          <button type="button" disabled={brcEventState === "loading"} onClick={() => void refreshBrcEvents()}>
            {brcEventState === "loading" ? "Checking…" : "Check now"}
          </button>
          <a href="https://api.burningman.org/request/" target="_blank" rel="noreferrer">Request a key</a>
        </div>
        <p className="hint brc-event-disclaimer">
          The key configured on this Gate stays on this machine; a browser override stays in that browser.
          Dots are a local “cool event” heuristic over unmodified official event details. Camp locations are
          disclosed on the map. This app is not affiliated, endorsed, or verified by Burning Man Project.
        </p>
        {brcEventState === "error" && <p className="warn" role="alert">{brcEventError}</p>}
        {brcEventState === "empty" && <p className="hint">No geocodable cool event starts in the next two hours.</p>}
        <div className="brc-event-log-head">
          <div>
            <strong>Event debug log</strong>
            <span className="hint">Parsed details, official type, chosen category, score, time, camp, address, and map point.</span>
          </div>
          <div>
            <button type="button" disabled={brcEventLog.length === 0} onClick={() => void copyLog()}>{copyLabel}</button>
            <button type="button" onClick={clearBrcEventLog}>Clear view</button>
          </div>
        </div>
        <div className="brc-event-debug-stream">
          {brcEventLog.length === 0 ? (
            <div className="dj-link-debug-empty">Choose Check now or open a BRC scene in Media.</div>
          ) : [...brcEventLog].reverse().map((entry) => (
            <details className={`brc-event-debug-entry level-${entry.level}`} key={entry.sequence}>
              <summary>
                <time>{new Date(entry.timestamp).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" })}</time>
                <span>{entry.level}</span>
                <strong>{entry.summary}</strong>
              </summary>
              <dl>
                {Object.entries(entry.details).map(([name, value]) => (
                  <div key={name}>
                    <dt>{name}</dt>
                    <dd>{String(value)}</dd>
                  </div>
                ))}
              </dl>
            </details>
          ))}
        </div>
      </div>
    </details>
  );
}

function DjWaveform({ samples, detail = false }: { samples: number[]; detail?: boolean }) {
  if (samples.length === 0) return <div className="dj-track-waveform-empty">No waveform received</div>;
  const width = 900;
  const height = detail ? 76 : 42;
  const points = samples
    .map((sample, index) => {
      const x = samples.length === 1 ? 0 : (index / (samples.length - 1)) * width;
      const y = height - (sample / 255) * (height - 2) - 1;
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(" ");
  return (
    <svg className={`dj-track-waveform ${detail ? "detail" : "preview"}`} viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" aria-label={detail ? "Detailed waveform" : "Waveform overview"}>
      <polyline points={points} />
    </svg>
  );
}

function formatTrackTime(seconds: number) {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${String(Math.round(seconds % 60)).padStart(2, "0")}`;
}

function DjLinkTracksPanel() {
  const { status } = useGate();
  const tracks = status?.pro_dj_link_tracks ?? [];
  return (
    <section className="panel dj-link-tracks-panel">
      <h2>Live rekordbox tracks</h2>
      <p className="hint">
        Resolved from the XDJ metadata server: track details, cues, loops, and analyzed waveforms.
        In PRO DJ LINK rhythm mode, Gate follows the playing deck through this waveform to provide
        microphone-free energy/level; LINK does not transmit live mixer meters or frequency bands.
      </p>
      {tracks.length === 0 ? (
        <div className="dj-link-debug-empty">Load a rekordbox-analyzed track on either deck…</div>
      ) : (
        <div className="dj-track-grid">
          {tracks.map((track) => (
            <article className="dj-track-card" key={track.deck}>
              <div className="dj-track-head">
                <span className="dj-track-deck">DECK {track.deck}</span>
                <div>
                  <h3>{track.loading ? "Reading track…" : track.title || `Track ${track.rekordbox_id}`}</h3>
                  <p>{track.artist || track.error || `${track.source_slot} · rekordbox ID ${track.rekordbox_id}`}</p>
                </div>
              </div>
              {track.error ? (
                <p className="warn">{track.error}</p>
              ) : !track.loading && (
                <>
                  <div className="dj-track-facts">
                    {track.album && <span>{track.album}</span>}
                    {track.genre && <span>{track.genre}</span>}
                    {track.key && <span>{track.key}</span>}
                    {track.bpm > 0 && <span>{track.bpm.toFixed(2)} BPM</span>}
                    {track.duration_seconds > 0 && <span>{formatTrackTime(track.duration_seconds)}</span>}
                    {track.year > 0 && <span>{track.year}</span>}
                    {track.bit_rate > 0 && <span>{track.bit_rate} kbps</span>}
                    <span>{track.source_slot} on player {track.source_player}</span>
                  </div>
                  <DjWaveform samples={track.waveform_preview} />
                  <DjWaveform samples={track.waveform_detail} detail />
                  <div className="dj-track-cues">
                    {track.cues.length === 0 ? <span className="hint">No cues returned</span> : track.cues.map((cue, index) => (
                      <span className={`dj-track-cue ${cue.kind}`} style={cue.color ? { borderColor: cue.color } : undefined} key={`${cue.kind}-${cue.position_ms}-${index}`}>
                        {cue.kind === "hot_cue" || cue.kind === "hot_loop"
                          ? `${cue.kind === "hot_loop" ? "HOT LOOP" : "HOT"} ${cue.hot_cue_number ?? ""}`
                          : cue.kind.toUpperCase()}
                        {" · "}{formatTrackTime(cue.position_ms / 1000)}
                        {cue.loop_end_ms !== null && `–${formatTrackTime(cue.loop_end_ms / 1000)}`}
                        {cue.comment && ` · ${cue.comment}`}
                      </span>
                    ))}
                  </div>
                  {track.phrase_analysis && (
                    <div className="dj-track-phrases">
                      <p className="hint">
                        Phrase analysis · {track.phrase_analysis.mood} mood · {track.phrase_analysis.bank} bank
                        {track.beat_grid.length > 0 ? ` · ${track.beat_grid.length} analyzed beats` : ""}
                      </p>
                      <div className="dj-track-phrase-list">
                        {track.phrase_analysis.phrases.map((phrase) => (
                          <span className={`dj-track-phrase kind-${phrase.kind}`} key={phrase.phrase_number}>
                            {phrase.phrase_number}. {phrase.kind}
                            {phrase.start_ms > 0 ? ` · ${formatTrackTime(phrase.start_ms / 1000)}` : ` · beat ${phrase.start_beat}`}
                            {phrase.fill_in ? " · fill" : ""}
                          </span>
                        ))}
                      </div>
                    </div>
                  )}
                </>
              )}
            </article>
          ))}
        </div>
      )}
    </section>
  );
}

function DjLinkDebugPanel() {
  const { djLinkLog, clearDjLinkLog } = useGate();
  const [showBeats, setShowBeats] = useState(false);
  const [copyLabel, setCopyLabel] = useState("Copy");
  const streamRef = useRef<HTMLDivElement>(null);
  const visible = showBeats ? djLinkLog : djLinkLog.filter((entry) => entry.category !== "beat");

  const copyVisible = async () => {
    const heading = `DJ LINK live inspector (${visible.length} entries; beats ${showBeats ? "included" : "filtered"})`;
    const text = [heading, ...visible.map((entry) => JSON.stringify(entry))].join("\n");
    try {
      await navigator.clipboard.writeText(text);
      setCopyLabel(`Copied ${visible.length}`);
    } catch {
      setCopyLabel("Copy failed");
    }
    window.setTimeout(() => setCopyLabel("Copy"), 1800);
  };

  useEffect(() => {
    const stream = streamRef.current;
    if (stream) stream.scrollTop = stream.scrollHeight;
  }, [visible.length]);

  return (
    <details className="panel settings-disclosure dj-link-debug-panel">
      <summary className="settings-disclosure-summary">
        <div>
          <h2>DJ LINK live inspector</h2>
          <p className="hint">
            Structured packet data and the visual decisions Gate derives from it. Latest 400 entries
            are retained in memory.
          </p>
        </div>
        <span className="settings-disclosure-meta">{visible.length} entries</span>
      </summary>
      <div className="dj-link-debug-head">
        <span className="hint">Inspect packet changes and the visuals they trigger.</span>
        <div className="dj-link-debug-actions">
          <label className="toggle-row">
            <input
              type="checkbox"
              checked={showBeats}
              onChange={(event) => setShowBeats(event.target.checked)}
            />
            Show every beat
          </label>
          <button type="button" disabled={visible.length === 0} onClick={() => void copyVisible()}>
            {copyLabel}
          </button>
          <button type="button" onClick={clearDjLinkLog}>Clear view</button>
        </div>
      </div>
      <div className="dj-link-debug-stream" ref={streamRef}>
        {visible.length === 0 ? (
          <div className="dj-link-debug-empty">Waiting for DJ LINK packet changes…</div>
        ) : (
          visible.map((entry) => (
            <details className={`dj-link-debug-entry cat-${entry.category}`} key={entry.sequence}>
              <summary>
                <span className="dj-link-debug-time">{(entry.elapsed_ms / 1000).toFixed(3)}s</span>
                <span className="dj-link-debug-category">{entry.category}</span>
                <span className="dj-link-debug-device">
                  {entry.device > 0 ? `device ${entry.device}` : "link"}
                </span>
                <span>{entry.summary}</span>
              </summary>
              <dl>
                {Object.entries(entry.fields).map(([name, value]) => (
                  <div key={name}>
                    <dt>{name}</dt>
                    <dd>{value}</dd>
                  </div>
                ))}
              </dl>
            </details>
          ))
        )}
      </div>
    </details>
  );
}

function DiagnosticsPanel() {
  const { client, config, status } = useGate();
  const [note, setNote] = useState("");
  const path = status?.diagnostics_path ?? "";
  return (
    <section className="panel">
      <h2>Diagnostics</h2>
      <p className="hint">
        Recent app logs are kept on the show machine in a bounded four-file set
        (about 4 MB total). Downloads are capped at 2 MB and redact join credentials.
      </p>
      <p className={status?.diagnostics_active ? "ok" : "warn"}>
        {status?.diagnostics_active ? "Persistent logging active" : "Persistent logging unavailable"}
        {status?.diagnostics_error ? ` — ${status.diagnostics_error}` : ""}
      </p>
      {path && <p className="diagnostics-path" title={path}>{path}</p>}
      <div className="add-row">
        <button
          disabled={!path}
          onClick={() => void navigator.clipboard.writeText(path)
            .then(() => setNote("Log path copied."))
            .catch(() => setNote("Could not copy the path; select it above."))}
        >Copy log path</button>
        <button
          disabled={!status?.diagnostics_active}
          onClick={() => void client.downloadDiagnostics(config?.server.join_token ?? "")
            .then(() => setNote("Diagnostics download started."))
            .catch((error: unknown) => setNote(error instanceof Error ? error.message : "Download failed."))}
        >Download recent diagnostics</button>
      </div>
      {note && <p className="hint" role="status">{note}</p>}
    </section>
  );
}

function RhythmPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const rhythm = config.rhythm;
  const commit = (patch: Partial<AppConfig["rhythm"]>) =>
    client.setConfig({ ...config, rhythm: { ...rhythm, ...patch } });
  const clock = status?.rhythm;
  const djEffects = rhythm.pro_dj_link_effects ?? defaultDjLinkEffects();

  return (
    <section className="panel">
      <h2>Lighting clock</h2>
      <p className="hint">
        Timing is independent from audio energy. An external DJ clock can lock every layer while
        each layer still gets level, bands, waveform, and spectrum from its selected audio source.
      </p>
      <label className="field-row">
        <span>Timing source</span>
        <select
          value={rhythm.source}
          onChange={(e) => commit({ source: e.target.value as AppConfig["rhythm"]["source"] })}
        >
          <option value="layer_audio">Each layer's audio detector</option>
          <option value="midi_clock">MIDI Clock (global)</option>
          <option value="pro_dj_link">Pioneer PRO DJ LINK (global)</option>
        </select>
      </label>
      {rhythm.source === "midi_clock" && (
        <>
          <label className="field-row">
            <span>MIDI input</span>
            <select
              value={rhythm.midi_port ?? ""}
              onChange={(e) => commit({ midi_port: e.target.value || null })}
            >
              <option value="">Select a MIDI input…</option>
              {rhythm.midi_port && !status?.midi_ports.includes(rhythm.midi_port) && (
                <option value={rhythm.midi_port}>{rhythm.midi_port} (missing)</option>
              )}
              {(status?.midi_ports ?? []).map((port) => (
                <option key={port} value={port}>{port}</option>
              ))}
            </select>
          </label>
        </>
      )}
      {rhythm.source === "pro_dj_link" && (
        <>
          <label className="toggle-row">
            <input
              type="checkbox"
              checked={rhythm.pro_dj_link_simulated}
              onChange={(e) => commit({ pro_dj_link_simulated: e.target.checked })}
            />
            Simulated CDJs (no hardware)
          </label>
          {rhythm.pro_dj_link_simulated && (
            <p className="hint">
              Two virtual players, 1 and 2, play a simulated set at 122 BPM in place of the network:
              an Auto DJ mixing a crate of invented tracks with rekordbox phrases, fill-ins, loops and
              hot-cue jumps. Their packets go through the same code as real CDJs', so the clock, the
              deck effects, the waveform energy and patches' DJ LINK node all see what they would on
              the night. The gate does not listen to the network while this is on.
            </p>
          )}
          {!rhythm.pro_dj_link_simulated && (
            <>
              {status?.firewall_pending && (
                <p className="warn">
                  Windows Firewall hasn't been authorized, so it drops the decks' packets on UDP
                  50000–50002. Use <b>Authorize</b> in the banner at the top, on the Gate machine.
                </p>
              )}
              <label className="field-row">
                <span>DJ network interface</span>
                <select
                  value={rhythm.pro_dj_link_interface}
                  onChange={(e) => commit({ pro_dj_link_interface: e.target.value })}
                >
                  <option value="">All wired IPv4 interfaces</option>
                  {(status?.interfaces ?? []).map((entry) => {
                    const ip = entry.split("—").pop()?.trim() ?? entry;
                    return <option key={entry} value={ip}>{entry}</option>;
                  })}
                </select>
              </label>
              <label className="toggle-row">
                <input
                  type="checkbox"
                  checked={rhythm.pro_dj_link_passive}
                  onChange={(e) => commit({ pro_dj_link_passive: e.target.checked })}
                />
                Strictly passive mode (may miss deck status and metadata)
              </label>
            </>
          )}
          <label className="field-row">
            <span>Deck</span>
            <select
              value={rhythm.pro_dj_link_player}
              onChange={(e) => commit({ pro_dj_link_player: Number(e.target.value) })}
            >
              <option value={0}>Auto — follow tempo master</option>
              {rhythm.pro_dj_link_player > 0 &&
                !status?.pro_dj_link_devices.some((d) => d.number === rhythm.pro_dj_link_player) && (
                  <option value={rhythm.pro_dj_link_player}>
                    Player {rhythm.pro_dj_link_player} (not detected)
                  </option>
                )}
              {(status?.pro_dj_link_devices ?? []).map((deck) => (
                <option key={deck.number} value={deck.number}>
                  Player {deck.number} — {deck.name}
                </option>
              ))}
            </select>
          </label>
          {!rhythm.pro_dj_link_simulated && (
            <label className="field-row">
              <span>Metadata identity</span>
              <select
                value={rhythm.pro_dj_link_metadata_player}
                onChange={(e) => commit({ pro_dj_link_metadata_player: Number(e.target.value) })}
              >
                {[3, 4, 5, 6].map((player) => (
                  <option key={player} value={player}>
                    Player {player}{status?.pro_dj_link_devices.some((deck) => deck.number === player) ? " — IN USE" : ""}
                  </option>
                ))}
              </select>
            </label>
          )}
          {(status?.pro_dj_link_devices ?? []).length > 0 && (
            <p className="hint">
              {(status?.pro_dj_link_devices ?? []).map((deck) => (
                <span key={deck.number}>
                  Deck {deck.number}: {deck.playing ? "playing" : "stopped"}
                  {deck.tempo_master ? " · MASTER" : ""}
                  {deck.synced ? " · SYNC" : ""}
                  {deck.cued ? " · CUE" : ""}
                  {deck.on_air ? " · on air" : " · off air"}
                  {deck.looping ? " · LOOP" : ""}
                  {deck.beats_until_cue != null ? ` · cue in ${deck.beats_until_cue} beats` : ""}
                  {deck.phrase
                    ? ` · ${deck.phrase.kind.toUpperCase()} ${(deck.phrase.progress * 100).toFixed(0)}%${deck.phrase.fill_in_active ? " · FILL" : ""}`
                    : ""}
                  {deck.track_length_secs > 0
                    ? ` · ${formatTrackTime(deck.playhead_ms / 1000)} / ${formatTrackTime(deck.track_length_secs)}`
                    : ""}
                  {"  "}
                </span>
              ))}
            </p>
          )}
          <p className="hint">
            Gate listens on UDP 50000–50002 and normally announces the unused identity above so decks
            send their read-only status stream. It never sends sync, transport, load, or master commands,
            and refuses metadata queries if that player number is detected. Auto follows the DJ LINK tempo master, including a mixer master,
            for global timing. Deck handoffs sweep an additive ribbon across the Gate; cue, play,
            loop, on-air, and inferred Hot Cue/seek changes fire localized additive effects. If Auto
            cannot see full status, select the playing deck number.
          </p>
          <details className="settings-disclosure dj-event-effects-disclosure">
            <summary className="settings-disclosure-summary">
              <div>
                <strong>DJ LINK event effects</strong>
                <span className="hint">Configure reactions and their colors for 11 LINK events.</span>
              </div>
              <span className="settings-disclosure-meta">
                {Object.values(djEffects).reduce((count, effects) => count + effects.length, 0)} effects
              </span>
            </summary>
            <DjLinkEffectsEditor
              value={djEffects}
              onChange={(pro_dj_link_effects) => commit({ pro_dj_link_effects })}
              showHeading={false}
            />
          </details>
        </>
      )}
      {rhythm.source !== "layer_audio" && (
        <>
          <label className="slider-row">
            <span>Latency offset</span>
            <input
              type="range"
              min={-250}
              max={250}
              step={1}
              value={rhythm.latency_ms}
              onChange={(e) => commit({ latency_ms: Number(e.target.value) })}
            />
            <span className="slider-val">{rhythm.latency_ms.toFixed(0)} ms</span>
          </label>
          <p className="hint">Positive values delay the visual beat; negative values lead it.</p>
          <label className="toggle-row">
            <input
              type="checkbox"
              checked={rhythm.fallback_to_audio}
              onChange={(e) => commit({ fallback_to_audio: e.target.checked })}
            />
            Fall back to audio if the external clock disappears
            {rhythm.fallback_to_audio && (
              <select
                value={rhythm.fallback_audio_source}
                onChange={(e) => commit({ fallback_audio_source: Number(e.target.value) })}
              >
                {config.audio.sources.map((source, i) => (
                  <option key={i} value={i}>{source.id}</option>
                ))}
              </select>
            )}
          </label>
        </>
      )}
      {clock && (
        <div className="meters">
          <span className={clock.active ? "ok" : "warn"}>
            {clock.active ? (clock.using_fallback ? "AUDIO FALLBACK" : "LOCKED") : "WAITING"}
          </span>
          <span className="bpm">{clock.bpm > 0 ? `${clock.bpm.toFixed(1)} BPM` : "—"}</span>
          <span className="hint">{clock.detail}</span>
        </div>
      )}
    </section>
  );
}

export function DjLinkEffectsEditor({
  value,
  onChange,
  showHeading = true,
}: {
  value: DjLinkEffectsConfig;
  onChange: (value: DjLinkEffectsConfig) => void;
  showHeading?: boolean;
}) {
  const update = (
    event: DjLinkEventKind,
    mutate: (effects: DjLinkEffectsConfig[DjLinkEventKind]) => void,
  ) => {
    const next = cloneDjLinkEffects(value);
    mutate(next[event]);
    onChange(next);
  };

  return (
    <div className="dj-event-effects">
      <div className={`dj-event-effects-head${showHeading ? "" : " compact"}`}>
        {showHeading ? (
          <div>
            <strong>DJ LINK event effects</strong>
            <span>Used by Layers and saved with each scene. Empty means no effect.</span>
          </div>
        ) : <span>Used by Layers and saved with each scene. “Deck” follows the player color.</span>}
        <button type="button" onClick={() => onChange(defaultDjLinkEffects())}>Reset defaults</button>
      </div>
      {DJ_LINK_EVENTS.map(({ kind: event, label }) => (
        <div className="dj-event-effect-row" key={event}>
          <span>{label}</span>
          <div className="dj-event-effect-list">
            {value[event].map((effect, index) => (
              <div className="dj-event-effect" key={`${event}-${index}`}>
                <select
                  aria-label={`${label} effect ${index + 1}`}
                  value={effect.kind}
                  onChange={(e) => update(event, (effects) => {
                    effects[index] = { ...effects[index], kind: e.target.value as EffectKind };
                  })}
                >
                  {DJ_EFFECT_OPTIONS.map((option) => (
                    <option key={option.kind} value={option.kind}>{option.label}</option>
                  ))}
                </select>
                <input
                  className="dj-event-effect-color"
                  type="color"
                  aria-label={`Choose ${label} effect ${index + 1} color${effect.hue < 0 ? " (currently deck color)" : ""}`}
                  title={effect.hue < 0 ? "Choose a fixed color instead of the deck color" : "Choose effect color"}
                  value={effect.hue < 0
                    ? "#ffffff"
                    : hsvToHex(effect.hue, effect.saturation, effect.brightness)}
                  onChange={(e) => update(event, (effects) => {
                    const color = liveColor("dj-link-effect", "DJ LINK effect", e.target.value);
                    effects[index] = {
                      ...effects[index],
                      hue: color.hue,
                      saturation: color.saturation,
                      brightness: color.brightness,
                    };
                  })}
                />
                <button
                  type="button"
                  className={`dj-event-effect-deck-color${effect.hue < 0 ? " active" : ""}`}
                  aria-label={`${effect.hue < 0 ? "Using" : "Use"} deck color for ${label} effect ${index + 1}`}
                  aria-pressed={effect.hue < 0}
                  onClick={() => update(event, (effects) => {
                    effects[index] = { ...effects[index], hue: -1 };
                  })}
                >Deck</button>
                <button
                  type="button"
                  aria-label={`Remove ${label} effect ${index + 1}`}
                  onClick={() => update(event, (effects) => void effects.splice(index, 1))}
                >×</button>
              </div>
            ))}
            <button
              type="button"
              className="dj-event-effect-add"
              onClick={() => update(event, (effects) => void effects.push(djEffect("burst")))}
            >＋ effect</button>
          </div>
        </div>
      ))}
    </div>
  );
}

function UpdatesPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const commit = (patch: Partial<AppConfig["update"]>) =>
    client.setConfig({ ...config, update: { ...config.update, ...patch } });
  return (
    <section className="panel">
      <h2>Updates</h2>
      <p className="hint">
        Running v{status?.version ?? "?"}
        {status?.update_available
          ? ` — v${status.update_available} is available.`
          : status?.update_state
            ? ` — ${status.update_state}.`
            : "."}{" "}
        Updating downloads the new binary beside this one and hot-swaps via the seamless
        takeover — the structure sees at most a frame.
      </p>
      <div className="add-row">
        <button onClick={() => client.send({ type: "check_update" })}>Check now</button>
        {status?.update_available && (
          <button onClick={() => client.send({ type: "install_update" })}>
            Update to v{status.update_available}
          </button>
        )}
      </div>
      {status && status.update_download_total > 0 && (
        <div className="update-progress">
          <div className="update-progress-track">
            <i
              style={{
                width: `${Math.min(100, (status.update_download_bytes / status.update_download_total) * 100)}%`,
              }}
            />
          </div>
          <span className="hint">
            Downloading v{status.update_available} —{" "}
            {(status.update_download_bytes / 1e6).toFixed(1)} of{" "}
            {(status.update_download_total / 1e6).toFixed(1)} MB. Interrupted downloads
            resume where they left off.
          </span>
        </div>
      )}
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={config.update.auto_check}
          onChange={(e) => commit({ auto_check: e.target.checked })}
        />
        Check automatically (startup + every 6 h)
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={config.update.auto_install}
          onChange={(e) => commit({ auto_install: e.target.checked })}
        />
        Install automatically when found
      </label>
      <label className="field-row">
        <span>Leave show mode at</span>
        <input
          type="time"
          value={config.update.leave_show_at ?? ""}
          onChange={(e) => commit({ leave_show_at: e.target.value || null })}
        />
        <span className="hint">
          Show mode hides the update controls, so a rig left in it overnight would never
          take one. Dropping out daily — at an hour the Gate is washed out by daylight
          anyway — is what makes &ldquo;not tonight&rdquo; mean tonight. Blank = never.
        </span>
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={config.autostart}
          onChange={(e) => client.setConfig({ ...config, autostart: e.target.checked })}
        />
        Launch at login (survives self-updates; venue power-cycle recovery)
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={status?.startup_enabled ?? false}
          disabled={!status?.startup_supported}
          onChange={(e) => client.send({ type: "set_launch_at_startup", enabled: e.target.checked })}
        />
        Launch at Windows startup
      </label>
      <p className="hint">{status?.startup_state}</p>
    </section>
  );
}

// ---------------------------------------------------------------------------

function ClientsPanel() {
  const { client, config, status } = useGate();
  const list = status?.client_list ?? [];
  return (
    <section className="panel">
      <h2>Clients</h2>
      <p className="hint">
        Devices that have connected. Revoking kicks a device immediately and blocks its id.
        With open join (below unchecked) a determined device could rejoin with a fresh
        identity — require the join token and rotate it for a real lockout.
        Admin devices get show control (settings, scenes, layers, updates); everyone
        else keeps the play surfaces. Grant admin here or via the Admin QR in ⊕ Connect.
      </p>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={config?.server.require_token ?? false}
          onChange={(e) => client.send({ type: "set_require_token", require: e.target.checked })}
        />
        Require join token (new devices must scan the Connect QR)
        <button onClick={() => client.send({ type: "rotate_join_token" })}>Rotate token</button>
        <button onClick={() => client.send({ type: "rotate_admin_token" })}>
          Rotate admin token
        </button>
      </label>
      <WifiAndPosterFields />
      <label className="field-row" style={{ maxWidth: 320 }}>
        <span>Max live viewers (WiFi guard)</span>
        <input
          type="number"
          min={1}
          max={64}
          value={config?.server.max_preview_clients ?? 10}
          onChange={(e) => {
            if (config) {
              client.setConfig({
                ...config,
                server: {
                  ...config.server,
                  max_preview_clients: Math.max(1, Number(e.target.value) || 1),
                },
              });
            }
          }}
        />
      </label>
      <p className="hint">
        Only this many clients stream the live view at once (a few Mbps per phone);
        extras queue for a slot but keep full control of taps, drawing, and effects.
      </p>
      <label className="field-row" style={{ maxWidth: 320 }}>
        <span>Phone preview fps cap (load shedding)</span>
        <input
          type="number"
          min={1}
          max={60}
          value={config?.server.preview_fps_cap ?? 60}
          onChange={(e) => {
            if (config) {
              client.setConfig({
                ...config,
                server: {
                  ...config.server,
                  preview_fps_cap: Math.min(60, Math.max(1, Number(e.target.value) || 1)),
                },
              });
            }
          }}
        />
      </label>
      <p className="hint">
        Applies to previews already streaming. The "engine is behind" toast offers 15;
        60 means no cap.
      </p>
      {list.length === 0 && <p className="hint">No devices yet — use ⊕ Connect in the top bar.</p>}
      {list.map((c) => (
        <div className="client-row" key={c.id}>
          <span className={c.connected ? "conn-dot on" : "conn-dot"} />
          <div className="client-identity">
            <input
              defaultValue={c.name}
              onBlur={(e) => {
                if (e.target.value !== c.name) {
                  client.send({ type: "rename_client", id: c.id, name: e.target.value });
                }
              }}
            />
            <span className="hint">{c.id === client.clientId ? "this device" : c.id}</span>
          </div>
          <div className="client-actions">
            <select
              aria-label="Guardrails"
              title="Guardrails: how much this device's changes are smoothed and limited"
              value={c.guardrail?.level ?? "standard"}
              onChange={(e) =>
                client.send({
                  type: "set_client_guardrail",
                  id: c.id,
                  guardrail: { ...(c.guardrail ?? DEFAULT_GUARDRAIL), level: e.target.value as GuardrailLevel },
                })
              }
            >
              {LEVELS.map((l) => (
                <option key={l.id} value={l.id}>{l.label}</option>
              ))}
            </select>
            <label className="check-row">
              <input
                type="checkbox"
                checked={c.admin}
                onChange={(e) =>
                  client.send({ type: "set_client_admin", id: c.id, admin: e.target.checked })
                }
              />
              <span>Admin</span>
            </label>
            {c.revoked ? (
              <button onClick={() => client.send({ type: "unrevoke_client", id: c.id })}>
                Restore
              </button>
            ) : (
              <button
                className="danger"
                onClick={() => client.send({ type: "revoke_client", id: c.id })}
              >
                Revoke
              </button>
            )}
            {!c.connected && (
              <button className="danger" onClick={() => client.send({ type: "forget_client", id: c.id })}>
                Forget
              </button>
            )}
          </div>
        </div>
      ))}
    </section>
  );
}

/** Perks a key can grant. The first five override the floor's toggles for the
 *  holder; the rest are read by the public page. Anything else can be typed. */
const KNOWN_PERKS: { id: string; label: string; hint: string }[] = [
  { id: "draw", label: "Draw", hint: "may draw even when the floor's drawing is off" },
  { id: "effects", label: "Effects", hint: "may fire effects even when off" },
  { id: "games", label: "Games", hint: "may play even when off" },
  { id: "knobs", label: "Knobs", hint: "may turn exposed patch params" },
  { id: "preview", label: "Preview", hint: "gets the small live stream" },
  { id: "big_brush", label: "Big brush", hint: "stroke size up to half the array" },
  { id: "strobe", label: "Strobe", hint: "the strobe pad appears" },
  { id: "cone", label: "Traffic cone", hint: "the orange cone shape pad appears" },
  // Hidden games (plans/hidden-modes.md): the holder may start and stop
  // them from the floor, and play them whatever the games toggle says.
  ...HIDDEN_GAMES.map((g) => ({
    id: g.perk!,
    label: `${g.name} game`,
    hint: `may start the hidden ${g.name} game from the floor`,
  })),
];

/** The internet-facing floor: its listener, what it may do, who is on it, and
 *  the secret keys that unlock more (plans/public-floor.md). */
/** The playground's submission queue: where it is and the token that opens
 *  it. Typed here, on the Gate machine; a remote client only ever sees the
 *  token blank, and the Patch tab's Submissions… button reads the queue
 *  through the backend. */
function SubmissionsPanel({ config }: { config: AppConfig }) {
  const { client } = useGate();
  const sub = config.submissions;
  const local =
    client.httpBase.startsWith("http://127.0.0.1") || client.httpBase.startsWith("http://localhost");
  const patch = (next: Partial<SubmissionsConfig>) =>
    client.setConfig({ ...config, submissions: { ...sub, ...next } });
  return (
    <section className="panel submissions-panel">
      <h2>Submissions</h2>
      <p className="hint">
        Patterns people send from the playground on empyreangate.org wait in a queue there.
        With the site's admin token set here, the Patch tab's <b>Submissions…</b> button lists
        them, opens one as a new patch in a click, and marks it used or declined. The token is
        the site repo's <code>ADMIN_TOKEN</code> secret; it stays on this machine.
      </p>
      <div className="public-grid">
        <label className="field-row">
          <span>Site</span>
          <input
            value={sub.site_url}
            placeholder="https://empyreangate.org"
            disabled={!local}
            onChange={(e) => patch({ site_url: e.target.value.trim() })}
          />
        </label>
        <label className="field-row">
          <span>Admin token</span>
          <input
            type="password"
            autoComplete="off"
            value={sub.token}
            placeholder={local ? "paste the site's admin token" : "set on the Gate machine"}
            disabled={!local}
            onChange={(e) => patch({ token: e.target.value.trim() })}
          />
        </label>
      </div>
    </section>
  );
}

function PublicFloorPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const pub = config.public;
  const st = status?.public;
  const patch = (next: Partial<PublicConfig>) =>
    client.setConfig({ ...config, public: { ...pub, ...next } });
  const patchKey = (id: string, next: Partial<UnlockKey>) =>
    patch({ keys: pub.keys.map((k) => (k.id === id ? { ...k, ...next } : k)) });
  const addKey = () =>
    patch({
      keys: [
        ...pub.keys,
        {
          id: typeof crypto.randomUUID === "function" ? crypto.randomUUID() : `key-${Date.now().toString(36)}`,
          name: `Key ${pub.keys.length + 1}`,
          secret: generateCodeWord(),
          perks: ["draw", "effects"],
          enabled: true,
          max_uses: 0,
          uses: 0,
          flourish: true,
        },
      ],
    });
  // Where a key URL points: the public URL once there is one, else the
  // listener itself (only reachable from this machine when bound to loopback).
  const base = pub.url.replace(/\/+$/, "") || `http://${pub.bind}:${pub.port}`;
  const keyUrl = (secret: string) => `${base}/k/${encodeURIComponent(secret)}`;
  const [copied, setCopied] = useState<string | null>(null);
  const copy = async (text: string, id: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(id);
      window.setTimeout(() => setCopied(null), 1500);
    } catch {
      window.prompt("Copy this", text);
    }
  };
  const perkToggle = (key: UnlockKey, perk: string) => {
    const has = key.perks.includes(perk);
    patchKey(key.id, { perks: has ? key.perks.filter((p) => p !== perk) : [...key.perks, perk] });
  };
  const extraPerks = (key: UnlockKey) =>
    key.perks.filter((p) => !KNOWN_PERKS.some((k) => k.id === p)).join(", ");
  return (
    <section className="panel public-floor-panel">
      <h2>Public floor</h2>
      <p className="hint">
        A second listener built to sit behind a reverse proxy (a cloudflared tunnel or
        Caddy on this machine) so a public URL can play the array: effects, drawing and
        games only, under rate limits, with its own level. It never grants show control
        and never serves this UI. Never point a proxy at the operator port — it refuses
        proxied requests on purpose. See <code>docs/public-deploy.md</code>.
      </p>
      <label className="toggle-row">
        <input type="checkbox" checked={pub.enabled} onChange={(e) => patch({ enabled: e.target.checked })} />
        Run the public listener
        {st && (
          <span className={`public-listen-state ${st.listening ? "ok" : pub.enabled ? "err" : ""}`}>
            {st.listening
              ? `listening on ${st.address}`
              : pub.enabled
                ? st.error || "starting…"
                : "off"}
          </span>
        )}
      </label>
      <div className="public-grid">
        <label className="field-row">
          <span>Bind</span>
          <select value={pub.bind} onChange={(e) => patch({ bind: e.target.value })}>
            <option value="127.0.0.1">127.0.0.1 — proxy on this machine</option>
            <option value="0.0.0.0">0.0.0.0 — proxy elsewhere on the LAN</option>
            {!["127.0.0.1", "0.0.0.0"].includes(pub.bind) && <option value={pub.bind}>{pub.bind}</option>}
          </select>
        </label>
        <label className="field-row">
          <span>Port</span>
          <input
            type="number"
            min={1}
            max={65535}
            value={pub.port}
            onChange={(e) => patch({ port: Math.min(65535, Math.max(1, Number(e.target.value) || 9521)) })}
          />
        </label>
        <label className="field-row public-url-field">
          <span>Public URL</span>
          <input
            value={pub.url}
            placeholder="https://play.example.com"
            onChange={(e) => patch({ url: e.target.value.trim() })}
          />
        </label>
        <label className="check-row">
          <input
            type="checkbox"
            checked={pub.trust_forwarded_headers}
            onChange={(e) => patch({ trust_forwarded_headers: e.target.checked })}
          />
          <span>Read the client IP from the proxy's headers (per-IP cap and roster only)</span>
        </label>
      </div>

      <h3>What the floor may do</h3>
      <label className="toggle-row">
        <input type="checkbox" checked={pub.open} onChange={(e) => patch({ open: e.target.checked })} />
        <strong>{pub.open ? "The floor is open" : "The floor is closed"}</strong>
        <span className="hint">— the master switch; key holders keep their perks either way</span>
      </label>
      <div className="public-caps">
        <label className="check-row">
          <input type="checkbox" checked={pub.allow_draw} onChange={(e) => patch({ allow_draw: e.target.checked })} />
          <span>Drawing</span>
        </label>
        <label className="check-row">
          <input type="checkbox" checked={pub.allow_effects} onChange={(e) => patch({ allow_effects: e.target.checked })} />
          <span>Effects and shapes</span>
        </label>
        <label className="check-row">
          <input type="checkbox" checked={pub.allow_games} onChange={(e) => patch({ allow_games: e.target.checked })} />
          <span>Playing games</span>
        </label>
        <label className="check-row">
          <input type="checkbox" checked={pub.allow_knobs} onChange={(e) => patch({ allow_knobs: e.target.checked })} />
          <span>Exposed patch knobs (no public knob surface yet; each turn writes the patch file)</span>
        </label>
      </div>
      <label className="field-row public-level">
        <span>Internet input level</span>
        <input
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={pub.input_level}
          onChange={(e) => patch({ input_level: Number(e.target.value) })}
        />
        <span>{Math.round(pub.input_level * 100)}%</span>
      </label>
      <p className="hint">
        Scales every public dab and effect, on top of the Floor input fader — turn the
        internet down without touching the phones in the room.
      </p>
      <div className="public-grid">
        <label className="field-row">
          <span>Preview fps per phone (0 = none)</span>
          <input
            type="number"
            min={0}
            max={10}
            value={pub.preview_fps}
            onChange={(e) => patch({ preview_fps: Math.min(10, Math.max(0, Number(e.target.value) || 0)) })}
          />
        </label>
        <label className="field-row">
          <span>Preview decimation (≥ 6)</span>
          <input
            type="number"
            min={6}
            max={64}
            value={pub.preview_decimate}
            onChange={(e) => patch({ preview_decimate: Math.min(64, Math.max(6, Number(e.target.value) || 6)) })}
          />
        </label>
        <label className="field-row">
          <span>Max connections</span>
          <input
            type="number"
            min={1}
            max={5000}
            value={pub.max_connections}
            onChange={(e) => patch({ max_connections: Math.max(1, Number(e.target.value) || 1) })}
          />
        </label>
        <label className="field-row">
          <span>Max per IP</span>
          <input
            type="number"
            min={1}
            max={100}
            value={pub.max_per_ip}
            onChange={(e) => patch({ max_per_ip: Math.max(1, Number(e.target.value) || 1) })}
          />
        </label>
        <label className="field-row">
          <span>Messages / s per phone</span>
          <input
            type="number"
            min={1}
            max={1000}
            value={pub.messages_per_second}
            onChange={(e) => patch({ messages_per_second: Math.max(1, Number(e.target.value) || 1) })}
          />
        </label>
      </div>
      <p className="hint">
        Every public viewer is uplink bandwidth out of the venue (≈ 1 KB per frame at the
        default decimation), and the array is above their heads — the preview stays off
        unless a show needs it.
      </p>

      <h3>Who is on the floor</h3>
      {st && (
        <p className="hint">
          {st.players} playing · {st.connections} sockets · peak {st.peak} · {st.total_joined} joined this
          run · {st.refused_full} refused as full · {st.kicked} kicked · {st.blocked} blocked
        </p>
      )}
      {st?.roster.map((p) => (
        <div className="client-row public-row" key={p.id}>
          <span className="conn-dot on" />
          <div className="client-identity">
            <strong>{p.name}</strong>
            <span className="hint">
              {p.ip} · {Math.round(p.connected_secs / 60)} min
              {p.last_input ? ` · ${p.last_input} ${Math.round(p.last_input_secs ?? 0)}s ago` : ""}
              {p.keys.length ? ` · ✦ ${p.keys.join(", ")}` : ""}
              {p.dropped ? ` · ${p.dropped} dropped` : ""}
            </span>
          </div>
          <div className="client-actions">
            <button className="danger" onClick={() => client.send({ type: "block_public", id: p.id })}>
              Block
            </button>
          </div>
        </div>
      ))}
      {st && st.roster_truncated > 0 && <p className="hint">…and {st.roster_truncated} more.</p>}
      {st && st.blocked_ids.length > 0 && (
        <div className="public-blocked">
          <span className="hint">Blocked:</span>
          {st.blocked_ids.map((id) => (
            <button key={id} className="ghost" onClick={() => client.send({ type: "unblock_public", id })}>
              {id.slice(0, 12)}… · Unblock
            </button>
          ))}
        </div>
      )}

      <h3>Secret keys</h3>
      <p className="hint">
        A key is a secret you hand to a group — on a card, a wristband, a QR in the camp,
        or read out over the mic. Whoever opens its link or types the code unlocks the
        perks below for their phone. Share the link or the code, never this page.
      </p>
      {pub.keys.map((key) => (
        <div className={`public-key ${key.enabled ? "" : "disabled"}`} key={key.id}>
          <div className="public-key-head">
            <label className="check-row">
              <input type="checkbox" checked={key.enabled} onChange={(e) => patchKey(key.id, { enabled: e.target.checked })} />
              <span>On</span>
            </label>
            <input
              className="public-key-name"
              value={key.name}
              aria-label="Key name"
              onChange={(e) => patchKey(key.id, { name: e.target.value })}
            />
            <input
              className="public-key-secret"
              value={key.secret}
              aria-label="Secret code"
              spellCheck={false}
              onChange={(e) => patchKey(key.id, { secret: e.target.value.replace(/\s+/g, "") })}
            />
            <button className="ghost" title="New code" onClick={() => patchKey(key.id, { secret: generateCodeWord() })}>
              🎲
            </button>
            <button className="ghost" onClick={() => copy(keyUrl(key.secret), key.id)}>
              {copied === key.id ? "Copied" : "Copy link"}
            </button>
            <button className="danger" onClick={() => patch({ keys: pub.keys.filter((k) => k.id !== key.id) })}>
              Delete
            </button>
          </div>
          <div className="public-key-body">
            <div className="public-key-perks">
              {KNOWN_PERKS.map((perk) => (
                <label key={perk.id} className={`public-perk ${key.perks.includes(perk.id) ? "on" : ""}`} title={perk.hint}>
                  <input type="checkbox" checked={key.perks.includes(perk.id)} onChange={() => perkToggle(key, perk.id)} />
                  <span>{perk.label}</span>
                </label>
              ))}
              <input
                className="public-key-extra"
                placeholder="other perks, comma-separated"
                aria-label="Other perks"
                defaultValue={extraPerks(key)}
                onBlur={(e) => {
                  const extra = e.target.value
                    .split(",")
                    .map((p) => p.trim())
                    .filter((p) => p && !KNOWN_PERKS.some((k) => k.id === p));
                  const known = key.perks.filter((p) => KNOWN_PERKS.some((k) => k.id === p));
                  patchKey(key.id, { perks: [...known, ...extra] });
                }}
              />
            </div>
            <div className="public-key-meta">
              <label className="field-row">
                <span>Max uses (0 = ∞)</span>
                <input
                  type="number"
                  min={0}
                  value={key.max_uses}
                  onChange={(e) => patchKey(key.id, { max_uses: Math.max(0, Number(e.target.value) || 0) })}
                />
              </label>
              <span className="hint">used {key.uses}×</span>
              <label className="check-row">
                <input type="checkbox" checked={key.flourish} onChange={(e) => patchKey(key.id, { flourish: e.target.checked })} />
                <span>Bloom on the array when redeemed</span>
              </label>
              {key.secret.length >= 4 ? (
                <img
                  className="qr public-key-qr"
                  src={`${client.httpBase}/qr.svg?data=${encodeURIComponent(keyUrl(key.secret))}`}
                  alt={`QR code for ${key.name}`}
                />
              ) : (
                <span className="warn">The code needs at least 4 characters.</span>
              )}
              <code className="join-url">{keyUrl(key.secret)}</code>
            </div>
          </div>
        </div>
      ))}
      <button onClick={addKey}>+ New key</button>
    </section>
  );
}

/** Wi-Fi credentials for the second QR in ⊕ Connect and on the poster, plus
 *  the poster's own long-term token. Typed in, never discovered: the show
 *  machine is usually wired, and the guest network is somebody else's. */
function WifiAndPosterFields() {
  const { client, config } = useGate();
  if (!config) return null;
  const server = config.server;
  const patch = (next: Partial<typeof server>) =>
    client.setConfig({ ...config, server: { ...server, ...next } });
  return (
    <div className="wifi-fields">
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={server.wifi_qr_enabled}
          onChange={(e) => patch({ wifi_qr_enabled: e.target.checked })}
        />
        Show a "join the Wi-Fi" QR beside the connect QR (and on the poster)
      </label>
      {server.wifi_qr_enabled && (
        <div className="wifi-grid">
          <label className="field-row">
            <span>Network (SSID)</span>
            <input
              value={server.wifi_ssid}
              placeholder="e.g. Entheos Guest"
              onChange={(e) => patch({ wifi_ssid: e.target.value })}
            />
          </label>
          <label className="field-row">
            <span>Security</span>
            <select
              value={server.wifi_security || "WPA"}
              onChange={(e) => patch({ wifi_security: e.target.value })}
            >
              <option value="WPA">WPA / WPA2 / WPA3</option>
              <option value="WEP">WEP</option>
              <option value="nopass">Open (no password)</option>
            </select>
          </label>
          {server.wifi_security !== "nopass" && (
            <label className="field-row">
              <span>Password</span>
              <input
                value={server.wifi_password}
                onChange={(e) => patch({ wifi_password: e.target.value })}
              />
            </label>
          )}
        </div>
      )}
      <p className="hint">
        The poster (⊕ Connect → Poster for event staff, Gate machine only) carries a
        separate long-term token, so rotating the everyday join token never
        invalidates what is taped to the wall.
        <button onClick={() => client.send({ type: "rotate_staff_token" })}>
          Rotate poster token
        </button>
      </p>
    </div>
  );
}

// ---------------------------------------------------------------------------

function Slider({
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

function NumberField({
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

// ---------------------------------------------------------------------------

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

function LayersPanel({ config }: { config: AppConfig }) {
  const { client } = useGate();
  const [kind, setKind] = useState<LayerKind>("noise_field");
  return (
    <section className="panel">
      <h2>Layers</h2>
      <p className="hint">Rendered bottom to top. Each layer picks an audio source to react to.</p>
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
        Autopilot's "walk which layers play" (Control tab) to tour them all hands-free.
      </p>
    </section>
  );
}

// ---------------------------------------------------------------------------

function AudioPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const sources = config.audio.sources;

  const commit = (next: AudioSourceConfig[]) => {
    client.setConfig({ ...config, audio: { sources: next } });
  };

  const updateSource = (i: number, patch: Partial<AudioSourceConfig>) => {
    const next = sources.map((s, j) => (j === i ? ({ ...s, ...patch } as AudioSourceConfig) : s));
    commit(next);
  };

  return (
    <section className="panel">
      <h2>Audio sources</h2>
      <p className="hint">
        Up to 4 analyzed in parallel — e.g. main stage feed + a local mic. Channels lets one
        multichannel interface feed several sources (blank = mix all). Remote sources take
        features from a browser client's mic; Video soundtrack follows the current Media-tab source.
      </p>
      {sources.map((s, i) => {
        const st = status?.audio[i];
        return (
          <div className="source-card" key={i}>
            <div className="layer-head">
              <input
                value={s.id}
                onChange={(e) => updateSource(i, { id: e.target.value })}
                style={{ width: "8em" }}
              />
              <select
                value={s.kind === "device" ? (s.loopback ? "loopback" : "device") : s.kind}
                onChange={(e) => {
                  const kind = e.target.value;
                  const base = {
                    id: s.id,
                    gain: s.gain,
                    brightness_follows_audio: s.brightness_follows_audio,
                  };
                  commit(
                    sources.map((x, j) =>
                      j === i
                        ? kind === "remote"
                          ? { ...base, kind: "remote", client_id: "" }
                          : kind === "video"
                            ? { ...base, kind: "video" }
                            : {
                              ...base,
                              kind: "device",
                              device: null,
                              channels: [],
                              loopback: kind === "loopback",
                            }
                        : x,
                    ) as AudioSourceConfig[],
                  );
                }}
              >
                <option value="device">Input device</option>
                <option value="loopback">System output (loopback)</option>
                <option value="remote">Remote (browser mic)</option>
                <option value="video">Video soundtrack</option>
              </select>
              {s.kind === "device" && (
                <>
                  <select
                    value={s.device ?? ""}
                    onChange={(e) => updateSource(i, { device: e.target.value || null })}
                  >
                    <option value="">{s.loopback ? "Default output" : "System default"}</option>
                    {(s.loopback ? (status?.output_devices ?? []) : (status?.input_devices ?? [])).map(
                      (d) => (
                        <option key={d.name} value={d.name}>
                          {d.name} ({d.channels} ch)
                        </option>
                      ),
                    )}
                  </select>
                  <ChannelPicker source={s} onChange={(channels) => updateSource(i, { channels })} />
                </>
              )}
              {s.kind === "remote" && (
                <input
                  placeholder="client id"
                  value={s.client_id}
                  onChange={(e) => updateSource(i, { client_id: e.target.value })}
                  style={{ width: "10em" }}
                />
              )}
              <label className="audio-brightness-toggle" title="Dim the whole gate when this source gets quiet">
                <input
                  type="checkbox"
                  checked={s.brightness_follows_audio ?? false}
                  onChange={(e) => updateSource(i, { brightness_follows_audio: e.target.checked })}
                />
                Follow brightness
              </label>
              <span className="spacer" />
              <button className="danger" onClick={() => commit(sources.filter((_, j) => j !== i))}>
                ✕
              </button>
            </div>
            {st && (
              <div className="meters">
                <Meter label="Level" v={st.level} />
                <Meter label="Bass" v={st.bass} />
                <Meter label="Mid" v={st.mid} />
                <Meter label="Treble" v={st.treble} />
                <span className="bpm">
                  {st.bpm > 0 && st.bpm_confidence >= 0.35
                    ? `${st.bpm.toFixed(0)} BPM`
                    : st.bpm > 0
                      ? "finding beat…"
                      : "—"}
                </span>
                <span className={st.active ? "ok" : "warn"}>
                  {st.active ? "active" : st.detail || "inactive"}
                </span>
              </div>
            )}
          </div>
        );
      })}
      {sources.length < 4 && (
        <button
          onClick={() =>
            commit([
              ...sources,
              {
                id: `source-${sources.length}`,
                kind: "device",
                device: null,
                channels: [],
                loopback: false,
                gain: 1,
                brightness_follows_audio: false,
              },
            ])
          }
        >
          Add source
        </button>
      )}
    </section>
  );
}

/// Channels as checkboxes (labeled 1-based like audio gear; stored 0-based).
/// All-checked is stored as [] = "all channels", so new devices Just Work.
/// Falls back to a text field when the count is unknown or absurd.
function ChannelPicker({
  source,
  onChange,
}: {
  source: AudioSourceConfig & { kind: "device" };
  onChange: (channels: number[]) => void;
}) {
  const { status } = useGate();
  const list = source.loopback ? (status?.output_devices ?? []) : (status?.input_devices ?? []);
  const count = source.device
    ? (list.find((d) => d.name === source.device)?.channels ?? 0)
    : source.loopback
      ? (status?.default_output_channels ?? 0)
      : (status?.default_input_channels ?? 0);

  if (count < 1 || count > 16) {
    return (
      <input
        placeholder="channels: blank = all"
        defaultValue={source.channels.join(",")}
        style={{ width: "10em" }}
        onBlur={(e) =>
          onChange(
            e.target.value
              .split(",")
              .map((x) => parseInt(x.trim(), 10))
              .filter((x) => !Number.isNaN(x) && x >= 0),
          )
        }
      />
    );
  }

  const active = (ch: number) => source.channels.length === 0 || source.channels.includes(ch);
  const toggle = (ch: number) => {
    const next = Array.from({ length: count }, (_, c) => c).filter((c) =>
      c === ch ? !active(c) : active(c),
    );
    // Never allow zero channels; and all-selected collapses to [] ("all").
    if (next.length === 0) return;
    onChange(next.length === count ? [] : next);
  };

  return (
    <span className="channel-picker">
      <span className="hint">ch</span>
      {Array.from({ length: count }, (_, ch) => (
        <button
          key={ch}
          className={`channel-btn ${active(ch) ? "active" : ""}`}
          onClick={() => toggle(ch)}
        >
          {ch + 1}
        </button>
      ))}
    </span>
  );
}

function Meter({ label, v }: { label: string; v: number }) {
  return (
    <span className="meter">
      <span className="meter-label">{label}</span>
      <span className="meter-track">
        <span className="meter-fill" style={{ width: `${Math.min(100, v * 100)}%` }} />
      </span>
    </span>
  );
}

// ---------------------------------------------------------------------------

function OutputPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const [confirmStop, setConfirmStop] = useState(false);
  const out = config.output;
  const commit = (patch: Partial<AppConfig["output"]>) =>
    client.setConfig({ ...config, output: { ...out, ...patch } });
  const invalidControllers = out.controllers.filter((c) => entryKind(c) === "invalid");

  // LED-wire fps ceiling: 800 kbps WS281x, 24 bits/px + ~300 µs reset per frame.
  const pxPerString = config.geometry.pixels_per_spoke;
  const wireFpsCap = 1 / ((pxPerString * 30e-6) + 300e-6);

  // Universe map, in the same u.chan notation controller software uses, so it can
  // be compared line by line against the patch the rig is already wired to.
  const ppu = Math.max(1, out.pixels_per_universe);
  const dataUniverses = Math.max(1, Math.ceil(pxPerString / ppu));
  const stride = Math.max(dataUniverses, out.universe_stride);
  const spokes = Math.max(1, config.geometry.spokes);
  const tailChannel = (pxPerString - (dataUniverses - 1) * ppu) * 3;
  const addr = (u: number, ch: number) =>
    `${String(u).padStart(3, "0")}.${String(ch).padStart(3, "0")}`;
  const spokeEnd = (spoke: number) =>
    addr(out.start_universe + spoke * stride + dataUniverses - 1, tailChannel);

  return (
    <section className="panel">
      <h2>sACN output</h2>
      {confirmStop && (
        <div className="modal-backdrop" onClick={() => setConfirmStop(false)}>
          <div className="modal close-guard" onClick={(e) => e.stopPropagation()}>
            <h2>Stop transmitting?</h2>
            <p>
              The rig is lit — {status?.sacn_universes ?? 0} universes at{" "}
              {status?.sacn_pps ?? 0} pkt/s. Turning output off goes dark
              immediately.
            </p>
            <button className="primary" autoFocus onClick={() => setConfirmStop(false)}>
              Keep transmitting
            </button>
            <button
              className="danger"
              onClick={() => {
                setConfirmStop(false);
                client.setSacnEnabled(false);
              }}
            >
              Go dark
            </button>
          </div>
        </div>
      )}
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={out.enabled}
          onChange={(e) => {
            // Turning output OFF while the rig is lit is the other one-tap way to
            // black out a live show, so it asks. Turning it ON never does.
            if (!e.target.checked && status && status.sacn_pps > 0) {
              setConfirmStop(true);
              return;
            }
            client.setSacnEnabled(e.target.checked);
          }}
        />
        Enable sACN output
        {status &&
          (out.enabled ? (
            status.sacn_pps > 0 ? (
              <span className="live-pill">
                TRANSMITTING · {status.sacn_universes} universes · {status.sacn_pps} pkt/s
              </span>
            ) : (
              <span className="warn">⚠ enabled but nothing on the wire — check the interface below</span>
            )
          ) : (
            <span className="hint">off</span>
          ))}
      </label>
      <label className="field-row" style={{ maxWidth: 460 }}>
        <span>Network interface</span>
        <select
          value={out.interface}
          onChange={(e) => commit({ interface: e.target.value })}
          style={{ flex: 1 }}
        >
          <option value="">OS default route</option>
          {(status?.interfaces ?? []).map((i) => {
            const ip = i.split("—").pop()?.trim() ?? i;
            return (
              <option key={i} value={ip}>
                {i}
              </option>
            );
          })}
        </select>
      </label>
      <p className="hint">
        Pick the interface that is on the lighting network — multicast leaves through this NIC.
      </p>
      <label className="field-row" style={{ maxWidth: 460 }}>
        <span>Source name</span>
        <input
          type="text"
          key={out.source_name}
          defaultValue={out.source_name}
          maxLength={63}
          placeholder="Empyrean Gate"
          onBlur={(e) => commit({ source_name: e.target.value })}
          style={{ flex: 1 }}
        />
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={out.discovery}
          onChange={(e) => commit({ discovery: e.target.checked })}
        />
        Advertise our universe list on the discovery universe (64214) every 10 s
      </label>
      <p className="hint">
        Receivers and tools like sACNView identify this source by name, and by its CID{" "}
        <code>{out.cid}</code> — generated once and persistent, so a restart or a handover
        between instances looks like the <em>same</em> source instead of a second one
        fighting the first in the receiver's merge. Discovery is what makes the source and
        its universes appear in those tools; turn it off only on a network where the extra
        multicast is unwelcome.
      </p>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={out.sync_to_render}
          onChange={(e) => commit({ sync_to_render: e.target.checked })}
        />
        Sync sACN to render fps (capped by the fps field below)
      </label>
      <div className="field-grid">
        <NumberField
          label={out.sync_to_render ? "fps cap" : "Fixed fps"}
          value={out.fps}
          min={1}
          max={120}
          onCommit={(v) => commit({ fps: v })}
        />
        <NumberField
          label="Sync universe (0 = off)"
          value={out.sync_universe}
          min={0}
          max={1024}
          onCommit={(v) => commit({ sync_universe: v })}
        />
        <NumberField
          label="Start universe"
          value={out.start_universe}
          min={1}
          max={1024}
          onCommit={(v) => commit({ start_universe: v })}
        />
        <NumberField
          label="Pixels / universe"
          value={out.pixels_per_universe}
          min={1}
          max={170}
          onCommit={(v) => commit({ pixels_per_universe: v })}
        />
        <NumberField
          label="Universes / spoke (0 = packed)"
          value={out.universe_stride}
          min={0}
          max={16}
          onCommit={(v) => commit({ universe_stride: v })}
        />
        <NumberField
          label="Strings / controller"
          value={out.strings_per_controller}
          min={1}
          max={16}
          onCommit={(v) => commit({ strings_per_controller: v })}
        />
        <NumberField
          label="LED gamma"
          value={out.led_gamma}
          step={0.1}
          min={1}
          max={4}
          onCommit={(v) => commit({ led_gamma: v })}
        />
        <NumberField
          label="Priority"
          value={out.priority}
          min={0}
          max={200}
          onCommit={(v) => commit({ priority: v })}
        />
      </div>
      <p className="hint">
        Universe map: spoke 0 = {addr(out.start_universe, 1)} → {spokeEnd(0)}, spoke 1 starts
        at {addr(out.start_universe + stride, 1)}, spoke {spokes - 1} ends at{" "}
        {spokeEnd(spokes - 1)}. That is {dataUniverses} universes of data per spoke (
        {spokes * dataUniverses} total)
        {stride > dataUniverses
          ? `, with ${stride - dataUniverses} reserved universes left dark between spokes.`
          : ", packed with no gaps."}{" "}
        Set universes/spoke to reserve room a controller patch already allocates — the rig's
        PixLites are mapped 6 per spoke with every other output wired, so the second half of
        each block waits for the doubling.
      </p>
      <p className="hint">
        Counting conventions, because they differ on purpose: <strong>spokes and pixels are
        0-based</strong> (spoke 0 … spoke {spokes - 1}, pixel 0 = the OUTER end), matching the
        Test tab and the engine's own indexing. <strong>Universes and channels are 1-based</strong>,
        because that is what goes on the wire and what controller software displays — start
        universe {out.start_universe} really is universe {out.start_universe}, and channel 1 is
        the first slot after the DMX start code. So the app's spoke 0 is the first strip in the
        controller's patch, whatever that patch calls it.
      </p>
      <p className="hint">
        LED-wire ceiling at {pxPerString} px/string: ~{wireFpsCap.toFixed(0)} fps (800 kbps ×
        24 bits/px + reset). Ethernet is not the limit. Sync universe uses E1.31 universe
        synchronization — PixLite Mk4 latches all universes on the sync packet (tear-free);
        receivers without support ignore it.
      </p>
      <div className="output-mode" role="group" aria-label="sACN destination mode">
        <button
          className={out.multicast ? "active" : ""}
          onClick={() => commit({ multicast: true })}
        >
          Multicast
          <span>Standard 239.255.x.x groups</span>
        </button>
        <button
          className={!out.multicast ? "active" : ""}
          onClick={() => commit({ multicast: false })}
        >
          Unicast
          <span>Only the controllers below</span>
        </button>
      </div>
      <p className="hint">
        Choose one destination mode. Multicast benefits from an IGMP-snooping switch;
        unicast keeps lighting traffic off unrelated switch ports.
      </p>
      <label className="field-col">
        <span>
          Controllers — IP or MAC address, one per line, in spoke order (controller N
          drives {out.strings_per_controller} spokes, N×{out.strings_per_controller}…N×
          {out.strings_per_controller}+{Math.max(1, out.strings_per_controller) - 1})
        </span>
        <textarea
          // Remount when the list changes elsewhere (the Test tab's "use as").
          key={out.controllers.join("\n")}
          rows={6}
          defaultValue={out.controllers.join("\n")}
          onBlur={(e) => commit({ controllers: parseControllerList(e.target.value) })}
          placeholder={"10.0.0.101\n00:50:C2:12:34:56\n…"}
        />
      </label>
      <p className="hint">
        An IP is used exactly as written. A MAC address makes the box findable wherever
        DHCP puts it: Empyrean asks the network where that box is, follows it when its
        address changes, and remembers it across restarts. Until a MAC is found, its
        spokes are sent multicast so they still light. A blank line leaves that
        controller's spokes without a destination.
      </p>
      {invalidControllers.length > 0 && (
        <p className="warn">
          Not an IP or MAC address (nothing is sent for these controllers' spokes):{" "}
          {invalidControllers.join(", ")}
        </p>
      )}
      {!out.multicast && out.controllers.every((c) => entryKind(c) === "empty") && (
        <p className="warn">Unicast is selected but no controllers are configured.</p>
      )}
    </section>
  );
}

// ---------------------------------------------------------------------------

function GeometryPanel({ config }: { config: AppConfig }) {
  const { client } = useGate();
  const g = config.geometry;
  const commit = (patch: Partial<AppConfig["geometry"]>) =>
    client.setConfig({ ...config, geometry: { ...g, ...patch } });

  const stripFt = (g.pixels_per_spoke / g.leds_per_meter) * 3.28084;
  const spanFt = g.outer_radius_ft - g.inner_radius_ft;

  return (
    <section className="panel">
      <h2>Geometry</h2>
      <div className="field-grid">
        <NumberField
          label="Spokes"
          value={g.spokes}
          min={1}
          max={128}
          onCommit={(v) => commit({ spokes: v })}
        />
        <NumberField
          label="Pixels / spoke"
          value={g.pixels_per_spoke}
          min={1}
          max={512}
          onCommit={(v) => commit({ pixels_per_spoke: v })}
        />
        <NumberField
          label="Outer radius (ft)"
          value={g.outer_radius_ft}
          step={0.01}
          min={1}
          max={60}
          onCommit={(v) => commit({ outer_radius_ft: v })}
        />
        <NumberField
          label="Inner radius (ft)"
          value={g.inner_radius_ft}
          step={0.01}
          min={0}
          max={60}
          onCommit={(v) => commit({ inner_radius_ft: v })}
        />
        <NumberField
          label="LEDs / meter"
          value={g.leds_per_meter}
          min={1}
          max={144}
          onCommit={(v) => commit({ leds_per_meter: v })}
        />
      </div>
      <p className="hint">
        Sanity check: {g.pixels_per_spoke} px at {g.leds_per_meter}/m = {stripFt.toFixed(1)} ft of
        strip; the outer→inner span is {spanFt.toFixed(1)} ft.{" "}
        {Math.abs(stripFt - spanFt) > 2 ? "⚠ these disagree — one of the numbers is off." : "✓ consistent."}
      </p>
      <p className="hint">Pixel 0 of every string is at the OUTER edge (fed from outside).</p>
    </section>
  );
}

// ---------------------------------------------------------------------------

/** Networked redundancy: a second Gate instance on the LAN can follow this
 *  one and — opt-in on both ends — take over sACN transmission if it dies. */
function RedundancyPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const p = config.peer;
  const peer = status?.peer;
  const commit = (patch: Partial<AppConfig["peer"]>) =>
    client.setConfig({ ...config, peer: { ...p, ...patch } });
  const following = p.follow.trim().length > 0;

  return (
    <section className="panel">
      <h2>Redundancy</h2>
      <p className="hint">
        A second Gate machine can run this app and follow this one — mirroring the show with
        its own output silent — and, if allowed on both ends, automatically continue
        transmission if this machine dies. The pair shares one sACN identity, so the rig sees
        a single uninterrupted source.
      </p>
      {peer && peer.role !== "" && (
        <p className={peer.split_brain || peer.transmitting ? "warn" : "hint"} role="status">
          {peer.detail}
          {peer.connected && peer.peer_name ? ` (${peer.peer_name}` : ""}
          {peer.connected && peer.peer_version ? ` · v${peer.peer_version})` : peer.connected && peer.peer_name ? ")" : ""}
        </p>
      )}
      <h3>On the show machine (leader)</h3>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={p.allow_backup}
          disabled={following}
          onChange={(e) => commit({ allow_backup: e.target.checked })}
        />
        Allow a backup instance to stand by and take over if this machine dies
      </label>
      <h3>On the spare machine (backup)</h3>
      <label className="field-row">
        <span>Follow leader at</span>
        <input
          defaultValue={p.follow}
          key={`follow-${p.follow}`}
          placeholder="host or host:port — empty = standalone"
          onBlur={(e) => commit({ follow: e.target.value.trim() })}
        />
      </label>
      <label className="field-row">
        <span>Leader join token</span>
        <input
          defaultValue={p.follow_token}
          key={`token-${p.follow_token}`}
          placeholder="from the leader's Connect dialog"
          onBlur={(e) => commit({ follow_token: e.target.value.trim() })}
        />
      </label>
      <label className="toggle-row">
        <input
          type="checkbox"
          checked={p.act_as_backup}
          disabled={!following}
          onChange={(e) => commit({ act_as_backup: e.target.checked })}
        />
        Act as the automatic backup transmitter (the leader must also allow it)
      </label>
      <div className="field-grid">
        <NumberField
          label="Takeover watchdog (ms)"
          value={p.watchdog_ms}
          min={500}
          max={60000}
          step={100}
          onCommit={(v) => commit({ watchdog_ms: v })}
        />
      </div>
      <p className="hint">
        While following, this instance mirrors the leader's show settings; its own machine-local
        settings (network interface, audio devices, tokens) stay local. The takeover also checks
        the wire: a leader that is unreachable but still transmitting is never preempted. On a
        unicast-only rig that wire check hears nothing, so the watchdog alone decides — give it
        margin.
      </p>
    </section>
  );
}

function ThisDevicePanel() {
  const { client, status } = useGate();
  const [micStop, setMicStop] = useState<(() => void) | null>(null);
  const [imuStop, setImuStop] = useState<(() => void) | null>(null);
  const [err, setErr] = useState("");

  // Phone motion turns (plans/imu-turns.md): where this device stands in the
  // line for the Phone IMU node, counted down locally from the last status,
  // and a buzz the moment its turn starts.
  const turns = status?.imu_turns;
  const me = client.clientId;
  const holding = turns?.holder === me;
  const place = turns ? turns.waiting.indexOf(me) + 1 : 0;
  const [secondsLeft, setSecondsLeft] = useState<number | null>(null);
  useEffect(() => {
    setSecondsLeft(turns?.seconds_left ?? null);
    if (turns?.seconds_left == null) return;
    const t = setInterval(() => setSecondsLeft((s) => (s == null ? s : Math.max(0, s - 1))), 1000);
    return () => clearInterval(t);
  }, [turns?.seconds_left, turns?.holder, turns?.waiting.length]);
  const wasHolding = useRef(false);
  useEffect(() => {
    if (holding && !wasHolding.current) navigator.vibrate?.([80, 40, 80]);
    wasHolding.current = holding;
  }, [holding]);

  return (
    <section className="panel this-device-panel">
      <h2>This device</h2>
      <p className="hint">
        Contribute this device's inputs to the show. Client id: <code>{client.clientId}</code> — add
        a Remote audio source with this id to use the mic as a beat source.
      </p>
      <label className="field-row device-name-row">
        <span>Device name</span>
        <input
          key={client.deviceName}
          defaultValue={client.deviceName}
          placeholder="e.g. DJ booth iPad"
          onBlur={(e) => client.setDeviceName(e.target.value)}
        />
      </label>
      <GuardrailPicker />
      <div className="add-row">
        <button
          onClick={async () => {
            try {
              setErr("");
              if (micStop) {
                micStop();
                setMicStop(null);
              } else {
                const stop = await startMic(client);
                setMicStop(() => stop);
              }
            } catch (e) {
              setErr(e instanceof Error ? e.message : String(e));
            }
          }}
        >
          {micStop ? "Stop microphone" : "Send microphone"}
        </button>
        <button
          onClick={async () => {
            try {
              setErr("");
              if (imuStop) {
                imuStop();
                setImuStop(null);
              } else {
                const stop = await startImu(client);
                setImuStop(() => stop);
              }
            } catch (e) {
              setErr(e instanceof Error ? e.message : String(e));
            }
          }}
        >
          {imuStop ? "Stop motion" : "Send motion / orientation"}
        </button>
      </div>
      {turns && (holding || place > 0) && (
        <p className={`imu-turn ${holding ? "ok" : "hint"}`} role="status">
          {holding
            ? secondsLeft == null
              ? "You have the gate's motion."
              : `You have the gate's motion for ${Math.round(secondsLeft)} s, then it passes on.`
            : `In line: ${ordinal(place)} of ${turns.waiting.length} for the gate's motion` +
              (secondsLeft == null ? "." : `, about ${Math.round(secondsLeft + (place - 1) * (turns.seconds_left ?? 0))} s.`)}
        </p>
      )}
      {err && <p className="warn" role="alert">{err}</p>}
    </section>
  );
}

/** 1 → "1st", 2 → "2nd", 11 → "11th". */
function ordinal(n: number): string {
  const tens = n % 100;
  if (tens >= 11 && tens <= 13) return `${n}th`;
  switch (n % 10) {
    case 1:
      return `${n}st`;
    case 2:
      return `${n}nd`;
    case 3:
      return `${n}rd`;
    default:
      return `${n}th`;
  }
}
