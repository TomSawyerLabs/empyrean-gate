# Controller addressing: zero-config unicast routing by universe

## Goal

Unicast sACN (see `plans/gate-network.md`) with **nothing to enter by hand**. Every
PixLite already knows which universes it listens to (that is why multicast works).
Empyrean reads each box's own settings over the Advatek HTTP API and sends every
universe straight to the box(es) that listen for it. Boxes are found by Advatek
discovery and by a unicast sweep of the lighting subnet, so finding them does not
depend on multicast either.

V1 (v0.17.0, 2026-10-19) needed each box's MAC typed into `output.controllers` in
spoke order ("Use as controller N"). Cameron, 2026-12-12: still too manual. V2
replaces it.

## Environment / context

- 16× PixLite E4-S Mk3, 4 spokes each, 64 spokes, 192 data universes. Answers
  Advatek DiscProt discovery (`src-tauri/src/discovery.rs`).
- **The Mk3 HTTP API**: Advatek's "PixLite Mk3 API v1.7 (2025-10-09)", mirrored in
  `trentwadams/LEDrums` at `docs/pixlite-api/PixLite Mk3 API v1.7 (20251009).md`
  (Advatek has no public link). xLights' `src-core/controllers/Pixlite16.cpp`
  (`GetMK3Config`) uses the same calls against real boxes.
  - `GET http://<ip>/ver` (no auth, no version) → `{"resp":"version","result":{"apiVer":
    [{"maj":"v1","min":[0,7]}],"fwVer","prodName","nickname","authReqd",
    "operUser":{"en","authReqd"}}}`.
  - `POST http://<ip>/<maj>.<minor>` (e.g. `/v1.7`), `Content-Type: application/json`,
    body `{"req":"configRead","id":1,"params":{"path":["pix","pixPort","auxPort"]}}`.
    **JSON members are strictly ordered: `req` must come first** (serialize a struct,
    not a `json!` map). Max 10 paths. Errors come back as HTTP 200 with `"err"`.
  - `constantRead` `["dev.pixPorts","dev.macAddr"]` gives the port count and the MAC
    (`00-1D-2E-…`), so a box found by the sweep has an identity too.
  - Auth: `?user=…&auth=Base64URL(SHA256(password))`. With an admin password set
    (`authReqd`), try the oper user if it is enabled with no password; otherwise
    report "password protected" — Empyrean has no password to send.
  - Universes a pixel port consumes: `pixPort.startUni[i]`/`startCh[i]`, data pixels
    `ceil(pixCount/group)`, channels per pixel 3 (RGB) or 4 (RGBW, `pix.colorType`),
    doubled for `pix.inFormat` "16Bit…". `pix.pixsSpanUni` false: whole pixels per
    universe (`512 / cpp`, i.e. 170 RGB); true: 512 contiguous channels.
    Port count is `dev.pixPorts`, doubled when `pix.expand`. Aux ports in
    "DMX512Out" with `dataSrc` "sACN" claim `auxPort.uni[i]`; `pix.liveIntSrc`
    "sACN" claims `pix.liveIntUni`. `pix.dataSrc` "Art-Net" means the box ignores sACN.

## Decisions already made (don't re-ask)

- Build zero-config routing by universe, then cut a minor release (Cameron,
  2026-12-12: "Build it then cut a new minor release").
- IP entries in `output.controllers` stay as a manual pin (a box Empyrean can't
  read). Blank lines, MAC entries (V1) and anything else are automatic.
- V1's MAC-entry routing and "Use as controller N" are removed (obsolete).

## Design

### Controller book (`addressing.rs`)

- Keyed by MAC (from DiscProt or `constantRead`). Per box: IP, model, nickname,
  firmware, claimed universes (+ per-port summary), data source, last read OK,
  last read error. Persisted to `controller-addresses.json` beside the config
  (versioned schema; the V1 file fails to parse and is replaced).
- **Routing per universe**: send to every *live* box (read OK within 90 s) that
  claims it; if none, to the *stale* boxes that last claimed it (a powered-off box
  keeps its universes until another box takes them); if none, **multicast
  fallback** (shown loudly in the UI). An IP pin overrides all of this for its
  controller's spokes. Two boxes claiming a universe both get it (what multicast
  did) and the UI flags it.
- A routing change bumps `SharedState.address_epoch`; the engine re-plans.

### Resolver thread

- Runs while unicast is selected. Each round (5 s while any of our universes is
  unrouted or a box is unread, else 30 s): DiscProt probe → read the config of every
  new box and re-read known boxes every 30 s (catches edits in Advatek Assistant).
- **Sweep**: when any of our universes has no live claimant, at most once a minute,
  `GET /ver` every host of the lighting interface's subnet (from `if-addrs`; only
  /22 or smaller), 64 at a time, short timeouts. Needs `output.interface` set.
- HTTP port: 80, overridable with `EMPYREAN_PIXLITE_HTTP_PORT` for the e2e fake.

### Status / UI

- `RuntimeStatus.controller_routing`: boxes (with claimed universe ranges, state,
  notes), per-spoke destination, unrouted universes, shared universes, pins.
- Diagnose (formerly Test) tab "Where sACN goes" shows it live. Settings explains
  that nothing needs entering; flags MAC/junk lines as ignored.
- Scan reconciliation: a found box is "expected" when it claims any of our
  universes or matches an IP pin.

## Plan / steps

1. [x] Plan (this file)
2. [x] `pixlite_api.rs`: `/ver`, `constantRead`, `configRead`, claims math, unit tests
       (JSON fixtures + a local HTTP server)
3. [x] Controller book + routing + cache + statuses, unit tests
4. [x] Resolver: DiscProt + reads + subnet sweep
5. [x] `SacnSender::configure` routes per universe; sync to every unicast IP; tests
6. [x] Status/protocol, scan reconciliation by claims
7. [x] UI: Diagnose "Where sACN goes", Settings hint, types, fixtures, layout test
8. [x] Fake PixLite serves the HTTP API; rewrite `scripts/addressing-test.ts`
9. [x] README, merge to master, release v0.20.0
10. [ ] **Real E4-S Mk3 validation** — never met a real box yet.
       Current. Has only met `scripts/fake-pixlite.ts` (e2e passed 2026-12-12). On the rig:
       Diagnose → "Where sACN goes" should list all 16 boxes as read, with every spoke "auto".

## Findings / gotchas

- Windows drops discovery replies without the inbound UDP firewall rule
  (49150/49151/5568, `firewall.rs`). The status must say "not found", not pretend.
- Legacy-protocol replies on 49150 are broadcast; two sockets bound to the same
  port on Windows get ambiguous delivery. The resolver and a manual scan must not
  probe at the same time (`probe_lock`).
- Discovery keys controllers by MAC, falling back to IP (two boxes answering from
  one address must both show).
- xLights treats `pixPort` arrays as twice `dev.pixPorts` long when not expanded;
  the API doc says the array has `dev.pixPorts` entries (doubled when expanded).
  Only the first `pixPorts × (expand ? 2 : 1)` entries count, whichever is true.
- `scripts/testmode-test.ts` and `scripts/addressing-test.ts` do not run in CI.

## Open questions for the user

(none)

## Things not to do

- Don't let discovery overwrite or second-guess an IP pin.
- Don't wait for a scan before sending at startup — use the cache.
- Don't go dark on an unrouted universe; multicast it and say so.
- Don't write anything to a box. Read-only API calls only (`/ver`, `constantRead`,
  `configRead`).
