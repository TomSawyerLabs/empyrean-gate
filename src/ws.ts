// WebSocket client for the Gate backend. Used identically by the Tauri webview,
// LAN browsers, and phones. Text = JSON protocol; binary = preview frames.

import { SHAPE_STYLE_DEFAULTS } from "./shapeStyle";
import { confirmDeviceName, loadDeviceName } from "./deviceNames";
import type {
  AppConfig,
  EffectCfg,
  GameKind,
  GameCommand,
  GameKey,
  LayerCfg,
  LightReport,
  MiniBatch,
  PatchDoc,
  PreviewFrame,
  ReportInfo,
  ServerMsg,
  TestConfig,
} from "./types";

const PREVIEW_MAGIC = 0x45475056;
const READY_PREVIEW_MAGIC = 0x45475256;
const MINI_PREVIEW_MAGIC = 0x45474d56;
const VIDEO_FRAME_MAGIC = 0x45475646;

export interface ResolvedMedia {
  playbackUrl: string;
  title: string;
  sourceUrl: string;
  resolvedBy: string;
}

export type BrcApiResource = "event" | "camp";

type Listener = (msg: ServerMsg) => void;
type FrameListener = (frame: PreviewFrame) => void;
type MiniListener = (batch: MiniBatch) => void;
type StatusListener = (connected: boolean) => void;

const DEV_BACKEND_KEY = "empyrean-dev-backend-port";
const DEV_BACKEND_PORTS = Array.from({ length: 10 }, (_, index) => 9520 + index);

function validPort(value: string | null): number | null {
  if (!value || !/^\d+$/.test(value)) return null;
  const port = Number(value);
  return port >= 1 && port <= 65535 ? port : null;
}

async function backendIsAvailable(hostname: string, port: number): Promise<boolean> {
  const controller = new AbortController();
  const timeout = window.setTimeout(() => controller.abort(), 350);
  try {
    const response = await fetch(`http://${hostname}:${port}/health`, {
      cache: "no-store",
      signal: controller.signal,
    });
    return response.ok;
  } catch {
    return false;
  } finally {
    window.clearTimeout(timeout);
  }
}

async function resolveDevBackendPort(): Promise<number> {
  const queryPort = validPort(new URLSearchParams(location.search).get("backend"));
  if (queryPort !== null) return queryPort;

  const remembered = validPort(localStorage.getItem(DEV_BACKEND_KEY));
  if (remembered !== null && await backendIsAvailable(location.hostname, remembered)) {
    return remembered;
  }

  const candidates = DEV_BACKEND_PORTS.filter((port) => port !== remembered);
  const availability = await Promise.all(
    candidates.map((port) => backendIsAvailable(location.hostname, port)),
  );
  const found = candidates.find((_port, index) => availability[index]);
  return found ?? remembered ?? 9520;
}

async function resolveBase(): Promise<{ http: string; ws: string }> {
  // Inside the Tauri webview, ask the shell which port the backend bound.
  const w = window as unknown as { __TAURI_INTERNALS__?: unknown };
  if (w.__TAURI_INTERNALS__) {
    const { invoke } = await import("@tauri-apps/api/core");
    const info = (await invoke("backend_info")) as { wsPort: number };
    return { http: `http://127.0.0.1:${info.wsPort}`, ws: `ws://127.0.0.1:${info.wsPort}/ws` };
  }
  // Independent Vite worktrees may each use a different backend. An explicit
  // ?backend=9521 wins; otherwise discover a live local Gate and remember it.
  if (import.meta.env.DEV) {
    const port = await resolveDevBackendPort();
    return { http: `http://${location.hostname}:${port}`, ws: `ws://${location.hostname}:${port}/ws` };
  }
  // Served by the backend itself.
  const proto = location.protocol === "https:" ? "wss" : "ws";
  return { http: location.origin, ws: `${proto}://${location.host}/ws` };
}

/// On (re)connect, detect a UI bundle older than what the backend now serves and
/// refresh. Vite content-hashes bundle filenames, so comparing the entry script name
/// in the freshly-fetched index.html against the one this page loaded is exact.
/// Meaningless in the Tauri webview (assets ship with the binary) and vite dev (HMR).
async function reloadIfStale(): Promise<void> {
  if ("__TAURI_INTERNALS__" in window || import.meta.env.DEV) return;
  try {
    const res = await fetch("/index.html", { cache: "no-store" });
    if (!res.ok) return;
    const served = (await res.text()).match(/\/assets\/index-[\w-]+\.js/)?.[0];
    const current = document
      .querySelector('script[src*="/assets/index-"]')
      ?.getAttribute("src");
    if (!served || !current || served === current) return;
    // One reload per target bundle — never loop even if something still serves stale.
    if (sessionStorage.getItem("empyrean-reloaded-for") === served) return;
    sessionStorage.setItem("empyrean-reloaded-for", served);
    location.reload();
  } catch {
    // Offline or backend restarting; the next reconnect will check again.
  }
}

export class GateClient {
  private ws: WebSocket | null = null;
  private listeners = new Set<Listener>();
  private frameListeners = new Set<FrameListener>();
  private readyFrameListeners = new Set<FrameListener>();
  private miniListeners = new Set<MiniListener>();
  private statusListeners = new Set<StatusListener>();
  private deniedListeners = new Set<(reason: string) => void>();
  private closed = false;
  private retryMs = 500;
  private videoSequence = 0;
  clientId: string;
  /** HTTP origin of the backend (for /qr.svg etc.); set once connect() resolves it. */
  httpBase = "";

  constructor() {
    this.clientId = localStorage.getItem("empyrean-client-id") ?? this.newClientId();
    // Arriving via a scanned connect QR: stash the join token, clean the URL.
    const params = new URLSearchParams(location.search);
    const join = params.get("join");
    if (join) {
      localStorage.setItem("empyrean-join-token", join);
      params.delete("join");
      const query = params.size > 0 ? `?${params.toString()}` : "";
      history.replaceState(null, "", location.pathname + query + location.hash);
    }
  }

  /** Same-origin bridge for the official API, whose required key header cannot pass browser CORS. */
  async fetchBrcApi(apiKey: string, resource: BrcApiResource, uid?: string): Promise<unknown> {
    const suffix = resource === "camp" && uid ? `/${encodeURIComponent(uid)}` : "";
    const response = await fetch(`${this.httpBase}/brc/${resource}${suffix}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        api_key: apiKey,
        client_id: this.clientId,
        token: localStorage.getItem("empyrean-join-token") ?? "",
      }),
    });
    if (!response.ok) {
      const detail = await response.text();
      throw new Error(detail || `Burning Man ${resource} request returned ${response.status}`);
    }
    return response.json();
  }

  /** This device's name for the roster. Never empty: a device that has not
   *  picked one gets a two-word default ("Dusty Badger") minted on first use,
   *  so the roster reads as people rather than as device-3f9a. */
  get deviceName(): string {
    return loadDeviceName();
  }

  setDeviceName(name: string) {
    const clean = name.trim().slice(0, 80);
    if (!clean) return;
    localStorage.setItem("empyrean-client-name", clean);
    confirmDeviceName();
    this.send({ type: "set_client_name", name: clean });
    this.nameListeners.forEach((l) => l(clean));
  }

  private nameListeners = new Set<(name: string) => void>();
  /** Fires whenever this device's name is changed from anywhere in the UI. */
  onDeviceName(l: (name: string) => void): () => void {
    this.nameListeners.add(l);
    return () => this.nameListeners.delete(l);
  }

  private newClientId(): string {
    const random = typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 14)}`;
    const id = `client-${random}`;
    localStorage.setItem("empyrean-client-id", id);
    return id;
  }

  async connect(): Promise<void> {
    if (this.closed) return;
    const base = await resolveBase();
    this.httpBase = base.http;
    const ws = new WebSocket(base.ws);
    ws.binaryType = "arraybuffer";
    this.ws = ws;

    ws.onopen = () => {
      if (import.meta.env.DEV) {
        const port = validPort(new URL(base.http).port);
        if (port !== null) localStorage.setItem(DEV_BACKEND_KEY, String(port));
      }
      this.retryMs = 500;
      void reloadIfStale();
      this.send({
        type: "hello",
        name: this.deviceName,
        client_id: this.clientId,
        token: localStorage.getItem("empyrean-join-token") ?? "",
      });
      this.statusListeners.forEach((l) => l(true));
    };
    ws.onmessage = (ev) => {
      if (typeof ev.data === "string") {
        const msg = JSON.parse(ev.data) as ServerMsg;
        if (msg.type === "denied") {
          // Refused: stop hammering the server with reconnects.
          this.closed = true;
          this.deniedListeners.forEach((l) => l(msg.reason));
        }
        this.listeners.forEach((l) => l(msg));
      } else {
        const buf = ev.data as ArrayBuffer;
        const mini = parseMiniBatch(buf);
        if (mini) {
          this.miniListeners.forEach((l) => l(mini));
          return;
        }
        const parsed = parsePreview(buf);
        if (parsed?.bus === "program") {
          // Flow control: the backend holds back new frames until recent ones
          // are acked, so a congested link drops frame rate instead of
          // building up seconds of buffered latency (ready frames ride along
          // with their program frame and are not acked separately).
          this.send({ type: "preview_ack", frame: parsed.frame.frameNumber });
          this.frameListeners.forEach((l) => l(parsed.frame));
        }
        if (parsed?.bus === "ready") this.readyFrameListeners.forEach((l) => l(parsed.frame));
      }
    };
    ws.onclose = () => {
      this.statusListeners.forEach((l) => l(false));
      if (!this.closed) {
        setTimeout(() => void this.connect(), this.retryMs);
        this.retryMs = Math.min(this.retryMs * 2, 5000);
      }
    };
    ws.onerror = () => ws.close();
  }

  close() {
    this.closed = true;
    this.ws?.close();
  }

  onMessage(l: Listener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  onFrame(l: FrameListener): () => void {
    this.frameListeners.add(l);
    return () => this.frameListeners.delete(l);
  }

  onReadyFrame(l: FrameListener): () => void {
    this.readyFrameListeners.add(l);
    return () => this.readyFrameListeners.delete(l);
  }

  onMiniBatch(l: MiniListener): () => void {
    this.miniListeners.add(l);
    return () => this.miniListeners.delete(l);
  }

  onStatus(l: StatusListener): () => void {
    this.statusListeners.add(l);
    return () => this.statusListeners.delete(l);
  }

  onDenied(l: (reason: string) => void): () => void {
    this.deniedListeners.add(l);
    return () => this.deniedListeners.delete(l);
  }

  send(msg: Record<string, unknown>) {
    if (this.ws?.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(msg));
    }
  }

  async downloadDiagnostics(joinToken: string): Promise<void> {
    const response = await fetch(`${this.httpBase}/diagnostics/recent`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      cache: "no-store",
      body: JSON.stringify({
        client_id: this.clientId,
        token: joinToken,
      }),
    });
    if (!response.ok) {
      throw new Error((await response.text()) || `Diagnostics returned ${response.status}`);
    }
    const url = URL.createObjectURL(await response.blob());
    const link = document.createElement("a");
    link.href = url;
    link.download = "empyrean-gate-diagnostics.txt";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }

  async resolveMedia(url: string): Promise<ResolvedMedia> {
    const response = await fetch(`${this.httpBase}/media/resolve`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        url,
        client_id: this.clientId,
        token: localStorage.getItem("empyrean-join-token") ?? "",
      }),
    });
    if (!response.ok) throw new Error((await response.text()) || `Media resolver returned ${response.status}`);
    const value = (await response.json()) as {
      playback_url: string;
      title: string;
      source_url: string;
      resolved_by: string;
    };
    return {
      playbackUrl: this.authenticatedMediaUrl(
        new URL(value.playback_url, `${this.httpBase}/`).toString(),
      ),
      title: value.title,
      sourceUrl: value.source_url,
      resolvedBy: value.resolved_by,
    };
  }

  authenticatedMediaUrl(url: string): string {
    const value = new URL(url, `${this.httpBase}/`);
    value.searchParams.set("client_id", this.clientId);
    return value.toString();
  }

  startVideo(title: string, sourceUrl: string) {
    this.videoSequence = 0;
    this.send({ type: "start_video", title, source_url: sourceUrl });
  }

  stopVideo(force = false) {
    this.send({ type: "stop_video", force });
  }

  /** Sends one RGBA8 frame if the socket is keeping up; otherwise drops it. */
  sendVideoFrame(width: number, height: number, rgba: Uint8ClampedArray): boolean {
    const ws = this.ws;
    const size = width * height * 4;
    if (
      !ws ||
      ws.readyState !== WebSocket.OPEN ||
      rgba.byteLength !== size ||
      ws.bufferedAmount > size * 2
    ) {
      return false;
    }
    const packet = new Uint8Array(12 + size);
    const header = new DataView(packet.buffer);
    header.setUint32(0, VIDEO_FRAME_MAGIC, true);
    header.setUint32(4, this.videoSequence++, true);
    header.setUint16(8, width, true);
    header.setUint16(10, height, true);
    packet.set(rgba, 12);
    ws.send(packet);
    return true;
  }

  // --- convenience wrappers ---
  setConfig(config: AppConfig) {
    this.send({ type: "set_config", config });
  }
  /** `instant`: a show button (Blackout, a quick-setting shortcut) that cuts
   *  at every guardrail level (plans/guardrail-modes.md). */
  setMaster(v: { brightness?: number; speed?: number; floor?: number; instant?: boolean }) {
    this.send({ type: "set_master", ...v });
  }
  setMasterHue(v: { enabled?: boolean; hue?: number; amount?: number; loose?: number }) {
    this.send({ type: "set_master_hue", ...v });
  }
  activateStack(stack: import("./types").SavedStack) {
    this.send({ type: "activate_stack", stack });
  }
  prepareStack(stack: import("./types").SavedStack) {
    this.send({ type: "prepare_stack", stack });
  }
  takeReady(readyId: string) {
    this.send({ type: "take_ready", ready_id: readyId });
  }
  startPerformanceRecording(name: string) {
    this.send({ type: "performance_record_start", name });
  }
  stopPerformanceRecording(name = "") {
    this.send({ type: "performance_record_stop", name });
  }
  playPerformance(id: string) {
    this.send({ type: "performance_play", id });
  }
  setSacnEnabled(enabled: boolean) {
    this.send({ type: "set_sacn_enabled", enabled });
  }
  authorizeFirewall() {
    this.send({ type: "authorize_firewall" });
  }
  /** Arm/disarm hardware test mode. Refused by the backend while a show runs. */
  setTestMode(active: boolean) {
    this.send({ type: "set_test_mode", active });
  }
  /** Change the live test parameters (works armed or not). */
  setTestConfig(test: TestConfig) {
    this.send({ type: "set_test_config", test });
  }
  /** Probe the lighting network for pixel controllers. Read-only. */
  discoverControllers() {
    this.send({ type: "discover_controllers" });
  }
  /** Start (kind) or stop (null) game mode. Gate machine only — the backend
   *  refuses it from remote clients, and while a show playlist is running. */
  setGameMode(game: GameKind | null, species?: number, claim = false) {
    this.send({ type: "set_game_mode", game, species, claim });
  }
  /** Leaving the DOOM page: give the controls up now. */
  gameRelease() {
    this.send({ type: "game_release" });
  }
  /** The phone that started Bad Apple!!: where the audio it plays is, less
   *  its output latency. The array follows it. */
  badAppleClock(positionMs: number, playing: boolean) {
    this.send({ type: "bad_apple_clock", position_ms: positionMs, playing });
  }
  /** Live game parameters (species count, effects overlay). Gate machine
   *  only — except `mirror`, which is the DOOM player's own view. */
  setGameConfig(cfg: { species?: number; effects_overlay?: boolean; mirror?: boolean }) {
    this.send({ type: "set_game_config", ...cfg });
  }
  /** Hold (down) or release a DOOM key. The first connection to send one
   *  holds the controls until it disconnects. */
  gameKey(key: GameKey, down: boolean) {
    this.send({ type: "game_key", key, down });
  }
  /** Inject into the running game. Open to every client; inputs merge. */
  gameInput(species: number, points: { angle: number; radius: number }[]) {
    this.send({ type: "game_input", species, points });
  }
  /** Named game action from a visible control or keyboard shortcut, by the
   *  player holding color chip `species` (whose ship fires, whose cycle turns). */
  gameCommand(command: GameCommand, species = 0) {
    this.send({ type: "game_command", command, species });
  }
  addLayer(layer: LayerCfg) {
    this.send({ type: "add_layer", layer });
  }
  updateLayer(index: number, layer: LayerCfg) {
    this.send({ type: "update_layer", index, layer });
  }
  removeLayer(index: number) {
    this.send({ type: "remove_layer", index });
  }
  moveLayer(from: number, to: number) {
    this.send({ type: "move_layer", from, to });
  }
  triggerEffect(effect: Partial<EffectCfg> & { kind: EffectCfg["kind"] }) {
    this.send({
      type: "trigger_effect",
      effect: {
        angle: 0,
        radius: 1,
        intensity: 1,
        size: 1,
        hue: -1,
        saturation: 0.85,
        brightness: 1,
        duration: 0,
        rotation: 0,
        grow: 0,
        ...SHAPE_STYLE_DEFAULTS,
        ...effect,
      },
    });
  }
  subscribePreview(fps: number, decimate: number, includeReady = false) {
    this.send({ type: "subscribe_preview", fps, decimate, include_ready: includeReady });
  }
  /** `detail`: samples along a spoke this client draws a Debug node at
   * Full detail with (0: send those as minis). */
  subscribeMiniPreviews(fps: number, detail = 0) {
    this.send({ type: "subscribe_mini_previews", fps, detail });
  }
  unsubscribeMiniPreviews() {
    this.send({ type: "unsubscribe_mini_previews" });
  }
  sendAudioFrame(
    f: { level: number; bass: number; mid: number; treble: number; flux: number },
    stream: "microphone" | "video" = "microphone",
  ) {
    this.send({ type: "audio_frame", stream, ...f });
  }
  sendImu(f: { yaw: number; pitch: number; roll: number; shake: number }) {
    this.send({ type: "imu", ...f });
  }

  // --- node-graph patches (mutations are loopback-only, enforced server-side) ---
  patchList() {
    this.send({ type: "patch_list" });
  }
  patchGet(id: string) {
    this.send({ type: "patch_get", id });
  }
  patchSave(patch: PatchDoc) {
    this.send({ type: "patch_save", patch });
  }
  patchDelete(id: string) {
    this.send({ type: "patch_delete", id });
  }
  patchActivate(id: string | null) {
    this.send({ type: "patch_activate", id });
  }
  /** Copy a patch (answered with `patch_forked`); `activate` puts the copy
   *  on air, in place of the original when that is the one playing. */
  patchFork(id: string, activate: boolean) {
    this.send({ type: "patch_fork", id, activate });
  }
  // --- AI agents (admin connections; the work runs on the Gate machine) ---
  /** Ask an agent: `session` continues one, `null` starts a new one on the
   *  patch on air. Progress arrives as `agents` messages. */
  agentAsk(session: number | null, text: string) {
    this.send({ type: "agent_ask", session, text });
  }
  agentStop(session: number) {
    this.send({ type: "agent_stop", session });
  }
  /** Take back what the agent's last request changed on air. */
  agentUndo(session: number) {
    this.send({ type: "agent_undo", session });
  }
  agentClose(session: number) {
    this.send({ type: "agent_close", session });
  }
  agentList() {
    this.send({ type: "agent_list" });
  }
  /** Get voice input ready on the Gate machine (downloads its model once). */
  speechPrepare() {
    this.send({ type: "speech_prepare" });
  }
  /** Turn a recording (base64 16 kHz 16-bit LE) into text, answered with
   *  `transcript` carrying the same `id`. */
  transcribe(id: number, pcm: string) {
    this.send({ type: "transcribe", id, pcm });
  }
  /** Store (or with `null`, remove) the Claude API key. Gate machine only;
   *  the key never comes back. */
  setAiKey(key: string | null) {
    this.send({ type: "set_ai_key", key });
  }
  /** Play an exposed param of the active patch — allowed from any client. */
  patchParam(node: string, param: string, value: number) {
    this.send({ type: "patch_param", node, param, value });
  }
  /** "I don't like what it just did" — freezes the last `seconds` of capture. */
  sendReport(description: string, seconds: number) {
    this.send({ type: "report", description, seconds });
  }
  async listReports(): Promise<ReportInfo[]> {
    const response = await fetch(`${this.httpBase}/reports`, { cache: "no-store" });
    if (!response.ok) throw new Error(`Reports listing returned ${response.status}`);
    return (await response.json()) as ReportInfo[];
  }
  reportFileUrl(id: string, file: string): string {
    return `${this.httpBase}/reports/${id}/${file}`;
  }
  /** "Why are the lights dark?": the light path now, 30 s of wire level and
   *  the cause journal. Admin only: the backend refuses a guest with an error
   *  message, and this rejects at the timeout. Calls in flight together share
   *  the next reply (it describes the present, whoever asked). */
  requestLightReport(timeoutMs = 5000): Promise<LightReport> {
    return new Promise((resolve, reject) => {
      if (this.ws?.readyState !== WebSocket.OPEN) {
        reject(new Error("Not connected to the Gate."));
        return;
      }
      const finish = () => {
        window.clearTimeout(timer);
        offMessage();
        offStatus();
      };
      const offMessage = this.onMessage((msg) => {
        if (msg.type !== "light_report") return;
        finish();
        resolve(msg.report);
      });
      const offStatus = this.onStatus((connected) => {
        if (connected) return;
        finish();
        reject(new Error("Lost the connection to the Gate."));
      });
      const timer = window.setTimeout(() => {
        finish();
        reject(new Error("The Gate did not answer the light report."));
      }, timeoutMs);
      this.send({ type: "light_report" });
    });
  }
}

export function parseMiniBatch(buf: ArrayBuffer): MiniBatch | null {
  if (buf.byteLength < 20) return null;
  const view = new DataView(buf);
  if (view.getUint32(0, true) !== MINI_PREVIEW_MAGIC) return null;
  const batch = view.getUint32(4, true);
  const spokes = view.getUint16(8, true);
  const pixels = view.getUint16(10, true);
  const kind = view.getUint8(12) === 1 ? 1 : (0 as const);
  const cellCount = view.getUint16(14, true);
  const scalarCount = view.getUint16(16, true);
  const cellLen = spokes * pixels * 3;
  let offset = 20;
  if (buf.byteLength < offset + cellCount * (4 + cellLen) + scalarCount * 8) return null;
  const cells: MiniBatch["cells"] = [];
  for (let c = 0; c < cellCount; c++) {
    const id = view.getUint16(offset, true);
    offset += 4;
    cells.push({ id, rgb: new Uint8Array(buf, offset, cellLen) });
    offset += cellLen;
  }
  const scalars: MiniBatch["scalars"] = [];
  for (let s = 0; s < scalarCount; s++) {
    const id = view.getUint16(offset, true);
    const value = view.getFloat32(offset + 4, true);
    offset += 8;
    scalars.push({ id, value });
  }
  // The Full detail tail, when the batch has one.
  if (buf.byteLength < offset + 4) return { batch, kind, spokes, pixels, cells, scalars };
  const detailPixels = view.getUint16(offset, true);
  const detailCount = view.getUint16(offset + 2, true);
  offset += 4;
  const detailLen = spokes * detailPixels * 3;
  if (buf.byteLength < offset + detailCount * (4 + detailLen)) return null;
  const detail: NonNullable<MiniBatch["detail"]> = { pixels: detailPixels, cells: [] };
  for (let c = 0; c < detailCount; c++) {
    const id = view.getUint16(offset, true);
    offset += 4;
    detail.cells.push({ id, rgb: new Uint8Array(buf, offset, detailLen) });
    offset += detailLen;
  }
  return { batch, kind, spokes, pixels, cells, scalars, detail };
}

export function parsePreview(buf: ArrayBuffer): { bus: "program" | "ready"; frame: PreviewFrame } | null {
  if (buf.byteLength < 12) return null;
  const view = new DataView(buf);
  const magic = view.getUint32(0, true);
  if (magic !== PREVIEW_MAGIC && magic !== READY_PREVIEW_MAGIC) return null;
  const frameNumber = view.getUint32(4, true);
  const spokes = view.getUint16(8, true);
  const pixels = view.getUint16(10, true);
  const rgb = new Uint8Array(buf, 12);
  if (rgb.length < spokes * pixels * 3) return null;
  return {
    bus: magic === READY_PREVIEW_MAGIC ? "ready" : "program",
    frame: { frameNumber, spokes, pixels, rgb },
  };
}
