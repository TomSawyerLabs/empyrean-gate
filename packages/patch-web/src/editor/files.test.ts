import { describe, expect, test } from "bun:test";
import { exportPatch, parsePatchFile } from "./files";
import { defaultCode, type PatchDoc } from "../types";

describe("parsePatchFile", () => {
  test("keeps a Code node's ports and body", () => {
    const doc: PatchDoc = {
      format: 5,
      id: "p",
      name: "Code",
      description: "",
      nodes: [{ id: "c", kind: "code", name: "", params: { twist: 2 }, pos: [0, 0], code: defaultCode() }],
      edges: [],
      exposed: [],
    };
    const back = parsePatchFile(exportPatch(doc));
    expect(back.nodes[0]!.code).toEqual(defaultCode());
    expect(back).toEqual(doc);
  });

  test("keeps a Note's text, a minimized node and a Blend's layers", () => {
    const doc: PatchDoc = {
      format: 5,
      id: "p",
      name: "Layers",
      description: "",
      nodes: [
        { id: "t", kind: "note", name: "", params: {}, pos: [0, 0], text: "hello" },
        { id: "b", kind: "blend", name: "", params: {}, pos: [1, 2], collapsed: true, layers: 3 },
      ],
      edges: [],
      exposed: [],
    };
    expect(parsePatchFile(exportPatch(doc))).toEqual(doc);
  });

  test("keeps a knob's drift and the patch's walk speed", () => {
    const doc: PatchDoc = {
      format: 5,
      id: "p",
      name: "Drift",
      description: "",
      nodes: [{ id: "bow", kind: "rainbow", name: "", params: {}, pos: [0, 0] }],
      edges: [],
      exposed: [{ node: "bow", param: "turns", label: "Turns", drift: 0.4 }],
      walk_speed: 0.25,
    };
    expect(parsePatchFile(exportPatch(doc))).toEqual(doc);
  });
});
