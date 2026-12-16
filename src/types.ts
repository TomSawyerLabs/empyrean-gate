// Mirrors src-tauri/src/protocol.rs, config.rs, layers.rs (serde snake_case JSON).

import type { PatchDoc, PatchShape, PatchSummary } from "@empyrean-gate/patch-web/types";

export type LayerKind =
  | "solid"
  | "gradient_radial"
  | "noise_field"
  | "noise_color"
  | "radial_waves"
  | "spiral"
  | "plasma"
  | "spoke_chase"
  | "sparkle"
  | "beat_rings"
  | "breathe"
  | "rainbow"
  | "wedges"
  | "interference"
  | "fire"
  | "meteors"
  | "warp"
  | "waveform"
  | "spectrum"
  | "video"
  | "entheos_weave"
  | "brc_map"
  | "brc_plan"
  | "golden_rose";

export type BlendMode = "add" | "multiply" | "screen" | "alpha_over" | "max";

/// Motion effects travel across the array; shapes are figures stamped where they
/// are tapped. Order is the GPU id — see `EffectKind::ALL` in layers.rs.
export type MotionEffectKind =
  | "burst"
  | "strobe"
  | "swoosh"
  | "collapse"
  | "bloom"
  | "pinwheel"
  | "twinkle"
  | "wipe"
  | "ring"
  | "rotate";

export type ShapeKind = "star" | "heart" | "flower" | "diamond" | "triangle" | "moon" | "cone";

export type EffectKind = MotionEffectKind | ShapeKind;

export type PenKind = "glow" | "ripple" | "sparkle" | "comet" | "ring" | "beam" | "ember";

export interface LayerCfg {
  kind: LayerKind;
  enabled: boolean;
  name: string;
  blend: BlendMode;
  opacity: number;
  speed: number;
  scale: number;
  audio_source: number;
  audio_amount: number;
  hue: number;
  hue_range: number;
  saturation: number;
  brightness: number;
  tilt_amount: number;
  walk_amount: number;
  param_a: number;
  param_b: number;
  param_c: number;
  param_d: number;
}

export interface SavedStack {
  id: string;
  name: string;
  layers: LayerCfg[];
  master_brightness: number;
  master_speed: number;
  walk_enabled: boolean;
  walk_layers: boolean;
  walk_min_layers: number;
  walk_speed: number;
  walk_depth: number;
  /** Scene-specific classic Layers reactions to granular DJ LINK events. */
  dj_link_effects?: DjLinkEffectsConfig;
}

export type PerformanceAction =
  | { action: "set_look"; stack: SavedStack; patch: string | null }
  | { action: "add_layer"; layer: LayerCfg }
  | { action: "update_layer"; index: number; layer: LayerCfg }
  | { action: "remove_layer"; index: number }
  | { action: "move_layer"; from: number; to: number }
  | { action: "set_master"; brightness: number | null; speed: number | null }
  | { action: "set_master_hue"; enabled: boolean | null; hue: number | null; amount: number | null; loose: number | null }
  | { action: "trigger_effect"; effect: EffectCfg }
  | { action: "paint"; pen: PenKind; points: { angle: number; radius: number }[]; hue: number; saturation: number; brightness: number; size: number; intensity: number }
  | { action: "patch_activate"; id: string | null }
  | { action: "patch_param"; node: string; param: string; value: number };

export interface PerformanceEvent {
  at_secs: number;
  action: PerformanceAction["action"];
}

export interface SavedPerformance {
  id: string;
  name: string;
  initial_stack: SavedStack;
  initial_patch: string | null;
  duration_secs: number;
  events: (PerformanceEvent & Record<string, unknown>)[];
}

export interface ShowPlaylistEntry {
  id: string;
  name: string;
  stack: SavedStack;
  duration_secs: number;
  transition_secs: number;
  /** Present = this cue runs a game world (absent in older configs). */
  game?: GameCue | null;
  /** Present when the cue replays captured control metadata. */
  performance?: SavedPerformance | null;
}

export interface SavedPlaylist {
  id: string;
  name: string;
  entries: ShowPlaylistEntry[];
  repeat: boolean;
}

export interface ShowSchedulerConfig {
  enabled: boolean;
  active_playlist_id: string;
  current_index: number;
}

export interface EffectCfg {
  kind: EffectKind;
  angle: number;
  radius: number;
  intensity: number;
  size: number;
  hue: number;
  saturation: number;
  brightness: number;
  duration: number;
  /** Shapes: the figure's own rotation, radians. `angle`/`radius` place it. */
  rotation: number;
  /** Shapes: scale drift over the life, -1 (shrinks away) .. 1 (doubles). */
  grow: number;
  /** Shapes: outline thickness, 0 (hairline) .. 1 (fat). 0.5 is the pre-control
   *  width; below ~0.3 the line is finer than the gap between spokes. */
  edge: number;
  /** Shapes: interior brightness, 0 (outline only) .. 1 (solid). */
  fill: number;
}

export interface GeometryConfig {
  spokes: number;
  pixels_per_spoke: number;
  outer_radius_ft: number;
  inner_radius_ft: number;
  leds_per_meter: number;
}

export interface OutputConfig {
  enabled: boolean;
  interface: string;
  sync_to_render: boolean;
  fps: number;
  sync_universe: number;
  start_universe: number;
  pixels_per_universe: number;
  /** Universes allocated per spoke (spacing between spoke start universes); 0 = packed. */
  universe_stride: number;
  controllers: string[];
  strings_per_controller: number;
  multicast: boolean;
  priority: number;
  led_gamma: number;
  /** Persistent E1.31 source identity (UUID). Generated on first run; never changes. */
  cid: string;
  source_name: string;
  discovery: boolean;
}

export interface ServerConfig {
  bind: string;
  port: number;
  max_preview_clients: number;
  auth_token: string | null;
  join_token: string;
  /** Redacted (empty) in configs sent to remote clients — only the Gate
   *  machine can mint admin QR codes. */
  admin_token: string;
  require_token: boolean;
  /** Long-term guest token for the printed poster; survives "Rotate token". */
  staff_token: string;
  wifi_qr_enabled: boolean;
  wifi_ssid: string;
  wifi_password: string;
  /** "WPA" | "WEP" | "nopass" */
  wifi_security: string;
  /** Ceiling on remote preview fps (load shedding); applied live. */
  preview_fps_cap: number;
  /** Refuse requests that arrive through a reverse proxy (the operator port
   *  treats loopback as the operator; the public listener and
   *  `proxied_port` are the surfaces built for a proxy). */
  refuse_proxied: boolean;
  /** The same console on 127.0.0.1 for a reverse proxy on this machine (the
   *  console's HTTPS name); proxied clients join like LAN phones. 0 = off. */
  proxied_port: number;
  /** The console's HTTPS address through that proxy; the Admin QR uses it.
   *  Empty = not set up. */
  console_url: string;
}

/** The internet-facing play surface: a second listener behind a reverse
 *  proxy (mirrors src-tauri PublicConfig; see plans/public-floor.md). */
export interface PublicConfig {
  enabled: boolean;
  /** 127.0.0.1 for a proxy on the show machine; 0.0.0.0 for one on the LAN. */
  bind: string;
  port: number;
  /** Where the public reaches the floor (https://play.example.com); for the QR
   *  and key URLs only. Empty until a domain exists. */
  url: string;
  trust_forwarded_headers: boolean;
  /** Master switch for public input; the listener stays up either way. */
  open: boolean;
  allow_draw: boolean;
  allow_effects: boolean;
  allow_games: boolean;
  allow_knobs: boolean;
  /** 0..1 multiplier on public dab/effect intensity, on top of Floor input. */
  input_level: number;
  /** Preview fps per public client; 0 = no stream (default). Max 10. */
  preview_fps: number;
  preview_decimate: number;
  max_connections: number;
  max_per_ip: number;
  messages_per_second: number;
  keys: UnlockKey[];
}

/** A secret handed to a group that unlocks perks for whoever presents it. */
export interface UnlockKey {
  id: string;
  name: string;
  /** Redacted (empty) in configs sent to guests. */
  secret: string;
  /** `draw` `effects` `games` `knobs` `preview` override the floor's toggles;
   *  anything else (`big_brush`, `strobe`) is for the public UI. */
  perks: string[];
  enabled: boolean;
  /** 0 = unlimited. */
  max_uses: number;
  uses: number;
  /** Fire a bloom at the centre when redeemed. */
  flourish: boolean;
}

/** The playground's submission queue (empyreangate.org), read by the Patch
 *  tab through the backend (mirrors src-tauri SubmissionsConfig). */
export interface SubmissionsConfig {
  site_url: string;
  /** Redacted (empty) in configs sent to remote clients; typed on the Gate
   *  machine, and a remote SetConfig never overwrites it. */
  token: string;
}

/** Operator's view of the public floor (part of RuntimeStatus). */
export interface PublicStatus {
  enabled: boolean;
  listening: boolean;
  error: string;
  address: string;
  url: string;
  open: boolean;
  connections: number;
  players: number;
  peak: number;
  total_joined: number;
  refused_full: number;
  kicked: number;
  blocked: number;
  blocked_ids: string[];
  roster: PublicPlayerInfo[];
  roster_truncated: number;
}

export interface PublicPlayerInfo {
  id: string;
  name: string;
  ip: string;
  connected_secs: number;
  last_input: string | null;
  last_input_secs: number | null;
  keys: string[];
  dropped: number;
}

/** What one public session may do right now. */
export interface PublicCapabilities {
  draw: boolean;
  effects: boolean;
  games: boolean;
  knobs: boolean;
  preview: boolean;
}

/** Everything the public page knows (mirrors src-tauri PublicSnapshot). */
export interface PublicSnapshot {
  title: string;
  open: boolean;
  caps: PublicCapabilities;
  perks: string[];
  unlocked: string[];
  players: number;
  you: string;
  game: GameModeStatus;
  spokes: number;
  pixels: number;
  inner_radius_ft: number;
  outer_radius_ft: number;
  preview_fps: number;
  preview_decimate: number;
  max_dab_size: number;
  /** The patch on air owns touch (send raw touches; needs caps.draw). */
  patch_touch: boolean;
}

/** Networked redundancy: follow a leader instance and optionally stand by as
 *  its automatic backup sACN transmitter (mirrors src-tauri PeerConfig). */
export interface PeerConfig {
  /** Leader to follow, "host" or "host:port" (default port 9520). Empty = standalone. */
  follow: string;
  /** The leader's join token, so this instance passes its hello gate. */
  follow_token: string;
  /** Leader side: accept one backup peer and stream handover state to it. */
  allow_backup: boolean;
  /** Follower side: arm as the automatic backup transmitter. */
  act_as_backup: boolean;
  /** Control-link watchdog before a takeover (ms). */
  watchdog_ms: number;
}

/** How much a device's changes are smoothed and limited (plans/guardrail-modes.md). */
export type GuardrailLevel = "guided" | "standard" | "expert";

export type GuardrailControl =
  | "master_brightness"
  | "master_speed"
  | "floor_level"
  | "master_hue_amount"
  | "layer_enable"
  | "layer_opacity"
  | "layer_speed"
  | "layer_scale"
  | "layer_audio_amount"
  | "layer_hue"
  | "layer_hue_range"
  | "layer_saturation"
  | "layer_brightness"
  | "layer_tilt_amount"
  | "layer_walk_amount"
  | "layer_param_a"
  | "layer_param_b"
  | "layer_param_c"
  | "layer_param_d";

export interface GuardrailCfg {
  level: GuardrailLevel;
  /** Expert only: rate limits in slider units per second. */
  rates: Partial<Record<GuardrailControl, number>>;
}

export interface ClientRecord {
  id: string;
  name: string;
  revoked: boolean;
  admin: boolean;
  guardrail?: GuardrailCfg;
}

export interface ClientInfo {
  id: string;
  name: string;
  guardrail?: GuardrailCfg;
  connected: boolean;
  revoked: boolean;
  admin: boolean;
  /** Place in connection order this run (1 = first); 0 while disconnected. */
  order: number;
  /** Holds a live-view slot (loopback always does). */
  viewing: boolean;
  /** 1-based place in the viewer-slot queue; 0 when not waiting. */
  queued: number;
  /** Kind of the last show-changing input ("tap", "draw", "master", …). */
  last_input: string | null;
  /** Seconds since that input. */
  last_input_secs: number | null;
}

export type AudioSourceConfig = {
  id: string;
  gain: number;
  /** Let this source's level drive the whole gate's brightness. */
  brightness_follows_audio?: boolean;
} & (
  | { kind: "device"; device: string | null; channels: number[]; loopback: boolean }
  | { kind: "remote"; client_id: string }
  | { kind: "video" }
);

export interface AudioConfig {
  sources: AudioSourceConfig[];
}

export type RhythmSource = "layer_audio" | "midi_clock" | "pro_dj_link";

export interface RhythmConfig {
  source: RhythmSource;
  midi_port: string | null;
  pro_dj_link_player: number;
  pro_dj_link_metadata_player: number;
  pro_dj_link_interface: string;
  pro_dj_link_passive: boolean;
  /** Two virtual CDJs play a simulated set instead of the network. */
  pro_dj_link_simulated: boolean;
  latency_ms: number;
  fallback_to_audio: boolean;
  fallback_audio_source: number;
  /** Omitted by the backend while unchanged from the Ring-loop defaults. */
  pro_dj_link_effects?: DjLinkEffectsConfig;
}

export type DjLinkEventKind =
  | "play" | "cue" | "cue_release" | "on_air" | "off_air"
  | "loop_start" | "loop_wrap" | "loop_end" | "jump"
  | "phrase_change" | "fill_in";

export type DjLinkEffectsConfig = Record<DjLinkEventKind, EffectCfg[]>;

export interface RenderConfig {
  fps: number;
  master_brightness: number;
  master_speed: number;
  /** Floor input level 0..1: scales taps, drawing and pads from every client. */
  floor_level: number;
  /** Master hue pull ("warm colors now") — live override, not part of stacks. */
  master_hue_enabled: boolean;
  /** Target hue in turns 0..1, same convention as LayerCfg.hue. */
  master_hue: number;
  /** Pull strength 0..1. */
  master_hue_amount: number;
  /** Loose mask: far-off hues keep their identity as flourishes. */
  /** Flourish keep-amount 0..1 (0 = strict pull). Bool through v0.10.15. */
  master_hue_loose: number;
  manual_transition_secs: number;
  /** Load shedding: the off-air Ready bus is not rendered while true. */
  ready_bus_paused: boolean;
  manual_bpm: number | null;
  beat_time: "half" | "normal" | "double";
  walk_enabled: boolean;
  walk_layers: boolean;
  walk_min_layers: number;
  walk_speed: number;
  walk_depth: number;
  /**
   * Local "HH:MM" at which layer phases are zeroed daily, or null for never.
   * Scheduled for daylight because the reset is a visible jump — see
   * `RenderConfig::phase_reset_at` in config.rs.
   */
  phase_reset_at: string | null;
}

export interface UpdateConfig {
  auto_check: boolean;
  auto_install: boolean;
  /** Local "HH:MM" at which a client sitting in show mode leaves it; null = never. */
  leave_show_at: string | null;
}

/** The AI agents' settings (machine-local, like `update`). The key is not here. */
export interface AiConfig {
  model: string;
  /** Most one request may cost, US dollars. */
  request_cap_usd: number;
  /** Most all requests together may cost in one night (noon to noon), US dollars. */
  night_cap_usd: number;
}

export interface WindowsConfig {
  aux_open: string[];
  launch_at_startup: boolean;
}

export type PlaylistKind = "url" | "local_file";

export interface PlaylistEntry {
  id: string;
  title: string;
  /** URL or absolute path on the Gate machine. */
  source: string;
  kind: PlaylistKind;
  /** Watched folder this entry was discovered in ("" for manual adds). */
  from_dir: string;
}

export interface VideoConfig {
  playlist: PlaylistEntry[];
  dirs: string[];
  auto_advance: boolean;
}

export interface VideoCacheStatus {
  id: string;
  state: "cached" | "downloading" | "pending" | "error" | "local";
  progress: number;
  bytes: number;
  error: string;
}

export interface BeatTapConfig {
  enabled: boolean;
  audio_source: number;
  spin: number;
  vary: boolean;
  radius: number;
  intensity: number;
  hue: number;
  every: number;
}

/** Bad Apple!! (plans/bad-apple.md); mirrors `config::BadAppleConfig`. */
export interface BadAppleConfig {
  /** Take over the array while a CDJ plays a track with Bad Apple in its title. */
  follow_dj_link: boolean;
  /** Added to the deck's playhead; positive shows a later frame. */
  offset_ms: number;
  /** "wrap": pushed outward around the hole; "flat": the plain picture. */
  mapping: "wrap" | "flat";
  /** What a deck playing it shows: a mask over the show, or the video. */
  deck_look: "mask" | "video";
  /** Hue in turns; negative is white. */
  hue: number;
  invert: boolean;
  /** Where the Gate fetches the video at runtime. */
  source_url: string;
  /** Fetch it when nothing is stored, and keep trying. Removing turns it off. */
  auto_download: boolean;
}

export interface AppConfig {
  geometry: GeometryConfig;
  output: OutputConfig;
  server: ServerConfig;
  public: PublicConfig;
  submissions: SubmissionsConfig;
  peer: PeerConfig;
  audio: AudioConfig;
  rhythm: RhythmConfig;
  render: RenderConfig;
  update: UpdateConfig;
  ai: AiConfig;
  windows: WindowsConfig;
  video: VideoConfig;
  beat_taps: BeatTapConfig;
  bad_apple: BadAppleConfig;
  autostart: boolean;
  layers: LayerCfg[];
  saved_stacks: SavedStack[];
  /** Independently rendered off-air scene waiting for a manual take. */
  ready_stack: SavedStack | null;
  saved_performances: SavedPerformance[];
  saved_playlists: SavedPlaylist[];
  show_scheduler: ShowSchedulerConfig;
  clients: ClientRecord[];
  /** Id of the node-graph patch the engine renders instead of the layer stack. */
  active_patch: string | null;
}

export interface DeviceInfo {
  name: string;
  /** Channel count of the device's default config (0 = unknown). */
  channels: number;
}

export interface AudioSourceStatus {
  id: string;
  active: boolean;
  /** Health note, e.g. "waiting for device". Empty when running. */
  detail: string;
  level: number;
  bass: number;
  mid: number;
  treble: number;
  bpm: number;
  /** 0..1 confidence in bpm; hide or dim the number when low. */
  bpm_confidence: number;
  beat_phase: number;
}

export interface RhythmStatus {
  active: boolean;
  using_fallback: boolean;
  source: string;
  detail: string;
  bpm: number;
  beat_phase: number;
  running: boolean;
  age_ms: number;
}

export interface ProDjLinkDeviceInfo {
  number: number;
  name: string;
  tempo_master: boolean;
  playing: boolean;
  cued: boolean;
  on_air: boolean;
  looping: boolean;
  beat_number: number;
  phrase: ProDjLinkActivePhrase | null;
  playhead_ms: number;
  /** "precise" (CDJ-3000 absolute position), "beat grid", "tempo", or "". */
  playhead_source: string;
  track_length_secs: number;
  pitch_percent: number;
  track_bpm: number;
  effective_bpm: number;
  phase_available: boolean;
  beat_phase: number;
  bar_phase: number;
  beat_elapsed_secs: number;
  beat_remaining_secs: number;
  bar_elapsed_secs: number;
  bar_remaining_secs: number;
  /** 0xffffffff means the track ends before this boundary. */
  next_beat_ms: number;
  second_beat_ms: number;
  next_bar_ms: number;
  fourth_beat_ms: number;
  second_bar_ms: number;
  eighth_beat_ms: number;
  synced: boolean;
  beat_in_bar: number;
  play_state: number;
  status_flags: number;
  beats_until_cue: number | null;
}

export interface ProDjLinkNetworkDeviceInfo {
  number: number;
  name: string;
  kind: "player" | "mixer" | "rekordbox" | "unknown";
  ip: string;
  mac: string;
}

export interface ProDjLinkDebugEntry {
  sequence: number;
  elapsed_ms: number;
  category: string;
  device: number;
  summary: string;
  fields: Record<string, string>;
}

export interface ProDjLinkCueInfo {
  kind: "memory" | "hot_cue" | "loop" | "hot_loop";
  hot_cue_number: number | null;
  position_ms: number;
  loop_end_ms: number | null;
  comment: string;
  color: string;
}

export interface ProDjLinkBeatGridEntry {
  beat_number: number;
  beat_in_bar: number;
  bpm: number;
  time_ms: number;
}

export interface ProDjLinkPhraseInfo {
  phrase_number: number;
  start_beat: number;
  end_beat: number;
  start_ms: number;
  end_ms: number;
  kind: string;
  raw_kind: number;
  fill_in: boolean;
  fill_in_beat: number | null;
}

export interface ProDjLinkPhraseAnalysis {
  mood: "high" | "mid" | "low";
  bank: string;
  end_beat: number;
  phrases: ProDjLinkPhraseInfo[];
}

export interface ProDjLinkActivePhrase {
  phrase_number: number;
  kind: string;
  mood: string;
  bank: string;
  start_beat: number;
  end_beat: number;
  progress: number;
  beats_remaining: number;
  fill_in_active: boolean;
}

export interface ProDjLinkTrackInfo {
  deck: number;
  source_player: number;
  source_slot: string;
  rekordbox_id: number;
  loading: boolean;
  error: string;
  title: string;
  artist: string;
  album: string;
  genre: string;
  key: string;
  label: string;
  comment: string;
  duration_seconds: number;
  bpm: number;
  rating: number;
  year: number;
  bit_rate: number;
  color_id: number | null;
  artwork_id: number;
  cues: ProDjLinkCueInfo[];
  beat_grid: ProDjLinkBeatGridEntry[];
  phrase_analysis: ProDjLinkPhraseAnalysis | null;
  waveform_preview: number[];
  waveform_detail: number[];
}

/** A Debug node of the patch on air that asks to be shown on Live (mirrors
 * src-tauri PatchTapInfo). Its mini goes by its id: `node:<id>` for a ring,
 * `scalar:<id>:in` for a meter. */
export interface PatchTapInfo {
  id: string;
  label: string;
  /** The shape of the wire it watches. */
  shape: PatchShape;
}

/** One frame's time by frame-loop stage, ms (`FrameBreakdown` in protocol.rs). */
export interface FrameBreakdown {
  interval_ms: number;
  work_ms: number;
  prep_ms: number;
  ready_ms: number;
  minis_ms: number;
  program_ms: number;
  other_ms: number;
  stall_ms: number;
  secs_ago: number;
}

export interface RuntimeStatus {
  gpu_error: string | null;
  gpu_name: string;
  engine_fps: number;
  frame_time_ms: number;
  render_transition_active: boolean;
  render_transition_progress: number;
  sacn_enabled: boolean;
  sacn_universes: number;
  sacn_pps: number;
  sacn_error: string | null;
  /** Our configured sACN priority, for comparing against a peer's. */
  sacn_priority: number;
  /** Other sACN sources heard right now; worst problem first. */
  sacn_peers: SacnPeer[];
  /** How many of our universes the watcher actually holds memberships for. */
  sacn_watched_universes: number;
  /** Why the watcher sees less than it wants to. */
  sacn_watch_error: string | null;
  config_error: string | null;
  power_error: string | null;
  fps_history: number[];
  pps_history: number[];
  /** Recent display-topology changes, newest first (last hour). */
  display_events: { secs_ago: number; detail: string }[];
  /** Several changes in a few minutes: a flapping cable. */
  display_flapping: boolean;
  gpu_resets: number;
  gpu_reset_secs_ago: number | null;
  /** Each active monitor: what it asks for (EDID) vs the largest mode offered. */
  display_links: {
    name: string;
    native_w: number;
    native_h: number;
    offered_w: number;
    offered_h: number;
    degraded: boolean;
  }[];
  /** Display-driver resets (TDR) in the last hour / day, from the event log. */
  tdr_last_hour: number;
  tdr_last_day: number;
  /** Render load per second bucket, percent of budget (can exceed 100). */
  load_history: number[];
  /** Late frames per second bucket: each one a visible hitch on the rig. */
  late_history: number[];
  /** Longest frame interval per second bucket, ms. */
  worst_frame_history: number[];
  /** Target frame interval, ms. */
  frame_budget_ms: number;
  /** Where the time went in the slowest frame of the last few seconds. */
  slowest_frame: FrameBreakdown | null;
  /** Backend-judged sustained underperformance; see LoadBanner. */
  load_warning: boolean;
  clients: number;
  audio: AudioSourceStatus[];
  rhythm: RhythmStatus;
  midi_ports: string[];
  pro_dj_link_devices: ProDjLinkDeviceInfo[];
  pro_dj_link_network_devices: ProDjLinkNetworkDeviceInfo[];
  pro_dj_link_debug: ProDjLinkDebugEntry[];
  pro_dj_link_tracks: ProDjLinkTrackInfo[];
  input_devices: DeviceInfo[];
  output_devices: DeviceInfo[];
  default_input_channels: number;
  default_output_channels: number;
  interfaces: string[];
  firewall_pending: boolean;
  startup_supported: boolean;
  startup_enabled: boolean;
  startup_state: string;
  video_cache: VideoCacheStatus[];
  client_list: ClientInfo[];
  master_brightness: number;
  master_speed: number;
  version: string;
  update_available: string | null;
  update_state: string;
  /** The release is already downloaded, so installing it is a spawn, not a wait. */
  update_staged: boolean;
  /** Bytes downloaded so far of an in-flight update download (0 when idle). */
  update_download_bytes: number;
  /** Total size of the update download from the release metadata (0 when idle). */
  update_download_total: number;
  video: VideoSourceStatus;
  /** True while a compiled node-graph patch renders instead of the layer stack. */
  patch_active: boolean;
  /** Why the active patch is NOT rendering (engine fell back to the stack). */
  patch_error: string | null;
  /** The active patch reads raw touch: canvases send `touch` events instead
   * of applying their tap or pen tool. */
  patch_touch: boolean;
  /** The active patch's Debug nodes whose Show on Live is on: Live shows a
   * mini of each. Empty without a patch on air. */
  patch_taps: PatchTapInfo[];
  /** Phone motion turns: which phone (client id) drives the Phone IMU node,
   * who waits behind it, and how long the holder has while someone waits. */
  imu_turns: { holder: string | null; waiting: string[]; seconds_left: number | null };
  show: ScheduledShowStatus;
  performance_recording: boolean;
  performance_recording_name: string;
  performance_recording_secs: number;
  test: TestModeStatus;
  game: GameModeStatus;
  /** Bad Apple!!: the imported video, a deck playing the track, and what is
   * showing (plans/bad-apple.md). */
  bad_apple: BadAppleStatus;
  /** The public floor listener and who is on it. */
  public: PublicStatus;
  /** True while a controller scan is in flight. */
  discovery_running: boolean;
  /** Where each `output.controllers` entry's universes go, and how that
   *  address was learned. */
  controller_routing: ControllerRouting;
  /** Leader/follower/backup relationship (both roles publish it). */
  peer: PeerStatusInfo;
  diagnostics_path: string;
  diagnostics_active: boolean;
  diagnostics_error: string;
  /** Every gate between the rendered show and the wire, the effective master
   *  and the measured wire level ("Why are the lights dark?"). */
  light_path: LightPath;
}

/** Channel level of the frames sent to the rig, 0..1. */
export interface WireLevel {
  /** The brightest channel. */
  max: number;
  /** The average over every channel. */
  mean: number;
}

/** A gate whose last change `LightPath.since_secs` reports. */
export type LightGate =
  | "sending"
  | "output_enabled"
  | "startup"
  | "follower"
  | "split_brain"
  | "close_grace"
  | "leaving"
  | "silent_stop"
  | "master_drop_latched"
  | "test_mode"
  | "game"
  | "patch_active";

/** `status.light_path` (mirrors src-tauri/src/lightpath.rs `LightPath`),
 *  sampled at 10 Hz by the engine. */
export interface LightPath {
  /** sACN is going out: output on and no hold (the engine's own predicate). */
  sending: boolean;
  holds: {
    /** Taking over from an older instance; must not send until it stops. */
    startup: boolean;
    /** Following a leader over the network (Redundancy). */
    follower: boolean;
    /** A backup transmission yielded because our CID reappeared on the wire. */
    split_brain: boolean;
    /** The last window closed on a live show; dark until resumed. */
    close_grace: boolean;
    /** Handed over to a successor instance; this one never sends again. */
    leaving: boolean;
    /** Stopped without E1.31 termination because a peer carries the stream
     *  on; cleared when this instance sends again. */
    silent_stop: boolean;
  };
  /** The master the GPU multiplied by: slewed fader (or show crossfade) ×
   *  DJ LINK master-drop × audio-follow. Unlike `status.master_brightness`. */
  effective_master: number;
  /** DJ LINK master-drop blackout latched (targets 0.015). */
  master_drop_latched: boolean;
  /** Audio-follow brightness multiplier (1 = not dimming; floor 0.18). */
  audio_follow: number;
  /** Output-on fade, 0..1 (wire only; the preview never fades). */
  output_fade: number;
  /** Layers reaching the frame (enabled, visible, not walked off). Not
   *  meaningful while a patch is on air (`status.patch_active`). */
  layers_live: number;
  /** The layer walk is moving layers in and out of the mix. */
  walk_active: boolean;
  /** Wire level of the last 100 ms (0 when not sending). */
  level: WireLevel;
  /** Seconds since each gate last changed; a gate unchanged since startup
   *  is absent. */
  since_secs: Partial<Record<LightGate, number>>;
}

/**
 * One cause-journal entry (the Report recorder's timeline, last 30 s).
 * System kinds (no `client`):
 * - `gate` `{gate: LightGate, on}`: a gate flipped. Carries `client` when an
 *   operator action explains it (output switch or Settings save, test mode,
 *   game, patch activation); `sending` inherits `output_enabled`'s.
 * - `show_advance` `{show, index, entry, transition_secs}`
 * - `gpu_reset` `{error}`, `gpu_error` `{error}`, `gpu_ready` `{gpu}`
 * - `sacn_error` `{error}` when an episode starts, `{error: null, recovered:
 *   true}` after 5 s without one
 * - `sacn_peer` `{change: "appeared" | "gone" | "started_winning" |
 *   "started_merging" | "stopped_contending", standing: "wins" | "merges" |
 *   "present", cid, name, ip, priority, our_priority, overlapping,
 *   preview_only}`
 * Operator kinds (with `client`): `master` `{brightness, speed, floor}`,
 * `master_hue`, `layer` `{op, …}`, `config` `{…, output_enabled}`, `stack`
 * `{op: "activate", id, name, layers, master_brightness}`, `take_ready`
 * `{ready_id}`, `patch_activate` `{id}`, `video`, `test_pattern`,
 * `game_command`. Play input and the kinds a `gate` entry supersedes
 * (`sacn`, `test_mode`, `game_mode`) are left out.
 */
export interface LightJournalEntry {
  ago_ms: number;
  kind: string;
  detail: Record<string, unknown>;
  /** The device whose action it was; absent for system events. */
  client?: string;
}

/** Reply to `light_report` (admin only). */
export interface LightReport {
  now: LightPath;
  /** 10 Hz wire level, last 30 s, oldest first. */
  history: { ago_ms: number; max: number; mean: number; sending: boolean }[];
  /** Last 30 s, oldest first. */
  journal: LightJournalEntry[];
}

/** Networked redundancy status (mirrors src-tauri PeerStatusInfo). */
export interface PeerStatusInfo {
  /** "off" (standalone) | "leader" | "follower". Empty before first publish. */
  role: string;
  connected: boolean;
  /** Backup transmission armed: both ends opted in. */
  armed: boolean;
  /** This instance is transmitting as the backup — the leader was lost. */
  transmitting: boolean;
  /** The other end: leader address (follower) or backup device name (leader). */
  peer_name: string;
  peer_version: string;
  /** Milliseconds since the other end was heard from; -1 = never. */
  last_seen_ms: number;
  /** Our shared sACN identity is on the wire from another machine. */
  split_brain: boolean;
  /** One-line human summary for Settings and banners. */
  detail: string;
}

// --- hardware test mode (mirrors src-tauri/src/testmode.rs) ---

export type TestPattern =
  | "blackout"
  | "solid"
  | "color_cycle"
  | "pixel_index"
  | "ruler"
  | "universe_marks"
  | "gradient"
  | "spoke_id"
  | "chase";

export type SpokeSelect = "all" | "one" | "controller" | "cycle";

export interface TestConfig {
  pattern: TestPattern;
  /** 0..1, applied to the whole test frame. */
  brightness: number;
  /** Hue in turns; negative = white. */
  hue: number;
  saturation: number;
  /** Nth pixel, counted from whichever end `from_inner` selects. */
  index: number;
  /** Count from the inner end instead of the outer feed end. */
  from_inner: boolean;
  width: number;
  chase_hz: number;
  blink_hz: number;
  spoke_select: SpokeSelect;
  spoke: number;
  controller: number;
  cycle_hz: number;
  /** Disarm automatically after this long; 0 = never. */
  auto_exit_secs: number;
}

export interface TestModeStatus {
  active: boolean;
  summary: string;
  expires_secs: number;
  config: TestConfig;
  /** Name of the playlist blocking arming, when a show is running. */
  blocked_by_show: string | null;
}

// --- game mode (mirrors src-tauri/src/game/mod.rs, plans/game-mode.md) ---

export type GameKind = "rps" | "life" | "spokewar" | "flak" | "radial_tetris" | "perimeter" | "gathering" | "rimfire" | "echo" | "spacewar" | "trails" | "rally" | "doom" | "bad_apple";
export type GameCommand =
  | "move_counter_clockwise"
  | "move_clockwise"
  | "rotate_clockwise"
  | "soft_drop"
  | "hard_drop"
  | "turn_left"
  | "turn_right"
  | "fire"
  | "hyperspace"
  | "superzap";

/** A key a phone can hold down for DOOM (mirrors `game::GameKey`). */
export type GameKey =
  | "up"
  | "down"
  | "left"
  | "right"
  | "strafe_left"
  | "strafe_right"
  | "fire"
  | "use"
  | "run"
  | "strafe"
  | "weapon1"
  | "weapon2"
  | "weapon3"
  | "weapon4"
  | "weapon5"
  | "weapon6"
  | "weapon7"
  | "escape"
  | "enter"
  | "yes"
  | "no"
  | "map";

/** DOOM's HUD and controller (mirrors `doom::DoomStatus`, plans/doom.md). */
export interface DoomStatus {
  health: number;
  armor: number;
  /** null for weapons that need none (fist, chainsaw). */
  ammo: number | null;
  max_ammo: number | null;
  weapon: string;
  kills: number;
  total_kills: number;
  /** "E1M1" */
  map: string;
  playing: boolean;
  menu: boolean;
  idle_secs: number;
  frames: number;
  /** Client id and name of whoever holds the controls; null = free. */
  controller_id: string | null;
  controller: string | null;
  turn: number;
  mirror: boolean;
}

/** A playlist entry that runs a game world over its scene. */
export interface GameCue {
  game: GameKind;
  species: number;
}

export interface BadAppleStatus {
  video: { title: string; frames: number; fps: number; duration_secs: number; bytes: number } | null;
  /** The imported file is there but would not load. */
  error: string | null;
  /** A deck playing (or briefly paused on) a Bad Apple track. */
  deck: number | null;
  /** The operator stopped the deck's takeover until no deck is on the track. */
  dismissed: boolean;
  playing: {
    /** 1-based; 0 before the start or past the end. */
    frame: number;
    frames: number;
    position_secs: number;
    deck: number | null;
    /** The deck (or the phone) is paused and the picture held. */
    paused: boolean;
    /** Following the phone that started it, which plays the audio. */
    listener: boolean;
    /** The deck plays another version: the video loops on its beats. */
    other_version: boolean;
  } | null;
  /** The stored source can be played as audio. */
  audio: boolean;
  /** A download, upload or conversion under way. */
  job: { stage: "downloading" | "receiving" | "converting"; fraction: number } | null;
  /** Why the last one failed, until the next one starts. */
  job_error: string | null;
}

export interface GameModeStatus {
  active: GameKind | null;
  /** One line naming the game and how long it has been running. */
  summary: string;
  species: number;
  effects_overlay: boolean;
  /** Started from the public floor by a key holder: the floor may stop it,
   *  and it stops itself after a few quiet minutes (plans/hidden-modes.md). */
  from_floor: boolean;
  /** Name of the playlist blocking a manual start, when a show is running. */
  blocked_by_show: string | null;
  /** DOOM's HUD while DOOM is the running game. Older backends omit it. */
  doom?: DoomStatus | null;
  /** Why the last game ended by itself, for a few seconds after. */
  ended?: string | null;
}

// --- controller routing (mirrors src-tauri/src/addressing.rs) ---

/** One pixel port's claim, read from the box. */
export interface PortClaim {
  /** 1-based, as Advatek Assistant numbers them. */
  port: number;
  pixels: number;
  first: number;
  last: number;
}

/** A PixLite Empyrean found, and what it is set up to receive. */
export interface BoxStatus {
  mac: string | null;
  ip: string;
  model: string;
  nickname: string;
  firmware: string;
  /** "live" (read within 90 s), "stale" (not answering; its universes still go to its
   *  last address unless another box takes them), "reading" (found, not read yet),
   *  "unreadable" (every read failed), "not-sacn" (set to Art-Net or an aux input). */
  state: "live" | "stale" | "reading" | "unreadable" | "not-sacn";
  data_source: string;
  /** The universes it listens to, e.g. "1–3, 7–9". */
  universes: string;
  universe_count: number;
  /** Our spokes whose universes it listens to, e.g. "0–3". */
  spokes: string;
  ports: PortClaim[];
  seen_secs_ago: number | null;
  error: string | null;
  /** Mismatches worth a look: wrong pixel counts, nothing of ours. */
  notes: string[];
}

export interface SpokeRoute {
  spoke: number;
  /** Controller IPs its universes are unicast to. */
  to: string[];
  how: "auto" | "pinned" | "multicast" | "partly-multicast" | "multicast-mode";
}

export interface SharedClaim {
  universes: string;
  boxes: string[];
}

export interface PinStatus {
  /** Position in `output.controllers`; controller N drives spokes N × strings_per_controller …. */
  index: number;
  ip: string;
  /** A box at that address answered recently. */
  answering: boolean;
}

/** Where sACN goes: read from the boxes themselves, no list to maintain. */
export interface ControllerRouting {
  /** Unicast is selected, so these routes are in use. */
  unicast: boolean;
  boxes: BoxStatus[];
  spokes: SpokeRoute[];
  /** Universes we send that no box claims (multicast meanwhile), e.g. "37–48". */
  unrouted: string;
  unrouted_count: number;
  /** Universes more than one box listens to. */
  shared: SharedClaim[];
  pins: PinStatus[];
  /** Controller-list lines that are neither an IP nor blank: ignored. */
  ignored_entries: string[];
  /** Why the subnet sweep cannot run, when it would help. */
  sweep_note: string | null;
}

// --- controller discovery (mirrors src-tauri/src/discovery.rs) ---

export interface FoundController {
  ip: string;
  /** Set only when the controller's own idea of its address disagrees with the
   *  address it answered from — a static IP that did not take, a stale lease. */
  reported_ip: string | null;
  mac: string;
  model: string;
  nickname: string;
  firmware: string;
  protocol: string;
  outputs: number;
  temperature_c: number | null;
  dhcp: boolean | null;
  /** This rig uses it: it listens to universes Empyrean sends, or an IP pin names it. */
  expected: boolean;
  /** The universes it is set up to receive, read from the box, e.g. "1–12". */
  universes: string;
  /** Why its settings could not be read. */
  read_error: string | null;
}

/**
 * Another sACN source on the wire, seen by the always-on watcher. Distinct from
 * {@link SacnSourceSeen}, which is a one-shot result of the Diagnose tab's scan and
 * carries no priority.
 */
export interface SacnPeer {
  cid: string;
  source_name: string;
  from_ip: string;
  /** Universes we have heard real data packets from it on. */
  universes: number[];
  /** Universes it advertises in its E1.31 discovery packets. */
  announced: number[];
  /** The intersection with our own output plan — the universes in dispute. */
  overlapping: number[];
  /** Its priority on a shared universe; null when only discovery told us it exists. */
  priority: number | null;
  our_priority: number;
  packets_per_sec: number;
  /** Everything it sends is Preview_Data: a visualiser, not a rival. */
  preview_only: boolean;
  /** Beats us on a shared universe — the receiver discards our frames. */
  wins: boolean;
  /** Equal priority on a shared universe: receivers merge HTP and the rig does
   *  what neither source asked for. */
  ties: boolean;
}

export interface SacnSourceSeen {
  cid: string;
  source_name: string;
  from_ip: string;
  universes: number[];
}

export interface DiscoveryResult {
  scanned_interface: string;
  duration_ms: number;
  found: FoundController[];
  missing: string[];
  unexpected: string[];
  other_sources: SacnSourceSeen[];
  errors: string[];
}

export interface ScheduledShowStatus {
  enabled: boolean;
  playlist_id: string;
  playlist_name: string;
  scene_name: string;
  index: number;
  total: number;
  remaining_secs: number;
  transition_progress: number;
}

export interface VideoSourceStatus {
  active: boolean;
  owner_id: string;
  owner_name: string;
  title: string;
  source_url: string;
  width: number;
  height: number;
  fps: number;
  frames: number;
}

export type ServerMsg =
  | { type: "state"; config: AppConfig; status: RuntimeStatus }
  | { type: "status"; status: RuntimeStatus }
  | { type: "beat"; source: number; bpm: number }
  | { type: "light_report"; report: LightReport }
  | { type: "pro_dj_link_debug"; entry: ProDjLinkDebugEntry }
  | {
      type: "preview_meta";
      spokes: number;
      pixels: number;
      decimate: number;
      outer_radius_ft: number;
      inner_radius_ft: number;
    }
  | {
      type: "mini_preview_meta";
      spokes: number;
      pixels: number;
      patch_nodes: string[];
      patch_scalars: { node: string; port: string }[];
    }
  | { type: "error"; message: string }
  | { type: "denied"; reason: string }
  | { type: "role"; admin: boolean }
  | { type: "report_saved"; report: ReportInfo }
  | { type: "preview_queue"; position: number }
  | { type: "patches"; patches: PatchSummary[] }
  | { type: "patch"; patch: PatchDoc }
  | { type: "patch_forked"; patch: PatchDoc; source: string }
  | { type: "patch_param_changed"; node: string; param: string; value: number }
  | { type: "agents"; sessions: AgentInfo[]; key_set: boolean; spent_tonight_usd: number; speech: SpeechStatus }
  | { type: "transcript"; id: number; text: string | null; error: string | null }
  | { type: "discovery"; result: DiscoveryResult }
  | { type: "public_state"; state: PublicSnapshot }
  | { type: "unlocked"; name: string; perks: string[] };

/** Where voice input stands on the Gate machine (`speech` in the backend). */
export type SpeechStatus =
  | { state: "not_downloaded" }
  | { state: "downloading"; done: number; total: number }
  | { state: "downloaded" }
  | { state: "loading" }
  | { state: "ready" }
  | { state: "failed"; message: string };

/** One AI agent session (see `agent::session` in the backend). */
export interface AgentInfo {
  id: number;
  name: string;
  /** The patch it has open. */
  target: { id: string; name: string } | null;
  busy: boolean;
  /** What it is doing now ("thinking", "running edit_patch", "stopping"). */
  doing: string;
  /** What it is saying, or how its last request ended. */
  last: string;
  spent_usd: number;
  can_undo: boolean;
  transcript: { who: string; text: string; at_ms: number }[];
}

// --- node-graph patches: shared with the playground (packages/patch-web) ---

export {
  codeParams,
  nodeParams,
  shapeAccepts,
  type CodeDef,
  type CodePort,
  type CodeReference,
  type PatchDoc,
  type PatchEdge,
  type PatchExposedParam,
  type PatchNode,
  type PatchNodeType,
  type PatchParamDef,
  type PatchPortDef,
  type PatchPortRef,
  type PatchShape,
  type PatchSummary,
} from "@empyrean-gate/patch-web/types";

/** Summary of a saved feedback bundle (see src-tauri/src/report.rs). */
export interface ReportInfo {
  id: string;
  created: string;
  created_unix_ms: number;
  description: string;
  reported_by: string;
  window_seconds: number;
  frames: number;
  app_version: string;
  /** Absolute path of the bundle directory on the Gate machine. */
  path: string;
}

export interface PreviewMeta {
  spokes: number;
  pixels: number;
  decimate: number;
  outer_radius_ft: number;
  inner_radius_ft: number;
}

export interface PreviewFrame {
  frameNumber: number;
  spokes: number;
  pixels: number;
  rgb: Uint8Array;
}

/** One decoded MINI_PREVIEW_MAGIC batch: tiny solo renders of each layer (or
 * each field node of the active patch) plus patch scalar meter values. */
export interface MiniBatch {
  batch: number;
  /** 0 = layer stack (ids are config layer indices), 1 = patch nodes (ids
   * index the latest mini_preview_meta lists). */
  kind: 0 | 1;
  spokes: number;
  pixels: number;
  cells: { id: number; rgb: Uint8Array }[];
  scalars: { id: number; value: number }[];
  /** Patch batches: the Debug nodes at Full detail, `spokes × pixels` each,
   * each standing in for the cell of the same id. Absent when there are
   * none (or the subscription asked for none). */
  detail?: { pixels: number; cells: { id: number; rgb: Uint8Array }[] };
}

export const LAYER_KINDS: LayerKind[] = [
  "solid",
  "gradient_radial",
  "noise_field",
  "noise_color",
  "radial_waves",
  "spiral",
  "plasma",
  "spoke_chase",
  "sparkle",
  "beat_rings",
  "breathe",
  "rainbow",
  "wedges",
  "interference",
  "fire",
  "meteors",
  "warp",
  "waveform",
  "spectrum",
  "video",
  "entheos_weave",
  "brc_map",
  "brc_plan",
  "golden_rose",
];

export const BLEND_MODES: BlendMode[] = ["add", "multiply", "screen", "alpha_over", "max"];

export const LAYER_LABELS: Record<LayerKind, string> = {
  solid: "Solid",
  gradient_radial: "Radial Gradient",
  noise_field: "Noise Field",
  noise_color: "Color Noise",
  radial_waves: "Harmonic Rings",
  spiral: "Spiral",
  plasma: "Plasma",
  spoke_chase: "Spoke Chase",
  sparkle: "Sparkle",
  beat_rings: "Beat Rings",
  breathe: "Breathe",
  rainbow: "Rainbow",
  wedges: "Wedges",
  interference: "Interference",
  fire: "Fire",
  meteors: "Meteors",
  warp: "Warp",
  waveform: "Waveform",
  spectrum: "Spectrum",
  video: "Video",
  entheos_weave: "Entheos Sigil",
  brc_map: "Black Rock City Map",
  brc_plan: "BRC Literal Plan",
  golden_rose: "Golden Rose",
};

/** Kind-specific labels for param_a..d, where meaningful. */
export const PARAM_LABELS: Partial<Record<LayerKind, [string?, string?, string?, string?]>> = {
  noise_field: ["Threshold"],
  radial_waves: ["Base freq", "Harmonics"],
  spiral: ["Arms", "Twist", "Sharpness"],
  spoke_chase: ["Speed", "Direction", "Tail length"],
  sparkle: ["Density", "Twinkle rate"],
  beat_rings: ["Ring width", "Direction"],
  breathe: ["Depth floor"],
  rainbow: ["Turns"],
  wedges: ["Slices", "Radial twist", "Edge softness"],
  interference: ["Frequency", "Orbit size", "Sharpness"],
  fire: ["Flame reach", "Flame stretch"],
  meteors: ["Density", "Rate/tail", "Direction"],
  warp: ["Star density", "Speed"],
  waveform: ["Ring radius", "Depth", "Thickness"],
  spectrum: ["Bar length", "From outer/inner"],
  video: ["Zoom", "Kaleidoscope", "Contrast", "Rotation"],
  entheos_weave: ["Outline width", "Star reach", "Orb glow", "Rotation"],
  brc_map: ["Street width", "Block fill", "Clock roads", "Rotation"],
  brc_plan: ["Street brightness", "Block fill", "Quarter-hour lines", "Rotation"],
  golden_rose: ["Odd petal family", "Curve width", "Sunflower seeds", "Point glow"],
};

export function defaultLayer(kind: LayerKind): LayerCfg {
  const layer: LayerCfg = {
    kind,
    enabled: true,
    name: LAYER_LABELS[kind],
    blend: "add",
    opacity: 1.0,
    speed: 1.0,
    scale: 1.0,
    audio_source: 0,
    audio_amount: 0.5,
    hue: 0.6,
    hue_range: 0.2,
    saturation: 0.9,
    brightness: 1.0,
    tilt_amount: 0.0,
    walk_amount: 0.25,
    param_a: 0.5,
    param_b: 0.5,
    param_c: 0.5,
    param_d: 0.5,
  };
  if (kind === "video") {
    layer.blend = "alpha_over";
    layer.audio_amount = 0.7;
    layer.hue_range = 1;
    layer.saturation = 1;
    layer.walk_amount = 0;
    layer.param_a = 0.5;
    layer.param_b = 0;
    layer.param_c = 0.35;
  }
  return layer;
}
