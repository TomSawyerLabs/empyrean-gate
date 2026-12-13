//! Where sACN goes in unicast mode, with nothing entered by hand.
//!
//! Every PixLite is already set up with the universes it listens to (that is why
//! multicast works). This module finds the boxes, reads those settings over the
//! Advatek HTTP API (`pixlite_api`), and sends each universe to the box(es) that
//! listen for it:
//!
//! - **Finding boxes**: Advatek discovery (`discovery::probe_controllers`, a
//!   multicast probe), plus a unicast sweep of the lighting subnet (`GET /ver` on
//!   every address) while any universe is still unrouted, so finding them does not
//!   depend on multicast working.
//! - **Routing** (`plan_routes`): a universe goes to every box that answered within
//!   `LIVE_SECS` and claims it; failing that, to the last address of any box that
//!   used to claim it (a box that is off keeps its universes until another takes
//!   them); failing that, multicast, so it still lights, and the UI says so.
//! - **Pins**: an IP in `output.controllers` sends that controller's spokes there,
//!   no questions asked. Blank lines, MAC addresses (the old way) and anything else
//!   are automatic.
//! - **Memory**: the book persists in `controller-addresses.json` beside the
//!   config, so a restart routes at once instead of waiting on the network.

use crate::config::{GeometryConfig, OutputConfig};
use crate::discovery::{DiscoveryResult, FoundController};
use crate::geometry;
use crate::pixlite_api::{self, BoxRead, PortClaim, Settings};
use crate::state::SharedState;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub type Mac = [u8; 6];

/// A box whose settings were read this recently is live: its claims win.
const LIVE_SECS: u64 = 90;
/// Re-read a live box this often, to notice edits made in Advatek Assistant.
const READ_INTERVAL: Duration = Duration::from_secs(30);
/// Retry a box whose last read failed.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// How long one discovery probe listens for replies.
const PROBE_WINDOW: Duration = Duration::from_millis(1500);
/// Discovery cadence while anything is unrouted or unread.
const SEARCH_INTERVAL: Duration = Duration::from_secs(5);
/// Discovery cadence once everything is routed to a live box.
const WATCH_INTERVAL: Duration = Duration::from_secs(30);
/// Subnet sweep cadence, only while some universe has no live box.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
/// The sweep covers a /22 at most.
const SWEEP_MIN_PREFIX: u32 = 22;
const SWEEP_CONCURRENCY: usize = 64;
const READ_CONCURRENCY: usize = 16;
const PUBLISH_INTERVAL: Duration = Duration::from_secs(1);
const CACHE_VERSION: u32 = 2;

/// What one `output.controllers` entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControllerRef {
    Empty,
    /// Pins the controller's spokes to this address.
    Ip(Ipv4Addr),
    /// The old (v0.17–v0.19) way to name a box. Now ignored: routing is automatic.
    Mac(Mac),
    Invalid,
}

pub fn parse_entry(entry: &str) -> ControllerRef {
    let entry = entry.trim();
    if entry.is_empty() {
        ControllerRef::Empty
    } else if let Ok(ip) = entry.parse::<Ipv4Addr>() {
        ControllerRef::Ip(ip)
    } else if let Some(mac) = parse_mac(entry) {
        ControllerRef::Mac(mac)
    } else {
        ControllerRef::Invalid
    }
}

/// Accepts `aa:bb:cc:dd:ee:ff`, `aa-bb-cc-dd-ee-ff`, `aabb.ccdd.eeff` and bare
/// `aabbccddeeff`, in any case: whatever a label, a router page, Advatek
/// discovery or the Advatek API happened to print.
pub fn parse_mac(text: &str) -> Option<Mac> {
    let text = text.trim();
    let hex: String = match text.len() {
        17 => {
            let sep = text.as_bytes()[2];
            if sep != b':' && sep != b'-' {
                return None;
            }
            let groups: Vec<&str> = text.split(sep as char).collect();
            if groups.len() != 6 || groups.iter().any(|g| g.len() != 2) {
                return None;
            }
            groups.concat()
        }
        14 => {
            let groups: Vec<&str> = text.split('.').collect();
            if groups.len() != 3 || groups.iter().any(|g| g.len() != 4) {
                return None;
            }
            groups.concat()
        }
        12 => text.to_string(),
        _ => return None,
    };
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, byte) in mac.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(mac)
}

/// Canonical form, matching what the discovery parsers print.
pub fn mac_text(mac: &Mac) -> String {
    mac.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "1–3, 7–9, 12" from ascending numbers.
pub fn ranges<T: Copy + Into<u32>>(sorted: &[T]) -> String {
    let mut parts = Vec::new();
    let mut iter = sorted.iter().map(|&v| v.into()).peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end = iter.next().unwrap();
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}–{end}")
        });
    }
    parts.join(", ")
}

/// One box the book knows, keyed by its MAC (or by `ip:<addr>` while its MAC is
/// unknown, e.g. a box that answered the sweep but refused the reads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoxRecord {
    pub ip: Ipv4Addr,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub firmware: String,
    /// What it listens to, from its last good read.
    pub settings: Option<Settings>,
    /// Unix seconds of the last good read; 0 = never.
    pub read_at: u64,
    /// Unix seconds anything last heard from it.
    pub seen_at: u64,
    /// Why the latest read failed, if it did.
    #[serde(skip)]
    pub error: Option<String>,
    /// Loaded from the cache and not read again since this process started.
    #[serde(skip)]
    pub from_cache: bool,
}

impl BoxRecord {
    fn new(ip: Ipv4Addr) -> Self {
        Self {
            ip,
            model: String::new(),
            nickname: String::new(),
            firmware: String::new(),
            settings: None,
            read_at: 0,
            seen_at: 0,
            error: None,
            from_cache: false,
        }
    }

    pub fn is_live(&self, now: u64) -> bool {
        !self.from_cache && self.read_at > 0 && now.saturating_sub(self.read_at) <= LIVE_SECS
    }

    /// The sACN universes it listens to (none for an Art-Net box or an unread one).
    pub fn universes(&self) -> &[u16] {
        self.settings.as_ref().map(|s| s.universes.as_slice()).unwrap_or(&[])
    }

    fn label(&self) -> String {
        let name = if !self.nickname.is_empty() {
            &self.nickname
        } else if !self.model.is_empty() {
            &self.model
        } else {
            return self.ip.to_string();
        };
        format!("{name} ({})", self.ip)
    }
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    boxes: BTreeMap<String, BoxRecord>,
}

/// Every box found, and what it listens to.
#[derive(Debug, Clone, Default)]
pub struct ControllerBook {
    boxes: BTreeMap<String, BoxRecord>,
    /// Something worth persisting changed since the last save.
    dirty: bool,
}

fn ip_id(ip: Ipv4Addr) -> String {
    format!("ip:{ip}")
}

impl ControllerBook {
    pub fn boxes(&self) -> impl Iterator<Item = (&String, &BoxRecord)> {
        self.boxes.iter()
    }

    pub fn by_mac(&self, mac: &Mac) -> Option<&BoxRecord> {
        self.boxes.get(&mac_text(mac))
    }

    /// Every address a box was last seen at.
    pub fn ips(&self) -> BTreeSet<Ipv4Addr> {
        self.boxes.values().map(|b| b.ip).collect()
    }

    /// Discovery replies: note where each box is now. A box that moved keeps
    /// what it listens to; its new address gets re-read.
    pub fn heard(&mut self, found: &[FoundController], now: u64) {
        for c in found {
            let (Some(mac), Ok(ip)) = (parse_mac(&c.mac), c.ip.parse::<Ipv4Addr>()) else {
                continue; // a legacy reply without a MAC: not a Mk3 we can read
            };
            self.boxes.remove(&ip_id(ip));
            let rec = self
                .boxes
                .entry(mac_text(&mac))
                .or_insert_with(|| BoxRecord::new(ip));
            if rec.ip != ip {
                log::info!("controller {} moved {} -> {ip}", mac_text(&mac), rec.ip);
                rec.ip = ip;
                self.dirty = true;
            }
            for (field, value) in [
                (&mut rec.model, &c.model),
                (&mut rec.nickname, &c.nickname),
                (&mut rec.firmware, &c.firmware),
            ] {
                if !value.is_empty() && *field != *value {
                    *field = value.clone();
                    self.dirty = true;
                }
            }
            rec.seen_at = now;
        }
    }

    /// A good read of the box at `ip`.
    pub fn read_ok(&mut self, ip: Ipv4Addr, read: &BoxRead, now: u64) {
        self.boxes.remove(&ip_id(ip));
        let id = mac_text(&read.mac);
        let rec = self.boxes.entry(id.clone()).or_insert_with(|| BoxRecord::new(ip));
        let before = rec.clone();
        rec.ip = ip;
        rec.model = read.version.model.clone();
        rec.nickname = read.version.nickname.clone();
        rec.firmware = read.version.firmware.clone();
        rec.settings = Some(read.settings.clone());
        rec.read_at = now;
        rec.seen_at = now;
        rec.error = None;
        rec.from_cache = false;
        if (&before.ip, &before.model, &before.nickname, &before.firmware, &before.settings)
            != (&rec.ip, &rec.model, &rec.nickname, &rec.firmware, &rec.settings)
        {
            self.dirty = true;
        }
        if before.settings != rec.settings {
            let s = rec.universes();
            log::info!("controller {id} at {ip} listens to universes {}", ranges(s));
        }
    }

    /// A failed read of the box at `ip`. A box answering the sweep whose MAC is
    /// still unknown is kept by address, so the UI can say why it is unread.
    pub fn read_failed(&mut self, ip: Ipv4Addr, error: String, now: u64) {
        if let Some(rec) = self.boxes.values_mut().find(|b| b.ip == ip) {
            if rec.error.as_deref() != Some(&error) {
                log::warn!("controller at {ip}: cannot read its settings: {error}");
            }
            rec.error = Some(error);
            return;
        }
        log::warn!("controller at {ip}: cannot read its settings: {error}");
        let mut rec = BoxRecord::new(ip);
        rec.error = Some(error);
        rec.seen_at = now;
        self.boxes.insert(ip_id(ip), rec);
    }

    /// Universe → boxes that should get it: live claimants, else the last known
    /// address of anything that claimed it.
    pub fn claims(&self, now: u64) -> BTreeMap<u16, Vec<Ipv4Addr>> {
        let mut live: BTreeMap<u16, Vec<Ipv4Addr>> = BTreeMap::new();
        let mut stale: BTreeMap<u16, Vec<Ipv4Addr>> = BTreeMap::new();
        for b in self.boxes.values() {
            let into = if b.is_live(now) { &mut live } else { &mut stale };
            for &u in b.universes() {
                into.entry(u).or_default().push(b.ip);
            }
        }
        for (u, ips) in stale {
            live.entry(u).or_insert(ips);
        }
        for ips in live.values_mut() {
            ips.sort();
            ips.dedup();
        }
        live
    }

    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default(); // first run
        };
        match serde_json::from_str::<CacheFile>(&text) {
            Ok(file) if file.version == CACHE_VERSION => Self {
                boxes: file
                    .boxes
                    .into_iter()
                    .map(|(id, b)| {
                        (
                            id,
                            BoxRecord {
                                from_cache: true,
                                ..b
                            },
                        )
                    })
                    .collect(),
                dirty: false,
            },
            Ok(_) | Err(_) => {
                // An older layout, or damage. Only a head start after a restart:
                // the resolver rebuilds it within seconds.
                log::warn!("ignoring {} (old or unreadable); rebuilding it", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&mut self, path: &Path) -> std::io::Result<()> {
        let file = CacheFile {
            version: CACHE_VERSION,
            // Boxes we never read hold nothing worth remembering.
            boxes: self
                .boxes
                .iter()
                .filter(|(id, b)| !id.starts_with("ip:") && b.settings.is_some())
                .map(|(id, b)| (id.clone(), b.clone()))
                .collect(),
        };
        let text = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        self.dirty = false;
        Ok(())
    }
}

pub fn cache_path() -> PathBuf {
    crate::config::config_path().with_file_name("controller-addresses.json")
}

/// Where one universe goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Unicast(Vec<Ipv4Addr>),
    Multicast,
}

/// Every universe we transmit and where it goes. A universe not in the map is
/// not sent at all (no pixels on it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Routes {
    pub by_universe: BTreeMap<u16, Route>,
    /// Universes sent to an IP pinned in `output.controllers`.
    pub pinned: BTreeSet<u16>,
}

fn pin_for_spoke(out: &OutputConfig, spoke: u32) -> Option<Ipv4Addr> {
    match parse_entry(geometry::controller_for_spoke(out, spoke)?) {
        ControllerRef::Ip(ip) => Some(ip),
        _ => None,
    }
}

pub fn plan_routes(geo: &GeometryConfig, out: &OutputConfig, book: &ControllerBook, now: u64) -> Routes {
    let mut routes = Routes::default();
    let claims = if out.multicast {
        BTreeMap::new()
    } else {
        book.claims(now)
    };
    for spoke in 0..geo.spokes {
        let pin = if out.multicast {
            None
        } else {
            pin_for_spoke(out, spoke)
        };
        for u in geometry::spoke_universes(geo, out, spoke) {
            let route = if out.multicast {
                Route::Multicast
            } else if let Some(ip) = pin {
                routes.pinned.insert(u);
                Route::Unicast(vec![ip])
            } else {
                match claims.get(&u) {
                    Some(ips) if !ips.is_empty() => Route::Unicast(ips.clone()),
                    _ => Route::Multicast,
                }
            };
            routes.by_universe.insert(u, route);
        }
    }
    routes
}

/// One box, as the UI shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BoxStatus {
    pub mac: Option<String>,
    pub ip: String,
    pub model: String,
    pub nickname: String,
    pub firmware: String,
    /// "live" (read within the last 90 s), "stale" (not answering; its universes
    /// still go to its last address unless another box takes them), "reading"
    /// (found, not read yet), "unreadable" (found, every read failed), or
    /// "not-sacn" (set to Art-Net or an aux input).
    pub state: String,
    pub data_source: String,
    /// The universes it listens to, e.g. "1–3, 7–9".
    pub universes: String,
    pub universe_count: u32,
    /// Our spokes whose universes it listens to, e.g. "0–3".
    pub spokes: String,
    pub ports: Vec<PortClaim>,
    pub seen_secs_ago: Option<u64>,
    pub error: Option<String>,
    /// Mismatches worth a look: wrong pixel counts, nothing of ours.
    pub notes: Vec<String>,
}

/// Where one spoke's universes go.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SpokeRoute {
    pub spoke: u32,
    pub to: Vec<String>,
    /// "auto", "pinned", "multicast" (no box claims it), "partly-multicast", or
    /// "multicast-mode" (multicast is selected in Settings).
    pub how: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SharedClaim {
    pub universes: String,
    pub boxes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PinStatus {
    /// Position in `output.controllers`: controller N drives spokes
    /// `N * strings_per_controller ..`.
    pub index: u32,
    pub ip: String,
    /// A box at that address answered recently.
    pub answering: bool,
}

/// Everything the UI needs to show where sACN goes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ControllerRouting {
    /// Unicast is selected, so these routes are in use.
    pub unicast: bool,
    pub boxes: Vec<BoxStatus>,
    pub spokes: Vec<SpokeRoute>,
    /// Universes we send that no box claims, e.g. "37–48". Multicast meanwhile.
    pub unrouted: String,
    pub unrouted_count: u32,
    /// Universes more than one box listens to (each gets a copy).
    pub shared: Vec<SharedClaim>,
    pub pins: Vec<PinStatus>,
    /// `output.controllers` lines that are neither an IP nor blank: ignored.
    pub ignored_entries: Vec<String>,
    /// Why the subnet sweep cannot run, when it would be useful.
    pub sweep_note: Option<String>,
}

pub fn routing_status(
    geo: &GeometryConfig,
    out: &OutputConfig,
    book: &ControllerBook,
    routes: &Routes,
    now: u64,
    sweep_note: Option<String>,
) -> ControllerRouting {
    let ours: BTreeSet<u16> = routes.by_universe.keys().copied().collect();
    let spoke_unis: Vec<Vec<u16>> = (0..geo.spokes)
        .map(|s| geometry::spoke_universes(geo, out, s))
        .collect();

    let mut boxes: Vec<(u16, BoxStatus)> = book
        .boxes
        .iter()
        .map(|(id, b)| {
            let claims: BTreeSet<u16> = b.universes().iter().copied().collect();
            let state = match &b.settings {
                None if b.error.is_some() => "unreadable",
                None => "reading",
                Some(s) if s.data_source != "sACN" => "not-sacn",
                Some(_) if b.is_live(now) => "live",
                Some(_) => "stale",
            };
            let spokes: Vec<u32> = (0..geo.spokes)
                .filter(|&s| spoke_unis[s as usize].iter().any(|u| claims.contains(u)))
                .collect();
            let mut notes = Vec::new();
            if let Some(s) = &b.settings {
                if s.data_source != "sACN" {
                    notes.push(format!(
                        "Takes its pixel data from {}, not sACN, so it ignores Empyrean.",
                        if s.data_source.is_empty() { "nothing" } else { &s.data_source }
                    ));
                } else if !claims.is_empty() && claims.is_disjoint(&ours) {
                    notes.push("Listens to none of the universes Empyrean sends.".into());
                }
                for p in &s.ports {
                    let overlaps = (p.first..=p.last).any(|u| ours.contains(&u));
                    if overlaps && p.pixels != geo.pixels_per_spoke {
                        notes.push(format!(
                            "Port {} is set to {} pixels; spokes have {}.",
                            p.port, p.pixels, geo.pixels_per_spoke
                        ));
                    }
                }
            }
            let first = claims.iter().next().copied().unwrap_or(u16::MAX);
            let status = BoxStatus {
                mac: (!id.starts_with("ip:")).then(|| id.clone()),
                ip: b.ip.to_string(),
                model: b.model.clone(),
                nickname: b.nickname.clone(),
                firmware: b.firmware.clone(),
                state: state.into(),
                data_source: b.settings.as_ref().map(|s| s.data_source.clone()).unwrap_or_default(),
                universes: ranges(b.universes()),
                universe_count: b.universes().len() as u32,
                spokes: ranges(&spokes),
                ports: b.settings.as_ref().map(|s| s.ports.clone()).unwrap_or_default(),
                seen_secs_ago: (b.seen_at > 0).then(|| now.saturating_sub(b.seen_at)),
                error: b.error.clone(),
                notes,
            };
            (first, status)
        })
        .collect();
    boxes.sort_by(|a, b| (a.0, &a.1.ip).cmp(&(b.0, &b.1.ip)));

    let labels: HashMap<Ipv4Addr, String> = book.boxes.values().map(|b| (b.ip, b.label())).collect();
    let label = |ip: &Ipv4Addr| labels.get(ip).cloned().unwrap_or_else(|| ip.to_string());

    let spokes = (0..geo.spokes)
        .map(|s| {
            let mut to: Vec<String> = Vec::new();
            let mut multicast = 0;
            let unis = &spoke_unis[s as usize];
            for u in unis {
                match routes.by_universe.get(u) {
                    Some(Route::Unicast(ips)) => {
                        for ip in ips {
                            let ip = ip.to_string();
                            if !to.contains(&ip) {
                                to.push(ip);
                            }
                        }
                    }
                    Some(Route::Multicast) => multicast += 1,
                    None => {}
                }
            }
            let how = if out.multicast {
                "multicast-mode"
            } else if unis.iter().any(|u| routes.pinned.contains(u)) {
                "pinned"
            } else if multicast > 0 && to.is_empty() {
                "multicast"
            } else if multicast > 0 {
                "partly-multicast"
            } else {
                "auto"
            };
            SpokeRoute {
                spoke: s,
                to,
                how: how.into(),
            }
        })
        .collect();

    let (unrouted, shared) = if out.multicast {
        (Vec::new(), Vec::new())
    } else {
        let unrouted: Vec<u16> = routes
            .by_universe
            .iter()
            .filter(|(_, r)| **r == Route::Multicast)
            .map(|(u, _)| *u)
            .collect();
        // Consecutive universes shared by the same boxes fold into one line.
        let mut shared: Vec<(Vec<u16>, Vec<Ipv4Addr>)> = Vec::new();
        for (u, r) in &routes.by_universe {
            let Route::Unicast(ips) = r else { continue };
            if ips.len() < 2 || routes.pinned.contains(u) {
                continue;
            }
            match shared.last_mut() {
                Some((us, last)) if last == ips && us.last().copied() == u.checked_sub(1) => us.push(*u),
                _ => shared.push((vec![*u], ips.clone())),
            }
        }
        let shared = shared
            .into_iter()
            .map(|(us, ips)| SharedClaim {
                universes: ranges(&us),
                boxes: ips.iter().map(label).collect(),
            })
            .collect();
        (unrouted, shared)
    };

    let mut pins = Vec::new();
    let mut ignored_entries = Vec::new();
    for (i, entry) in out.controllers.iter().enumerate() {
        match parse_entry(entry) {
            ControllerRef::Ip(ip) => pins.push(PinStatus {
                index: i as u32,
                ip: ip.to_string(),
                answering: book.boxes.values().any(|b| b.ip == ip && b.is_live(now)),
            }),
            ControllerRef::Mac(_) | ControllerRef::Invalid => ignored_entries.push(entry.trim().to_string()),
            ControllerRef::Empty => {}
        }
    }

    ControllerRouting {
        unicast: !out.multicast,
        boxes: boxes.into_iter().map(|(_, b)| b).collect(),
        spokes,
        unrouted_count: unrouted.len() as u32,
        unrouted: ranges(&unrouted),
        shared,
        pins,
        ignored_entries,
        sweep_note,
    }
}

/// Mark which scanned controllers this rig uses (they listen to our universes,
/// or an IP pin names them), list pins nothing answered for, and fill in what
/// each box listens to.
pub fn reconcile_scan(
    out: &OutputConfig,
    book: &ControllerBook,
    routes: &Routes,
    result: &mut DiscoveryResult,
) {
    let ours: BTreeSet<u16> = routes.by_universe.keys().copied().collect();
    let pins: Vec<Ipv4Addr> = out
        .controllers
        .iter()
        .filter_map(|e| match parse_entry(e) {
            ControllerRef::Ip(ip) => Some(ip),
            _ => None,
        })
        .collect();
    for c in result.found.iter_mut() {
        let rec = parse_mac(&c.mac).and_then(|m| book.by_mac(&m));
        let claims = rec.map(|r| r.universes()).unwrap_or(&[]);
        c.universes = ranges(claims);
        c.read_error = rec.and_then(|r| r.error.clone());
        let pinned = c.ip.parse::<Ipv4Addr>().is_ok_and(|ip| pins.contains(&ip));
        c.expected = pinned || claims.iter().any(|u| ours.contains(u));
    }
    let mut missing: Vec<String> = pins
        .iter()
        .filter(|ip| !result.found.iter().any(|c| c.ip == ip.to_string()))
        .map(|ip| ip.to_string())
        .collect();
    missing.sort();
    missing.dedup();
    result.missing = missing;
    result.unexpected = result
        .found
        .iter()
        .filter(|c| !c.expected)
        .map(|c| c.ip.clone())
        .collect();
}

/// Read many boxes at once.
pub async fn read_all(
    client: &reqwest::Client,
    port: u16,
    ips: Vec<Ipv4Addr>,
) -> Vec<(Ipv4Addr, Result<BoxRead, String>)> {
    futures_util::stream::iter(ips)
        .map(|ip| async move { (ip, pixlite_api::read(client, SocketAddrV4::new(ip, port)).await) })
        .buffer_unordered(READ_CONCURRENCY)
        .collect()
        .await
}

pub fn apply_reads(book: &mut ControllerBook, reads: &[(Ipv4Addr, Result<BoxRead, String>)], now: u64) {
    for (ip, r) in reads {
        match r {
            Ok(read) => book.read_ok(*ip, read, now),
            Err(e) => book.read_failed(*ip, e.clone(), now),
        }
    }
}

/// Every host address of `ip`'s subnet except `ip` itself, for the sweep.
pub fn sweep_targets(ip: Ipv4Addr, netmask: Ipv4Addr) -> Result<Vec<Ipv4Addr>, String> {
    let prefix = netmask.to_bits().count_ones();
    if prefix < SWEEP_MIN_PREFIX {
        return Err(format!(
            "The lighting network is a /{prefix}, too big to sweep (/{SWEEP_MIN_PREFIX} at most); \
             boxes are found by Advatek discovery only."
        ));
    }
    if prefix >= 31 {
        return Ok(Vec::new());
    }
    let network = ip.to_bits() & netmask.to_bits();
    let broadcast = network | !netmask.to_bits();
    Ok((network + 1..broadcast)
        .map(Ipv4Addr::from_bits)
        .filter(|&a| a != ip)
        .collect())
}

/// The netmask of the local interface holding `ip`.
fn netmask_of(ip: Ipv4Addr) -> Result<Ipv4Addr, String> {
    use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig};
    let ifaces = NetworkInterface::show().map_err(|e| format!("Cannot list network interfaces: {e}"))?;
    let v4 = ifaces
        .into_iter()
        .flat_map(|i| i.addr)
        .find_map(|a| match a {
            Addr::V4(v4) if v4.ip == ip => Some(v4),
            _ => None,
        })
        .ok_or_else(|| format!("No network interface has the address {ip} any more; re-pick it in Settings."))?;
    v4.netmask
        .ok_or_else(|| format!("The interface at {ip} reports no netmask, so its subnet cannot be swept."))
}

/// Addresses among `targets` that answer `GET /ver` like a PixLite Mk3.
async fn sweep(client: &reqwest::Client, port: u16, targets: Vec<Ipv4Addr>) -> Vec<Ipv4Addr> {
    futures_util::stream::iter(targets)
        .map(|ip| async move {
            pixlite_api::is_pixlite(client, SocketAddrV4::new(ip, port))
                .await
                .then_some(ip)
        })
        .buffer_unordered(SWEEP_CONCURRENCY)
        .filter_map(|ip| async move { ip })
        .collect()
        .await
}

/// A manual scan's answers: note them, and read any box not read yet so the
/// scan result can say what each one listens to. Blocking; call it off the
/// async runtime's worker threads.
pub fn record_scan(state: &SharedState, result: &mut DiscoveryResult, handle: &tokio::runtime::Handle) {
    let now = unix_now();
    state.addresses.write().heard(&result.found, now);
    let unread: Vec<Ipv4Addr> = {
        let book = state.addresses.read();
        result
            .found
            .iter()
            .filter(|c| {
                parse_mac(&c.mac)
                    .and_then(|m| book.by_mac(&m))
                    .is_none_or(|b| !b.is_live(now))
            })
            .filter_map(|c| c.ip.parse().ok())
            .collect()
    };
    if !unread.is_empty() {
        let client = {
            let _guard = handle.enter();
            pixlite_api::read_client()
        };
        let port = pixlite_api::http_port_from_env();
        let reads = handle.block_on(read_all(&client, port, unread));
        apply_reads(&mut state.addresses.write(), &reads, now);
    }
    let cfg = Rig::of(state);
    let book = state.addresses.read();
    let routes = plan_routes(&cfg.geometry, &cfg.output, &book, now);
    reconcile_scan(&cfg.output, &book, &routes, result);
    // The resolver notices the book changed and re-plans the sender.
}

/// The two config sections routing depends on, without cloning the whole config.
struct Rig {
    geometry: GeometryConfig,
    output: OutputConfig,
}

impl Rig {
    fn of(state: &SharedState) -> Self {
        let cfg = state.config.read();
        Self {
            geometry: cfg.geometry.clone(),
            output: cfg.output.clone(),
        }
    }
}

pub fn spawn(state: Arc<SharedState>) {
    // Read here, on the main thread, so a bad value stops startup loudly.
    let port = pixlite_api::http_port_from_env();
    std::thread::Builder::new()
        .name("controller-resolver".into())
        .spawn(move || Resolver::new(state, port).run())
        .expect("spawn controller-resolver thread");
}

struct Resolver {
    state: Arc<SharedState>,
    port: u16,
    rt: tokio::runtime::Runtime,
    read_client: reqwest::Client,
    sweep_client: reqwest::Client,
    next_probe: Instant,
    /// When each address is next due a read.
    next_read: HashMap<Ipv4Addr, Instant>,
    last_sweep: Option<Instant>,
    sweep_note: Option<String>,
    routes: Routes,
}

impl Resolver {
    fn new(state: Arc<SharedState>, port: u16) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("controller resolver runtime");
        let (read_client, sweep_client) = {
            let _guard = rt.enter();
            (pixlite_api::read_client(), pixlite_api::sweep_client())
        };
        Self {
            state,
            port,
            rt,
            read_client,
            sweep_client,
            next_probe: Instant::now(),
            next_read: HashMap::new(),
            last_sweep: None,
            sweep_note: None,
            routes: Routes::default(),
        }
    }

    fn run(mut self) {
        let mut epoch = u32::MAX;
        let mut next_publish = Instant::now();
        while !self.state.shutdown.load(Ordering::Relaxed) {
            let now = Instant::now();
            // A config change (unicast switched on, a new pin) looks again now.
            let current_epoch = self.state.epoch();
            if current_epoch != epoch {
                epoch = current_epoch;
                self.next_probe = now;
                next_publish = now;
            }
            let cfg = Rig::of(&self.state);
            if !cfg.output.multicast {
                self.round(&cfg, now);
            }
            self.replan(&cfg);
            if now >= next_publish {
                next_publish = now + PUBLISH_INTERVAL;
                self.publish(&cfg);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    fn round(&mut self, cfg: &Rig, now: Instant) {
        // 1. Advatek discovery.
        if now >= self.next_probe {
            if let Some(_ports) = self.state.probe_lock.try_lock() {
                let (found, errors) = crate::discovery::probe_controllers(&cfg.output.interface, PROBE_WINDOW);
                for e in errors {
                    log::debug!("controller resolver: {e}");
                }
                self.state.addresses.write().heard(&found, unix_now());
                let busy = self.unrouted(cfg) || self.anything_unread();
                self.next_probe = Instant::now() + if busy { SEARCH_INTERVAL } else { WATCH_INTERVAL };
            } else {
                // A manual scan holds the discovery ports; it feeds the book itself.
                self.next_probe = now + Duration::from_secs(1);
            }
        }

        // 2. Read every box that is due.
        let due: Vec<Ipv4Addr> = self
            .state
            .addresses
            .read()
            .ips()
            .into_iter()
            .filter(|ip| self.next_read.get(ip).is_none_or(|t| now >= *t))
            .collect();
        if !due.is_empty() {
            self.read(due);
        }

        // 3. Sweep the subnet while some universe has no live box.
        if self.unrouted_live(cfg) {
            let due = self.last_sweep.is_none_or(|t| now.duration_since(t) >= SWEEP_INTERVAL);
            if due {
                self.last_sweep = Some(now);
                self.sweep(cfg);
            }
        } else {
            self.sweep_note = None;
        }
    }

    fn read(&mut self, ips: Vec<Ipv4Addr>) {
        let reads = self.rt.block_on(read_all(&self.read_client, self.port, ips));
        let after = Instant::now();
        for (ip, r) in &reads {
            let wait = if r.is_ok() { READ_INTERVAL } else { RETRY_INTERVAL };
            self.next_read.insert(*ip, after + wait);
        }
        apply_reads(&mut self.state.addresses.write(), &reads, unix_now());
    }

    fn sweep(&mut self, cfg: &Rig) {
        let iface = cfg.output.interface.trim();
        let Ok(ip) = iface.parse::<Ipv4Addr>() else {
            self.sweep_note = Some(
                "Pick the lighting network's interface in Settings so Empyrean can also \
                 look for controllers address by address, without multicast."
                    .into(),
            );
            return;
        };
        let targets = match netmask_of(ip).and_then(|mask| sweep_targets(ip, mask)) {
            Ok(t) => t,
            Err(e) => {
                self.sweep_note = Some(e);
                return;
            }
        };
        self.sweep_note = None;
        let known = self.state.addresses.read().ips();
        let targets: Vec<Ipv4Addr> = targets.into_iter().filter(|a| !known.contains(a)).collect();
        let count = targets.len();
        let started = Instant::now();
        let found = self.rt.block_on(sweep(&self.sweep_client, self.port, targets));
        log::info!(
            "controller sweep: {count} address(es) in {:.1} s, {} new PixLite(s)",
            started.elapsed().as_secs_f32(),
            found.len()
        );
        if !found.is_empty() {
            self.read(found);
        }
    }

    /// Some universe we send has no box that answered recently.
    fn unrouted_live(&self, cfg: &Rig) -> bool {
        let now = unix_now();
        let book = self.state.addresses.read();
        let live: BTreeSet<u16> = book
            .boxes
            .values()
            .filter(|b| b.is_live(now))
            .flat_map(|b| b.universes().iter().copied())
            .collect();
        let routes = plan_routes(&cfg.geometry, &cfg.output, &book, now);
        routes
            .by_universe
            .keys()
            .any(|u| !routes.pinned.contains(u) && !live.contains(u))
    }

    fn unrouted(&self, cfg: &Rig) -> bool {
        let book = self.state.addresses.read();
        plan_routes(&cfg.geometry, &cfg.output, &book, unix_now())
            .by_universe
            .values()
            .any(|r| *r == Route::Multicast)
    }

    fn anything_unread(&self) -> bool {
        let now = unix_now();
        self.state.addresses.read().boxes.values().any(|b| !b.is_live(now))
    }

    /// Re-plan, persist, and tell the engine when where sACN goes has changed.
    fn replan(&mut self, cfg: &Rig) {
        {
            let mut book = self.state.addresses.write();
            if book.dirty
                && let Err(e) = book.save(&cache_path())
            {
                log::warn!("cannot save controller addresses: {e}");
                book.dirty = false; // don't retry every 250 ms; the next change will
            }
        }
        let routes = plan_routes(&cfg.geometry, &cfg.output, &self.state.addresses.read(), unix_now());
        if routes != self.routes {
            self.routes = routes;
            log::info!("controller routing changed; re-planning sACN destinations");
            self.state.address_epoch.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn publish(&self, cfg: &Rig) {
        let status = routing_status(
            &cfg.geometry,
            &cfg.output,
            &self.state.addresses.read(),
            &self.routes,
            unix_now(),
            if cfg.output.multicast { None } else { self.sweep_note.clone() },
        );
        self.state.status.lock().controller_routing = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixlite_api::Version;

    const MAC: Mac = [0x00, 0x1D, 0x2E, 0x00, 0x00, 0x10];
    const MAC2: Mac = [0x00, 0x1D, 0x2E, 0x00, 0x00, 0x11];
    const IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 20);
    const IP2: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 21);

    #[test]
    fn entries_classify_as_ip_mac_empty_or_invalid() {
        assert_eq!(parse_entry(""), ControllerRef::Empty);
        assert_eq!(parse_entry("   "), ControllerRef::Empty);
        assert_eq!(parse_entry(" 10.0.0.5 "), ControllerRef::Ip(Ipv4Addr::new(10, 0, 0, 5)));
        assert_eq!(parse_entry("00:1d:2e:00:00:10"), ControllerRef::Mac(MAC));
        assert_eq!(parse_entry("pixlite-3"), ControllerRef::Invalid);
        assert_eq!(parse_entry("10.0.0.256"), ControllerRef::Invalid);
    }

    #[test]
    fn mac_accepts_every_common_spelling() {
        for text in [
            "00:1D:2E:00:00:10",
            "00:1d:2e:00:00:10",
            "00-1D-2E-00-00-10",
            "001d.2e00.0010",
            "001D2E000010",
        ] {
            assert_eq!(parse_mac(text), Some(MAC), "{text}");
        }
        for text in ["00:1D:2E:00:00", "00:1D-2E:00:00:10", "00:1D:2E:00:00:1G", "+01D2E000010"] {
            assert_eq!(parse_mac(text), None, "{text}");
        }
        assert_eq!(mac_text(&MAC), "00:1D:2E:00:00:10");
    }

    #[test]
    fn ranges_fold_runs() {
        assert_eq!(ranges::<u16>(&[]), "");
        assert_eq!(ranges(&[1u16, 2, 3, 7, 8, 9, 12]), "1–3, 7–9, 12");
        assert_eq!(ranges(&[5u32]), "5");
    }

    fn read(mac: Mac, universes: Vec<u16>) -> BoxRead {
        BoxRead {
            version: Version {
                api: "v1.7".into(),
                user: None,
                model: "PixLite E4-S Mk3".into(),
                nickname: "box".into(),
                firmware: "1.4.2".into(),
            },
            mac,
            settings: Settings {
                data_source: "sACN".into(),
                ports: vec![PortClaim {
                    port: 1,
                    pixels: 4,
                    first: universes[0],
                    last: *universes.last().unwrap(),
                }],
                universes,
            },
        }
    }

    /// Two spokes of 4 px, one universe each (1 and 2), unicast.
    fn rig() -> (GeometryConfig, OutputConfig) {
        let geo = GeometryConfig {
            spokes: 2,
            pixels_per_spoke: 4,
            ..Default::default()
        };
        let out = OutputConfig {
            pixels_per_universe: 4,
            universe_stride: 0,
            start_universe: 1,
            multicast: false,
            strings_per_controller: 1,
            ..Default::default()
        };
        (geo, out)
    }

    #[test]
    fn each_universe_goes_to_the_box_that_claims_it() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        book.read_ok(IP2, &read(MAC2, vec![2]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert_eq!(routes.by_universe[&1], Route::Unicast(vec![IP]));
        assert_eq!(routes.by_universe[&2], Route::Unicast(vec![IP2]));
    }

    #[test]
    fn an_unclaimed_universe_is_multicast_so_it_still_lights() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert_eq!(routes.by_universe[&2], Route::Multicast);
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!((s.unrouted.as_str(), s.unrouted_count), ("2", 1));
        assert_eq!(s.spokes[1].how, "multicast");
        assert_eq!(s.spokes[0].how, "auto");
    }

    #[test]
    fn multicast_mode_ignores_the_book_and_pins() {
        let (geo, mut out) = rig();
        out.multicast = true;
        out.controllers = vec!["10.9.9.9".into()];
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1, 2]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert!(routes.by_universe.values().all(|r| *r == Route::Multicast));
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert!(!s.unicast);
        assert_eq!(s.unrouted_count, 0, "nothing is 'unrouted' when multicast is the choice");
    }

    #[test]
    fn an_ip_pin_wins_over_what_boxes_claim() {
        let (geo, mut out) = rig();
        out.controllers = vec!["10.9.9.9".into(), "".into()];
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1, 2]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert_eq!(routes.by_universe[&1], Route::Unicast(vec![Ipv4Addr::new(10, 9, 9, 9)]));
        assert_eq!(routes.by_universe[&2], Route::Unicast(vec![IP]), "blank = automatic");
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!(s.spokes[0].how, "pinned");
        assert_eq!(s.pins[0].ip, "10.9.9.9");
        assert!(!s.pins[0].answering);
    }

    #[test]
    fn old_mac_entries_and_junk_are_automatic_and_reported() {
        let (geo, mut out) = rig();
        out.controllers = vec!["00:1d:2e:00:00:99".into(), "box 2".into()];
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1, 2]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert!(routes.by_universe.values().all(|r| *r == Route::Unicast(vec![IP])));
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!(s.ignored_entries, vec!["00:1d:2e:00:00:99", "box 2"]);
    }

    #[test]
    fn two_boxes_on_one_universe_both_get_it_and_it_is_flagged() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1, 2]), 100);
        book.read_ok(IP2, &read(MAC2, vec![1, 2]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        assert_eq!(routes.by_universe[&1], Route::Unicast(vec![IP, IP2]));
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!(s.shared.len(), 1, "one line for the run 1–2");
        assert_eq!(s.shared[0].universes, "1–2");
        assert_eq!(s.shared[0].boxes, vec!["box (10.0.0.20)", "box (10.0.0.21)"]);
    }

    #[test]
    fn a_live_box_takes_universes_from_a_silent_one() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        // Long after: the old box has not answered, a new one claims universe 1.
        book.read_ok(IP2, &read(MAC2, vec![1]), 1000);
        let routes = plan_routes(&geo, &out, &book, 1000);
        assert_eq!(routes.by_universe[&1], Route::Unicast(vec![IP2]));
    }

    #[test]
    fn a_silent_box_keeps_its_universes_when_nobody_else_claims_them() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        let routes = plan_routes(&geo, &out, &book, 100_000);
        assert_eq!(
            routes.by_universe[&1],
            Route::Unicast(vec![IP]),
            "a box that is off is not a reason to multicast"
        );
        let s = routing_status(&geo, &out, &book, &routes, 100_000, None);
        assert_eq!(s.boxes[0].state, "stale");
    }

    #[test]
    fn a_box_that_moves_keeps_its_identity() {
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        let moved = FoundController {
            ip: "10.0.0.99".into(),
            mac: "00:1D:2E:00:00:10".into(),
            ..Default::default()
        };
        book.heard(&[moved], 110);
        assert_eq!(book.boxes.len(), 1);
        assert_eq!(book.by_mac(&MAC).unwrap().ip, Ipv4Addr::new(10, 0, 0, 99));
        assert_eq!(book.by_mac(&MAC).unwrap().universes(), &[1]);
    }

    #[test]
    fn a_box_that_cannot_be_read_is_kept_by_address_with_the_reason() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        book.read_failed(IP, "password protected".into(), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!(s.boxes[0].state, "unreadable");
        assert_eq!(s.boxes[0].error.as_deref(), Some("password protected"));
        assert_eq!(s.boxes[0].mac, None);
        // A later good read replaces the placeholder with the box's real identity.
        book.read_ok(IP, &read(MAC, vec![1]), 110);
        assert_eq!(book.boxes.len(), 1);
        assert!(book.by_mac(&MAC).is_some());
    }

    #[test]
    fn status_notes_mismatches() {
        let (geo, out) = rig();
        let mut book = ControllerBook::default();
        let mut wrong_count = read(MAC, vec![1]);
        wrong_count.settings.ports[0].pixels = 300;
        book.read_ok(IP, &wrong_count, 100);
        book.read_ok(IP2, &read(MAC2, vec![900]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        let s = routing_status(&geo, &out, &book, &routes, 100, None);
        assert_eq!(s.boxes[0].notes, vec!["Port 1 is set to 300 pixels; spokes have 4."]);
        assert_eq!(s.boxes[0].spokes, "0");
        assert_eq!(s.boxes[1].notes, vec!["Listens to none of the universes Empyrean sends."]);
    }

    #[test]
    fn the_cache_round_trips_and_marks_boxes_stale() {
        let dir = std::env::temp_dir().join(format!("empyrean-addr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controller-addresses.json");

        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1, 2, 3]), 1000);
        book.read_failed(IP2, "no answer".into(), 1000);
        book.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("00:1D:2E:00:00:10"), "keyed by readable MAC: {text}");
        assert!(!text.contains("10.0.0.21"), "unread boxes are not remembered: {text}");

        let loaded = ControllerBook::load(&path);
        let b = loaded.by_mac(&MAC).unwrap();
        assert!(b.from_cache && !b.is_live(1000), "not live until read again");
        assert_eq!(b.universes(), &[1, 2, 3]);
        assert_eq!(loaded.claims(1000)[&2], vec![IP], "but it routes at once");

        // The V1 layout (MAC → address only) is replaced, not misread.
        std::fs::write(&path, r#"{"controllers":{"00:1D:2E:00:00:10":{"ip":"10.0.0.5","seen":1}}}"#).unwrap();
        assert!(ControllerBook::load(&path).boxes.is_empty());
        std::fs::write(&path, "not json").unwrap();
        assert!(ControllerBook::load(&path).boxes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_reconciliation_is_by_what_boxes_listen_to() {
        let (geo, mut out) = rig();
        out.controllers = vec!["10.0.0.30".into(), "10.0.0.31".into()];
        let mut book = ControllerBook::default();
        book.read_ok(IP, &read(MAC, vec![1]), 100);
        book.read_ok(IP2, &read(MAC2, vec![900]), 100);
        let routes = plan_routes(&geo, &out, &book, 100);
        let mut result = DiscoveryResult {
            found: vec![
                FoundController { ip: IP.to_string(), mac: mac_text(&MAC), ..Default::default() },
                FoundController { ip: IP2.to_string(), mac: mac_text(&MAC2), ..Default::default() },
                FoundController { ip: "10.0.0.30".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        reconcile_scan(&out, &book, &routes, &mut result);
        // Pins take every spoke here, so box 1 is expected only by its claims on
        // our universe list, which the pins still send.
        assert!(result.found[0].expected, "claims universe 1, which we send");
        assert_eq!(result.found[0].universes, "1");
        assert!(!result.found[1].expected, "listens to nothing of ours");
        assert!(result.found[2].expected, "pinned by IP");
        assert_eq!(result.missing, vec!["10.0.0.31"]);
        assert_eq!(result.unexpected, vec![IP2.to_string()]);
    }

    #[test]
    fn sweep_targets_cover_the_subnet_but_not_us() {
        let me = Ipv4Addr::new(10, 255, 0, 5);
        let t = sweep_targets(me, Ipv4Addr::new(255, 255, 255, 0)).unwrap();
        assert_eq!(t.len(), 253);
        assert_eq!(t[0], Ipv4Addr::new(10, 255, 0, 1));
        assert_eq!(*t.last().unwrap(), Ipv4Addr::new(10, 255, 0, 254));
        assert!(!t.contains(&me));
        assert_eq!(sweep_targets(me, Ipv4Addr::new(255, 255, 252, 0)).unwrap().len(), 1021);
        assert!(sweep_targets(me, Ipv4Addr::new(255, 255, 0, 0)).is_err(), "a /16 is too big");
        assert!(sweep_targets(me, Ipv4Addr::new(255, 255, 255, 255)).unwrap().is_empty());
    }

    #[test]
    fn the_sweep_finds_a_pixlite_and_skips_what_is_not_one() {
        use crate::pixlite_api::test_support::*;
        let fake = serve(ver_json(false, None), constant_json("00-1D-2E-00-00-10", 4), config_json(1));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let client = rt.block_on(async { pixlite_api::sweep_client() });
        // The fake is on 127.0.0.1; 127.0.0.2 has nothing on that port.
        let found = rt.block_on(sweep(
            &client,
            fake.addr.port(),
            vec![Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2)],
        ));
        assert_eq!(found, vec![Ipv4Addr::LOCALHOST]);
    }

    #[test]
    fn routes_cover_exactly_the_universes_we_send() {
        let geo = GeometryConfig::default();
        let out = OutputConfig {
            multicast: false,
            ..Default::default()
        };
        let routes = plan_routes(&geo, &out, &ControllerBook::default(), 0);
        let planned: Vec<u16> = routes.by_universe.keys().copied().collect();
        assert_eq!(planned, geometry::universe_list(&geo, &out));
    }
}
