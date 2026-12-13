# Controller addressing: fixed IPs and MAC-keyed discovery

## Goal

Unicast sACN (see `plans/gate-network.md`) needs to know each PixLite's IP. Support
both ways of getting it:

- **Fixed IP** — what exists today: `output.controllers` holds IPv4 addresses in
  spoke order.
- **MAC-keyed** — a controller entry may instead be the box's MAC address. Empyrean
  finds the box's current IP with Advatek discovery, keeps it current in the
  background, and remembers it across restarts. No static IPs or DHCP
  reservations needed.

Entries can be mixed freely in one list.

## Environment / context

- 16× PixLite E4-S Mk3, answering Advatek DiscProt (Mk3+) discovery — already
  implemented read-only in `src-tauri/src/discovery.rs` (the Test tab's Scan).
- Routing today: `geometry::controller_for_spoke` picks list entry
  `spoke / strings_per_controller`; `SacnSender::configure` parses it as an IPv4
  address. Anything unparsable silently gets no destination.
- The engine rebuilds the sender plan when `(geometry, output)` changes
  (`engine/mod.rs`, the `output_cfg_key` check). `configure` carries sequence
  numbers across rebuilds and only terminates universes the new plan drops.

## Decisions already made (don't re-ask)

- Both modes supported, mixable per entry (user, 2026-10-19).
- One list, one field: `output.controllers` stays `Vec<String>`; each entry is
  classified as empty / IPv4 / MAC / invalid. No config migration, no new UI
  concept beyond "you may type a MAC here".
- MAC, not the Advatek nickname, is the identity: it is unique and permanent,
  and needs no setup on the box. (A replacement box has a new MAC, so swapping a
  box means editing one entry, exactly as with fixed IPs.)

## Design

### Resolution

- New module `src-tauri/src/addressing.rs`:
  - `parse_entry` → `Empty | Ip(Ipv4Addr) | Mac([u8; 6]) | Invalid`. MAC accepts
    `aa:bb:…`, `aa-bb-…`, `aabb.ccdd.eeff` and bare 12 hex digits, any case.
  - `AddressBook`: MAC → (IP, when last seen, where from: scan / cache).
  - Cache persisted next to the config file (`controller-addresses.json`), so a
    restart sends to the last-known IP immediately instead of waiting on a scan.
  - Resolver thread (`addressing::spawn`, started beside `sacnwatch::spawn`):
    runs a controller-only probe (DiscProt + legacy, no sACN listen) whenever the
    config is in unicast mode and has at least one MAC entry. Every ~5 s while any
    MAC is unresolved, every ~30 s once all are. Skips a round while a manual scan
    holds the probe ports.
  - A manual Test-tab scan also feeds the book.
  - Any change bumps `SharedState.address_epoch`; the engine folds that into
    its reconfigure check, so the sender re-plans only when an address actually
    changes.
- `SacnSender::configure` takes the book. A MAC entry that resolves → unicast to
  its IP. **A MAC entry that has never resolved → that controller's universes go
  multicast** until it is found (12 universes ≈ 3 Mbps flood: harmless, and
  better than dark spokes). IP entries are never touched by discovery.
- Sync packets go to every resolved controller IP, plus the sync multicast group
  if any controller is on fallback.

### Visibility

- `RuntimeStatus.controller_addresses`: per entry — index, entry text, kind,
  current IP, source (configured / discovered / cached / multicast fallback /
  invalid / empty), seconds since last seen.
- Test tab: per-controller address table; found controllers show their MAC with
  a one-tap "use as controller N" to write it into the list.
- Settings: the controller textarea says "IP or MAC address, one per line" and
  flags invalid lines.
- Scan reconciliation (`found / missing / unexpected`) matches MAC entries by MAC.

## Plan / steps

1. [x] `addressing.rs`: entry parsing + MAC normalisation + unit tests
2. [x] Address book + cache file + resolver thread
3. [x] `SacnSender::configure` uses the book; fallback multicast; tests
4. [x] Engine reconfigure on `address_epoch`; status publishing
5. [x] Discovery reconciliation by MAC; manual scan feeds the book
6. [x] UI: Settings hint/validation (`src/controllerAddress.ts`, mirrored parser
       with `bun test`), Test tab "Where sACN goes" list + "Use as controller N"
7. [x] E2E `scripts/addressing-test.ts` against a headless backend and
       `scripts/fake-pixlite.ts`: the resolver finds a MAC with no manual scan,
       an unknown MAC sits on fallback, empty/invalid entries are reported, scan
       reconciliation matches by MAC, the cache file remembers both boxes.
       Output stays off, so it does not prove packets reach the fake — that is the
       sender unit tests' job.
8. [x] README
9. [ ] **Real E4-S Mk3 validation** — the whole discovery path, this included, has
       still only met the fake. First time on the rig: put two boxes in by MAC,
       watch "Where sACN goes", and power-cycle one to see it re-found.

## Findings / gotchas

- Windows drops discovery replies without the inbound UDP firewall rule
  (49150/49151/5568, `firewall.rs`) — the resolver silently finds nothing without
  it. The status must say "not found", not pretend.
- Legacy-protocol replies on 49150 are broadcast; two sockets bound to the same
  port on Windows get ambiguous delivery. That is why the resolver and the manual
  scan must not probe at the same time.

- **Discovery keyed controllers by source IP**, so two boxes answering from one
  address collapsed into one entry (seen with the fake, which answers for two
  boxes from one IP; on a real network it would hide one side of an IP
  conflict). Now keyed by MAC, falling back to IP.
- The Settings textarea used to drop blank lines, which silently shifted every
  later controller's spokes. Interior blank lines are now kept, since position
  is what assigns spokes; "Use as controller N" pads with blanks.
- `scripts/testmode-test.ts` had been failing since `ea03565` (arming crossfades
  for 0.75 s; it asserted the first frames). Fixed in `78d3a51`. Neither e2e
  script runs in CI.

## Open questions for the user

1. (2026-12-12) Cameron: the "Use as controller N" step is still too manual. Proposed
   **zero-config routing by universe**: each PixLite Mk3 serves an HTTP JSON API
   (xLights `src-core/controllers/Pixlite16.cpp`, `GetMK3Config`): `GET /ver` gives the
   API version, then `POST /<apiVer>` `{"req":"configRead","id":1,"params":{"path":[""]}}`
   returns `config.pix.dataSrc`, `config.pixPort.startUni[]`, `pixCount[]`,
   `config.pix.expand`, `config.pix.pixsSpanUni` and `config.auxPort.uni[]`. The boxes
   already know which universes they want (multicast works today), so Empyrean reads
   that and unicasts each universe to the box that claims it: no controller list.
   Find boxes with DiscProt plus a unicast `GET /ver` sweep of the lighting subnet, so
   discovery doesn't depend on multicast either. Also flag any box whose config doesn't
   match the geometry, and any universe that no box claims or two boxes claim. Existing IP
   entries stay as an override. **Recommendation: build it**, awaiting yes.

## Things not to do

- Don't let discovery overwrite or second-guess an IP entry.
- Don't wait for a scan before sending at startup — use the cache.
- Don't go dark on an unresolved MAC; fall back to multicast for that controller.
