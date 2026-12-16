// Settings → Access: clients and join tokens, the public floor, submissions,
// and the AI agents' key and caps.

import { useState } from "react";
import { Button, Group, Input, Label, NumberField, TextField } from "react-aria-components";
import { useAgents } from "../Agents";
import { useGate } from "../state";
import type { AiConfig, AppConfig, GuardrailLevel, PublicConfig, SubmissionsConfig, UnlockKey } from "../types";
import { generateCodeWord } from "../deviceNames";
import { HIDDEN_GAMES } from "../gameCatalog";
import { DEFAULT_GUARDRAIL, LEVELS } from "../guardrails";

export function ClientsPanel() {
  const { client, config, status } = useGate();
  const list = status?.client_list ?? [];
  return (
    <section className="panel">
      <h2>Clients</h2>
      <p className="hint">
        Admin devices get show control; everyone else gets the play surfaces. Revoke kicks a
        device and blocks its id — with the join token required and rotated, it stays out.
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
      <ConsoleUrlField />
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
      <details className="settings-advanced">
        <summary>Advanced: live-view limits</summary>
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
      </details>
    </section>
  );
}

/** The console's HTTPS name (docs/public-deploy.md, "The console over HTTPS").
 *  Committed on blur, normalised to an origin with no trailing slash. */
function ConsoleUrlField() {
  const { client, config } = useGate();
  const saved = config?.server.console_url ?? "";
  const [draft, setDraft] = useState<string | null>(null);
  if (!config) return null;
  const commit = () => {
    if (draft === null) return;
    const next = draft.trim().replace(/\/+$/, "");
    setDraft(null);
    if (next !== saved) client.setConfig({ ...config, server: { ...config.server, console_url: next } });
  };
  return (
    <div className="console-url">
      <TextField className="field-col" value={draft ?? saved} onChange={setDraft} onBlur={commit}>
        <Label>Console URL</Label>
        <Input placeholder="https://app.example.org" onKeyDown={(e) => e.key === "Enter" && commit()} />
      </TextField>
      <p className="hint">
        The console's HTTPS address, through a proxy on this machine pointed at port{" "}
        {config.server.proxied_port || "(off)"}. The Admin QR uses it, so admin phones can use the 🎤.
      </p>
    </div>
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
export function PublicFloorPanel({ config }: { config: AppConfig }) {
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
  // Everything but the switch: shown when the floor is running, one click
  // away while it is off.
  const floorSettings = (
    <>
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
    </>
  );

  return (
    <section className="panel public-floor-panel">
      <h2>Public floor</h2>
      <p className="hint">
        A second listener for a public URL behind a reverse proxy: effects, drawing, and games
        only, rate-limited, never show control. Point the proxy here, never at the operator
        port. See <code>docs/public-deploy.md</code>.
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
      {pub.enabled ? (
        floorSettings
      ) : (
        <details className="settings-advanced">
          <summary>Listener, perks, and keys</summary>
          {floorSettings}
        </details>
      )}
    </section>
  );
}

/** The playground's submission queue: where it is and the token that opens
 *  it. Typed here, on the Gate machine; a remote client only ever sees the
 *  token blank, and the Patch tab's Submissions… button reads the queue
 *  through the backend. */
export function SubmissionsPanel({ config }: { config: AppConfig }) {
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
      <div className="settings-two-col">
        <label className="field-col">
          <span>Site</span>
          <input
            value={sub.site_url}
            placeholder="https://empyreangate.org"
            disabled={!local}
            onChange={(e) => patch({ site_url: e.target.value.trim() })}
          />
        </label>
        <label className="field-col">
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

/** A dollar amount, committed on blur or Enter. */
function DollarField({ label, value, onChange }: { label: string; value: number; onChange: (v: number) => void }) {
  return (
    <NumberField
      className="field-col"
      value={value}
      minValue={0}
      step={0.5}
      formatOptions={{ style: "currency", currency: "USD" }}
      onChange={(v) => {
        if (Number.isFinite(v)) onChange(v);
      }}
    >
      <Label>{label}</Label>
      <Group className="number-group">
        <Button slot="decrement">−</Button>
        <Input />
        <Button slot="increment">+</Button>
      </Group>
    </NumberField>
  );
}

export function AiPanel({ config }: { config: AppConfig }) {
  const { client } = useGate();
  const agents = useAgents();
  const [key, setKey] = useState("");
  const local =
    client.httpBase.startsWith("http://127.0.0.1") || client.httpBase.startsWith("http://localhost");
  const ai = config.ai;
  const patch = (next: Partial<AiConfig>) => client.setConfig({ ...config, ai: { ...ai, ...next } });
  const keySet = agents?.keySet ?? false;
  return (
    <section className="panel ai-panel">
      <h2>AI</h2>
      <p className="hint">
        The Agents button in the top bar lets an admin tell an agent what to change. The agents run on
        Claude ({ai.model}) and are billed to the API key set here. The key stays on this machine: it is
        not in the config, snapshots or reports, and no screen can read it back.
      </p>
      <p>{keySet ? "A key is stored." : "No key is stored, so the agents are off."}</p>
      {local ? (
        <div className="settings-two-col">
          <TextField className="field-col" type="password" value={key} onChange={setKey} autoComplete="off">
            <Label>{keySet ? "Replace the key" : "Claude API key"}</Label>
            <Input placeholder="sk-ant-…" />
          </TextField>
          <div className="submission-actions">
            <button
              type="button"
              className="primary"
              disabled={key.trim() === ""}
              onClick={() => {
                client.setAiKey(key.trim());
                setKey("");
              }}
            >
              Store key
            </button>
            {keySet && (
              <button type="button" onClick={() => client.setAiKey(null)}>
                Remove key
              </button>
            )}
          </div>
        </div>
      ) : (
        <p className="hint">The key is set on the Gate machine.</p>
      )}
      <div className="settings-two-col">
        <DollarField label="Most one request may cost" value={ai.request_cap_usd} onChange={(v) => patch({ request_cap_usd: v })} />
        <DollarField label="Most a night may cost (noon to noon)" value={ai.night_cap_usd} onChange={(v) => patch({ night_cap_usd: v })} />
      </div>
      {agents && <p className="hint">Spent tonight: ${agents.spentTonight.toFixed(2)}.</p>}
    </section>
  );
}
