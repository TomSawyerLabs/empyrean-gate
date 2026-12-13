// The Patch tab: the shared node-graph editor (packages/patch-web) wired to this
// gate. Editing is only possible from the Gate machine itself — the backend
// refuses mutations from non-loopback connections — so remote clients get a
// read-only view of the graph.

import { useEffect, useMemo, useRef, useState } from "react";
import {
  openPatchFromDisk,
  PatchEditor,
  savePatchToDisk,
  type GlobalControl,
  type PatchDoc,
  type PatchEditorHandle,
  type CodeReference,
  type PatchNodeType,
  type PatchStatus,
  type PatchStore,
} from "@empyrean-gate/patch-web/editor";
import { getMiniHub } from "./miniPreview";
import { canEditPatches } from "./NowPlaying";
import { SubmissionsDrawer } from "./PatchSubmissions";
import { describeSlowFrame, hitchesNow, slowFrame } from "./frameTiming";
import { useGate, useThrottled } from "./state";
import type { GateClient } from "./ws";

/** The gate's patch store, over the WebSocket protocol. */
function gateStore(client: GateClient): PatchStore {
  return {
    list: () => client.patchList(),
    get: (id) => client.patchGet(id),
    save: (doc) => client.patchSave(doc),
    remove: (id) => client.patchDelete(id),
    activate: (id) => client.patchActivate(id),
    subscribe: (listener) =>
      client.onMessage((msg) => {
        if (msg.type === "patches") listener({ type: "patches", patches: msg.patches });
        else if (msg.type === "patch") listener({ type: "patch", patch: msg.patch });
        else if (msg.type === "patch_param_changed") {
          listener({ type: "param", node: msg.node, param: msg.param, value: msg.value });
        }
      }),
  };
}

/** `request`: a patch to land on (the now-playing chip, a fork just made),
 *  even when the editor already has another one open. */
export default function Patch({ request }: { request: { id: string; n: number } | null }) {
  const { client, config, status, connected } = useGate();
  const editor = useRef<PatchEditorHandle>(null);
  // The first request is where the editor opens; later ones move it.
  const [initialLocation] = useState(() => (request ? { patch: request.id, path: [] } : null));
  const firstRequest = useRef(request?.n);
  useEffect(() => {
    if (!request || request.n === firstRequest.current) return;
    editor.current?.navigate({ patch: request.id, path: [] });
  }, [request]);
  const store = useMemo(() => gateStore(client), [client]);
  const [registry, setRegistry] = useState<PatchNodeType[] | null>(null);
  const [presets, setPresets] = useState<PatchDoc[]>([]);
  // What a Code node body may use (the editor's completion and hover docs).
  const [codeReference, setCodeReference] = useState<CodeReference | null>(null);
  const [importError, setImportError] = useState<string | null>(null);
  // The playground's queue (empyreangate.org), as a drawer beside the editor.
  // Opening a submission goes through the editor's own `open`, which the
  // toolbar hook hands us on each render.
  const [showSubmissions, setShowSubmissions] = useState(false);
  const openInEditor = useRef<(doc: PatchDoc, asNew?: boolean) => void>(() => {});

  // Editing works only where the backend will accept it: loopback connections.
  const canEdit = canEditPatches(client);

  // Palette (from the backend registry) and presets, once connected.
  useEffect(() => {
    if (!connected) return;
    let stale = false;
    void fetch(`${client.httpBase}/patch/registry`)
      .then((r) => r.json())
      .then((types: PatchNodeType[]) => {
        if (!stale) setRegistry(types);
      })
      .catch(() => {});
    void fetch(`${client.httpBase}/patch/presets`)
      .then((r) => r.json())
      .then((docs: PatchDoc[]) => {
        if (!stale) setPresets(docs);
      })
      .catch(() => {});
    void fetch(`${client.httpBase}/patch/code-reference`)
      .then((r) => r.json())
      .then((ref: CodeReference) => {
        if (!stale) setCodeReference(ref);
      })
      .catch(() => {});
    return () => {
      stale = true;
    };
  }, [connected, client]);

  // The engine publishes its status from the render loop (~2 Hz): each one
  // is a beat of the editor's status dot, so the dot stops if the engine does.
  const [beat, setBeat] = useState(0);
  useEffect(() => {
    if (status) setBeat((b) => b + 1);
  }, [status]);
  const patchStatus: PatchStatus | null = status
    ? {
        active: status.patch_active,
        error: status.patch_error ?? null,
        beat,
        details: [
          ["Frame rate", `${Math.round(status.engine_fps)} fps`],
          ["Frame time", `${status.frame_time_ms.toFixed(1)} ms`],
          ["Render load", `${status.load_history.at(-1) ?? 0}%`],
          ["Hitches", `${hitchesNow(status)} in the last second`],
          ["Slowest frame", slowFrame(status) ? describeSlowFrame(slowFrame(status)!) : "on time"],
          ["GPU", status.gpu_name || "unknown"],
        ],
        note: "Measured by the gate's render engine.",
      }
    : null;

  // The gate's master brightness and speed, as a card in the editor's canvas.
  // They are the Live tab's sliders, so any client may move them (the graph
  // itself stays read-only off the Gate machine). Local state keeps a drag
  // smooth; the echoed config is taken back once the hand is still.
  const [brightness, setBrightness] = useState(1);
  const [speed, setSpeed] = useState(1);
  const lastSet = useRef(0);
  const remoteBrightness = config?.render.master_brightness ?? 1;
  const remoteSpeed = config?.render.master_speed ?? 1;
  useEffect(() => {
    if (Date.now() - lastSet.current < 400) return;
    setBrightness(remoteBrightness);
    setSpeed(remoteSpeed);
  }, [remoteBrightness, remoteSpeed]);
  const sendMaster = useThrottled((v: { brightness?: number; speed?: number }) =>
    client.setMaster(v),
  );
  // Frozen views are this tab's: leaving it lets them run again (the Live
  // tab's layer thumbnails share the hub).
  useEffect(() => () => getMiniHub(client).play(), [client]);

  const globals: GlobalControl[] = [
    {
      name: "brightness",
      label: "Brightness",
      value: brightness,
      min: 0,
      max: 1,
      format: (v) => `${Math.round(v * 100)}%`,
      onChange: (v) => {
        lastSet.current = Date.now();
        setBrightness(v);
        sendMaster({ brightness: v });
      },
    },
    {
      name: "speed",
      label: "Speed",
      value: speed,
      min: 0,
      max: 4,
      step: 0.05,
      format: (v) => `${v.toFixed(2)}×`,
      onChange: (v) => {
        lastSet.current = Date.now();
        setSpeed(v);
        sendMaster({ speed: v });
      },
    },
  ];

  return (
    <>
    <PatchEditor
      store={store}
      registry={registry}
      presets={presets}
      codeReference={codeReference}
      convertToCode={async (doc, node) => {
        const r = await fetch(`${client.httpBase}/patch/convert-to-code`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ patch: doc, node }),
        });
        const json = (await r.json()) as PatchDoc | { error: string };
        if (!r.ok || "error" in json) throw new Error("error" in json ? json.error : "conversion failed");
        return json;
      }}
      ready={connected}
      editorRef={editor}
      initialLocation={initialLocation}
      activeId={config?.active_patch ?? null}
      status={patchStatus}
      canEdit={canEdit}
      readOnlyHint="read-only — edit on the Gate machine"
      minis={getMiniHub(client)}
      transport={getMiniHub(client)}
      globals={globals}
      globalsNote="The Live tab's master brightness and speed, outside the patch: speed scales every Time node and phase, brightness scales the Output. To react to them, add a Gate globals node."
      nodeExtras={(node) =>
        node.kind === "video_in" ? (
          <p className="hint">
            Shows the gate's live video: whatever the Media tab is playing. For a fixed
            picture, use a Still image node, which carries its own image.
          </p>
        ) : null
      }
      toolbarExtra={({ doc, open }) => (
        <>
          {canEdit && (
            <button
              type="button"
              className={showSubmissions ? "active" : undefined}
              title="Patterns people sent from the playground on empyreangate.org"
              onClick={() => {
                openInEditor.current = open;
                setShowSubmissions((v) => !v);
              }}
            >
              Submissions…
            </button>
          )}
          {canEdit && (
            <button
              title="Open a patch file (for example one saved from the empyreangate.org playground) as a new patch"
              onClick={() => {
                setImportError(null);
                openPatchFromDisk()
                  .then(async (d) => {
                    if (!d) return;
                    // Upgrade an older file first, so the editor shows exactly
                    // what will be stored and rendered.
                    const res = await fetch(`${client.httpBase}/patch/migrate`, {
                      method: "POST",
                      headers: { "content-type": "application/json" },
                      body: JSON.stringify(d),
                    });
                    if (!res.ok) throw new Error(`The gate could not read that patch (${res.status}).`);
                    open((await res.json()) as PatchDoc, true);
                  })
                  .catch((e: unknown) => setImportError(e instanceof Error ? e.message : String(e)));
              }}
            >
              Import…
            </button>
          )}
          {canEdit && doc?.id && (
            <button
              aria-label={
                doc.id === config?.active_patch
                  ? "Fork: put a copy on air in this one's place and open it"
                  : "Fork: make a copy of this patch and open it"
              }
              onClick={() => client.patchFork(doc.id, doc.id === config?.active_patch)}
            >
              ⑂ Fork
            </button>
          )}
          {doc && (
            <button
              title="Save this patch to a file"
              onClick={() => void savePatchToDisk(doc).catch(() => {})}
            >
              Export…
            </button>
          )}
          {importError && <span className="patch-status error">⚠ {importError}</span>}
        </>
      )}
    />
    {showSubmissions && canEdit && (
      <SubmissionsDrawer
        client={client}
        onOpen={(doc) => openInEditor.current(doc, true)}
        onClose={() => setShowSubmissions(false)}
      />
    )}
    </>
  );
}
