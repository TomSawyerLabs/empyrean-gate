// The crew's AI agents (plans/live-patches-and-ai.md, step 3): a chip in the
// top bar opens a drawer where an admin tells an agent what to change. The
// agents work in the backend, on the Gate machine: each holds one patch, a
// change to the crew's patch on air goes on as a fork in its place, and Undo
// takes back what a request put on air.

import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Label, TextArea, TextField } from "react-aria-components";
import { useGate } from "./state";
import type { AgentInfo } from "./types";

type Agents = { sessions: AgentInfo[]; keySet: boolean; spentTonight: number };

const usd = (n: number) => `$${n.toFixed(2)}`;

export function useAgents(): Agents | null {
  const { client, connected } = useGate();
  const [agents, setAgents] = useState<Agents | null>(null);
  useEffect(() => {
    if (!connected) return;
    const off = client.onMessage((msg) => {
      if (msg.type === "agents") {
        setAgents({ sessions: msg.sessions, keySet: msg.key_set, spentTonight: msg.spent_tonight_usd });
      }
    });
    client.agentList();
    return off;
  }, [client, connected]);
  return agents;
}

/** The top bar's entry to the agents: admins only. */
export function AgentsChip() {
  const { admin } = useGate();
  const agents = useAgents();
  const [open, setOpen] = useState(false);
  if (!admin) return null;
  const busy = agents?.sessions.filter((s) => s.busy).length ?? 0;
  return (
    <>
      <button
        className={`ghost agents-chip${busy ? " busy" : ""}`}
        aria-expanded={open}
        aria-label={busy ? `Agents: ${busy} working` : "Agents"}
        onClick={() => setOpen((v) => !v)}
      >
        ✦ <span className="btn-label">Agents</span>
        {busy > 0 && <span className="agents-badge">{busy}</span>}
      </button>
      {open && agents && createPortal(<AgentsDrawer agents={agents} onClose={() => setOpen(false)} />, document.body)}
    </>
  );
}

function AgentsDrawer({ agents, onClose }: { agents: Agents; onClose: () => void }) {
  const { client, config } = useGate();
  const [target, setTarget] = useState<number | null>(null);
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  // An error that arrives soon after a send is about it.
  const sentAt = useRef(0);
  // A new agent is picked once it shows up.
  const known = useRef<Set<number> | null>(null);

  useEffect(
    () =>
      client.onMessage((msg) => {
        if (msg.type === "error" && Date.now() - sentAt.current < 5000) setError(msg.message);
      }),
    [client],
  );

  useEffect(() => {
    const ids = new Set(agents.sessions.map((s) => s.id));
    if (known.current) {
      const fresh = [...ids].find((id) => !known.current?.has(id));
      if (fresh !== undefined) setTarget(fresh);
    }
    known.current = ids;
    if (target !== null && !ids.has(target)) setTarget(null);
  }, [agents.sessions, target]);

  const chosen = agents.sessions.find((s) => s.id === target) ?? null;
  const cap = config?.ai.night_cap_usd;
  const canAsk = agents.keySet && text.trim() !== "" && !chosen?.busy;

  const ask = () => {
    if (!canAsk) return;
    setError(null);
    sentAt.current = Date.now();
    client.agentAsk(target, text.trim());
    setText("");
  };
  const act = (fn: () => void) => {
    setError(null);
    sentAt.current = Date.now();
    fn();
  };

  return (
    <aside className="side-drawer agents-drawer" aria-label="Agents">
      <header>
        <h2>Agents</h2>
        <button type="button" onClick={onClose} aria-label="Close">
          ✕
        </button>
      </header>
      <p className="hint">
        Tell an agent what to change. A new one starts on the patch on air; its first change goes on as a
        copy in that patch's place, so the crew's patch stays as it was and Undo puts it back. Every change
        is built and checked off-air first.
      </p>
      <p className="agents-spend">
        Tonight: {usd(agents.spentTonight)}
        {cap !== undefined && ` of ${usd(cap)}`}
      </p>
      {!agents.keySet && (
        <p className="patch-status error">
          ⚠ No Claude API key on this gate: set one in Settings → Access → AI, on the Gate machine.
        </p>
      )}

      <div className="agents-compose">
        <div className="segmented" role="radiogroup" aria-label="Who to ask">
          <button
            type="button"
            role="radio"
            aria-checked={target === null}
            className={target === null ? "active" : undefined}
            onClick={() => setTarget(null)}
          >
            New agent
          </button>
          {agents.sessions.map((s) => (
            <button
              key={s.id}
              type="button"
              role="radio"
              aria-checked={target === s.id}
              className={target === s.id ? "active" : undefined}
              onClick={() => setTarget(s.id)}
            >
              {s.name}
            </button>
          ))}
        </div>
        <TextField
          className="agents-ask"
          value={text}
          onChange={setText}
          isDisabled={!agents.keySet}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              ask();
            }
          }}
        >
          <Label className="visually-hidden">{chosen ? `Ask ${chosen.name}` : "Ask a new agent"}</Label>
          <TextArea rows={3} placeholder="slower, and more blue at the edges" />
        </TextField>
        <button type="button" className="primary" disabled={!canAsk} onClick={ask}>
          {chosen ? `Ask ${chosen.name}` : "Ask"}
        </button>
        {chosen?.busy && <span className="hint"> {chosen.name} is working.</span>}
      </div>
      {error && <p className="patch-status error">⚠ {error}</p>}

      {agents.sessions.length > 0 && (
        <ul className="agents-list">
          {agents.sessions.map((s) => (
            <li key={s.id} className={s.id === target ? "chosen" : undefined}>
              <div className="agent-head">
                <strong>{s.name}</strong>
                {s.target && <span>◆ {s.target.name}</span>}
                <span className={`agent-state${s.busy ? " busy" : ""}`}>{s.busy ? s.doing || "working" : "idle"}</span>
                <span>{usd(s.spent_usd)}</span>
              </div>
              {s.last && <p className="agent-last">{s.last}</p>}
              {s.transcript.length > 0 && (
                <details>
                  <summary>Transcript ({s.transcript.length})</summary>
                  <ol className="agent-transcript">
                    {s.transcript.map((line, i) => (
                      <li key={i}>
                        <b>{line.who}:</b> {line.text}
                      </li>
                    ))}
                  </ol>
                </details>
              )}
              <div className="submission-actions">
                {s.busy ? (
                  <button type="button" onClick={() => act(() => client.agentStop(s.id))}>
                    ■ Stop
                  </button>
                ) : (
                  <button type="button" disabled={!s.can_undo} onClick={() => act(() => client.agentUndo(s.id))}>
                    ↶ Undo
                  </button>
                )}
                <button type="button" onClick={() => act(() => client.agentClose(s.id))}>
                  Close
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}
    </aside>
  );
}
