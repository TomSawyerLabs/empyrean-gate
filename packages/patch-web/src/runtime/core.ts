// The patch core (crates/empyrean-patch-wasm), loaded once. Everything that
// knows a document rule or a GPU layout is in there; this file only parses
// its JSON answers into types.

import init, * as wasm from "../../wasm/patch.js";
import type { CodeReference, PatchDoc, PatchGroup, PatchNodeType, PatchShapeDef } from "../types";

export type { PatchSim, PreparedPatch } from "../../wasm/patch.js";

export interface Limits {
  patchFormat: number;
  maxNodes: number;
  maxEdges: number;
  maxEffects: number;
  maxDabs: number;
  audioSources: number;
  scopeWave: number;
  scopeSpectrum: number;
  scopeFloats: number;
  maxSlabFloats: number;
  maxPreviewNodes: number;
  miniPixels: number;
  globalsBytes: number;
  audioBytes: number;
  effectBytes: number;
  dabBytes: number;
  djEvents: number;
  maxTouches: number;
  touchBytes: number;
  maxImages: number;
  imageSize: number;
  mediaBufferBytes: number;
  maxMediaBytes: number;
}

/** A palette group's name and purpose (the crate's `registry::Group`). */
export interface GroupInfo {
  id: PatchGroup;
  label: string;
  blurb: string;
}

/** What changes in the agent guide from one host to the next. */
export interface GuideOptions {
  /** How the reader reaches the tools, in one paragraph of markdown (the
   * playground: WebMCP and `window.empyrean`; the CLI: its MCP server). */
  access?: string;
  /** Where the playground is, for links. */
  playground?: string;
  /** Leave out the node reference (for a short overview). */
  brief?: boolean;
}

/** A node type in brief, as an agent lists them. */
/** What a frame looks like, in numbers: enough for an agent that cannot see
 * the picture to tell black from lit, one color from many, still from moving
 * (compare two frames). */
export interface FrameStats {
  /** Share of LEDs visibly lit (brightest channel over 4%). */
  lit: number;
  /** Mean brightness over all LEDs, 0..1 (brightest channel). */
  mean: number;
  /** Brightest LED, 0..1. */
  peak: number;
  /** Hues of the lit LEDs, biggest share first (at most four), from a
   * twelve-bin histogram; `hue` 0..1 (0 red, 1/3 green, 2/3 blue). Unsaturated
   * light counts as `white`. */
  colors: { name: string; hue: number | null; share: number }[];
  /** Mean brightness per ring band, outer edge first (eight bands). */
  radial: number[];
  /** Mean brightness per eighth of the circle, from spoke 0 (bottom)
   * counter-clockwise. */
  angular: number[];
}

export interface NodeSummary {
  kind: string;
  label: string;
  category: PatchNodeType["category"];
  group: PatchGroup;
  description: string;
  /** `name:shape`. */
  inputs: string[];
  outputs: string[];
  params: string[];
}

/** A tool every host offers its agents (crate `agent::tools`). */
export interface AgentToolDef {
  name: string;
  title: string;
  description: string;
  input_schema: Record<string, unknown>;
  /** Changes nothing. */
  read_only: boolean;
}

export interface PatchCore {
  registry: PatchNodeType[];
  /** What a Code node body may use (helpers, structs, globals, CPU builtins). */
  codeReference: CodeReference;
  /** The wire shapes, what flows on each and what each input accepts. */
  shapes: PatchShapeDef[];
  /** JSON Schema (2020-12) of a patch document, from the Rust types. */
  schema: Record<string, unknown>;
  /** "Convert to Code": node `id` of `doc` as a Code node, same wires and
   * knobs, a body that reproduces it. Throws when the kind cannot be. */
  convertToCode(doc: PatchDoc, id: string): PatchDoc;
  presets: PatchDoc[];
  limits: Limits;
  /** Effect kinds by wire name, in GPU-id order. */
  effectKinds: string[];
  /** Upgrade an older patch document to the current format (adds the wiring
   * format 1's Output implied). Run it where documents come in. */
  migrate(doc: PatchDoc): PatchDoc;
  /** The gate's own pre-flight check: `[]` when the patch can run. */
  validate(doc: PatchDoc): string[];
  /** The palette groups, in order. */
  groups: GroupInfo[];
  /** Every node type in brief, in registry order. */
  nodeSummaries: NodeSummary[];
  /** The tools every host offers its agents, in order. */
  agentTools: AgentToolDef[];
  /** The guide an agent reads first, as markdown. */
  agentGuide(options?: GuideOptions): string;
  /** `doc` with the edit operations applied (see `agent/edit.ts`); throws
   * `op <n> (<name>): <reason>` on the first that cannot apply. */
  applyOps(doc: PatchDoc, ops: unknown): PatchDoc;
  /** `doc` with each picture replaced by `kept:<n> bytes`. */
  withoutMedia(doc: PatchDoc): PatchDoc;
  /** `doc` with the pictures `withoutMedia` left out put back from `open`. */
  restoreMedia(doc: PatchDoc, open: PatchDoc | null): PatchDoc;
  /** What one frame (`spokes` × `pixels` RGB, spoke-major) looks like, in numbers. */
  frameStats(rgb: Uint8Array, spokes: number, pixels: number): FrameStats;
  /** Compile a patch for an array of `spokes` × `pixels`; throws the
   * validation/codegen message when it cannot run. */
  createSim(doc: PatchDoc, spokes: number, pixels: number, innerOverOuter: number): wasm.PatchSim;
}

let loading: Promise<PatchCore> | null = null;

/** Load (once) and return the patch core. In a browser the wasm is fetched
 * next to this module; where `fetch` cannot read files (Node, Bun), pass the
 * bytes of `wasm/patch_bg.wasm`. */
export function loadPatchCore(wasmBytes?: BufferSource): Promise<PatchCore> {
  loading ??= init(wasmBytes ? { module_or_path: wasmBytes } : undefined).then(() => ({
    registry: JSON.parse(wasm.registry()) as PatchNodeType[],
    codeReference: JSON.parse(wasm.codeReference()) as CodeReference,
    shapes: JSON.parse(wasm.shapes()) as PatchShapeDef[],
    schema: JSON.parse(wasm.schema()) as Record<string, unknown>,
    convertToCode(doc, id) {
      return JSON.parse(wasm.convertToCode(JSON.stringify(doc), id)) as PatchDoc;
    },
    presets: JSON.parse(wasm.presets()) as PatchDoc[],
    limits: JSON.parse(wasm.limits()) as Limits,
    effectKinds: JSON.parse(wasm.effect_kinds()) as string[],
    migrate(doc: PatchDoc) {
      return JSON.parse(wasm.migrate(JSON.stringify(doc))) as PatchDoc;
    },
    validate(doc: PatchDoc) {
      const r = JSON.parse(wasm.validate(JSON.stringify(doc))) as {
        ok: boolean;
        errors?: string[];
      };
      return r.ok ? [] : (r.errors ?? ["invalid patch"]);
    },
    createSim(doc, spokes, pixels, innerOverOuter) {
      return new wasm.PatchSim(JSON.stringify(doc), spokes, pixels, innerOverOuter);
    },
    groups: JSON.parse(wasm.groups()) as GroupInfo[],
    nodeSummaries: JSON.parse(wasm.nodeSummaries()) as NodeSummary[],
    agentTools: JSON.parse(wasm.agentTools()) as AgentToolDef[],
    agentGuide(options = {}) {
      return wasm.agentGuide(JSON.stringify(options));
    },
    applyOps(doc, ops) {
      return JSON.parse(wasm.applyOps(JSON.stringify(doc), JSON.stringify(ops))) as PatchDoc;
    },
    withoutMedia(doc) {
      return JSON.parse(wasm.withoutMedia(JSON.stringify(doc))) as PatchDoc;
    },
    restoreMedia(doc, open) {
      return JSON.parse(wasm.restoreMedia(JSON.stringify(doc), open ? JSON.stringify(open) : "")) as PatchDoc;
    },
    frameStats(rgb, spokes, pixels) {
      return JSON.parse(wasm.frameStats(rgb, spokes, pixels)) as FrameStats;
    },
  }));
  return loading;
}
