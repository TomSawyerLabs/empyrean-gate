// Troubleshooting panels for the Diagnose tab: the DJ LINK live inspector, the
// Black Rock City event-dot log, and recent diagnostics logs.

import { useEffect, useRef, useState } from "react";
import { useGate } from "./state";
import { BRC_EVENT_CATEGORIES } from "./ambientScenes";

export function DjLinkDebugPanel() {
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

export function BrcEventsPanel() {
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

export function DiagnosticsPanel() {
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
