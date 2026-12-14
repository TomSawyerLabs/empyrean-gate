// Small edits to a patch, for an agent that should not have to resend the
// whole document to turn one knob: the operations' types. Applying them is
// the patch core's (`core.applyOps`, crate `agent::ops`), which every host
// shares; laying the graph out afterwards is the editor's (`arranged`).

import { arrangeDoc } from "../editor/arrange";
import type { CodeDef, PatchDoc, PatchPortRef } from "../types";

/** A port as `{ node, port }` or as the string `"node.port"`. */
export type PortRef = PatchPortRef | string;

export type PatchOp =
  | {
      op: "add_node";
      /** Default: the next free `n<k>`. */
      id?: string;
      kind: string;
      name?: string;
      params?: Record<string, number>;
      /** A Code node's ports and body. */
      code?: CodeDef;
      /** A Sub-patch node's document. */
      sub?: PatchDoc;
      /** A Blend's number of layers (default 1). */
      layers?: number;
      /** Default: placed right of the graph (or use `arrange`). */
      pos?: [number, number];
    }
  | { op: "remove_node"; node: string }
  /** A Blend's number of layers; fewer drops the top ones, wires and all. */
  | { op: "set_layers"; node: string; layers: number }
  | {
      op: "set_params";
      node: string;
      /** Knob values by param name; null returns a knob to its default. */
      params: Record<string, number | null>;
    }
  | { op: "set_code"; node: string; code: Partial<CodeDef> }
  | { op: "rename_node"; node: string; name: string }
  | {
      op: "connect";
      from: PortRef;
      to: PortRef;
    }
  | { op: "disconnect"; to: PortRef; from?: PortRef }
  | { op: "set_info"; name?: string; description?: string }
  | { op: "expose"; node: string; param: string; label?: string; drift?: number }
  | { op: "unexpose"; node: string; param: string };

/** `doc` laid out left to right by its wires. */
export function arranged(doc: PatchDoc): PatchDoc {
  const at = arrangeDoc(doc);
  return { ...doc, nodes: doc.nodes.map((n) => ({ ...n, pos: at.get(n.id) ?? n.pos })) };
}
