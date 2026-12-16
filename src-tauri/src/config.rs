//! Application configuration: geometry of the installation, sACN output, audio
//! sources, server, and the layer stack. Persisted as JSON in the user config dir.

use crate::layers::{BlendMode, LayerCfg, LayerKind};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Matches the workload ceiling exercised by engine-smoke. A corrupt config or
/// remote client must not turn one settings update into an unbounded GPU allocation.
pub const MAX_PIXEL_COUNT: usize = 500_000;
pub const MAX_E131_UNIVERSE: u32 = 63_999;
pub const MAX_CLIENT_RECORDS: usize = 256;
/// Internal one-cue transport used when a saved performance is played like a
/// scene. It is hidden from the authored all-night playlist UI.
pub const PERFORMANCE_SCENE_PLAYLIST_ID: &str = "__performance_scene_player";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeometryConfig {
    /// Number of radial spokes (strings).
    pub spokes: u32,
    /// Pixels per spoke. Pixel 0 is at the OUTER radius (strings are fed from outside).
    pub pixels_per_spoke: u32,
    /// Outer (major) radius in feet, where pixel 0 of each spoke sits. Not the
    /// truss: the Gate's truss circle is 60 ft across, but the strips start at
    /// the sails' outer edge, just inside it (see the default).
    pub outer_radius_ft: f32,
    /// Inner (minor) radius in feet, where the last pixel of each spoke sits.
    pub inner_radius_ft: f32,
    /// Informational; used to sanity-check spoke length against pixel count in the UI.
    pub leds_per_meter: f32,
}

impl Default for GeometryConfig {
    fn default() -> Self {
        Self {
            spokes: 64,
            pixels_per_spoke: 378,
            // From the Entheos design drawings A-06/A-07 (2022-04-28): truss
            // circle 60'-0" outside, ~58'-0" inside; each LED sail runs from
            // 57'-11¾" across (28.99 ft radius) in to 13'-0⅛" (6.5 ft), and
            // the strips are fed from the outside, so pixel 0 sits at the
            // sail's outer edge. The strip is shorter than the sail: 378 px
            // at 60/m put the last pixel 377/60 m = 20.61 ft further in, at
            // 8.38 ft, leaving ~1.9 ft of sail bare by the hub. Was 25 / 8
            // (a 50 ft ring) until 2026-10-22.
            outer_radius_ft: 28.99,
            inner_radius_ft: 8.38,
            leds_per_meter: 60.0,
        }
    }
}

impl GeometryConfig {
    /// The default radii until 2026-10-22: a guessed 50 ft ring.
    const OLD_DEFAULT_RADII_FT: (f32, f32) = (25.0, 8.0);

    /// Moves a config still on the old default radii to the drawings' (see
    /// `Default`). Every saved config carries a geometry, so `serde(default)`
    /// alone never reaches one written before the change. Radii someone set by
    /// hand are left alone. True if anything changed.
    pub fn migrate_old_default_radii(&mut self) -> bool {
        if (self.outer_radius_ft, self.inner_radius_ft) != Self::OLD_DEFAULT_RADII_FT {
            return false;
        }
        let new = Self::default();
        self.outer_radius_ft = new.outer_radius_ft;
        self.inner_radius_ft = new.inner_radius_ft;
        true
    }

    pub fn pixel_count(&self) -> usize {
        (self.spokes as usize)
            .saturating_mul(self.pixels_per_spoke as usize)
            .min(MAX_PIXEL_COUNT)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// Master switch — defaults OFF so a fresh install never floods a network.
    pub enabled: bool,
    /// Local interface IP to send from (source for unicast, egress for multicast).
    /// Empty = OS default route — on a multi-homed machine that is often the wrong
    /// NIC for the lighting network, so pick one in Settings.
    pub interface: String,
    /// Send an sACN frame for every rendered frame (capped by `fps`).
    pub sync_to_render: bool,
    /// sACN frame-rate cap (also the fixed rate when `sync_to_render` is off).
    pub fps: f32,
    /// E1.31 universe synchronization: data packets carry this sync address and a
    /// sync packet per frame releases all universes at once (tear-free on receivers
    /// that support it, e.g. PixLite Mk4; others ignore it). 0 = disabled.
    pub sync_universe: u16,
    /// First universe number; each spoke starts on a fresh universe boundary.
    pub start_universe: u16,
    /// Pixels per universe (170 * 3 = 510 channels fits the 512-channel DMX frame).
    pub pixels_per_universe: u16,
    /// Universes allocated per spoke — the spacing between consecutive spokes'
    /// start universes. 0 = pack tightly, using only what the pixels need.
    /// The existing rig is patched 6 per spoke while only 3 carry data (378 px at
    /// 170/universe): the 16 PixLite E4-S Mk3 boxes have 8 outputs each and only every
    /// other output is wired today, so the controller map already reserves the
    /// second half of each block for the planned doubling. Spoke N therefore
    /// starts at `start_universe + N * 6` — 1, 7, 13 … 379 — and universes
    /// 4-6, 10-12 … are deliberately left dark.
    pub universe_stride: u16,
    /// Unicast destinations, one per controller in spoke order. Used only when
    /// `multicast` is false; controller i drives `strings_per_controller` spokes.
    /// Empty entries leave the corresponding spokes without an output destination.
    pub controllers: Vec<String>,
    pub strings_per_controller: u32,
    /// Destination mode: true sends only to sACN multicast groups (239.255.u.u),
    /// false sends only to the configured controller addresses.
    pub multicast: bool,
    /// E1.31 priority (default 100).
    pub priority: u8,
    /// Gamma applied to LED output only (preview shows the raw pattern).
    pub led_gamma: f32,
    /// E1.31 source identity: a UUID that receivers key ALL per-source state on —
    /// merge arbitration, sequence tracking, and the 2.5 s source-loss timeout.
    /// Generated once on first run and then persistent: the spec requires it to
    /// survive restarts and upgrades, and a changed CID makes every receiver treat
    /// us as a brand-new source while the old identity lingers in its merge table
    /// (visible HTP-merge artifacts, and controllers with a 2–4 source cap can
    /// refuse the new one). A handover between instances is seamless precisely
    /// because the successor reads this same CID out of the config.
    pub cid: String,
    /// E1.31 source name, shown by receivers and diagnostic tools. 64 bytes on the
    /// wire (UTF-8, null-terminated); longer names are truncated.
    pub source_name: String,
    /// Advertise our universe list on the E1.31 discovery universe (64214,
    /// 239.255.250.214) every 10 s while transmitting. This is what makes the
    /// source — and which universes it drives — visible in sACNView and controller
    /// UIs. Costs one small multicast packet per 10 s.
    pub discovery: bool,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interface: String::new(),
            sync_to_render: true,
            fps: 60.0,
            sync_universe: 0,
            start_universe: 1,
            pixels_per_universe: 170,
            universe_stride: 6,
            controllers: Vec::new(),
            strings_per_controller: 4,
            multicast: true,
            priority: 100,
            led_gamma: 2.2,
            cid: String::new(), // filled on first load (see `load`)
            source_name: "Empyrean Gate".into(),
            discovery: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub port: u16,
    /// Max clients streaming the live preview at once — the preview is >98% of
    /// per-client bandwidth, so this is the WiFi safety valve. Clients beyond the
    /// cap keep full control (taps/drawing/effects are tiny) and wait in a queue
    /// for a viewing slot.
    pub max_preview_clients: u32,
    /// Legacy placeholder, superseded by `join_token` + `require_token`.
    pub auth_token: Option<String>,
    /// Join token embedded in the connect QR URL. Generated on first run; the
    /// "rotate" action replaces it (locking out devices that only had the old one,
    /// when `require_token` is on).
    pub join_token: String,
    /// Second join token that grants show control (see `ClientRecord::admin`).
    /// Only ever sent to loopback clients — the connect dialog on the Gate
    /// machine offers it as the "Admin" QR; remote clients receive a redacted
    /// config so a guest can never read it out of their own state.
    pub admin_token: String,
    /// When true, unknown clients must present the join token (scan the QR) to
    /// connect. Loopback clients (the desktop app's own webview) always may.
    /// Off = open LAN access; revocation is then only a client-id blocklist.
    pub require_token: bool,
    /// Third guest-level token, for the printed poster event staff put up. It
    /// survives "Rotate token" (which is meant to shake off a crowd's phones,
    /// not the poster on the wall) and only changes when rotated on its own.
    pub staff_token: String,
    /// Show a "join the Wi-Fi" QR beside the connect QR and on the poster.
    pub wifi_qr_enabled: bool,
    /// Wi-Fi credentials for that QR (typed in by the operator; never
    /// discovered). Empty SSID = nothing to show.
    pub wifi_ssid: String,
    pub wifi_password: String,
    /// "WPA" (also covers WPA2/3), "WEP", or "nopass" for an open network.
    pub wifi_security: String,
    /// Ceiling on remote clients' preview frame rate (a load-shedding knob:
    /// every remote viewer costs an encode + a send per frame). Applied live
    /// to existing subscriptions, not just new ones.
    pub preview_fps_cap: u32,
    /// Refuse requests that arrive through a reverse proxy (`X-Forwarded-For`,
    /// `CF-Connecting-IP`, `X-Real-IP`, `Forwarded`). This listener treats a
    /// loopback peer as the operator, and a proxy on the show machine connects
    /// from loopback — so proxying it would make every visitor the operator.
    /// The public listener (`PublicConfig`) and `proxied_port` are the
    /// surfaces built to sit behind a proxy. Leave this on; it exists so the
    /// one fatal misconfiguration fails loudly instead of silently.
    pub refuse_proxied: bool,
    /// The same console for a reverse proxy on this machine: Caddy serving the
    /// venue LAN's HTTPS name, cloudflared carrying it from the internet. It
    /// binds 127.0.0.1 only and believes the proxy's forwarded client address,
    /// so nobody arriving through it is ever the loopback operator; they join
    /// like any LAN phone. HTTPS is what lets a phone's browser use the mic.
    /// 0 turns it off. Machine-local, like the rest of `server`.
    pub proxied_port: u16,
    /// The console's HTTPS address through that proxy
    /// (`https://app.example.org`), once it exists. The Connect dialog's Admin
    /// QR uses it instead of this machine's LAN address. Empty = not set up.
    pub console_url: String,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            port: 9520,
            max_preview_clients: 10,
            refuse_proxied: true,
            proxied_port: 9522,
            console_url: String::new(),
            auth_token: None,
            join_token: String::new(),
            admin_token: String::new(),
            staff_token: String::new(),
            wifi_qr_enabled: false,
            wifi_ssid: String::new(),
            wifi_password: String::new(),
            wifi_security: "WPA".into(),
            preview_fps_cap: 60,
            // A fresh show machine should not accept arbitrary control messages
            // from every device on the venue LAN. The desktop remains exempt and
            // its Connect QR carries the generated token.
            require_token: true,
        }
    }
}

/// The public floor: a second listener built to sit behind a reverse proxy
/// (cloudflared tunnel, Caddy) and be reached from the internet. It never
/// grants show control, never consults the remembered-client list, never
/// serves the operator UI, and accepts an allowlist of play messages under
/// per-connection rate limits. See `public_server.rs`, `public.rs`, and
/// `plans/public-floor.md`.
///
/// TLS is deliberately not here: the proxy terminates it (cloudflared at the
/// edge; Caddy with DNS-01 for the LAN direct path). This listener speaks
/// plain HTTP to the proxy next to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PublicConfig {
    /// Start the listener. Off on a fresh install; the floor is opened on
    /// purpose, from Settings → Public floor.
    pub enabled: bool,
    /// Bind address. `127.0.0.1` for a proxy on the show machine (the
    /// default); `0.0.0.0` only when the proxy runs on another LAN host.
    pub bind: String,
    pub port: u16,
    /// The URL the public reaches the floor at (`https://play.example.com`).
    /// Used for the public QR code and the key URLs; the listener itself does
    /// not care. Empty until a domain exists.
    pub url: String,
    /// Take the client's IP from `CF-Connecting-IP` / `X-Forwarded-For` when
    /// the TCP peer is the proxy (loopback or a private address). Used for the
    /// per-IP connection cap and the roster only — never for privilege.
    pub trust_forwarded_headers: bool,
    /// Master switch for public *input* (the listener stays up and the UI says
    /// "the floor is closed"). Flipped live mid-show.
    pub open: bool,
    /// What the public may do while the floor is open. Each is a live toggle.
    pub allow_draw: bool,
    pub allow_effects: bool,
    pub allow_games: bool,
    /// Exposed patch params. Off by default: every change persists the patch
    /// file, which is a disk write per message.
    pub allow_knobs: bool,
    /// 0..1 multiplier on the intensity of every public dab and effect, on top
    /// of the LAN "Floor input" fader — so the internet can be turned down
    /// without touching the phones in the room.
    pub input_level: f32,
    /// Preview frames per second streamed to each public client; 0 = none
    /// (default: the array is above their heads). Capped at 10; each viewer is
    /// uplink bandwidth out of the venue.
    pub preview_fps: u32,
    /// Keep every Nth pixel along a spoke in public preview frames (min 6).
    pub preview_decimate: u32,
    /// Concurrent public connections; beyond it the upgrade gets 503.
    pub max_connections: u32,
    /// Concurrent connections from one client IP (one phone opens one).
    pub max_per_ip: u32,
    /// Sustained messages per second per connection; bursts of twice that are
    /// absorbed. Drawing batches at ~30 Hz, so 40 leaves headroom and stops a
    /// script cold.
    pub messages_per_second: u32,
    /// Secret keys that unlock perks — see `UnlockKey`.
    pub keys: Vec<UnlockKey>,
}

impl Default for PublicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1".into(),
            port: 9521,
            url: String::new(),
            trust_forwarded_headers: true,
            open: true,
            allow_draw: true,
            allow_effects: true,
            allow_games: true,
            allow_knobs: false,
            input_level: 1.0,
            preview_fps: 0,
            preview_decimate: 12,
            max_connections: 300,
            max_per_ip: 6,
            messages_per_second: 40,
            keys: Vec::new(),
        }
    }
}

/// A secret the operator hands to a group — on a card, a wristband, a QR in
/// the camp, or read out over the mic — that unlocks perks for whoever
/// presents it: `https://play.example.com/?key=<secret>`,
/// `https://play.example.com/k/<secret>`, or typed into the public UI.
///
/// Perks are plain strings. Five of them override the floor's capability
/// toggles for the holder (`draw`, `effects`, `games`, `knobs`, `preview`);
/// anything else is passed to the public UI for it to react to (`big_brush`,
/// `strobe`, …). Adding an easter egg is adding a string and the code that
/// honours it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UnlockKey {
    /// Stable id for edits and the redemption counter.
    pub id: String,
    /// Shown in the roster and in the holder's "Unlocked: …" toast.
    pub name: String,
    /// The secret itself: URL-safe, case-sensitive, at least 4 characters.
    pub secret: String,
    pub perks: Vec<String>,
    pub enabled: bool,
    /// Redemptions allowed; 0 = unlimited. Counted per connection, so a
    /// reload spends another use — size it for the group, not the person.
    pub max_uses: u32,
    /// Redemptions so far (persisted).
    pub uses: u32,
    /// Fire a bloom at the array's centre when the key is redeemed, so the
    /// group sees its unlock land.
    pub flourish: bool,
}

/// Networked redundancy: follow another instance on the LAN and optionally
/// stand by as its automatic backup sACN transmitter. Both halves are opt-in —
/// the leader must allow a backup, the follower must ask to be one — and the
/// failover keeps the leader's persistent CID + sequence numbering so receivers
/// see one continuous source (see plans/network-follower.md).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerConfig {
    /// Leader to follow, as "host" or "host:port" (default port 9520).
    /// Empty = standalone (the normal single-instance case).
    pub follow: String,
    /// The leader's join token, so this instance passes its hello gate.
    pub follow_token: String,
    /// Leader side: accept one backup peer and stream handover-critical state
    /// (sequence numbers, layer phases) to it.
    pub allow_backup: bool,
    /// Follower side: arm as an automatic backup transmitter. Transmission on
    /// leader loss requires BOTH this and the leader's `allow_backup`.
    pub act_as_backup: bool,
    /// How long leader pulses may go missing before the backup concludes the
    /// leader is dead (control-link watchdog). The wire check — is the shared
    /// CID still being transmitted? — is consulted independently of this.
    pub watchdog_ms: u32,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            follow: String::new(),
            follow_token: String::new(),
            allow_backup: false,
            act_as_backup: false,
            watchdog_ms: 2000,
        }
    }
}

impl PeerConfig {
    /// The leader's host and port ("host[:port]", default 9520).
    pub fn leader_addr(&self) -> Option<(String, u16)> {
        let follow = self.follow.trim();
        if follow.is_empty() {
            return None;
        }
        match follow.rsplit_once(':') {
            // Only treat the suffix as a port when it parses as one — a bare
            // IPv6 literal or a hostname with a colon-free tail stays whole.
            Some((host, port)) if port.parse::<u16>().is_ok() => {
                Some((host.to_string(), port.parse().unwrap()))
            }
            _ => Some((follow.to_string(), 9520)),
        }
    }
}

/// A client device that has connected at least once. Identified by the persistent
/// id the client keeps in localStorage; named for humans; revocable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientRecord {
    pub id: String,
    pub name: String,
    pub revoked: bool,
    /// Show control: config, scenes, layers, masters, test mode, updates.
    /// Granted by joining with the admin token (or from the Clients panel);
    /// everyone else gets the play surfaces only. Loopback connections are
    /// always admin regardless of this flag.
    pub admin: bool,
    /// How much this device's changes are smoothed and limited
    /// (plans/guardrail-modes.md).
    pub guardrail: crate::guardrails::GuardrailCfg,
}

/// Random URL-safe token used by join links and authenticated local handover.
pub fn generate_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The loose/flourishes mask was a bool through v0.10.15 and is a 0..1 amount
/// since — the shader always consumed it as a float, so `true` was exactly
/// 1.0. Configs, recordings, and wire messages written by older versions must
/// keep parsing, hence bool-or-number here.
pub fn de_loose_amount<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        Legacy(bool),
        Amount(f32),
    }
    Ok(match Loose::deserialize(d)? {
        Loose::Legacy(on) => f32::from(u8::from(on)),
        Loose::Amount(a) => a,
    })
}

pub fn de_loose_amount_opt<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<f32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        Legacy(bool),
        Amount(f32),
    }
    Ok(Option::<Loose>::deserialize(d)?.map(|l| match l {
        Loose::Legacy(on) => f32::from(u8::from(on)),
        Loose::Amount(a) => a,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioSourceKind {
    /// A local capture device (cpal). `device: None` = system default input.
    /// `channels`: which channels of the device to mix into this source's mono
    /// analysis signal; empty = all channels. Lets one multichannel interface feed
    /// several sources (e.g. stage feed on 1+2, local mic on 3).
    /// `loopback: true` captures an OUTPUT device's playback (WASAPI loopback) —
    /// use whatever is playing on this machine as the beat source.
    Device {
        device: Option<String>,
        channels: Vec<u32>,
        #[serde(default)]
        loopback: bool,
    },
    /// Features streamed from a remote browser client (its microphone) over WebSocket.
    /// `client_id` is matched against the id the remote client announces.
    Remote { client_id: String },
    /// Features extracted in the browser from the soundtrack of the currently
    /// active video. Packets are accepted only from that video's owning client.
    Video,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioSourceConfig {
    /// Stable id, referenced by layers (`audio_source` index is positional though —
    /// the id is for display and remote matching).
    pub id: String,
    #[serde(flatten)]
    pub kind: AudioSourceKind,
    pub gain: f32,
    /// When enabled, this source's level contributes to the whole-gate
    /// brightness envelope. Multiple opted-in sources are combined as a soft
    /// maximum, so redundant feeds do not make the gate brighter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub brightness_follows_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// Up to `layers::MAX_AUDIO_SOURCES` analyzed in parallel; layers pick one by index.
    pub sources: Vec<AudioSourceConfig>,
}

/// Where the musical clock used by beat-synchronized visuals comes from. Audio
/// energy remains per-layer regardless of this choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RhythmSource {
    /// Preserve the original behavior: each layer follows the beat detector for
    /// the same audio source it uses for level/bands/spectrum.
    #[default]
    LayerAudio,
    /// One MIDI Timing Clock drives every layer; audio remains independently
    /// selectable per layer. Intended for DJ mixers, bridges, and controllers.
    MidiClock,
    /// Observe a Pioneer/AlphaTheta PRO DJ LINK network. Observer mode announces
    /// a read-only peer so players send their unicast status packets.
    ProDjLink,
}

/// Additive effects fired by each granular PRO DJ LINK event while the classic
/// Layers renderer is active. Lists allow combinations such as Jump = Burst +
/// Strobe; an empty list disables that event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DjLinkEffectsConfig {
    pub play: Vec<crate::layers::EffectCfg>,
    pub cue: Vec<crate::layers::EffectCfg>,
    pub cue_release: Vec<crate::layers::EffectCfg>,
    pub on_air: Vec<crate::layers::EffectCfg>,
    pub off_air: Vec<crate::layers::EffectCfg>,
    pub loop_start: Vec<crate::layers::EffectCfg>,
    pub loop_wrap: Vec<crate::layers::EffectCfg>,
    pub loop_end: Vec<crate::layers::EffectCfg>,
    pub jump: Vec<crate::layers::EffectCfg>,
    pub phrase_change: Vec<crate::layers::EffectCfg>,
    pub fill_in: Vec<crate::layers::EffectCfg>,
}

impl DjLinkEffectsConfig {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn event(&self, event: usize) -> &[crate::layers::EffectCfg] {
        use crate::state::*;
        match event {
            DJ_EVENT_PLAY => &self.play,
            DJ_EVENT_CUE => &self.cue,
            DJ_EVENT_CUE_RELEASE => &self.cue_release,
            DJ_EVENT_ON_AIR => &self.on_air,
            DJ_EVENT_OFF_AIR => &self.off_air,
            DJ_EVENT_LOOP_START => &self.loop_start,
            DJ_EVENT_LOOP_WRAP => &self.loop_wrap,
            DJ_EVENT_LOOP_END => &self.loop_end,
            DJ_EVENT_JUMP => &self.jump,
            DJ_EVENT_PHRASE => &self.phrase_change,
            DJ_EVENT_FILL => &self.fill_in,
            _ => &[],
        }
    }
}

fn dj_effect(
    kind: crate::layers::EffectKind,
    intensity: f32,
    size: f32,
    radius: f32,
    duration: f32,
) -> crate::layers::EffectCfg {
    crate::layers::EffectCfg {
        kind,
        intensity,
        size,
        radius,
        duration,
        ..Default::default()
    }
}

impl Default for DjLinkEffectsConfig {
    fn default() -> Self {
        use crate::layers::EffectKind as E;
        Self {
            play: vec![dj_effect(E::Burst, 1.4, 1.25, 0.7, 1.1)],
            cue: vec![dj_effect(E::Burst, 1.15, 0.7, 0.82, 0.7)],
            cue_release: vec![dj_effect(E::Collapse, 0.8, 0.7, 0.82, 0.65)],
            on_air: vec![dj_effect(E::Swoosh, 1.5, 1.8, 0.8, 1.35)],
            off_air: vec![dj_effect(E::Collapse, 1.1, 1.2, 0.8, 1.1)],
            loop_start: vec![dj_effect(E::Ring, 1.7, 1.1, 0.5, 1.2)],
            loop_wrap: vec![dj_effect(E::Ring, 1.35, 0.85, 0.5, 0.75)],
            loop_end: vec![dj_effect(E::Ring, 1.15, 1.2, 0.5, 0.9)],
            jump: vec![
                dj_effect(E::Burst, 2.0, 1.5, 0.85, 1.25),
                dj_effect(E::Strobe, 1.0, 1.0, 0.5, 0.22),
            ],
            phrase_change: Vec::new(),
            fill_in: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RhythmConfig {
    pub source: RhythmSource,
    /// Exact operating-system MIDI input port name. None means no port selected;
    /// it never silently substitutes another device after a disconnect.
    pub midi_port: Option<String>,
    /// 0 follows the reported tempo master. 1..6 pins one player number, useful
    /// with hardware that broadcasts beat packets but not full status to listeners.
    pub pro_dj_link_player: u8,
    /// Unused player number used only as the dbserver query identity. Gate never
    /// sends transport/master commands. XDJ-XZ decks occupy 1 and 2, so 3 is the
    /// safe default; metadata queries are refused if that number is observed.
    pub pro_dj_link_metadata_player: u8,
    /// IPv4 address of the DJ-network interface. Empty observes all usable NICs.
    pub pro_dj_link_interface: String,
    /// Disable peer announcements. This is stricter but misses unicast status on
    /// hardware that only sends rich state to announced peers.
    pub pro_dj_link_passive: bool,
    /// Play a simulated set on two virtual CDJs (players 1 and 2) instead of
    /// listening to the network: for testing a gate with no CDJs. Its packets
    /// go through the same handlers as real ones (`prolink_sim.rs`).
    pub pro_dj_link_simulated: bool,
    /// Shift the lighting clock relative to the external input to compensate for LED/audio
    /// transport latency. Positive values make the visual beat happen later.
    pub latency_ms: f32,
    /// If the external clock stops arriving, keep the show moving from this audio detector.
    pub fallback_to_audio: bool,
    pub fallback_audio_source: u32,
    /// Scene-owned classic-renderer reactions. Omitted from JSON while default
    /// so existing config fixtures and files remain stable.
    #[serde(default, skip_serializing_if = "DjLinkEffectsConfig::is_default")]
    pub pro_dj_link_effects: DjLinkEffectsConfig,
}

impl Default for RhythmConfig {
    fn default() -> Self {
        Self {
            source: RhythmSource::LayerAudio,
            midi_port: None,
            pro_dj_link_player: 0,
            pro_dj_link_metadata_player: 3,
            pro_dj_link_interface: String::new(),
            pro_dj_link_passive: false,
            pro_dj_link_simulated: false,
            latency_ms: 0.0,
            fallback_to_audio: true,
            fallback_audio_source: 0,
            pro_dj_link_effects: DjLinkEffectsConfig::default(),
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            sources: vec![AudioSourceConfig {
                id: "main".into(),
                kind: AudioSourceKind::Device {
                    device: None,
                    channels: Vec::new(),
                    loopback: false,
                },
                gain: 1.0,
                brightness_follows_audio: false,
            }],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderConfig {
    pub fps: f32,
    pub master_brightness: f32,
    pub master_speed: f32,
    /// Floor input level 0..1: scales every tap, pen stroke and effect pad
    /// from every client (the play surface), so an operator can turn the
    /// crowd's input all the way down without touching the layers. Live
    /// override like the master hue — deliberately not part of `SavedStack`.
    pub floor_level: f32,
    /// Master hue ("warm colors now"): when enabled, the final composite is
    /// pulled toward `master_hue`. Deliberately NOT part of `SavedStack` — it
    /// is a live operator override and must survive scene changes.
    pub master_hue_enabled: bool,
    /// Target hue in turns 0..1, the same convention as `LayerCfg::hue`.
    pub master_hue: f32,
    /// Pull strength 0..1. At 1 every saturated pixel lands on the target hue
    /// (value and saturation still vary, so patterns keep their shape).
    pub master_hue_amount: f32,
    /// Loose mask amount 0..1: hues near the target always snap to it; the
    /// further this is turned up, the more far-off hues keep their identity —
    /// flourishes survive instead of being crushed. 0 = strict pull.
    /// Was a bool through v0.10.15 (the shader always consumed it as a float);
    /// old configs and recordings still parse via `de_loose_amount`.
    #[serde(deserialize_with = "de_loose_amount", default)]
    pub master_hue_loose: f32,
    /// Duration of an operator-triggered scene, stack, or patch handoff. The
    /// outgoing and incoming renderers remain live for the whole crossfade.
    pub manual_transition_secs: f32,
    /// Load shedding: skip rendering the off-air Ready bus (its preview goes
    /// dark, nothing on the wire changes). The bus is a whole second render
    /// per frame while a scene is prepared.
    pub ready_bus_paused: bool,
    /// When set, drive the lighting beat clock at this BPM instead of following
    /// the audio detector. Half/normal/double time is applied afterward.
    pub manual_bpm: Option<f32>,
    /// Musical clock presented to lighting effects. Tempo detection remains at the
    /// source rate; this only changes the beat phase/BPM consumed by the show.
    pub beat_time: BeatTime,
    /// Autopilot: slow mean-reverting random walk over layer parameters, so an
    /// unattended show keeps evolving for hours. Each layer's `walk_amount` scales
    /// how far its parameters may wander from where the sliders are set.
    pub walk_enabled: bool,
    /// Also walk WHICH layers play (Gray-code style: one layer fades in or out per
    /// step), on top of the parameter walk.
    pub walk_layers: bool,
    /// Never fewer than this many of the enabled layers playing at once.
    pub walk_min_layers: u32,
    /// Walk rate multiplier (1.0 ≈ minutes-scale evolution).
    pub walk_speed: f32,
    /// Global multiplier on every layer's walk amount: how FAR parameters wander.
    /// 1.0 = subtle; 2-3 = clearly visible evolution.
    pub walk_depth: f32,
    /// Local wall-clock time, `"HH:MM"`, at which every layer's accumulated
    /// phase is zeroed once a day. `None` never resets.
    ///
    /// Phase grows for as long as a layer stays in the stack, and crosses to the
    /// GPU as an f32, so the per-frame step eventually quantizes into visible
    /// stepping. Most kinds dodge that via `phase_period` or `split_phase`, but
    /// the noise-driven ones (Fire, NoiseField, NoiseColor) have no period to
    /// wrap to and no integer to split off — for those the only cure is to start
    /// the clock over, which is a visible jump. So it is scheduled for an hour
    /// when nobody can see the array: the Gate is outdoors and washed out by
    /// daylight roughly 09:00–17:00.
    pub phase_reset_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BeatTime {
    Half,
    #[default]
    Normal,
    Double,
}

impl BeatTime {
    pub fn multiplier(self) -> f32 {
        match self {
            Self::Half => 0.5,
            Self::Normal => 1.0,
            Self::Double => 2.0,
        }
    }
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            fps: 60.0,
            master_brightness: 1.0,
            master_speed: 1.0,
            floor_level: 1.0,
            ready_bus_paused: false,
            master_hue_enabled: false,
            master_hue: 0.0,
            master_hue_amount: 1.0,
            master_hue_loose: 0.0,
            manual_transition_secs: 3.0,
            manual_bpm: None,
            beat_time: BeatTime::Normal,
            walk_enabled: true,
            walk_layers: false,
            walk_min_layers: 2,
            walk_speed: 1.0,
            walk_depth: 1.0,
            phase_reset_at: Some("12:00".into()),
        }
    }
}

/// Bad Apple!! (plans/bad-apple.md). The video itself is imported into the
/// config dir (`badapple::data_dir`), not kept here.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BadAppleConfig {
    /// Take over the array while a CDJ plays a track titled Bad Apple,
    /// following that deck's playhead.
    pub follow_dj_link: bool,
    /// Added to the deck's playhead: positive shows a later frame. For a
    /// version of the song whose intro differs from the video's.
    pub offset_ms: i32,
    pub mapping: crate::badapple::Mapping,
    /// What a deck playing it shows: a mask over the show, or the video.
    pub deck_look: crate::badapple::Look,
    /// Hue in turns; negative = white.
    pub hue: f32,
    /// Light the shadows instead of the background.
    pub invert: bool,
    /// Where the Gate fetches the video at runtime (a provider page or a
    /// direct MP4; plans/bad-apple.md phase 2).
    pub source_url: String,
    /// Fetch `source_url` when nothing is stored, and keep trying until it
    /// works. Removing the video turns this off.
    pub auto_download: bool,
}

/// The widely mirrored YouTube upload of the PV: its 360p muxed MP4 (H.264
/// and AAC) is what the media resolver picks.
pub const BAD_APPLE_SOURCE_URL: &str = "https://www.youtube.com/watch?v=FtutLA63Cp8";

impl Default for BadAppleConfig {
    fn default() -> Self {
        Self {
            follow_dj_link: true,
            offset_ms: 0,
            mapping: crate::badapple::Mapping::Wrap,
            deck_look: crate::badapple::Look::Mask,
            hue: -1.0,
            invert: false,
            source_url: BAD_APPLE_SOURCE_URL.into(),
            auto_download: true,
        }
    }
}

/// Automated "taps": fire a burst on every beat at a point that orbits the ring —
/// the automated version of tapping the preview in a circle on the beat, which
/// makes fun spiral effects.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BeatTapConfig {
    pub enabled: bool,
    /// Which audio source's beat drives the taps.
    pub audio_source: u32,
    /// Orbit speed in turns per beat; negative reverses. 0.0833 = one lap / 12 beats.
    pub spin: f32,
    /// Slowly drift the spin speed (autopilot-style), so the spiral keeps changing.
    pub vary: bool,
    /// Tap position radius, 0 (center) .. 1 (outer edge).
    pub radius: f32,
    pub intensity: f32,
    /// Hue in turns; negative = white.
    pub hue: f32,
    /// Fire on every Nth beat (1 = every beat).
    pub every: u32,
}

impl Default for BeatTapConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            audio_source: 0,
            spin: 0.0833,
            vary: true,
            radius: 0.8,
            intensity: 0.7,
            hue: -1.0,
            every: 1,
        }
    }
}

/// Where a playlist entry's media lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistKind {
    /// A web URL — downloaded into the local media cache so playback never
    /// depends on venue internet.
    Url,
    /// A file on the Gate machine (added directly or found in a watched folder).
    LocalFile,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    /// Stable id; also names the cache file and the /media/file/{id} route.
    pub id: String,
    pub title: String,
    /// URL or absolute local path.
    pub source: String,
    pub kind: PlaylistKind,
    /// Set when this entry was auto-discovered in a watched folder (its value is
    /// that folder), so folder rescans can reconcile without touching manual adds.
    #[serde(default)]
    pub from_dir: String,
}

/// Video playlist: URLs added by any client plus files discovered in watched
/// folders on the Gate machine. URL entries are cached to disk in the background.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    pub playlist: Vec<PlaylistEntry>,
    /// Folders on the Gate machine scanned (recursively) for video files.
    pub dirs: Vec<String>,
    /// Advance to the next playlist entry when one finishes playing.
    pub auto_advance: bool,
}

/// The playground's submissions (empyreangate.org), pulled into the Patch
/// tab's Submissions drawer. The site lists its queue behind an admin
/// token; this backend fetches with it (`/patch/submissions*` on the
/// operator port, loopback only), so the token never reaches a browser.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubmissionsConfig {
    /// The site whose `/api/submissions` holds the queue.
    pub site_url: String,
    /// Its admin token (the site repo's `ADMIN_TOKEN` secret). Blank in
    /// every config sent to a remote client and kept across a remote
    /// `SetConfig`, like the admin token: it is typed on the Gate machine.
    pub token: String,
}

impl Default for SubmissionsConfig {
    fn default() -> Self {
        Self {
            site_url: "https://empyreangate.org".into(),
            token: String::new(),
        }
    }
}

/// Self-update behavior (see `updater.rs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    /// Poll GitHub Releases for newer versions (startup + every 6 h).
    pub auto_check: bool,
    /// Install updates as soon as they are found. The swap is a seamless takeover,
    /// but taking an update mid-show is the operator's call — off by default.
    pub auto_install: bool,
    /// Local wall-clock `"HH:MM"` at which a client sitting in show mode leaves it,
    /// or `None` to never.
    ///
    /// Show mode hides the chrome an update is offered through, so a rig left in it
    /// with `auto_install` switched off for the night would never take an update
    /// again. Dropping out of show mode each morning is what makes "suppress it for
    /// tonight" mean tonight rather than forever.
    ///
    /// Same shape and the same reasoning as `RenderConfig::phase_reset_at`: pick an
    /// hour when the Gate is washed out by daylight and nobody is watching it.
    pub leave_show_at: Option<String>,
}

/// The crew's AI agents (see `agent::session`). Machine-local: the key and
/// the spend belong to the machine that makes the calls, so a follower
/// adopting the leader's show keeps its own. The key itself is not here (it
/// would travel with snapshots and reports): see `agent::key`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AiConfig {
    /// The Claude model the agents run on.
    pub model: String,
    /// Most one request may cost, in US dollars.
    pub request_cap_usd: f32,
    /// Most all requests together may cost in one night (noon to noon,
    /// local time), in US dollars.
    pub night_cap_usd: f32,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            model: crate::agent::anthropic::DEFAULT_MODEL.into(),
            request_cap_usd: 2.0,
            night_cap_usd: 20.0,
        }
    }
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install: false,
            leave_show_at: Some("09:00".into()),
        }
    }
}

/// Desktop window bookkeeping, so a restart (or self-update handover) restores the
/// same set of windows. Geometry itself is persisted per-label by
/// tauri-plugin-window-state; this only remembers WHICH aux windows were open.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowsConfig {
    /// Tabs with a popped-out window open (e.g. "control", "live").
    pub aux_open: Vec<String>,
    /// Create a shortcut in this Windows user's Startup folder. The shortcut is
    /// refreshed each launch so self-updated versioned binaries do not go stale.
    pub launch_at_startup: bool,
}

/// A named, reusable capture of the layer stack and the motion settings that
/// shape it. Saved with the main config so every control device sees the same
/// library and it survives backend restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedStack {
    pub id: String,
    pub name: String,
    pub layers: Vec<LayerCfg>,
    /// Scene-level output level, kept with Ready so preview and Take agree.
    pub master_brightness: f32,
    pub master_speed: f32,
    pub walk_enabled: bool,
    pub walk_layers: bool,
    pub walk_min_layers: u32,
    pub walk_speed: f32,
    pub walk_depth: f32,
    #[serde(default, skip_serializing_if = "DjLinkEffectsConfig::is_default")]
    pub dj_link_effects: DjLinkEffectsConfig,
}

/// A pixel-free recording of a live performance. The initial look plus timestamped
/// control messages recreate long sessions without storing rendered RGB frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPerformance {
    pub id: String,
    pub name: String,
    pub initial_stack: SavedStack,
    pub initial_patch: Option<String>,
    pub duration_secs: f32,
    pub events: Vec<PerformanceEvent>,
}

impl Default for SavedPerformance {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled performance".into(),
            initial_stack: SavedStack::default(),
            initial_patch: None,
            duration_secs: 0.0,
            events: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerformanceEvent {
    pub at_secs: f32,
    #[serde(flatten)]
    pub action: PerformanceAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PerformanceAction {
    SetLook {
        stack: SavedStack,
        patch: Option<String>,
    },
    AddLayer {
        layer: LayerCfg,
    },
    UpdateLayer {
        index: usize,
        layer: LayerCfg,
    },
    RemoveLayer {
        index: usize,
    },
    MoveLayer {
        from: usize,
        to: usize,
    },
    SetMaster {
        brightness: Option<f32>,
        speed: Option<f32>,
        /// Absent in recordings made before v0.11.0.
        #[serde(default)]
        floor: Option<f32>,
    },
    SetMasterHue {
        enabled: Option<bool>,
        hue: Option<f32>,
        amount: Option<f32>,
        /// 0..1 since v0.10.16; recordings made when this was a bool replay
        /// as 0/1 (see `de_loose_amount_opt`).
        #[serde(deserialize_with = "de_loose_amount_opt", default)]
        loose: Option<f32>,
    },
    TriggerEffect {
        effect: crate::layers::EffectCfg,
    },
    Paint {
        pen: crate::layers::PenKind,
        points: Vec<crate::layers::DabPoint>,
        hue: f32,
        saturation: f32,
        brightness: f32,
        size: f32,
        intensity: f32,
    },
    PatchActivate {
        id: Option<String>,
    },
    PatchParam {
        node: String,
        param: String,
        value: f32,
    },
}

/// A playlist entry that runs a game world instead of (strictly: on top of) a
/// scene — "2am: twenty minutes of Ecosystem". The zero-player attract mode is
/// what makes an unattended game segment viable (plans/game-mode.md). The
/// entry's stack still crossfades in underneath and is what the array reveals
/// when the game fades out at the next cue.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameCue {
    pub game: crate::game::GameKind,
    /// Species count / palette slots for the sim.
    pub species: u8,
}

impl Default for GameCue {
    fn default() -> Self {
        Self {
            game: crate::game::GameKind::Rps,
            species: 3,
        }
    }
}

/// One timed composition in a saved unattended show. The stack is embedded rather
/// than referenced by id so a playlist remains intact if its source scene is later
/// edited or deleted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShowPlaylistEntry {
    pub id: String,
    pub name: String,
    pub stack: SavedStack,
    /// Time from this scene's arrival until the scheduler advances.
    pub duration_secs: f32,
    /// Crossfade time when entering this scene.
    pub transition_secs: f32,
    /// Present = this cue runs a game world over its scene. Skipped when
    /// absent so existing configs and the fixture serialize unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game: Option<GameCue>,
    /// Embedded so deleting the source recording does not break an authored show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub performance: Option<SavedPerformance>,
}

impl Default for ShowPlaylistEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled scene".into(),
            stack: SavedStack::default(),
            duration_secs: 1_800.0,
            transition_secs: 20.0,
            game: None,
            performance: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPlaylist {
    pub id: String,
    pub name: String,
    pub entries: Vec<ShowPlaylistEntry>,
    /// Continue from the first entry after the last one finishes.
    pub repeat: bool,
}

impl Default for SavedPlaylist {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled show".into(),
            entries: Vec::new(),
            repeat: true,
        }
    }
}

/// Runtime selection for the backend-owned unattended show. The active index is
/// persisted at each change, so a headless restart resumes the same playlist.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ShowSchedulerConfig {
    pub enabled: bool,
    pub active_playlist_id: String,
    pub current_index: u32,
}

impl Default for SavedStack {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: "Untitled stack".into(),
            layers: Vec::new(),
            master_brightness: 1.0,
            master_speed: 1.0,
            walk_enabled: false,
            walk_layers: false,
            walk_min_layers: 1,
            walk_speed: 1.0,
            walk_depth: 1.0,
            dj_link_effects: DjLinkEffectsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub geometry: GeometryConfig,
    pub output: OutputConfig,
    pub server: ServerConfig,
    /// The internet-facing play surface (second listener). Off by default.
    pub public: PublicConfig,
    /// The playground's submission queue (empyreangate.org) for the Patch tab.
    pub submissions: SubmissionsConfig,
    pub peer: PeerConfig,
    pub audio: AudioConfig,
    pub rhythm: RhythmConfig,
    pub render: RenderConfig,
    pub update: UpdateConfig,
    pub ai: AiConfig,
    pub windows: WindowsConfig,
    pub video: VideoConfig,
    pub beat_taps: BeatTapConfig,
    /// Bad Apple!! (plans/bad-apple.md): how the imported video follows the
    /// decks and how it looks on the ring.
    pub bad_apple: BadAppleConfig,
    /// Register the app to launch at login (per-user Run key; survives
    /// self-updates because the running exe re-registers itself at startup).
    pub autostart: bool,
    pub layers: Vec<LayerCfg>,
    /// Named layer-stack captures shared by all clients.
    pub saved_stacks: Vec<SavedStack>,
    /// The independently rendered off-air look prepared for the next manual take.
    /// `None` means the operator has not loaded the Ready bus yet.
    pub ready_stack: Option<SavedStack>,
    /// Pixel-free, backend-replayable performance captures.
    pub saved_performances: Vec<SavedPerformance>,
    /// Reusable timed shows and the currently running selection.
    pub saved_playlists: Vec<SavedPlaylist>,
    pub show_scheduler: ShowSchedulerConfig,
    /// Known client devices (see `ClientRecord`).
    pub clients: Vec<ClientRecord>,
    /// Id of the node-graph patch the engine renders instead of the layer
    /// stack; `None` renders the stack (a dev-time bridge until the stack is
    /// retired — see `plans/node-graph.md`).
    pub active_patch: Option<String>,
}

impl AppConfig {
    /// The playlist the show scheduler is actually running, if any. "Enabled" on
    /// its own is not enough — the selection can point at a deleted or empty
    /// playlist, in which case nothing is being driven. Shared by the engine's
    /// cue clock and by the test-mode gate so both agree on what "a show is
    /// running" means.
    pub fn running_show(&self) -> Option<&SavedPlaylist> {
        if !self.show_scheduler.enabled {
            return None;
        }
        self.saved_playlists
            .iter()
            .find(|p| p.id == self.show_scheduler.active_playlist_id && !p.entries.is_empty())
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            geometry: GeometryConfig::default(),
            output: OutputConfig::default(),
            server: ServerConfig::default(),
            public: PublicConfig::default(),
            submissions: SubmissionsConfig::default(),
            peer: PeerConfig::default(),
            audio: AudioConfig::default(),
            rhythm: RhythmConfig::default(),
            render: RenderConfig::default(),
            update: UpdateConfig::default(),
            ai: AiConfig::default(),
            windows: WindowsConfig::default(),
            video: VideoConfig::default(),
            beat_taps: BeatTapConfig::default(),
            bad_apple: BadAppleConfig::default(),
            autostart: false,
            layers: default_layer_stack(),
            saved_stacks: Vec::new(),
            ready_stack: None,
            saved_performances: Vec::new(),
            saved_playlists: Vec::new(),
            show_scheduler: ShowSchedulerConfig::default(),
            clients: Vec::new(),
            active_patch: None,
        }
    }
}

impl AppConfig {
    /// Reject values that can panic, overflow protocol fields, or allocate beyond
    /// the workload the engine is designed and tested to sustain.
    pub fn validate(&self) -> Result<(), String> {
        if self.geometry.spokes == 0 || self.geometry.pixels_per_spoke == 0 {
            return Err("geometry must have at least one spoke and one pixel per spoke".into());
        }
        let pixels = (self.geometry.spokes as usize)
            .checked_mul(self.geometry.pixels_per_spoke as usize)
            .ok_or_else(|| "geometry pixel count overflowed".to_string())?;
        if pixels > MAX_PIXEL_COUNT {
            return Err(format!(
                "geometry requests {pixels} pixels; the tested limit is {MAX_PIXEL_COUNT}"
            ));
        }
        if self.output.pixels_per_universe == 0 || self.output.pixels_per_universe > 170 {
            return Err("pixels per universe must be between 1 and 170".into());
        }
        if self.output.start_universe == 0 || self.output.start_universe as u32 > MAX_E131_UNIVERSE
        {
            return Err(format!(
                "start universe must be between 1 and {MAX_E131_UNIVERSE}"
            ));
        }
        if self.output.sync_universe as u32 > MAX_E131_UNIVERSE {
            return Err(format!(
                "sync universe must be 0 or between 1 and {MAX_E131_UNIVERSE}"
            ));
        }
        if self.output.strings_per_controller == 0 {
            return Err("strings per controller must be at least 1".into());
        }
        let universes_per_spoke = self
            .geometry
            .pixels_per_spoke
            .div_ceil(self.output.pixels_per_universe as u32);
        let universe_count = universes_per_spoke
            .checked_mul(self.geometry.spokes)
            .ok_or_else(|| "sACN universe count overflowed".to_string())?;
        let last_universe = self.output.start_universe as u32 + universe_count.saturating_sub(1);
        if last_universe > MAX_E131_UNIVERSE {
            return Err(format!(
                "geometry reaches universe {last_universe}; E1.31 data universes stop at {MAX_E131_UNIVERSE}"
            ));
        }
        if self.layers.len() > crate::layers::MAX_LAYERS {
            return Err(format!(
                "live stack has {} layers; the limit is {}",
                self.layers.len(),
                crate::layers::MAX_LAYERS
            ));
        }
        if self.audio.sources.len() > crate::layers::MAX_AUDIO_SOURCES {
            return Err(format!(
                "{} audio sources configured; the limit is {}",
                self.audio.sources.len(),
                crate::layers::MAX_AUDIO_SOURCES
            ));
        }
        if let Some(stack) = self
            .saved_stacks
            .iter()
            .chain(
                self.saved_playlists
                    .iter()
                    .flat_map(|playlist| playlist.entries.iter().map(|entry| &entry.stack)),
            )
            .find(|stack| stack.layers.len() > crate::layers::MAX_LAYERS)
        {
            return Err(format!(
                "saved stack '{}' has {} layers; the limit is {}",
                stack.name,
                stack.layers.len(),
                crate::layers::MAX_LAYERS
            ));
        }
        if self.server.port == 0 {
            return Err("server port must be between 1 and 65535".into());
        }
        if !matches!(self.server.bind.as_str(), "0.0.0.0" | "127.0.0.1") {
            return Err(
                "server bind must be 0.0.0.0 (LAN + local) or 127.0.0.1 (local only)".into(),
            );
        }
        if self.clients.len() > MAX_CLIENT_RECORDS {
            return Err(format!(
                "{} remembered clients; the limit is {MAX_CLIENT_RECORDS}",
                self.clients.len()
            ));
        }
        if !self.peer.follow.trim().is_empty() {
            if self.peer.allow_backup {
                return Err(
                    "an instance cannot both follow a leader and allow a backup of its own \
                     — pick one role per instance"
                        .into(),
                );
            }
            if self.peer.follow.trim().chars().any(char::is_whitespace) {
                return Err("the leader address must not contain spaces".into());
            }
        }
        if self.peer.watchdog_ms < 500 {
            return Err("the backup watchdog must be at least 500 ms".into());
        }
        Ok(())
    }
}

/// Merge a peer instance's config into ours, adopting the SHOW — what the array
/// does — while keeping every machine-local fact. Used in both directions of
/// the leader/backup relationship: a follower mirroring its leader, and a
/// returned leader reclaiming state from the backup that covered the outage.
///
/// Kept: `server` (own port/tokens — a remote snapshot has the admin token
/// redacted anyway), `peer` (own role), `output.interface` (a NIC on another
/// machine), `output.enabled` is adopted (a backup must mirror whether the show
/// transmits at all), `audio` (device names don't exist on this machine),
/// `rhythm` inputs ARE adopted (PRO DJ LINK is network-wide; a missing MIDI
/// port degrades to the audio fallback, which is this app's normal behavior),
/// `windows`/`autostart`/`update` (local machine policy), `clients` (own
/// device list).
pub fn adopt_show_config(local: &mut AppConfig, remote: AppConfig) {
    let server = local.server.clone();
    let peer = local.peer.clone();
    let interface = local.output.interface.clone();
    let audio = local.audio.clone();
    let windows = local.windows.clone();
    let update = local.update.clone();
    let ai = local.ai.clone();
    let autostart = local.autostart;
    let clients = local.clients.clone();
    *local = remote;
    local.server = server;
    local.peer = peer;
    local.output.interface = interface;
    local.audio = audio;
    local.windows = windows;
    local.update = update;
    local.ai = ai;
    local.autostart = autostart;
    local.clients = clients;
}

/// A stack that looks good out of the box: deep noise base, harmonic rings riding
/// the bass, sparkles on the treble, and beat rings — followed by a shelf of
/// ready-tuned layers that ship switched OFF, so an operator can bring a spiral
/// or a fire in with one tap instead of building it from the kind picker. The
/// autopilot only walks enabled layers, so the shelf stays dark until asked.
fn default_layer_stack() -> Vec<LayerCfg> {
    vec![
        LayerCfg {
            kind: LayerKind::NoiseColor,
            name: "Nebula base".into(),
            blend: BlendMode::AlphaOver,
            opacity: 1.0,
            speed: 0.25,
            scale: 1.2,
            audio_amount: 0.3,
            hue: 0.65,
            hue_range: 0.25,
            brightness: 0.5,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::RadialWaves,
            name: "Harmonic rings".into(),
            blend: BlendMode::Add,
            opacity: 0.6,
            speed: 1.0,
            scale: 1.0,
            audio_amount: 0.8,
            hue: 0.55,
            hue_range: 0.1,
            param_a: 3.0,
            param_b: 4.0,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Sparkle,
            name: "Treble glitter".into(),
            blend: BlendMode::Add,
            opacity: 0.7,
            speed: 1.0,
            audio_amount: 0.9,
            hue: 0.12,
            hue_range: 0.05,
            saturation: 0.3,
            param_a: 0.15,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::BeatRings,
            name: "Beat rings".into(),
            blend: BlendMode::Add,
            opacity: 0.8,
            audio_amount: 1.0,
            hue: 0.85,
            hue_range: 0.0,
            param_a: 0.08,
            ..Default::default()
        },
        // ---- The shelf: tuned, off by default. Parameters borrowed from the
        // ---- scene studies in src/scenes.ts so each reads well the moment
        // ---- it is switched on.
        LayerCfg {
            kind: LayerKind::Spiral,
            name: "Gold spiral".into(),
            enabled: false,
            blend: BlendMode::Add,
            opacity: 0.48,
            speed: 0.36,
            scale: 0.62,
            audio_amount: 0.08,
            hue: 0.085,
            hue_range: 0.13,
            saturation: 0.9,
            brightness: 0.82,
            walk_amount: 0.14,
            param_a: 0.28,
            param_b: 0.68,
            param_c: 0.42,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Plasma,
            name: "Purple glowscape".into(),
            enabled: false,
            blend: BlendMode::Screen,
            opacity: 0.54,
            speed: 0.34,
            scale: 0.68,
            audio_amount: 0.08,
            hue: 0.69,
            hue_range: 0.14,
            saturation: 0.86,
            brightness: 0.68,
            walk_amount: 0.16,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Fire,
            name: "Banked embers".into(),
            enabled: false,
            blend: BlendMode::Screen,
            opacity: 0.4,
            speed: 0.4,
            scale: 0.62,
            audio_amount: 0.12,
            hue: 0.015,
            hue_range: 0.1,
            saturation: 0.93,
            brightness: 0.7,
            walk_amount: 0.16,
            param_a: 0.42,
            param_b: 0.34,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Meteors,
            name: "Drifting coals".into(),
            enabled: false,
            blend: BlendMode::Add,
            opacity: 0.32,
            speed: 0.68,
            scale: 1.0,
            audio_amount: 0.16,
            hue: 0.035,
            hue_range: 0.12,
            saturation: 0.86,
            brightness: 0.94,
            walk_amount: 0.12,
            param_a: 0.12,
            param_b: 0.1,
            param_c: 0.18,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Warp,
            name: "Star current".into(),
            enabled: false,
            blend: BlendMode::Add,
            opacity: 0.32,
            speed: 0.42,
            scale: 0.8,
            audio_amount: 0.06,
            hue: 0.57,
            hue_range: 0.25,
            saturation: 0.55,
            brightness: 0.9,
            walk_amount: 0.1,
            param_a: 0.1,
            param_b: 0.16,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Interference,
            name: "Interstellar veil".into(),
            enabled: false,
            blend: BlendMode::Screen,
            opacity: 0.58,
            speed: 0.32,
            scale: 0.52,
            audio_amount: 0.06,
            hue: 0.63,
            hue_range: 0.2,
            saturation: 0.82,
            brightness: 0.72,
            walk_amount: 0.16,
            param_a: 0.2,
            param_b: 0.62,
            param_c: 0.3,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::SpokeChase,
            name: "Processional light".into(),
            enabled: false,
            blend: BlendMode::Add,
            opacity: 0.16,
            speed: 0.4,
            scale: 0.8,
            audio_amount: 0.12,
            hue: 0.62,
            hue_range: 0.32,
            saturation: 0.58,
            brightness: 0.84,
            walk_amount: 0.1,
            param_a: 0.1,
            param_b: 0.14,
            ..Default::default()
        },
        LayerCfg {
            kind: LayerKind::Rainbow,
            name: "Journey wash".into(),
            enabled: false,
            blend: BlendMode::Max,
            opacity: 0.3,
            speed: 0.42,
            scale: 0.72,
            audio_amount: 0.04,
            hue: 0.04,
            hue_range: 0.34,
            saturation: 0.82,
            brightness: 0.48,
            walk_amount: 0.12,
            param_a: 0.28,
            ..Default::default()
        },
    ]
}

pub fn config_path() -> PathBuf {
    // Override for tests / portable installs / running several isolated instances.
    if let Ok(p) = std::env::var("EMPYREAN_CONFIG") {
        return PathBuf::from(p);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("EmpyreanGate")
        .join("config.json")
}

pub fn load() -> AppConfig {
    let path = config_path();
    let file_lock = match ConfigFileLock::acquire(&path) {
        Ok(lock) => Some(lock),
        Err(e) => {
            log::error!("cannot lock config {}: {e}", path.display());
            None
        }
    };
    let tmp = path.with_extension("json.tmp");
    let bak = path.with_extension("json.bak");
    // A broken main config falls back to the .bak kept by `save` — losing the
    // config wouldn't just reset the show, it would regenerate the sACN CID.
    let mut recovered = false;
    let mut cfg = match read_config(&path) {
        Ok(cfg) => {
            log::info!("loaded config from {}", path.display());
            cfg
        }
        Err(e) if path.exists() => {
            log::error!(
                "config at {} is invalid ({e}); trying recovery files",
                path.display()
            );
            recovered = true;
            load_recovery(&tmp, &bak)
        }
        Err(_) if tmp.exists() || bak.exists() => {
            // Main missing with recovery files present: a save may have been
            // interrupted between renames. A complete temp file is the newest
            // snapshot; the backup is the last known-good fallback.
            log::warn!("no config at {}; trying recovery files", path.display());
            recovered = true;
            load_recovery(&tmp, &bak)
        }
        Err(_) => {
            log::info!("no config at {}; using defaults", path.display());
            AppConfig::default()
        }
    };
    // First-run identities. Both must be written back immediately: the sACN CID in
    // particular is only useful if it is the SAME one next launch.
    let mut dirty = recovered; // rewrite a good main config after any fallback
    if cfg.server.join_token.is_empty() {
        cfg.server.join_token = generate_token();
        dirty = true;
    }
    if cfg.server.admin_token.is_empty() {
        cfg.server.admin_token = generate_token();
        dirty = true;
    }
    if cfg.server.staff_token.is_empty() {
        cfg.server.staff_token = generate_token();
        dirty = true;
    }
    if cfg.output.cid.is_empty() {
        cfg.output.cid = uuid::Uuid::new_v4().to_string();
        log::info!("generated sACN source CID {}", cfg.output.cid);
        dirty = true;
    }
    if cfg.geometry.migrate_old_default_radii() {
        log::info!(
            "geometry: moved the old default radii (25 / 8 ft) to the drawings' ({} / {} ft)",
            cfg.geometry.outer_radius_ft,
            cfg.geometry.inner_radius_ft
        );
        dirty = true;
    }
    if dirty {
        if file_lock.is_none() {
            log::error!(
                "generated/recovered config is not persisted because its lock is unavailable"
            );
        } else if let Err(e) = save_to_path(&cfg, &path) {
            log::error!(
                "failed to persist recovered/generated config {}: {e}",
                path.display()
            );
        }
    }
    // Isolated integration tests and parallel local instances can choose a port
    // without rewriting the persisted operator configuration.
    if let Some(port) = std::env::var("EMPYREAN_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        cfg.server.port = port;
    }
    cfg
}

fn read_config(path: &std::path::Path) -> Result<AppConfig, String> {
    std::fs::read_to_string(path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
        .and_then(|cfg: AppConfig| {
            cfg.validate()?;
            Ok(cfg)
        })
}

fn load_recovery(tmp: &std::path::Path, bak: &std::path::Path) -> AppConfig {
    for (kind, path) in [("temporary file", tmp), ("backup", bak)] {
        match read_config(path) {
            Ok(cfg) => {
                log::warn!("recovered config from {kind} {}", path.display());
                return cfg;
            }
            Err(e) if path.exists() => {
                log::error!("config {kind} {} unusable ({e})", path.display());
            }
            Err(_) => {}
        }
    }
    log::error!("no usable config recovery file; using defaults");
    AppConfig::default()
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    crate::autostart::sync(cfg.autostart);
    let path = config_path();
    let _file_lock = ConfigFileLock::acquire(&path)
        .map_err(|e| format!("cannot lock {}: {e}", path.display()))?;
    save_to_path(cfg, &path).map_err(|e| format!("{}: {e}", path.display()))
}

struct ConfigFileLock {
    _file: std::fs::File,
}

impl ConfigFileLock {
    fn acquire(path: &std::path::Path) -> std::io::Result<Self> {
        use fs2::FileExt;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let lock_path = path.with_extension("json.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        file.lock_exclusive()?;
        Ok(Self { _file: file })
    }
}

fn save_to_path(cfg: &AppConfig, path: &std::path::Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // Crash-safe write: a plain overwrite truncates first, so a power cut
    // mid-save destroys the config (and with it the persistent sACN CID).
    // Instead: write + fsync a temp file, keep the previous config as .bak,
    // then rename into place — at every instant either the old file, the
    // backup, or the new file is intact, and `load` knows to try the .bak.
    let tmp = path.with_extension("json.tmp");
    let bak = path.with_extension("json.bak");
    use std::io::Write;
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if path.exists() {
        match std::fs::remove_file(&bak) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(path, &bak)?;
    }
    // If this rename fails, deliberately retain both the synced temp file and
    // the backup. `load` prefers the temp snapshot and can finish recovery.
    std::fs::rename(&tmp, path)?;

    // Persist the directory entry as well as the file contents on Unix. Windows
    // does not support opening directories through std::fs::File.
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compare fixtures without caring how git checked them out. `str::lines`
    /// splits on `\n` and drops a trailing `\r`, so this needs no escape
    /// sequences — which matters, because an earlier version of this helper was
    /// written through a shell heredoc that mangled `\r\n` into a real newline,
    /// quietly turning it into a no-op and only failing on Windows CI.
    /// `.gitattributes` pins these fixtures to LF as well; this is the backstop.
    fn normalize_lines(text: &str) -> String {
        text.lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string()
    }

    #[test]
    fn fixture_comparison_ignores_line_endings() {
        assert_eq!(normalize_lines("a\r\nb\r\n"), normalize_lines("a\nb"));
        assert_ne!(normalize_lines("a\nb"), normalize_lines("a\nc"));
    }

    /// The show machine's config was saved with the old 25 / 8 ft default, and
    /// must reach the drawings' radii on the next launch without anyone opening
    /// Settings. A hand-set geometry must not move.
    #[test]
    fn the_old_default_radii_move_to_the_drawings() {
        let new = GeometryConfig::default();
        let mut old = GeometryConfig {
            outer_radius_ft: 25.0,
            inner_radius_ft: 8.0,
            ..GeometryConfig::default()
        };
        assert!(old.migrate_old_default_radii());
        assert_eq!(
            (old.outer_radius_ft, old.inner_radius_ft),
            (new.outer_radius_ft, new.inner_radius_ft)
        );
        assert!(!old.migrate_old_default_radii(), "runs once");

        let mut set = GeometryConfig {
            outer_radius_ft: 25.0,
            inner_radius_ft: 7.5,
            ..GeometryConfig::default()
        };
        assert!(!set.migrate_old_default_radii());
        assert_eq!((set.outer_radius_ft, set.inner_radius_ft), (25.0, 7.5));
    }

    /// A config written by an older build has no `phase_reset_at`, and what it
    /// deserializes to decides whether an installation that has been running for
    /// months suddenly starts resetting its layer phases at noon. Container-level
    /// `#[serde(default)]` fills missing fields from `RenderConfig::default()`,
    /// not from `Option::default()`, so it does — which is intended, but it is a
    /// behaviour change on upgrade and belongs pinned rather than assumed.
    #[test]
    fn an_older_config_inherits_the_daily_phase_reset() {
        let older = serde_json::json!({
            "fps": 60.0,
            "master_brightness": 1.0,
            "master_speed": 1.0,
            "manual_bpm": null,
            "beat_time": "normal",
            "walk_enabled": true,
            "walk_layers": false,
            "walk_min_layers": 2,
            "walk_speed": 1.0,
            "walk_depth": 1.0,
        });
        let cfg: RenderConfig = serde_json::from_value(older).expect("older render config");
        assert_eq!(cfg.phase_reset_at.as_deref(), Some("12:00"));
        // …and an explicit null still means never.
        let opted_out = serde_json::json!({ "phase_reset_at": null });
        let cfg: RenderConfig = serde_json::from_value(opted_out).expect("opted-out config");
        assert_eq!(cfg.phase_reset_at, None);
        // Unchanged fields keep coming from Default, not from zero.
        assert_eq!(cfg.fps, 60.0);
    }

    #[test]
    fn audio_brightness_follow_is_opt_in_and_backwards_compatible() {
        let older = serde_json::json!({
            "id": "main",
            "kind": "device",
            "device": null,
            "channels": [],
            "loopback": false,
            "gain": 1.0
        });
        let source: AudioSourceConfig =
            serde_json::from_value(older).expect("older audio source config");
        assert!(!source.brightness_follows_audio);

        let mut opted_in = source;
        opted_in.brightness_follows_audio = true;
        let value = serde_json::to_value(opted_in).expect("serialize opted-in audio source");
        assert_eq!(value["brightness_follows_audio"], true);
    }

    /// The web UI's layout tests drive a mock backend that replays a committed
    /// snapshot of the default config (no GPU, no audio device, deterministic).
    /// A fixture that silently drifts from the real defaults would test a UI
    /// nobody runs, so it is regenerated from here rather than hand-maintained:
    /// `EMPYREAN_UPDATE_FIXTURES=1 cargo test fixture`.
    #[test]
    fn peer_leader_addr_parses_host_and_port() {
        let mut peer = PeerConfig::default();
        assert_eq!(peer.leader_addr(), None, "empty = standalone");
        peer.follow = "192.168.1.20".into();
        assert_eq!(peer.leader_addr(), Some(("192.168.1.20".into(), 9520)));
        peer.follow = "gate-backup:9600".into();
        assert_eq!(peer.leader_addr(), Some(("gate-backup".into(), 9600)));
        peer.follow = "  gate.local  ".into();
        assert_eq!(peer.leader_addr(), Some(("gate.local".into(), 9520)));
        // A suffix that is not a port stays part of the host.
        peer.follow = "weird:name".into();
        assert_eq!(peer.leader_addr(), Some(("weird:name".into(), 9520)));
    }

    #[test]
    fn peer_roles_are_validated() {
        let mut cfg = AppConfig::default();
        cfg.peer.follow = "leader.local".into();
        cfg.peer.act_as_backup = true;
        assert!(cfg.validate().is_ok(), "a plain backup follower is fine");

        cfg.peer.allow_backup = true;
        let err = cfg.validate().unwrap_err();
        assert!(
            err.contains("one role"),
            "an instance must not be leader and follower at once: {err}"
        );

        cfg.peer.allow_backup = false;
        cfg.peer.watchdog_ms = 100;
        assert!(
            cfg.validate().unwrap_err().contains("watchdog"),
            "a hair-trigger watchdog is a split brain waiting to happen"
        );
    }

    /// The show crosses machines; machine-local facts must not. This is the
    /// contract both directions of the leader/backup relationship rely on.
    #[test]
    fn adopting_a_show_keeps_machine_local_facts() {
        let mut local = AppConfig::default();
        local.server.port = 9600;
        local.server.join_token = "local-join".into();
        local.peer.follow = "leader.local".into();
        local.peer.act_as_backup = true;
        local.output.interface = "192.168.7.2".into();
        local.autostart = true;
        local.ai.night_cap_usd = 5.0;
        local.clients.push(ClientRecord {
            id: "ipad".into(),
            name: "Booth iPad".into(),
            revoked: false,
            admin: true,
            guardrail: Default::default(),
        });

        let mut remote = AppConfig::default();
        remote.server.port = 9520;
        remote.server.join_token = String::new(); // redacted-ish snapshot
        remote.output.interface = "10.0.0.5".into(); // the LEADER's NIC
        remote.output.cid = "8ea9ffbc-32bf-4bfd-9f66-01c1a4a06b6d".into();
        remote.output.enabled = true;
        remote.output.priority = 120;
        remote.render.master_brightness = 0.4;
        remote.active_patch = Some("patch-7".into());
        remote.layers.clear();
        remote.ai.night_cap_usd = 500.0;

        adopt_show_config(&mut local, remote);

        // The show came across…
        assert_eq!(local.output.cid, "8ea9ffbc-32bf-4bfd-9f66-01c1a4a06b6d");
        assert!(local.output.enabled);
        assert_eq!(local.output.priority, 120);
        assert_eq!(local.render.master_brightness, 0.4);
        assert_eq!(local.active_patch.as_deref(), Some("patch-7"));
        assert!(local.layers.is_empty());

        // …and the machine stayed itself.
        assert_eq!(local.server.port, 9600);
        assert_eq!(local.server.join_token, "local-join");
        assert_eq!(local.peer.follow, "leader.local");
        assert!(local.peer.act_as_backup);
        assert_eq!(local.output.interface, "192.168.7.2");
        assert!(local.autostart);
        assert_eq!(local.ai.night_cap_usd, 5.0);
        assert_eq!(local.clients.len(), 1, "own device list is kept");
    }

    /// The flourishes mask was a bool through v0.10.15; configs, saved
    /// performances, and stale client bundles still say true/false.
    #[test]
    fn legacy_loose_bools_read_as_full_or_zero_amount() {
        let cfg: AppConfig =
            serde_json::from_str(r#"{"render":{"master_hue_loose":true}}"#).unwrap();
        assert_eq!(cfg.render.master_hue_loose, 1.0);
        let cfg: AppConfig =
            serde_json::from_str(r#"{"render":{"master_hue_loose":false}}"#).unwrap();
        assert_eq!(cfg.render.master_hue_loose, 0.0);
        let cfg: AppConfig =
            serde_json::from_str(r#"{"render":{"master_hue_loose":0.35}}"#).unwrap();
        assert_eq!(cfg.render.master_hue_loose, 0.35);

        // A recorded performance event from an old capture replays too.
        let ev: PerformanceAction = serde_json::from_str(
            r#"{"action":"set_master_hue","enabled":true,"hue":0.1,"amount":0.5,"loose":true}"#,
        )
        .unwrap();
        assert!(matches!(
            ev,
            PerformanceAction::SetMasterHue {
                loose: Some(l),
                ..
            } if l == 1.0
        ));
    }

    #[test]
    fn peer_config_round_trips_and_tolerates_old_files() {
        // An old config.json with no peer section deserializes to defaults.
        let old: AppConfig = serde_json::from_str("{}").expect("empty config parses");
        assert_eq!(old.peer.follow, "");
        assert!(!old.peer.allow_backup && !old.peer.act_as_backup);
        assert_eq!(old.peer.watchdog_ms, 2000);

        let mut cfg = AppConfig::default();
        cfg.peer.follow = "leader:9521".into();
        cfg.peer.follow_token = "tok".into();
        cfg.peer.act_as_backup = true;
        let json = serde_json::to_string(&cfg).unwrap();
        let back: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.peer.follow, "leader:9521");
        assert_eq!(back.peer.follow_token, "tok");
        assert!(back.peer.act_as_backup);
    }

    #[test]
    fn default_config_fixture_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("default-config.json");
        // Compared as TEXT, not as parsed JSON: serde_json's default float parser
        // is allowed to land a ULP away from the value that was written, so a
        // freshly-written fixture would fail a Value == Value comparison on
        // hue 0.12. Text also catches formatting and key-order drift, which is
        // fine for a file nobody edits by hand.
        let current =
            serde_json::to_string_pretty(&AppConfig::default()).expect("serialize default config");
        if std::env::var("EMPYREAN_UPDATE_FIXTURES").is_ok() {
            std::fs::create_dir_all(path.parent().expect("fixture dir"))
                .expect("create fixture dir");
            std::fs::write(&path, format!("{current}\n")).expect("write fixture");
            return;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "missing {} ({e}); regenerate with EMPYREAN_UPDATE_FIXTURES=1 cargo test fixture",
                path.display()
            )
        });
        assert_eq!(
            normalize_lines(&text),
            normalize_lines(&current),
            "tests/fixtures/default-config.json is stale; regenerate with \
             EMPYREAN_UPDATE_FIXTURES=1 cargo test fixture"
        );
    }

    /// Same contract for the runtime status the mock backend replays. The UI
    /// reads status fields without optional chaining in places, so a fixture
    /// missing a field the backend now sends white-screens a tab — which is how
    /// this fixture came to exist.
    #[test]
    fn default_status_fixture_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("default-status.json");
        let current = serde_json::to_string_pretty(&crate::protocol::RuntimeStatus::default())
            .expect("serialize default status");
        if std::env::var("EMPYREAN_UPDATE_FIXTURES").is_ok() {
            std::fs::create_dir_all(path.parent().expect("fixture dir"))
                .expect("create fixture dir");
            std::fs::write(&path, format!("{current}\n")).expect("write fixture");
            return;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "missing {} ({e}); regenerate with EMPYREAN_UPDATE_FIXTURES=1 cargo test fixture",
                path.display()
            )
        });
        assert_eq!(
            normalize_lines(&text),
            normalize_lines(&current),
            "tests/fixtures/default-status.json is stale; regenerate with \
             EMPYREAN_UPDATE_FIXTURES=1 cargo test fixture"
        );
    }

    #[test]
    fn config_without_rhythm_section_keeps_legacy_behavior() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("rhythm");
        let config: AppConfig = serde_json::from_value(value).unwrap();
        assert_eq!(config.rhythm.source, RhythmSource::LayerAudio);
        assert!(config.rhythm.fallback_to_audio);
    }

    #[test]
    fn legacy_config_gets_an_idle_empty_show_scheduler() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("saved_playlists");
        object.remove("show_scheduler");
        let config: AppConfig = serde_json::from_value(value).unwrap();
        assert!(config.saved_playlists.is_empty());
        assert!(!config.show_scheduler.enabled);
        assert!(config.show_scheduler.active_playlist_id.is_empty());
    }

    #[test]
    fn dj_link_layer_defaults_make_every_loop_event_a_ring() {
        let effects = DjLinkEffectsConfig::default();
        for event in [
            crate::state::DJ_EVENT_LOOP_START,
            crate::state::DJ_EVENT_LOOP_WRAP,
            crate::state::DJ_EVENT_LOOP_END,
        ] {
            let configured = effects.event(event);
            assert_eq!(configured.len(), 1);
            assert_eq!(configured[0].kind, crate::layers::EffectKind::Ring);
        }
        assert_eq!(effects.jump.len(), 2, "compound reactions remain possible");
        assert!(effects.phrase_change.is_empty());
    }

    #[test]
    fn default_dj_link_effect_map_stays_implicit_in_saved_json() {
        let value = serde_json::to_value(AppConfig::default()).unwrap();
        assert!(value["rhythm"].get("pro_dj_link_effects").is_none());

        let mut custom = AppConfig::default();
        custom.rhythm.pro_dj_link_effects.loop_wrap[0].kind = crate::layers::EffectKind::Moon;
        let value = serde_json::to_value(custom).unwrap();
        assert_eq!(
            value["rhythm"]["pro_dj_link_effects"]["loop_wrap"][0]["kind"],
            "moon"
        );
    }

    #[test]
    fn legacy_windows_config_does_not_enable_startup() {
        let mut value = serde_json::to_value(AppConfig::default()).unwrap();
        value["windows"]
            .as_object_mut()
            .unwrap()
            .remove("launch_at_startup");
        let config: AppConfig = serde_json::from_value(value).unwrap();
        assert!(!config.windows.launch_at_startup);
    }

    #[test]
    fn playlist_embeds_a_restart_safe_scene_snapshot() {
        let stack = SavedStack {
            id: "scene-a".into(),
            name: "Scene A".into(),
            layers: default_layer_stack(),
            walk_enabled: true,
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.saved_playlists.push(SavedPlaylist {
            id: "night".into(),
            name: "All night".into(),
            entries: vec![ShowPlaylistEntry {
                id: "cue-a".into(),
                name: "Scene A".into(),
                stack,
                duration_secs: 2_100.0,
                transition_secs: 20.0,
                game: None,
                performance: None,
            }],
            repeat: true,
        });
        config.show_scheduler = ShowSchedulerConfig {
            enabled: true,
            active_playlist_id: "night".into(),
            current_index: 0,
        };

        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(restored.show_scheduler.enabled);
        assert_eq!(
            restored.saved_playlists[0].entries[0].stack.layers.len(),
            default_layer_stack().len()
        );
        assert_eq!(
            restored.saved_playlists[0].entries[0].duration_secs,
            2_100.0
        );
    }

    #[test]
    fn older_saved_stacks_default_to_full_brightness() {
        let mut value = serde_json::to_value(SavedStack::default()).unwrap();
        value.as_object_mut().unwrap().remove("master_brightness");
        let restored: SavedStack = serde_json::from_value(value).unwrap();
        assert_eq!(restored.master_brightness, 1.0);
    }

    #[test]
    fn performance_capture_round_trips_as_an_embedded_playlist_cue() {
        let performance = SavedPerformance {
            id: "performance-a".into(),
            name: "Opening set".into(),
            initial_stack: SavedStack {
                id: "opening".into(),
                name: "Opening look".into(),
                layers: default_layer_stack(),
                ..Default::default()
            },
            initial_patch: Some("patch-a".into()),
            duration_secs: 3_600.0,
            events: vec![PerformanceEvent {
                at_secs: 12.5,
                action: PerformanceAction::SetMaster {
                    brightness: Some(0.75),
                    speed: Some(1.25),
                    floor: None,
                },
            }],
        };
        let mut config = AppConfig::default();
        config.saved_performances.push(performance.clone());
        config.saved_playlists.push(SavedPlaylist {
            id: "performance-player".into(),
            name: "Now playing".into(),
            entries: vec![ShowPlaylistEntry {
                id: "performance-cue".into(),
                name: performance.name.clone(),
                stack: performance.initial_stack.clone(),
                duration_secs: performance.duration_secs,
                transition_secs: 0.0,
                game: None,
                performance: Some(performance),
            }],
            repeat: false,
        });

        let restored: AppConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        let restored_performance = restored.saved_playlists[0].entries[0]
            .performance
            .as_ref()
            .expect("performance cue");
        assert_eq!(
            restored_performance.initial_patch.as_deref(),
            Some("patch-a")
        );
        assert_eq!(restored_performance.events.len(), 1);
        assert!(matches!(
            restored_performance.events[0].action,
            PerformanceAction::SetMaster {
                brightness: Some(0.75),
                speed: Some(1.25),
                floor: None,
            }
        ));
    }
}
