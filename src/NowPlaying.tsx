// The top bar's "now playing" chip (plans/now-playing-patch.md): what the array
// shows right now, on every tab — a game, a node-graph patch, or the layer
// stack. For a patch it opens a card to jump to it in the editor or fork it:
// the copy goes on air in its place, carrying on from its timers and phases,
// so edits to the copy are live and the original stays as it was.

import { useEffect, useState } from "react";
import QuickPopover, { type PopoverAnchor } from "./QuickPopover";
import { SCENE_PRESETS } from "./scenes";
import { useGate } from "./state";
import type { AppConfig, RuntimeStatus, SavedStack } from "./types";
import type { GateClient } from "./ws";

// What is on air is what gets named: layers switched off (the default stack
// ships a shelf of them) don't stop a stack from being "Original Gate".
export const stackSignature = (layers: SavedStack["layers"]) =>
  JSON.stringify(layers.filter((layer) => layer.enabled));

/** The saved stack or scene study the layer stack on air matches, if any. */
export function stackName(config: AppConfig): string | null {
  const on = stackSignature(config.layers);
  return (
    (config.saved_stacks ?? []).find((s) => stackSignature(s.layers) === on)?.name ??
    SCENE_PRESETS.find((s) => stackSignature(s.layers) === on)?.name ??
    null
  );
}

/** The backend accepts patch edits only from the Gate machine itself. */
export function canEditPatches(client: GateClient): boolean {
  return client.httpBase.startsWith("http://127.0.0.1") || client.httpBase.startsWith("http://localhost");
}

type OnAir =
  | { kind: "game"; label: string }
  | { kind: "patch"; id: string; label: string; broken: boolean }
  | { kind: "layers"; label: string };

function onAir(config: AppConfig, status: RuntimeStatus | null, patchName: string | undefined): OnAir {
  if (status?.game.active) return { kind: "game", label: status.game.summary || status.game.active };
  if (config.active_patch) {
    return {
      kind: "patch",
      id: config.active_patch,
      label: patchName ?? "Patch",
      broken: Boolean(status?.patch_error),
    };
  }
  const enabled = config.layers.filter((l) => l.enabled).length;
  const name =
    (status?.show.enabled && status.show.scene_name) ||
    stackName(config) ||
    `${enabled} layer${enabled === 1 ? "" : "s"}`;
  return { kind: "layers", label: name };
}

const MARK: Record<OnAir["kind"], string> = { game: "🎮", patch: "◆", layers: "▤" };
const WHAT: Record<OnAir["kind"], string> = { game: "Game", patch: "Patch", layers: "Layers" };

export function NowPlayingChip({
  onOpenTab,
  onOpenPatch,
}: {
  onOpenTab: (tab: "games") => void;
  onOpenPatch: (id: string) => void;
}) {
  const { client, config, status, connected, admin } = useGate();
  const [names, setNames] = useState<Map<string, string>>(new Map());
  const [card, setCard] = useState<PopoverAnchor | null>(null);
  const [forking, setForking] = useState(false);
  const active = config?.active_patch ?? null;

  useEffect(() => {
    if (!connected || !active) return;
    const off = client.onMessage((msg) => {
      if (msg.type === "patches") setNames(new Map(msg.patches.map((p) => [p.id, p.name])));
      else if (msg.type === "patch_forked" || msg.type === "error") setForking(false);
    });
    if (!names.has(active)) client.patchList();
    return off;
    // The list is only re-requested when the active id is one we cannot name.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, connected, active]);

  if (!config) return null;
  const now = onAir(config, status, active ? names.get(active) : undefined);
  const broken = now.kind === "patch" && now.broken;
  const body = (
    <>
      <span className="now-chip-what">
        <span className="patch-chip-mark">{MARK[now.kind]}</span> {WHAT[now.kind]}
      </span>{" "}
      {now.label}
      {broken && <span className="patch-chip-state">fallback</span>}
    </>
  );
  const className = `patch-chip now-chip ${now.kind} ${broken ? "broken" : ""}`;
  const ariaLabel = `Now playing: ${WHAT[now.kind]}, ${now.label}`;

  if (!admin || now.kind === "layers") {
    return (
      <span className={className} aria-label={ariaLabel}>
        {body}
      </span>
    );
  }
  if (now.kind === "game") {
    return (
      <button className={className} aria-label={`${ariaLabel}. Open the Games tab`} onClick={() => onOpenTab("games")}>
        {body}
      </button>
    );
  }
  const editable = canEditPatches(client);
  return (
    <>
      <button
        className={className}
        aria-label={`${ariaLabel}. Open or fork it`}
        aria-expanded={card !== null}
        onClick={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setCard({ x: r.left, y: r.bottom + 4 });
        }}
      >
        {body}
      </button>
      {card && (
        <QuickPopover anchor={card} onClose={() => setCard(null)} label="Patch on air" className="now-card">
          <p className="now-card-title">
            <span className="patch-chip-mark">◆</span> {now.label}
          </p>
          {broken && <p className="hint">Its last change failed to build, so the version before it is still playing.</p>}
          <div className="now-card-actions">
            <button
              onClick={() => {
                setCard(null);
                onOpenPatch(now.id);
              }}
            >
              Open in editor
            </button>
            {editable && (
              <button
                className="primary"
                disabled={forking || broken}
                onClick={() => {
                  setForking(true);
                  setCard(null);
                  client.patchFork(now.id, true);
                }}
              >
                {forking ? "Forking…" : "⑂ Fork & edit live"}
              </button>
            )}
          </div>
          <p className="hint">
            {editable
              ? "Fork puts a copy on air in its place, without a jump, and opens it: your edits show live, the original stays as it was."
              : "Forking and editing work on the Gate machine."}
          </p>
        </QuickPopover>
      )}
    </>
  );
}
