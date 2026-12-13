// Settings → Rig: sACN output, the array's geometry, and networked redundancy.

import { useState } from "react";
import { useGate } from "../state";
import type { AppConfig } from "../types";
import { entryKind, parseControllerList } from "../controllerAddress";
import { NumberField } from "./fields";

export function OutputPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const [confirmStop, setConfirmStop] = useState(false);
  const out = config.output;
  const commit = (patch: Partial<AppConfig["output"]>) =>
    client.setConfig({ ...config, output: { ...out, ...patch } });
  // Only an IP pins a controller; MACs (the old way) and anything else are ignored.
  const ignoredControllers = out.controllers.filter((c) => {
    const kind = entryKind(c);
    return kind === "mac" || kind === "invalid";
  });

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
      <p className="hint">The interface on the lighting network; multicast leaves through it.</p>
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
          <span>Straight to each PixLite</span>
        </button>
      </div>
      <p className="hint">
        Multicast suits an IGMP-snooping switch; unicast keeps lighting traffic off other ports
        and needs no IGMP at all. Unicast finds the PixLites by itself and reads which
        universes each one is set up to receive, so there is nothing to enter.
      </p>
      <label className="field-col">
        <span>
          Pinned controllers (optional) — an IP per line, in spoke order (controller N
          drives {out.strings_per_controller} spokes, N×{out.strings_per_controller}…N×
          {out.strings_per_controller}+{Math.max(1, out.strings_per_controller) - 1})
        </span>
        <textarea
          // Remount when another client changes the list.
          key={out.controllers.join("\n")}
          rows={4}
          defaultValue={out.controllers.join("\n")}
          onBlur={(e) => commit({ controllers: parseControllerList(e.target.value) })}
          placeholder={"Empty: every spoke is routed automatically"}
        />
      </label>
      <p className="hint">
        Leave this empty. An IP on line N sends controller N's spokes to that address no
        matter what, for a box Empyrean cannot read; blank lines are automatic. Diagnose →
        Where sACN goes shows every box found and what it receives.
      </p>
      <p className="hint">
        Universe map: spoke 0 = {addr(out.start_universe, 1)} → {spokeEnd(0)}, spoke{" "}
        {spokes - 1} ends at {spokeEnd(spokes - 1)} · {dataUniverses} universes per spoke
        {stride > dataUniverses ? `, ${stride - dataUniverses} reserved` : ", packed"} ·{" "}
        {spokes * dataUniverses} total.
      </p>
      <details className="settings-advanced">
        <summary>Advanced: source name, timing, priority, and universes</summary>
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
          Set universes/spoke to reserve room a controller patch already allocates — the
          rig's PixLites are mapped 6 per spoke with every other output wired, so the second
          half of each block waits for the doubling.
        </p>
        <p className="hint">
          Counting conventions, because they differ on purpose: <strong>spokes and pixels are
          0-based</strong> (spoke 0 … spoke {spokes - 1}, pixel 0 = the OUTER end), matching the
          Diagnose tab and the engine's own indexing. <strong>Universes and channels are 1-based</strong>,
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
      </details>
      {ignoredControllers.length > 0 && (
        <p className="warn">
          Ignored, not an IP address (those controllers' spokes are routed automatically):{" "}
          {ignoredControllers.join(", ")}
        </p>
      )}
    </section>
  );
}

export function GeometryPanel({ config }: { config: AppConfig }) {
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

/** Networked redundancy: a second Gate instance on the LAN can follow this
 *  one and — opt-in on both ends — take over sACN transmission if it dies.
 *  One role choice shows only the fields that role uses. */
type RedundancyRole = "standalone" | "leader" | "spare";

const REDUNDANCY_ROLES: { id: RedundancyRole; label: string; note: string }[] = [
  { id: "standalone", label: "Standalone", note: "No backup" },
  { id: "leader", label: "Show machine", note: "Live output; allows a spare" },
  { id: "spare", label: "Spare", note: "Silent standby; takes over if lost" },
];

export function RedundancyPanel({ config }: { config: AppConfig }) {
  const { client, status } = useGate();
  const p = config.peer;
  const peer = status?.peer;
  const commit = (patch: Partial<AppConfig["peer"]>) =>
    client.setConfig({ ...config, peer: { ...p, ...patch } });
  const following = p.follow.trim().length > 0;
  const configured: RedundancyRole = following ? "spare" : p.allow_backup ? "leader" : "standalone";
  // "Spare" is a choice before it is a config: it has no leader address yet.
  const [picked, setPicked] = useState<RedundancyRole | null>(null);
  const role = picked ?? configured;

  const choose = (next: RedundancyRole) => {
    setPicked(next === "spare" && !following ? "spare" : null);
    if (next === "standalone") commit({ allow_backup: false, follow: "", act_as_backup: false });
    if (next === "leader") commit({ allow_backup: true, follow: "", act_as_backup: false });
    if (next === "spare") commit({ allow_backup: false });
  };

  return (
    <section className="panel">
      <h2>Redundancy</h2>
      <p className="hint">
        A spare mirrors this machine silently and, if both allow it, takes over sACN output
        if this one goes down. The rig sees one uninterrupted source.
      </p>
      {peer && peer.role !== "" && (
        <p className={peer.split_brain || peer.transmitting ? "warn" : "hint"} role="status">
          {peer.detail}
          {peer.connected && peer.peer_name ? ` (${peer.peer_name}` : ""}
          {peer.connected && peer.peer_version ? ` · v${peer.peer_version})` : peer.connected && peer.peer_name ? ")" : ""}
        </p>
      )}
      <div className="output-mode three" role="radiogroup" aria-label="This machine's redundancy role">
        {REDUNDANCY_ROLES.map((r) => (
          <button
            key={r.id}
            type="button"
            role="radio"
            aria-checked={role === r.id}
            className={role === r.id ? "active" : ""}
            onClick={() => choose(r.id)}
          >
            {r.label}
            <span>{r.note}</span>
          </button>
        ))}
      </div>
      {role === "leader" && (
        <p className="hint">
          A spare that follows this machine with its join token stands by, and takes over if
          this machine stops answering.
        </p>
      )}
      {role === "spare" && (
        <>
          <label className="field-row">
            <span>Follow leader at</span>
            <input
              defaultValue={p.follow}
              key={`follow-${p.follow}`}
              placeholder="host or host:port"
              onBlur={(e) => {
                const follow = e.target.value.trim();
                if (follow) setPicked(null);
                commit({ follow });
              }}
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
            Take over transmission if the leader dies (the leader must allow it too)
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
            While following, this machine mirrors the leader's show settings; its machine-local
            settings (network interface, audio devices, tokens) stay its own. A leader that is
            unreachable but still transmitting is never preempted. On a unicast-only rig that
            wire check hears nothing, so the watchdog alone decides — give it margin.
          </p>
        </>
      )}
    </section>
  );
}
