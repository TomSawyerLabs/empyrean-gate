// "Why are the lights dark?" — the reasoning, kept free of React so it can be
// unit-tested. The panel (WhyDark.tsx) only renders what this decides.
//
// The chain follows a frame from the GPU to the rig: engine → output switch →
// holds → wire → other sources → what is being rendered → the measured wire
// level. The verdict is the first link that is broken (dark), else the first
// that is dimming, else "lit". The preview is never evidence: it is taken
// before the output fade, gamma and every sACN gate, so it can look lit while
// the wire is dark. Only `light_path.level` (measured on the wire) is.

import { contenders, peerLabel, severity } from "./sacnPeers";
import type { AppConfig, LightGate, LightJournalEntry, LightReport, RuntimeStatus } from "./types";

/** Brightest wire channel below this reads as dark. */
export const DARK_LEVEL = 0.02;
/** A dark frame after one at least this bright is a "went dark" moment. */
const LIT_LEVEL = 0.05;
/** Master (after every multiplier) at or below this counts as a blackout. */
const MASTER_DARK = 0.03;
/** …and below this as dimming. */
const MASTER_DIM = 0.25;

/** `idle`: not broken, just downstream of a link that stopped output. */
export type LinkState = "ok" | "dim" | "dark" | "info" | "idle";

/** One-tap remedies the panel knows how to perform. */
export type Fix =
  | { kind: "output_on" }
  | { kind: "disarm_test" }
  | { kind: "stop_game" }
  | { kind: "master_full" }
  | { kind: "layers_on" }
  | { kind: "open"; hash: string; label: string };

export interface ChainLink {
  id: "engine" | "output" | "holds" | "wire" | "rig" | "content" | "measured";
  label: string;
  state: LinkState;
  /** One line: what this link is doing right now. */
  detail: string;
  /** Seconds since the gate behind this link last changed, when known. */
  since?: number;
  fix?: Fix;
  /** The verdict's opening word when this link is the cause ("Dark" by default). */
  verdictWord?: string;
}

export interface Verdict {
  /** `standby`: this machine is deliberately not the one lighting the rig
   *  (following a leader, or stood down for it). */
  state: "lit" | "dim" | "dark" | "standby" | "unknown";
  headline: string;
  fix?: Fix;
  /** The link the verdict blames; its own fix button is not repeated. */
  cause?: ChainLink["id"];
}

const pct = (v: number) => `${Math.round(v * 100)}%`;

/** "4 s", "2 min", "1 h": how long a gate has been the way it is. */
export function formatSince(secs: number): string {
  if (secs < 90) return `${Math.max(0, Math.round(secs))} s`;
  if (secs < 5400) return `${Math.round(secs / 60)} min`;
  return `${Math.round(secs / 3600)} h`;
}

function since(status: RuntimeStatus, gate: LightGate): number | undefined {
  return status.light_path.since_secs[gate];
}

export function diagnose(status: RuntimeStatus, config: AppConfig): ChainLink[] {
  const lp = status.light_path;
  const links: ChainLink[] = [];

  // 1. Engine: no GPU, no frames, nothing to send.
  links.push(
    status.gpu_error
      ? { id: "engine", label: "Engine", state: "dark", detail: `GPU unavailable: ${status.gpu_error}` }
      : { id: "engine", label: "Engine", state: "ok", detail: `Rendering at ${Math.round(status.engine_fps)} fps` },
  );

  // 2. The output switch, as the backend reports it (the live state, not the
  // last config this client happened to receive).
  links.push(
    status.sacn_enabled
      ? { id: "output", label: "Output switch", state: "ok", detail: "sACN output is on", since: since(status, "output_enabled") }
      : {
          id: "output",
          label: "Output switch",
          state: "dark",
          detail: "sACN output is off",
          since: since(status, "output_enabled"),
          fix: { kind: "output_on" },
        },
  );

  // 3. Holds: output is on but the engine is deliberately not sending.
  const h = lp.holds;
  const hold: ChainLink | null = h.leaving
    ? { id: "holds", label: "Standby & holds", state: "dark", detail: "Handed over to a newer instance; this one never sends again", since: since(status, "leaving") }
    : h.close_grace
      ? { id: "holds", label: "Standby & holds", state: "dark", detail: "The last window was closed on a live show; dark until it is reopened", since: since(status, "close_grace") }
      : h.follower
        ? {
            id: "holds",
            label: "Standby & holds",
            state: "info",
            detail: `${status.peer.peer_name || "The show machine"} is transmitting; this machine is the backup`,
            since: since(status, "follower"),
            fix: { kind: "open", hash: "settings/rig", label: "Redundancy settings" },
          }
        : h.split_brain
          ? { id: "holds", label: "Standby & holds", state: "dark", detail: "Our sACN identity is on the wire from another machine, so this one yields", since: since(status, "split_brain") }
          : h.startup
            ? { id: "holds", label: "Standby & holds", state: "dark", detail: "Waiting for the previous instance to stop before taking over", since: since(status, "startup") }
            : h.silent_stop
              ? { id: "holds", label: "Standby & holds", state: "info", detail: "Stopped as backup; the returning leader carries the stream", since: since(status, "silent_stop") }
              : null;
  links.push(hold ?? { id: "holds", label: "Standby & holds", state: "ok", detail: "Active transmitter" });

  // 4. The wire.
  if (lp.sending && status.sacn_pps === 0) {
    links.push({
      id: "wire",
      label: "Wire",
      state: "dark",
      detail: status.sacn_error ? `Nothing on the wire: ${status.sacn_error}` : "Sending, but no packets are leaving — check the network interface",
      fix: { kind: "open", hash: "settings/rig", label: "sACN settings" },
    });
  } else if (status.sacn_error) {
    links.push({ id: "wire", label: "Wire", state: "dim", detail: `sACN error: ${status.sacn_error}`, fix: { kind: "open", hash: "settings/rig", label: "sACN settings" } });
  } else if (lp.sending) {
    links.push({ id: "wire", label: "Wire", state: "ok", detail: `${status.sacn_pps.toLocaleString()} packets/s to ${status.sacn_universes} universes`, since: since(status, "sending") });
  } else {
    links.push({ id: "wire", label: "Wire", state: "idle", detail: "Paused: nothing is being sent (see above)", since: since(status, "sending") });
  }

  // 5. Other sources fighting for the rig.
  const level = severity(status.sacn_peers);
  const rivals = contenders(status.sacn_peers);
  const diagnoseLink = { kind: "open", hash: "diagnose", label: "Inspect sources" } as const;
  const priorities = (p: (typeof rivals)[number]) => ` (priority ${p.priority} vs. ${p.our_priority})`;
  links.push(
    level === "overridden"
      ? (() => {
          const winner = rivals.find((p) => p.wins) ?? rivals[0];
          return {
            id: "rig" as const,
            label: "Other sources",
            state: "dark" as const,
            detail: `${peerLabel(winner)} outranks this app${priorities(winner)}, so the rig follows it`,
            fix: diagnoseLink,
            verdictWord: "Overridden",
          };
        })()
      : level === "merging"
        ? { id: "rig", label: "Other sources", state: "dim", detail: `${peerLabel(rivals.find((p) => p.ties) ?? rivals[0])} merges with this app at equal priority`, fix: diagnoseLink, verdictWord: "Merging" }
        : level === "present"
          ? { id: "rig", label: "Other sources", state: "info", detail: `${peerLabel(rivals[0])} shares our universes but loses` }
          : { id: "rig", label: "Other sources", state: "ok", detail: "No other source on our universes" },
  );

  // 6. What is being rendered.
  links.push(content(status, config));

  // 7. Ground truth: the wire level.
  links.push(
    !lp.sending
      ? { id: "measured", label: "Output level", state: "idle", detail: "Not transmitting" }
      : lp.level.max < DARK_LEVEL
        ? { id: "measured", label: "Output level", state: "dark", detail: `The frames on the wire are black (peak ${pct(lp.level.max)})` }
        : lp.output_fade < 1
          ? { id: "measured", label: "Output level", state: "dim", detail: `Fading up after output came on (${pct(lp.output_fade)})` }
          : { id: "measured", label: "Output level", state: "ok", detail: `Peak channel ${pct(lp.level.max)}, average ${pct(lp.level.mean)}` },
  );
  return links;
}

function content(status: RuntimeStatus, config: AppConfig): ChainLink {
  const lp = status.light_path;
  const base = { id: "content", label: "Show" } as const;
  if (status.test.active) {
    // The rig is lit, just not with the show: dim, not dark (a Blackout test
    // pattern still reads dark on the measured link below).
    return { ...base, state: "dim", verdictWord: "Test mode", detail: `Overriding the show with ${status.test.summary}`, since: since(status, "test_mode"), fix: { kind: "disarm_test" } };
  }
  if (lp.master_drop_latched) {
    return { ...base, state: "dark", detail: "Blacked out after the DJ LINK master audio dropped; the lights return when the music does", since: since(status, "master_drop_latched") };
  }
  if (lp.effective_master <= MASTER_DARK) {
    const fader = config.render.master_brightness;
    return {
      ...base,
      state: "dark",
      detail:
        fader <= MASTER_DARK
          ? `Master brightness is at ${pct(fader)}`
          : `Master is at ${pct(lp.effective_master)} after dimming (fader ${pct(fader)})`,
      fix: fader <= MASTER_DARK ? { kind: "master_full" } : undefined,
    };
  }
  if (!status.patch_active && !status.game.active && lp.layers_live === 0) {
    return {
      ...base,
      state: "dark",
      detail: lp.walk_active ? "No layers playing: the layer walk has every layer off" : "No layers playing",
      fix: config.layers.length > 0 ? { kind: "layers_on" } : { kind: "open", hash: "control/layers", label: "Layer stack editor" },
    };
  }
  if (lp.audio_follow < 0.5) {
    return { ...base, state: "dim", detail: `Audio-follow has dimmed to ${pct(lp.audio_follow)}: the audio source is quiet`, fix: { kind: "open", hash: "settings/sound", label: "Audio sources" } };
  }
  if (lp.effective_master < MASTER_DIM) {
    return { ...base, state: "dim", detail: `Master brightness is at ${pct(lp.effective_master)}`, fix: { kind: "master_full" } };
  }
  if (status.game.active) {
    return { ...base, state: "info", detail: `A game replaces the show: ${status.game.summary}`, since: since(status, "game"), fix: { kind: "stop_game" } };
  }
  if (status.patch_active) {
    return {
      ...base,
      state: status.patch_error ? "dim" : "info",
      detail: status.patch_error ? `Patch on air has an error: ${status.patch_error}` : "A patch is on air (it may render dark on its own)",
      since: since(status, "patch_active"),
    };
  }
  return { ...base, state: "ok", detail: `${lp.layers_live} ${lp.layers_live === 1 ? "layer" : "layers"} playing, master ${pct(lp.effective_master)}` };
}

export function verdict(status: RuntimeStatus | null, config: AppConfig | null, links: ChainLink[] | null): Verdict {
  if (!status || !config || !links) return { state: "unknown", headline: "Waiting for the backend…" };
  const dark = links.find((l) => l.state === "dark" && l.id !== "measured");
  if (dark) return { state: "dark", headline: `${dark.verdictWord ?? "Dark"}: ${lowerFirst(dark.detail)}.`, fix: dark.fix, cause: dark.id };
  // A follower sends nothing on purpose; the rig's light is the leader's.
  const standby = links.find((l) => l.id === "holds" && l.state === "info");
  if (standby) return { state: "standby", headline: `Standby: ${lowerFirst(standby.detail)}.`, fix: standby.fix, cause: standby.id };
  const measured = links.find((l) => l.id === "measured");
  const dim = links.find((l) => l.state === "dim");
  if (measured?.state === "dark") {
    // Something upstream dims rather than cuts, but the wire says black: that
    // dimming is the best explanation there is (a Blackout test pattern, a
    // master at 1 %).
    if (dim && dim.id !== "measured") return { state: "dark", headline: `${dim.verdictWord ?? "Dark"}: ${lowerFirst(dim.detail)}.`, fix: dim.fix, cause: dim.id };
    return { state: "dark", headline: `Dark: ${lowerFirst(measured.detail)}, and nothing upstream explains it — the show itself is rendering black.` };
  }
  if (dim) return { state: "dim", headline: `${dim.verdictWord ? `${dim.verdictWord}: ${lowerFirst(dim.detail)}` : dim.detail}.`, fix: dim.fix, cause: dim.id };
  return { state: "lit", headline: `Lit: ${lowerFirst(measured?.detail ?? "sending")}.` };
}

const lowerFirst = (s: string) => (/^[A-Z][a-z]/.test(s) && !/^(DJ|GPU|sACN)/.test(s) ? s[0].toLowerCase() + s.slice(1) : s);

// --- "Why did they just go dark?" -----------------------------------------

export interface DarkMoment {
  /** How long ago the wire went from lit to dark. */
  agoMs: number;
  /** The journal entry that best explains it, if any. */
  cause: LightJournalEntry | null;
}

/** How far before the drop an event may be and still explain it (slews and
 *  fades take up to about a second and a half to reach black). */
const CAUSE_LEAD_MS = 2500;
/** …and how far after (the 10 Hz history and the journal are sampled apart). */
const CAUSE_LAG_MS = 300;

/** The most recent lit → dark transition in the last 30 s, and its likely cause. */
export function lastDarkening(report: LightReport): DarkMoment | null {
  const h = report.history;
  let dropAt: number | null = null;
  for (let i = h.length - 1; i > 0; i--) {
    const before = h[i - 1];
    const after = h[i];
    const wasLit = before.sending && before.max >= LIT_LEVEL;
    const isDark = !after.sending || after.max < DARK_LEVEL;
    if (wasLit && isDark) {
      dropAt = after.ago_ms;
      break;
    }
  }
  if (dropAt === null) return null;
  // Older entries have larger ago_ms. Prefer the latest event at or before the
  // drop; allow a little lag for sampling.
  const candidates = report.journal.filter(
    (e) => e.ago_ms >= dropAt - CAUSE_LAG_MS && e.ago_ms <= dropAt + CAUSE_LEAD_MS && explainsDark(e),
  );
  candidates.sort((a, b) => a.ago_ms - b.ago_ms);
  return { agoMs: dropAt, cause: candidates[0] ?? null };
}

/** Whether a journal entry is the kind of thing that can take the rig dark. */
function explainsDark(e: LightJournalEntry): boolean {
  const d = e.detail;
  switch (e.kind) {
    case "gate":
      // The derived `sending` gate restates another one; prefer the cause.
      return d.gate !== "sending";
    case "master":
      return typeof d.brightness === "number" && d.brightness <= MASTER_DIM;
    case "config":
      return d.output_enabled === false || (typeof d.master_brightness === "number" && d.master_brightness <= MASTER_DIM);
    case "sacn_peer":
      return d.change === "started_winning" || d.change === "started_merging" || d.change === "appeared";
    case "sacn_error":
      return d.recovered !== true;
    case "gpu_reset":
    case "gpu_error":
    case "stack":
    case "take_ready":
    case "patch_activate":
    case "show_advance":
    case "layer":
    case "test_pattern":
    case "game_command":
      return true;
    default:
      return false;
  }
}

const GATE_PHRASES: Record<LightGate, [on: string, off: string]> = {
  sending: ["started sending", "stopped sending"],
  output_enabled: ["turned sACN output on", "turned sACN output off"],
  startup: ["started waiting to take over", "finished taking over"],
  follower: ["started following the leader", "stopped following the leader"],
  split_brain: ["heard our sACN identity from another machine", "stopped hearing our identity elsewhere"],
  close_grace: ["closed the last window on a live show", "reopened the window"],
  leaving: ["handed over to a newer instance", "stopped handing over"],
  silent_stop: ["stopped as backup for the returning leader", "resumed sending"],
  master_drop_latched: ["the DJ LINK master audio dropped", "the music came back after a DJ LINK drop"],
  test_mode: ["armed test mode", "disarmed test mode"],
  game: ["started a game", "stopped the game"],
  patch_active: ["put a patch on air", "took the patch off air"],
};

/** One journal entry as a phrase: "Layout test turned sACN output off". */
export function describeEntry(e: LightJournalEntry): string {
  const d = e.detail;
  const who = e.client ? `“${e.client}” ` : "";
  const text = (() => {
    switch (e.kind) {
      case "gate": {
        const phrases = GATE_PHRASES[d.gate as LightGate];
        return phrases ? phrases[d.on ? 0 : 1] : `${String(d.gate)} ${d.on ? "on" : "off"}`;
      }
      case "master":
        return typeof d.brightness === "number" ? `set master brightness to ${pct(d.brightness)}` : "moved the master";
      case "master_hue":
        return "changed the master hue";
      case "layer":
        return `${d.op ? `${String(d.op)} a` : "changed a"} layer`;
      case "config":
        return d.output_enabled === false ? "saved settings with output off" : "saved settings";
      case "stack":
        return `loaded the stack ${d.name ? `“${String(d.name)}”` : ""}`.trim();
      case "take_ready":
        return "took the Ready stack";
      case "patch_activate":
        return d.id ? "put a patch on air" : "took the patch off air";
      case "show_advance":
        return `the scheduled show moved on${d.entry ? ` to “${String(d.entry)}”` : ""}`;
      case "gpu_reset":
        return `the GPU reset${d.error ? `: ${String(d.error)}` : ""}`;
      case "gpu_error":
        return `the GPU failed${d.error ? `: ${String(d.error)}` : ""}`;
      case "gpu_ready":
        return "the GPU came back";
      case "sacn_error":
        return d.recovered ? "sACN errors stopped" : `sACN error: ${String(d.error)}`;
      case "sacn_peer": {
        const name = String(d.name || d.ip || "another sACN source");
        const change: Record<string, string> = {
          appeared: "appeared on our universes",
          gone: "went away",
          started_winning: "started overriding this app",
          started_merging: "started merging with this app",
          stopped_contending: "stopped contending",
        };
        return `${name} ${change[String(d.change)] ?? String(d.change)}`;
      }
      case "video":
        return "changed the video";
      case "test_pattern":
        return "changed the test pattern";
      case "game_command":
        return "sent a game command";
      default:
        return e.kind.replace(/_/g, " ");
    }
  })();
  const sentence = `${who}${text}`;
  return sentence[0].toUpperCase() + sentence.slice(1);
}

/** "4.2 s ago (8:52:13 PM)": relative, then the viewer's local clock time. */
export function formatAgo(agoMs: number, now = Date.now()): string {
  const at = new Date(now - agoMs).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" });
  return `${Math.max(0, Math.round(agoMs / 1000))} s ago (${at})`;
}
