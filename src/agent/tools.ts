// The agent API as tool definitions: names, descriptions and JSON-Schema
// inputs an agent reads, and handlers that answer in MCP's result shape
// (`{ content: [...] }`). The same list is registered with the browser
// (WebMCP, `registerWebMcp`) and served over stdio by the command line's
// MCP server, so a tool means the same thing wherever an agent meets it.

import { toBase64 } from "../runtime/ring";
import type { PatchApi } from "./api";
import type { PatchOp } from "./edit";

export type ToolContent = { type: "text"; text: string } | { type: "image"; data: string; mimeType: string };

export interface ToolResult {
  content: ToolContent[];
  isError?: boolean;
}

export interface AgentTool {
  name: string;
  title: string;
  description: string;
  inputSchema: Record<string, unknown>;
  annotations?: {
    /** Changes nothing. */
    readOnlyHint?: boolean;
    /** Has an effect outside the page (none of ours do; Submit stays human). */
    consequentialHint?: boolean;
  };
  execute(input: Record<string, unknown>): Promise<ToolResult>;
}

const text = (value: unknown): ToolResult => ({
  content: [{ type: "text", text: typeof value === "string" ? value : JSON.stringify(value, null, 2) }],
});

type Execute = AgentTool["execute"];

/** What each shared tool does on this host (its name, description and
 * schema are the core's: `core.agentTools`, crate `agent::tools`). */
function executors(api: PatchApi): Partial<Record<string, Execute>> {
  return {
    get_guide: async (i) => text(i.brief ? api.guide({ brief: true }) : api.guide()),
    list_node_types: async (i) =>
      text(api.nodeTypes(typeof i.group === "string" ? i.group : typeof i.category === "string" ? i.category : undefined)),
    describe_node_types: async (i) => text(api.describe(asStrings(i.kinds))),
    list_presets: async () => text(api.presets()),
    get_preset: async (i) => text(api.preset(String(i.name))),
    open_preset: async (i) => text(await api.openPreset(String(i.name))),
    get_patch: async (i) => text(api.getPatch(i.include_media === true) ?? "No patch is open."),
    validate_patch: async (i) => text(api.validate(asPatch(i.patch))),
    set_patch: async (i) =>
      text(await api.setPatch(asPatch(i.patch), { asNew: i.as_new === true, arrange: i.arrange === true })),
    edit_patch: async (i) => text(await api.edit(i.ops as PatchOp[], { arrange: i.arrange === true })),
    ...(api.canSnapshot
      ? {
          snapshot: async (i) => {
            const shot = await api.snapshot({
              frames: num(i.frames) ?? 4,
              interval: num(i.interval),
              warmup: num(i.warmup),
              restart: i.restart === true,
              size: num(i.size),
              sheet: i.sheet !== false,
            });
            return {
              content: [
                { type: "text", text: JSON.stringify({ layout: shot.layout, frames: shot.frames }, null, 2) },
                ...shot.images.map((png) => ({ type: "image" as const, data: toBase64(png), mimeType: "image/png" })),
              ],
            };
          },
        }
      : {}),
    ...(api.canLink ? { share_link: async (i) => text(await api.link(i.patch ? asPatch(i.patch) : undefined)) } : {}),
  } satisfies Record<string, Execute>;
}

/** Every shared tool this host can run (`snapshot` only where something
 * renders, `share_link` only where there is a playground), plus a host's
 * own `extra`. */
export function patchTools(api: PatchApi, extra: AgentTool[] = []): AgentTool[] {
  const run = executors(api);
  const tools: AgentTool[] = api.core.agentTools.flatMap((t) => {
    const execute = run[t.name];
    return execute
      ? [
          {
            name: t.name,
            title: t.title,
            description: t.description,
            inputSchema: t.input_schema,
            ...(t.read_only ? { annotations: { readOnlyHint: true } } : {}),
            execute,
          },
        ]
      : [];
  });
  return [...tools, ...extra].map((t) => ({ ...t, execute: guarded(t.execute) }));
}

/** Errors become a tool result the agent can read, not an exception. */
function guarded(run: AgentTool["execute"]): AgentTool["execute"] {
  return async (input) => {
    try {
      return await run(input && typeof input === "object" ? input : {});
    } catch (e) {
      return { content: [{ type: "text", text: e instanceof Error ? e.message : String(e) }], isError: true };
    }
  };
}

function asStrings(v: unknown): string[] {
  if (!Array.isArray(v)) throw new Error("expected a list of strings");
  return v.map(String);
}

function asPatch(v: unknown) {
  if (typeof v === "string") v = JSON.parse(v);
  if (!v || typeof v !== "object" || Array.isArray(v)) throw new Error("patch must be a patch document (an object)");
  return v as Parameters<PatchApi["validate"]>[0];
}

function num(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

// --- WebMCP --------------------------------------------------------------------

interface ModelContext {
  registerTool(
    tool: {
      name: string;
      title?: string;
      description: string;
      inputSchema?: object;
      annotations?: object;
      execute(input: Record<string, unknown>, options?: unknown): Promise<unknown>;
    },
    options?: { signal?: AbortSignal },
  ): Promise<void> | { unregister?(): void } | void;
}

/** The browser's WebMCP entry point, where it has one: `document.modelContext`
 * (current draft), else the older `navigator.modelContext`. */
export function webMcp(): ModelContext | null {
  const g = globalThis as { document?: { modelContext?: ModelContext }; navigator?: { modelContext?: ModelContext } };
  const mc = g.document?.modelContext ?? g.navigator?.modelContext;
  return mc && typeof mc.registerTool === "function" ? mc : null;
}

/**
 * Offer `tools` to the browser's agent through WebMCP, until `signal`
 * aborts. Resolves with how many were registered (0 where the browser has no
 * WebMCP); a tool the browser refuses is skipped, not fatal.
 */
export async function registerWebMcp(tools: AgentTool[], signal: AbortSignal): Promise<number> {
  const mc = webMcp();
  if (!mc) return 0;
  let n = 0;
  for (const t of tools) {
    if (signal.aborted) break;
    try {
      const r = await mc.registerTool(
        {
          name: t.name,
          title: t.title,
          description: t.description,
          inputSchema: t.inputSchema,
          annotations: t.annotations ?? {},
          execute: (input) => t.execute(input ?? {}),
        },
        { signal },
      );
      // The older API handed back a handle instead of taking a signal.
      if (r && typeof r === "object" && typeof r.unregister === "function") {
        signal.addEventListener("abort", () => r.unregister?.(), { once: true });
      }
      n++;
    } catch {
      // Refused (a name taken by another script, say): carry on.
    }
  }
  return n;
}
