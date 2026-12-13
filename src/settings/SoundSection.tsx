// Settings → Sound: audio sources, the lighting clock, and live DJ LINK tracks.

import { useGate } from "../state";
import {
  cloneDjLinkEffects,
  defaultDjLinkEffects,
  DJ_EFFECT_OPTIONS,
  DJ_LINK_EVENTS,
  djEffect,
} from "../djLinkEffects";
import type { AppConfig, AudioSourceConfig, DjLinkEffectsConfig, DjLinkEventKind, EffectKind } from "../types";
import { hsvToHex, liveColor } from "../liveColors";

export function AudioPanel({ config }: { config: AppConfig }) {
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

export function RhythmPanel({ config }: { config: AppConfig }) {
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
                  {deck.playhead_source ? ` · ${deck.playhead_source} timing` : ""}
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

export function DjLinkTracksPanel() {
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
