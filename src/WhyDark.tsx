// "Why dark?" — one button in the top bar (every tab, show mode too) that
// answers "why are my lights off?" and "why did they just go off?". The
// reasoning lives in whyDark.ts; this renders it, polls the backend's 30 s
// light report while open, and performs the one-tap fixes.

import { useEffect, useMemo, useState } from "react";
import { useGate } from "./state";
import type { AppConfig, LightReport } from "./types";
import {
  describeEntry,
  diagnose,
  formatAgo,
  formatSince,
  lastDarkening,
  verdict,
  type ChainLink,
  type Fix,
} from "./lightDiagnosis";

const WINDOW_MS = 30_000;
const POLL_MS = 1000;

function useVerdict() {
  const { status, config } = useGate();
  return useMemo(() => {
    const links = status && config ? diagnose(status, config) : null;
    return { links, verdict: verdict(status, config, links) };
  }, [status, config]);
}

/** The top-bar button. Tinted when the rig is dark or dimmed. */
export function WhyDarkButton({ onOpen }: { onOpen: () => void }) {
  const { verdict: v } = useVerdict();
  const [label, short] =
    v.state === "dark"
      ? ["Why dark?", "Dark"]
      : v.state === "dim"
        ? ["Why dim?", "Dim"]
        : v.state === "standby"
          ? ["Standby", "Standby"]
          : v.state === "lit"
            ? ["Lit", ""]
            : ["Lights", ""];
  return (
    <button className={`ghost why-dark-btn is-${v.state}`} aria-label={`${label} ${v.headline}`} onClick={onOpen}>
      <span className="why-dark-dot" aria-hidden="true" /> <span className="btn-label">{label}</span>
      {/* Phones drop .btn-label; an abnormal state keeps one word there. */}
      {short && <span className="why-dark-short">{short}</span>}
    </button>
  );
}

function fixLabel(fix: Fix): string {
  switch (fix.kind) {
    case "output_on":
      return "Turn output on";
    case "disarm_test":
      return "Disarm test mode";
    case "stop_game":
      return "Stop the game";
    case "master_full":
      return "Master to 100%";
    case "layers_on":
      return "All layers on";
    case "open":
      return fix.label;
  }
}

export default function WhyDarkPanel({ onClose }: { onClose: () => void }) {
  const { client, config, requestLightReport } = useGate();
  const { links, verdict: v } = useVerdict();
  const [report, setReport] = useState<LightReport | null>(null);
  const [error, setError] = useState("");
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    let live = true;
    const poll = () =>
      requestLightReport()
        .then((r) => {
          if (!live) return;
          setReport(r);
          setNow(Date.now());
          setError("");
        })
        .catch((e: unknown) => live && setError(e instanceof Error ? e.message : String(e)));
    void poll();
    const timer = window.setInterval(() => void poll(), POLL_MS);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, [requestLightReport]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const apply = (fix: Fix, cfg: AppConfig | null) => {
    switch (fix.kind) {
      case "output_on":
        client.setSacnEnabled(true);
        break;
      case "disarm_test":
        client.setTestMode(false);
        break;
      case "stop_game":
        client.setGameMode(null);
        break;
      case "master_full":
        client.setMaster({ brightness: 1 });
        break;
      case "layers_on":
        if (cfg) client.setConfig({ ...cfg, layers: cfg.layers.map((l) => ({ ...l, enabled: true })) });
        break;
      case "open":
        location.hash = fix.hash;
        onClose();
        break;
    }
  };

  const drop = report ? lastDarkening(report) : null;
  // Newest first, numbered to match the markers on the strip. The derived
  // `sending` gate only restates the switch or hold beside it.
  const events = report
    ? report.journal.filter((e) => !(e.kind === "gate" && e.detail.gate === "sending")).sort((a, b) => a.ago_ms - b.ago_ms)
    : [];

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal why-dark-modal"
        role="dialog"
        aria-labelledby="why-dark-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="why-dark-head">
          <h2 id="why-dark-title">
            {v.state === "standby"
              ? "Who is lighting the rig?"
              : v.state === "lit"
                ? "Light output"
                : `Why are the lights ${v.state === "dim" ? "dim" : "dark"}?`}
          </h2>
          <button className="ghost" aria-label="Close" onClick={onClose}>
            ✕
          </button>
        </div>

        <div className={`why-dark-verdict is-${v.state}`} role="status">
          <p>{v.headline}</p>
          {v.fix && (
            <button className={v.fix.kind === "open" ? "" : "primary"} onClick={() => apply(v.fix!, config)}>
              {fixLabel(v.fix)}
            </button>
          )}
        </div>

        {drop && (
          <p className="why-dark-drop">
            <strong>Went dark {formatAgo(drop.agoMs, now)}</strong>
            {drop.cause ? (
              <>
                {" — "}
                {describeEntry(drop.cause)}
                {Math.abs(drop.cause.ago_ms - drop.agoMs) >= 500 ? `, ${formatAgo(drop.cause.ago_ms, now)}` : ""}.
              </>
            ) : (
              " — no recorded action explains it, so look at the show itself (a patch, a scene, the audio)."
            )}
          </p>
        )}

        <WireStrip
          report={report}
          dropAgoMs={drop?.agoMs ?? null}
          eventAgos={events.map((e) => e.ago_ms)}
          standby={v.state === "standby"}
        />
        {error && <p className="warn">Light report unavailable: {error}</p>}

        <h3>From the GPU to the rig</h3>
        <ol className="why-dark-chain">
          {links?.map((l) => (
            <ChainRow key={l.id} link={l} showFix={l.id !== v.cause} onFix={(fix) => apply(fix, config)} />
          ))}
        </ol>

        <h3>Last 30 seconds</h3>
        {events.length === 0 ? (
          <p className="hint">No output changes in the last 30 seconds.</p>
        ) : (
          <ol className="why-dark-events">
            {events.map((e, i) => (
              <li key={`${e.kind}-${e.ago_ms}-${i}`} className={drop?.cause === e ? "cause" : ""}>
                <span className="why-dark-event-n">{i + 1}</span>
                <span className="why-dark-event-ago">{formatAgo(e.ago_ms, now)}</span>
                <span>{describeEntry(e)}</span>
              </li>
            ))}
          </ol>
        )}
      </div>
    </div>
  );
}

function ChainRow({ link, showFix, onFix }: { link: ChainLink; showFix: boolean; onFix: (fix: Fix) => void }) {
  return (
    <li className={`why-dark-link is-${link.state}`}>
      <span className="why-dark-link-dot" aria-label={link.state} />
      <span className="why-dark-link-label">{link.label}</span>
      <span className="why-dark-link-detail">
        {link.detail}
        {link.since !== undefined && <span className="hint"> · for {formatSince(link.since)}</span>}
      </span>
      {link.fix && showFix && (
        <button className="ghost" onClick={() => onFix(link.fix!)}>
          {fixLabel(link.fix)}
        </button>
      )}
    </li>
  );
}

/** 30 s of measured wire level: brightest channel as a line, average as an
 *  area, not-sending stretches shaded, numbered event ticks and the drop. */
function WireStrip({
  report,
  dropAgoMs,
  eventAgos,
  standby,
}: {
  report: LightReport | null;
  dropAgoMs: number | null;
  eventAgos: number[];
  /** Not sending on purpose (a follower): shade it as standby, not as a fault. */
  standby: boolean;
}) {
  const W = 600;
  const H = 104;
  // A gutter above the plot carries the event numbers.
  const TOP = 16;
  const x = (agoMs: number) => W * (1 - Math.min(WINDOW_MS, Math.max(0, agoMs)) / WINDOW_MS);
  const y = (v: number) => H - 4 - Math.min(1, Math.max(0, v)) * (H - TOP - 6);
  const h = report?.history ?? [];
  const maxLine = h.map((s) => `${x(s.ago_ms).toFixed(1)},${y(s.max).toFixed(1)}`).join(" ");
  const meanArea =
    h.length > 0
      ? `${x(h[0].ago_ms).toFixed(1)},${H} ${h.map((s) => `${x(s.ago_ms).toFixed(1)},${y(s.mean).toFixed(1)}`).join(" ")} ${x(h[h.length - 1].ago_ms).toFixed(1)},${H}`
      : "";
  // Runs of samples where nothing was sent.
  const gaps: [number, number][] = [];
  for (const s of h) {
    if (s.sending) continue;
    const last = gaps[gaps.length - 1];
    if (last && Math.abs(last[1] - s.ago_ms) <= 150) last[1] = s.ago_ms;
    else gaps.push([s.ago_ms, s.ago_ms]);
  }
  return (
    <figure className="why-dark-strip">
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label="Measured wire level over the last 30 seconds">
        {gaps.map(([a, b]) => (
          <rect
            key={a}
            className={standby ? "why-dark-gap standby" : "why-dark-gap"}
            x={x(a)}
            width={Math.max(2, x(b) - x(a))}
            y={TOP}
            height={H - TOP}
          />
        ))}
        <polygon className="why-dark-mean" points={meanArea} />
        <polyline className="why-dark-max" points={maxLine} />
        {eventAgos.map((ago, i) => (
          <g key={`${ago}-${i}`} className="why-dark-tick">
            <line x1={x(ago)} x2={x(ago)} y1={TOP} y2={H} />
            <text x={Math.min(W - 6, Math.max(6, x(ago)))} y={11} textAnchor="middle">
              {i + 1}
            </text>
          </g>
        ))}
        {dropAgoMs !== null && <line className="why-dark-drop-line" x1={x(dropAgoMs)} x2={x(dropAgoMs)} y1={TOP} y2={H} />}
      </svg>
      <figcaption className="hint">
        <span className="why-dark-axis">
          <span>30 s ago</span>
          <span>now</span>
        </span>
        <span className="why-dark-legend">
          <span><i className="sw-peak" /> Peak</span>
          <span><i className="sw-mean" /> Average</span>
          <span><i className={standby ? "sw-gap standby" : "sw-gap"} /> {standby ? "Standby" : "Not sending"}</span>
          {dropAgoMs !== null && (
            <span>
              <i className="sw-drop" /> Went dark
            </span>
          )}
        </span>
      </figcaption>
    </figure>
  );
}
