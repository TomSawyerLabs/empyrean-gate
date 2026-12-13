// Settings → System: updates and this device's own inputs.

import { useEffect, useRef, useState } from "react";
import { useGate } from "../state";
import { startImu, startMic } from "../sensors";
import type { AppConfig } from "../types";
import GuardrailPicker from "../GuardrailPicker";

export function UpdatesPanel({ config }: { config: AppConfig }) {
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
      </label>
      <p className="hint">
        Show mode hides the update controls, so a rig left in it overnight would never
        take one. Dropping out daily — at an hour the Gate is washed out by daylight
        anyway — is what makes &ldquo;not tonight&rdquo; mean tonight. Blank = never.
      </p>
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

export function ThisDevicePanel() {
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
