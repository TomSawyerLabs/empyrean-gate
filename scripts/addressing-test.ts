// End-to-end test for zero-config unicast routing, against a running backend
// (empyrean-gate --headless) and a fake PixLite on real sockets.
//
// Proves the part the unit tests cannot: that the background resolver really
// probes the network on its own, hears a DiscProt reply, reads the box's settings
// over HTTP, and routes the universes the box claims to the address it answered
// from, with nothing entered by hand; and that pins, ignored entries and
// unrouted universes are reported rather than silently dropped.
//
// Output stays OFF throughout, so nothing reaches a rig; where packets would go
// is covered by the sender's unit tests in src-tauri/src/sacn.rs.
//
// Run against an isolated config (the fake is started by this script and serves
// its HTTP API on FAKE_HTTP_PORT, default 9547):
//   EMPYREAN_CONFIG=$TEMP/addr-e2e/config.json EMPYREAN_PORT=9541 \
//     EMPYREAN_PIXLITE_HTTP_PORT=9547 ./src-tauri/target/debug/empyrean-gate.exe --headless
//   E2E_BASE=http://127.0.0.1:9541 bun scripts/addressing-test.ts

const BASE = process.env.E2E_BASE ?? "http://127.0.0.1:9520";
const WS_URL = `${BASE.replace("http", "ws")}/ws`;
const HTTP_PORT = process.env.FAKE_HTTP_PORT ?? "9547";

// What scripts/fake-pixlite.ts answers with.
const FAKE_MAC = "00:1D:2E:00:00:10";
const FAKE_UNIVERSES = "1–3, 7–9, 13–15, 19–21";

function fail(msg: string): never {
  console.error(`ADDRESSING FAIL: ${msg}`);
  fake.kill();
  process.exit(1);
}

const fake = Bun.spawn(["bun", "scripts/fake-pixlite.ts", "1", HTTP_PORT], {
  stdout: "ignore",
  stderr: "inherit",
});

let config: Record<string, any> | null = null;
let status: Record<string, any> | null = null;
let discovery: Record<string, any> | null = null;

const ws = new WebSocket(WS_URL);
ws.onmessage = (ev) => {
  if (typeof ev.data !== "string") return;
  const msg = JSON.parse(ev.data);
  if (msg.type === "state") {
    config = msg.config;
    status = msg.status;
  } else if (msg.type === "status") {
    status = msg.status;
  } else if (msg.type === "discovery") {
    discovery = msg.result;
  }
};

const send = (m: unknown) => ws.send(JSON.stringify(m));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function waitFor<T>(
  what: string,
  get: () => T | null | undefined,
  ms = 8000,
  seen?: () => unknown,
): Promise<T> {
  const deadline = Date.now() + ms;
  for (;;) {
    const v = get();
    if (v !== null && v !== undefined && v !== false) return v as T;
    if (Date.now() > deadline) {
      fail(`timed out waiting for ${what}${seen ? `; last seen: ${JSON.stringify(seen())}` : ""}`);
    }
    await sleep(50);
  }
}

await new Promise<void>((resolve, reject) => {
  ws.onopen = () => resolve();
  ws.onerror = () => reject(new Error(`cannot connect to ${WS_URL}`));
});
send({ type: "hello", name: "addressing-e2e", client_id: "addressing-e2e", token: "" });
await waitFor("the initial state", () => config && status);
const original = structuredClone(config!);
if (original.output.enabled) fail("run this against an isolated config with sACN output off");

const routing = () => status?.controller_routing as any;
const setControllers = (controllers: string[]) =>
  send({
    type: "set_config",
    config: { ...config, output: { ...config!.output, multicast: false, controllers } },
  });

// ------------------------------------------------------------ resolver
console.log("Automatic routing:");
setControllers([]);
// No scan is requested and nothing is entered: the resolver must find the box,
// read it, and route by what it claims.
const found = await waitFor(
  "the resolver to find and read the fake",
  () => routing()?.boxes?.find((b: any) => b.mac === FAKE_MAC && b.state === "live"),
  20000,
  routing,
);
if (found.universes !== FAKE_UNIVERSES) fail(`claimed universes: ${JSON.stringify(found)}`);
console.log(`  OK  ${FAKE_MAC} found at ${found.ip}, read: universes ${found.universes}`);
if (found.spokes !== "0–3") fail(`spokes it drives: ${JSON.stringify(found)}`);
console.log("  OK  it drives spokes 0–3");

const r = await waitFor("spoke routes", () => routing()?.spokes?.[0]?.to?.length && routing(), 5000, routing);
if (r.spokes[0].how !== "auto" || r.spokes[0].to[0] !== found.ip) {
  fail(`spoke 0 goes to the box: ${JSON.stringify(r.spokes[0])}`);
}
console.log(`  OK  spoke 0 is unicast to ${found.ip}`);
if (r.spokes[4].how !== "multicast") fail(`spoke 4 has no box: ${JSON.stringify(r.spokes[4])}`);
const universes = r.spokes.length * 3;
if (r.unrouted_count !== universes - 12) fail(`unrouted count: ${r.unrouted_count} of ${universes}`);
console.log(`  OK  the other ${r.unrouted_count} universes are reported unrouted (multicast meanwhile)`);

// ------------------------------------------------------------ pins and junk
console.log("\nThe controller list:");
setControllers(["", "10.9.9.9"]);
const pinned = await waitFor("the pin", () => routing()?.spokes?.[4]?.how === "pinned" && routing(), 5000, routing);
if (pinned.spokes[4].to[0] !== "10.9.9.9" || pinned.spokes[0].how !== "auto") {
  fail(`an IP pins only its controller's spokes: ${JSON.stringify(pinned.spokes.slice(0, 8))}`);
}
if (pinned.pins[0]?.answering !== false) fail(`a pin nothing answers at says so: ${JSON.stringify(pinned.pins)}`);
console.log("  OK  an IP pins controller 2's spokes; a blank line stays automatic");

setControllers(["00:1D:2E:00:00:99", "junk"]);
const ignored = await waitFor(
  "ignored entries",
  () => routing()?.ignored_entries?.length === 2 && routing(),
  5000,
  routing,
);
if (ignored.spokes[0].how !== "auto") fail(`a MAC entry is automatic: ${JSON.stringify(ignored.spokes[0])}`);
console.log("  OK  MAC entries and junk are ignored and reported");

// ------------------------------------------------------------ manual scan
console.log("\nScan reconciliation:");
setControllers(["", "10.9.9.9"]);
await waitFor("the pin again", () => routing()?.pins?.length === 1);
send({ type: "discover_controllers" });
const scan = await waitFor("a discovery result", () => discovery, 20000);
const box = (scan.found as any[]).find((c) => c.mac === FAKE_MAC);
if (!box?.expected || box.universes !== FAKE_UNIVERSES) {
  fail(`the box is expected by what it listens to: ${JSON.stringify(scan.found)}`);
}
console.log("  OK  the box is expected because it listens to our universes");
if (JSON.stringify(scan.missing) !== JSON.stringify(["10.9.9.9"])) {
  fail(`the unanswered pin is missing: ${JSON.stringify(scan.missing)}`);
}
console.log("  OK  an unanswered pin is missing");

// ------------------------------------------------------------ cache file
const cfgPath = process.env.EMPYREAN_CONFIG;
if (cfgPath) {
  const cachePath = cfgPath.replace(/[^\\/]+$/, "controller-addresses.json");
  const text = await Bun.file(cachePath).text().catch(() => "");
  if (!text.includes(FAKE_MAC) || !text.includes('"universes"')) {
    fail(`the cache should remember the box and its universes: ${cachePath}: ${text}`);
  }
  console.log(`  OK  the box and its universes are remembered in ${cachePath}`);
} else {
  console.log("  --  EMPYREAN_CONFIG not set here; skipping the cache-file check");
}

// ------------------------------------------------------------------ restore
send({ type: "set_config", config: original });
await waitFor("the original config", () =>
  JSON.stringify(config?.output.controllers) === JSON.stringify(original.output.controllers) &&
  config?.output.multicast === original.output.multicast,
);
ws.close();
fake.kill();
console.log("\nADDRESSING E2E PASSED");
process.exit(0);
