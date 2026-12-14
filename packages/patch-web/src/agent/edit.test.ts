import { describe, expect, test } from "bun:test";
import type { PatchDoc } from "../types";
import { arranged } from "./edit";
import { hasPatchLink, patchLink, readPatchLink } from "./link";

function doc(): PatchDoc {
  return {
    format: 5,
    id: "p1",
    name: "Test",
    description: "",
    nodes: [
      { id: "bow", kind: "rainbow", name: "", params: { speed: 0.5 }, pos: [0, 0] },
      { id: "out", kind: "output", name: "", params: {}, pos: [300, 0] },
    ],
    edges: [{ from: { node: "bow", port: "out" }, to: { node: "out", port: "in" } }],
    exposed: [{ node: "bow", param: "speed", label: "Speed" }],
  };
}

describe("arranged", () => {
  test("lays the graph out left to right", () => {
    const next = arranged(doc());
    expect(next.nodes[0]!.pos[0]).toBeLessThan(next.nodes[1]!.pos[0]);
  });
});

describe("patch links", () => {
  test("a compressed link round-trips and opens as a new patch", async () => {
    const url = await patchLink(doc(), "https://example.org/playground#old");
    expect(url.startsWith("https://example.org/playground#patch=z")).toBe(true);
    expect(hasPatchLink(url)).toBe(true);
    expect(await readPatchLink(url)).toEqual({ ...doc(), id: "" });
  });

  test("plain JSON works, percent-encoded or not, after other fragment params", async () => {
    const json = JSON.stringify({ ...doc(), description: "a & b" });
    expect((await readPatchLink(`#patch=${encodeURIComponent(json)}`))?.description).toBe("a & b");
    expect((await readPatchLink(`#x=1&patch=${json}`))?.name).toBe("Test");
  });

  test("no patch is null; a damaged one says so", async () => {
    expect(await readPatchLink("https://example.org/playground")).toBeNull();
    expect(hasPatchLink("#other=1")).toBe(false);
    await expect(readPatchLink("#patch=zAAAA")).rejects.toThrow("damaged");
    await expect(readPatchLink("#patch=%7Bnope")).rejects.toThrow("not JSON");
  });
});
