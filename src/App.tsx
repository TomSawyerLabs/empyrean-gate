import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import Control from "./Control";
import Doom from "./Doom";
import BadApple from "./BadApple";
import Games from "./Games";
import { EFFECTS } from "./effects";
import Live from "./Live";
import { loadSelectedLiveColor } from "./liveColors";
import Media from "./Media";
import Replay from "./Replay";
import ReportModal from "./Report";
import WhyDarkPanel, { WhyDarkButton } from "./WhyDark";
import Settings from "./settings/Settings";
import Diagnose from "./Diagnose";
import { contenders, peerLabel, peerVerdict, severity } from "./sacnPeers";
import Ready from "./Ready";
import { describeSlowFrame, hitchesNow, slowFrame } from "./frameTiming";
import { useGate } from "./state";
import { AgentsChip } from "./Agents";
import { NowPlayingChip } from "./NowPlaying";
import { generateDeviceName } from "./deviceNames";
import { IDLE_MS, scan, snooze, startSentry, type IdleWindow } from "./windowSentry";
import type { GameKind } from "./types";

// The patch editor pulls in React Flow; lazy so phones on the play surfaces
// never pay for it.
const Patch = lazy(() => import("./Patch"));

const TABS = [
  { id: "live", label: "Live" },
  { id: "ready", label: "Ready" },
  { id: "media", label: "Media" },
  { id: "patch", label: "Patch" },
  { id: "replay", label: "Archive" },
  { id: "control", label: "Control" },
  { id: "games", label: "Games" },
  { id: "diagnose", label: "Diagnose" },
  { id: "settings", label: "Settings" },
] as const;

// Pages with a hash but no nav entry: the easter eggs. /#doom (plans/doom.md)
// and /#badapple (plans/bad-apple.md) are reached by the URL or by typing
// "doom" / "badapple" on any keyboard — see SECRET_CODES.
const HIDDEN_TABS = [
  { id: "doom", label: "DOOM" },
  { id: "badapple", label: "Bad Apple!!" },
] as const;

const NAV_TABS: ReadonlyArray<{ id: TabId; label: string }> = TABS;
const ALL_TABS: ReadonlyArray<{ id: TabId; label: string }> = [...TABS, ...HIDDEN_TABS];

type TabId = (typeof TABS)[number]["id"] | (typeof HIDDEN_TABS)[number]["id"];

/// What a guest connection (joined without the admin token) gets to see. The
/// backend refuses show-control messages from guests anyway; this keeps the UI
/// honest about it instead of offering controls that error.
const GUEST_TAB_IDS: ReadonlyArray<TabId> = ["live", "games", "doom", "badapple"];

/// Keystrokes within this gap chain into a typed code.
const SECRET_CODE_GAP_MS = 1500;
/// Typed anywhere, these open their hidden page. The Gate machine's own
/// window has no URL bar, so this is how it gets there.
const SECRET_CODES: ReadonlyArray<string> = ["doom", "badapple"];
const SECRET_CODE_LENGTH = Math.max(...SECRET_CODES.map((code) => code.length));

/// Where a running game's ▶ Play goes: DOOM and Bad Apple!! have their own
/// pages; every other game plays on the Games tab.
function playPage(game: GameKind | null): TabId {
  return game === "doom" ? "doom" : game === "bad_apple" ? "badapple" : "games";
}

function tabFromHash(): TabId {
  // A tab may carry a sub-route after a slash (#settings/rig, #control/layers);
  // the page itself reads that part.
  const h = location.hash.replace("#", "").split("/")[0];
  // Old bookmarks / PWA shortcuts used #view and #draw; both merged into Live.
  if (h === "view" || h === "draw") return "live";
  // Test was renamed Diagnose when it took in the debug panels.
  if (h === "test") return "diagnose";
  return ALL_TABS.find((t) => t.id === h)?.id ?? "live";
}

const IN_TAURI = "__TAURI_INTERNALS__" in window;
const IS_LOCAL_UI = IN_TAURI || ["localhost", "127.0.0.1", "::1"].includes(location.hostname);

const SHOW_MODE_KEY = "empyrean-show-mode";

function defaultPerformanceName(): string {
  return `Performance ${new Date().toLocaleString([], {
    month: "short", day: "numeric", hour: "numeric", minute: "2-digit",
  })}`;
}
/// Date (local) that the scheduled show-mode exit last fired, so it fires once a day.
const SHOW_MODE_LEFT_KEY = "empyrean-show-mode-left-on";

/// Show mode: the native window goes real fullscreen while retaining the tab bar,
/// so every performance surface stays reachable. The preference lives in
/// localStorage (which survives restarts and self-update binary swaps, since the
/// webview data folder is keyed by the app identifier), and is re-applied on
/// mount — so the app comes back in whatever state it was closed in. Browser
/// clients get the chrome-hiding half; only Tauri can take a window fullscreen.
function useShowMode(leaveAt: string | null | undefined): [boolean, (on: boolean) => void] {
  const [on, setOn] = useState(() => localStorage.getItem(SHOW_MODE_KEY) === "1");

  const set = useCallback((next: boolean) => {
    setOn(next);
    localStorage.setItem(SHOW_MODE_KEY, next ? "1" : "0");
  }, []);

  // Drop out of show mode once a day, at a local hour when the Gate is washed
  // out by daylight anyway.
  //
  // Show mode hides the chrome an update is offered through, so a rig left in it
  // with auto-install switched off for the night would never take an update
  // again. This is what makes "not tonight" mean tonight rather than forever.
  //
  // Keyed on the DATE it last fired, not on "is it 09:00 right now": a machine
  // asleep or a tab throttled across the boundary still leaves show mode on its
  // next tick instead of silently missing the day.
  useEffect(() => {
    if (!on || !leaveAt) return;
    const match = /^(\d{1,2}):(\d{2})$/.exec(leaveAt.trim());
    if (!match) return;
    const dueMinutes = Number(match[1]) * 60 + Number(match[2]);

    const check = () => {
      const now = new Date();
      const today = `${now.getFullYear()}-${now.getMonth() + 1}-${now.getDate()}`;
      if (localStorage.getItem(SHOW_MODE_LEFT_KEY) === today) return;
      if (now.getHours() * 60 + now.getMinutes() < dueMinutes) return;
      localStorage.setItem(SHOW_MODE_LEFT_KEY, today);
      set(false);
    };

    // Mark today as already handled when show mode is turned on AFTER the hour
    // has passed — otherwise entering show mode at 21:00 would immediately kick
    // you back out, having "crossed" 09:00 twelve hours ago.
    const now = new Date();
    if (now.getHours() * 60 + now.getMinutes() >= dueMinutes) {
      const today = `${now.getFullYear()}-${now.getMonth() + 1}-${now.getDate()}`;
      if (localStorage.getItem(SHOW_MODE_LEFT_KEY) !== today) {
        localStorage.setItem(SHOW_MODE_LEFT_KEY, today);
      }
    }

    const timer = window.setInterval(check, 30_000);
    return () => window.clearInterval(timer);
  }, [on, leaveAt, set]);

  useEffect(() => {
    if (!IN_TAURI) return;
    void (async () => {
      const { getCurrentWindow } = await import("@tauri-apps/api/window");
      const win = getCurrentWindow();
      await win.setFullscreen(on);
      // Topmost while in show mode: without it the Windows taskbar can raise
      // itself over the fullscreen window (edge swipe, focus hiccups) and then
      // eats every touch aimed at controls along the bottom edge.
      await win.setAlwaysOnTop(on);
    })();
  }, [on]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "F11") {
        e.preventDefault();
        set(!on);
      } else if (e.key === "Escape" && on && !document.querySelector(".modal-backdrop")) {
        // A dialog on top owns Escape first — leaving show mode out from under
        // an open Report would lose what the operator had typed.
        e.preventDefault();
        set(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [on, set]);

  return [on, set];
}

async function openNewWindow(tab: TabId) {
  // Rust creates it with a stable label (aux-<tab>) so its geometry persists and
  // it is recreated after restarts/self-updates; re-invoking focuses the existing.
  const { invoke } = await import("@tauri-apps/api/core");
  await invoke("open_aux", { tab });
}

/// Fullscreen overlay while the backend is unreachable. Appears after a short
/// grace period (so sub-second blips never flash it) and dismisses itself the
/// moment the connection returns.
function DisconnectedOverlay({ disabled = false }: { disabled?: boolean }) {
  const { connected } = useGate();
  const [visible, setVisible] = useState(false);
  const [since, setSince] = useState<number | null>(null);
  const [, forceTick] = useState(0);

  useEffect(() => {
    if (connected) {
      setVisible(false);
      setSince(null);
      return;
    }
    const started = Date.now();
    setSince(started);
    const grace = setTimeout(() => setVisible(true), 2000);
    const tick = setInterval(() => forceTick((n) => n + 1), 1000);
    return () => {
      clearTimeout(grace);
      clearInterval(tick);
    };
  }, [connected]);

  if (disabled || !visible || connected) return null;
  const secs = since ? Math.floor((Date.now() - since) / 1000) : 0;
  return (
    <div className="disconnected-overlay">
      <div className="disconnected-box">
        <div className="disconnected-spinner" />
        <h1>Backend unreachable</h1>
        <p>
          Lost the connection to the Empyrean Gate backend
          {secs >= 5 ? ` ${secs} seconds ago` : ""}. Reconnecting automatically — this
          message will disappear as soon as it&apos;s back.
        </p>
        <p className="hint">
          If it doesn&apos;t come back: is the Gate app (or headless backend) running? Are
          you on the same network?
        </p>
      </div>
    </div>
  );
}

/// Percent of an in-flight update download, or null when nothing is
/// downloading (0/0 is the updater's idle state).
function downloadPct(
  status: { update_download_bytes: number; update_download_total: number } | null | undefined,
): number | null {
  if (!status || status.update_download_total <= 0) return null;
  return Math.min(
    100,
    Math.round((status.update_download_bytes / status.update_download_total) * 100),
  );
}

/// The update controls that show mode gets, since it hides the top bar the
/// version chip lives in; in show mode it sits in the top bar next to the
/// show-mode toggle. Renders nothing at all until there is an update to act
/// on — the show surface is deliberately near-empty.
///
/// Installing mid-show is allowed on purpose: the two-phase handover costs about
/// a frame, which is the whole reason it exists. What was missing was any way to
/// see it coming or to say "not during this set".
function ShowModeUpdate() {
  const { client, status, config, admin } = useGate();
  const [busy, setBusy] = useState(false);
  const next = status?.update_available;
  if (!next || !config || !admin) return null;

  const auto = config.update.auto_install;
  const note = status?.update_state;
  const pct = downloadPct(status);
  return (
    <div className="show-update">
      <button
        className="show-update-install"
        disabled={busy}
        onClick={() => {
          setBusy(true);
          client.send({ type: "install_update" });
        }}
      >
        {pct !== null
          ? `⤓ Downloading v${next}… ${pct}%`
          : busy || note === "handing over…"
            ? `Updating to v${next}…`
            : status?.update_staged
              ? `⤓ Update to v${next} now`
              : `⤓ Get v${next}`}
      </button>
      {pct !== null && (
        <span className="show-update-bar">
          <i style={{ width: `${pct}%` }} />
        </span>
      )}
      <label className="show-update-auto">
        <input
          type="checkbox"
          checked={auto}
          onChange={(event) =>
            client.setConfig({
              ...config,
              update: { ...config.update, auto_install: event.target.checked },
            })
          }
        />
        <span>Auto-update</span>
      </label>
    </div>
  );
}

/// Small version tag in the corner. Click checks for updates; when a newer
/// release is known it lights up and a click hot-swaps to it (seamless takeover).
function VersionChip() {
  const { client, status, admin } = useGate();
  const [busy, setBusy] = useState(false);
  if (!status?.version) return null;
  const next = status.update_available;
  const note = status.update_state;

  // Guests can look but not touch: updating is show control.
  if (!admin) {
    return <span className="version-chip">v{status.version}</span>;
  }

  const pct = downloadPct(status);
  if (next) {
    return (
      <button
        className="version-chip update"
        onClick={() => {
          setBusy(true);
          client.send({ type: "install_update" });
        }}
      >
        v{status.version} → v{next}
        {pct !== null
          ? ` · downloading ${pct}%`
          : busy || note
            ? ` · ${note || "updating…"}`
            : " · click to update"}
      </button>
    );
  }
  return (
    <button
      className="version-chip"
      onClick={() => client.send({ type: "check_update" })}
    >
      v{status.version}
      {note ? ` · ${note}` : ""}
    </button>
  );
}

const CONNECT_INTERFACE_KEY = "empyrean-connect-interface";

/** The Wi-Fi QR payload phones understand (`WIFI:T:WPA;S:ssid;P:pass;;`),
 *  with the characters that would break it escaped. */
export function wifiQrPayload(server: {
  wifi_ssid: string;
  wifi_password: string;
  wifi_security: string;
}): string {
  const esc = (s: string) => s.replace(/([\\;,:"])/g, "\\$1");
  const security = server.wifi_security === "nopass" ? "nopass" : server.wifi_security || "WPA";
  const password = security === "nopass" ? "" : `P:${esc(server.wifi_password)};`;
  return `WIFI:T:${security};S:${esc(server.wifi_ssid)};${password};`;
}

function ConnectModal({ onClose }: { onClose: () => void }) {
  const { client, config, status } = useGate();
  const interfaces = status?.interfaces ?? [];
  const nameOf = (i: string) => i.split("—")[0]?.trim() ?? i;
  const addrOf = (i: string) => i.split("—").pop()?.trim() ?? i;
  const addresses = interfaces.map(addrOf);
  // The picked interface survives restarts — a show machine has several NICs
  // and the right one doesn't change between nights. What is remembered is the
  // interface NAME, not its address: Ethernet addresses come from DHCP and a
  // remembered bare IP stopped matching at the next venue, so the picker fell
  // back to the first interface every time. A value stored by an older build
  // IS a bare IP; match it by address so it keeps working until re-picked.
  const [pick, setPick] = useState<string>(() => localStorage.getItem(CONNECT_INTERFACE_KEY) ?? "");
  const remembered =
    interfaces.find((i) => nameOf(i) === pick) ?? interfaces.find((i) => addrOf(i) === pick);
  const chosen = (remembered ? addrOf(remembered) : addresses[0]) ?? "";
  // The admin token is redacted from configs sent to remote clients, so the
  // Admin option only ever appears on the Gate machine itself.
  const adminToken = config?.server.admin_token ?? "";
  // The public floor's URL, once a domain exists: the same QR dialog hands it
  // out, so the venue poster and the internet can share one address.
  const publicUrl = config?.public.enabled && config.public.url ? config.public.url : "";
  // Once the public URL exists it IS the venue QR (Cameron, 2026-10-11): one
  // address to explain, reachable from the dance floor through the LAN DNS
  // override and from home through the tunnel. Guest stays a tap away for crew.
  const [access, setAccess] = useState<"guest" | "admin" | "public">(publicUrl ? "public" : "guest");
  const token = access === "admin" && adminToken ? adminToken : config?.server.join_token ?? "";
  const port = config?.server.port ?? 9520;
  // Admins get the console's HTTPS name once it exists: a phone's browser only
  // lets a secure page use the mic (the Agents drawer's 🎤).
  const consoleUrl = config?.server.console_url ?? "";
  const url =
    access === "public" && publicUrl
      ? publicUrl
      : access === "admin" && consoleUrl
        ? `${consoleUrl}/?join=${token}`
        : `http://${chosen}:${port}/?join=${token}`;
  // The Wi-Fi code sits beside the join code, well apart, each under a big
  // numbered heading — a phone camera must never see both at once.
  const wifi = config?.server.wifi_qr_enabled && config.server.wifi_ssid ? config.server : null;
  const wifiPayload = wifi ? wifiQrPayload(wifi) : "";
  // The poster carries the long-term staff token, which only the Gate machine
  // holds the right to hand out (same rule as the Admin QR).
  const staffToken = config?.server.staff_token ?? "";
  // With a public URL the poster carries that instead — no token to go stale.
  const posterUrl = adminToken && (publicUrl || (staffToken && chosen))
    ? `${client.httpBase}/poster.html?${new URLSearchParams({
        url: publicUrl || `http://${chosen}:${port}/?join=${staffToken}`,
        ...(wifi ? { wifi: wifiPayload, ssid: wifi.wifi_ssid } : {}),
      }).toString()}`
    : "";
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className={`modal connect-modal ${wifi ? "with-wifi" : ""}`} onClick={(e) => e.stopPropagation()}>
        <h2>Connect a device</h2>
        <p className="hint">
          {wifi
            ? "Two scans: the Wi-Fi first, then the show. Add it to your home screen."
            : "Scan from a phone/iPad on the same network, then Add to Home Screen."}
        </p>
        {interfaces.length > 1 && (
          <select
            value={chosen}
            onChange={(e) => {
              const match = interfaces.find((i) => addrOf(i) === e.target.value);
              const value = match ? nameOf(match) : e.target.value;
              setPick(value);
              localStorage.setItem(CONNECT_INTERFACE_KEY, value);
            }}
          >
            {interfaces.map((i) => {
              const addr = i.split("—").pop()?.trim() ?? i;
              return (
                <option key={i} value={addr}>
                  {i}
                </option>
              );
            })}
          </select>
        )}
        {(adminToken || publicUrl) && (
          <div className="connect-access" role="group" aria-label="Access level">
            <button
              className={access === "guest" ? "active" : ""}
              onClick={() => setAccess("guest")}
            >
              Guest
            </button>
            {adminToken && (
              <button
                className={access === "admin" ? "active" : ""}
                onClick={() => setAccess("admin")}
              >
                Admin
              </button>
            )}
            {publicUrl && (
              <button
                className={access === "public" ? "active" : ""}
                onClick={() => setAccess("public")}
              >
                Public
              </button>
            )}
          </div>
        )}
        {(adminToken || publicUrl) && (
          <p className="hint">
            {access === "admin"
              ? "Admin: full show control — settings, scenes, layers, updates."
              : access === "public"
                ? "Public: the internet-facing floor — effects, drawing and games, with the operator's limits. Works from anywhere."
                : "Guest: drawing, effects, and games only. Most people get this one."}
          </p>
        )}
        <div className="connect-codes">
          {wifi && (
            <section className="connect-code">
              <h3>1 · Join the Wi-Fi</h3>
              <img
                className="qr"
                src={`${client.httpBase}/qr.svg?data=${encodeURIComponent(wifiPayload)}`}
                alt={`Wi-Fi QR code for network ${wifi.wifi_ssid}`}
              />
              <code className="join-url">Network: {wifi.wifi_ssid}</code>
            </section>
          )}
          <section className="connect-code">
            {wifi && <h3>2 · Open the show</h3>}
            {chosen || access === "public" || (access === "admin" && consoleUrl) ? (
              <img
                className="qr"
                src={`${client.httpBase}/qr.svg?data=${encodeURIComponent(url)}`}
                alt={`QR code for ${url}`}
              />
            ) : (
              <p className="warn">No network interface found.</p>
            )}
            <code className="join-url">{url}</code>
          </section>
        </div>
        <div className="connect-actions">
          {posterUrl && (
            <a className="button-link" href={posterUrl} target="_blank" rel="noreferrer">
              🖨 Poster for event staff
            </a>
          )}
          <button onClick={onClose}>Close</button>
        </div>
      </div>
    </div>
  );
}

/// The X on a touch display sits a few pixels from the controls, and hitting it
/// mid-show kills the engine and blacks out the rig. The native side refuses the
/// close while sACN is transmitting and asks here instead; anything else (output
/// off, no show running) closes normally with no dialog in the way.
function CloseGuard() {
  const { status } = useGate();
  const [asking, setAsking] = useState(false);

  useEffect(() => {
    if (!IN_TAURI) return;
    let stop: (() => void) | undefined;
    void (async () => {
      const { listen } = await import("@tauri-apps/api/event");
      const { invoke } = await import("@tauri-apps/api/core");
      stop = await listen("close-requested", () => setAsking(true));
      // Only now is the guard allowed to refuse a close. If this never runs —
      // the webview failed to load, an older build, a crash on mount — the
      // native side stays disarmed and the window closes normally.
      await invoke("set_close_guard_ready", { ready: true });
    })();
    return () => {
      stop?.();
      void import("@tauri-apps/api/core").then(({ invoke }) =>
        invoke("set_close_guard_ready", { ready: false }),
      );
    };
  }, []);

  if (!asking) return null;
  const universes = status?.sacn_universes ?? 0;
  const invokeCommand = async (command: string) => {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke(command);
  };

  return (
    <div className="modal-backdrop">
      <div className="modal close-guard">
        <h2>The show is live</h2>
        <p>
          sACN is transmitting{universes > 0 ? ` on ${universes} universes` : ""}.
          Closing stops the engine and the lights go dark.
        </p>
        <button
          className="primary"
          autoFocus
          onClick={() => {
            setAsking(false);
            void invokeCommand("cancel_close");
          }}
        >
          Keep the show running
        </button>
        <button className="danger" onClick={() => void invokeCommand("confirm_close")}>
          Stop the show and close
        </button>
      </div>
    </div>
  );
}

/// Another sACN source is driving universes we drive.
///
/// This gets banner treatment for the same reason test mode does: it changes what
/// the rig is doing, the cause is off-screen, and every second spent looking for
/// the bug in the show is a second wasted. Shown on every tab and in show mode —
/// being mid-performance is exactly when it matters.
function SacnContentionBanner() {
  const { status } = useGate();
  const peers = status?.sacn_peers ?? [];
  const level = severity(peers);
  if (level === "clear") return null;
  const rivals = contenders(peers);
  const headline =
    level === "overridden"
      ? "Another sACN source is overriding this one"
      : level === "merging"
        ? "Another sACN source is merging with this one"
        : "Another sACN source shares these universes";

  return (
    <div className={`banner sacn-peer-banner ${level}`}>
      <span className="sacn-peer-dot" />
      <div className="sacn-peer-body">
        <strong>{headline}</strong>
        <ul>
          {rivals.slice(0, 3).map((p) => (
            <li key={p.cid}>
              <span className="sacn-peer-name">{peerLabel(p)}</span>
              {p.from_ip && p.source_name ? <span className="hint"> at {p.from_ip}</span> : null}
              {" — "}
              {peerVerdict(p)}
            </li>
          ))}
        </ul>
        {rivals.length > 3 && (
          <span className="hint">and {rivals.length - 3} more — see Diagnose → Controllers</span>
        )}
      </div>
    </div>
  );
}

/// Everything the ≤700px topbar cannot show, behind one corner button.
///
/// A phone has room for a single row of chrome, and the Live tab wants every pixel
/// under it. The old narrow breakpoint spent that row on a two-line grid of seven
/// tabs and simply `display: none`d Show mode, Connect, New window, the connection
/// state and the version chip — which made them unreachable rather than merely
/// small. They all live in here now, and the tab row's height goes back to the
/// array.
function TopbarMenu({
  tab,
  onSelectTab,
  onOpenPatch,
  onClose,
  onShowMode,
  onConnect,
  onNewWindow,
  newWindowBusy,
  tabs,
}: {
  tab: TabId;
  onSelectTab: (t: TabId) => void;
  onOpenPatch: (id: string) => void;
  onClose: () => void;
  onShowMode: () => void;
  onConnect: () => void;
  onNewWindow: () => void;
  newWindowBusy: boolean;
  tabs: ReadonlyArray<{ id: TabId; label: string }>;
}) {
  const { connected, status } = useGate();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div className="topbar-menu-backdrop" onClick={onClose}>
      <div className="topbar-menu" onClick={(e) => e.stopPropagation()}>
        {/* The backdrop covers the topbar, so the button that opened this is not
            available to close it. Tapping outside works but is not discoverable;
            an explicit × is. The app name comes back with it — the narrow topbar
            has no room for the title. */}
        <div className="topbar-menu-head">
          <h2>Empyrean Gate</h2>
          <button className="ghost" aria-label="Close menu" onClick={onClose}>
            ×
          </button>
        </div>
        <nav className="topbar-menu-tabs">
          {tabs.map((t) => (
            <button
              key={t.id}
              className={tab === t.id ? "active" : ""}
              onClick={() => {
                onSelectTab(t.id);
                onClose();
              }}
            >
              {t.label}
            </button>
          ))}
        </nav>
        <div className="topbar-menu-actions">
          <button
            onClick={() => {
              onShowMode();
              onClose();
            }}
          >
            ⛶ Show mode
          </button>
          <button
            onClick={() => {
              onConnect();
              onClose();
            }}
          >
            ⊕ Connect a device
          </button>
          {IN_TAURI && (
            <button
              disabled={newWindowBusy}
              onClick={() => {
                onNewWindow();
                onClose();
              }}
            >
              {newWindowBusy ? "Opening…" : "⧉ New window"}
            </button>
          )}
        </div>
        <div className="topbar-menu-foot">
          <span className={connected ? "conn ok" : "conn bad"}>
            {connected ? "connected" : "reconnecting…"}
          </span>
          <NowPlayingChip
            onOpenTab={(t) => {
              onSelectTab(t);
              onClose();
            }}
            onOpenPatch={(id) => {
              onOpenPatch(id);
              onClose();
            }}
          />
          <NameChip />
          {status && <span className="gpu-name">{status.gpu_name}</span>}
          <VersionChip />
        </div>
      </div>
    </div>
  );
}

/** This device's name, as the roster will show it, with a tap-to-rename
 *  dialog. No "pick a name" nudge here: the operator console has no use for
 *  one (the public floor page keeps its own). */
function NameChip() {
  const { client } = useGate();
  const [name, setName] = useState(() => client.deviceName);
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState(name);
  useEffect(
    () =>
      client.onDeviceName(setName),
    [client],
  );
  const commit = (value: string) => {
    client.setDeviceName(value);
    setOpen(false);
  };
  return (
    <>
      <button
        className="name-chip"
        aria-label={`Your device name is ${name}. Change it`}
        onClick={() => {
          setDraft(name);
          setOpen(true);
        }}
      >
        ☺ {name}
      </button>
      {open && (
        <div className="modal-backdrop" onClick={() => setOpen(false)}>
          <div className="modal name-modal" onClick={(e) => e.stopPropagation()}>
            <h2>This device's name</h2>
            <p>How this device shows in the client roster. Roll another or type your own.</p>
            <form
              className="name-form"
              onSubmit={(e) => {
                e.preventDefault();
                commit(draft);
              }}
            >
              <input
                autoFocus
                maxLength={80}
                value={draft}
                aria-label="Device name"
                onChange={(e) => setDraft(e.target.value)}
              />
              <button type="button" className="ghost" onClick={() => setDraft(generateDeviceName())}>
                🎲 Another
              </button>
            </form>
            <div className="name-actions">
              <button className="primary" onClick={() => commit(draft)} disabled={!draft.trim()}>
                {draft.trim() === name ? "Keep it" : "Use this name"}
              </button>
              <button className="ghost" onClick={() => setOpen(false)}>
                Not now
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}

/** Sustained underperformance, judged by the engine (load over budget or
 *  frames starved for several seconds in a row). Dismissible — and it stays
 *  dismissed until the warning has cleared and come back — with the three
 *  load-shedding moves that cost the show least, in that order. */
function LoadBanner() {
  const { client, config, status, admin } = useGate();
  const [dismissedAt, setDismissedAt] = useState<number | null>(null);
  const warning = Boolean(status?.load_warning);
  useEffect(() => {
    if (!warning) setDismissedAt(null);
  }, [warning]);
  if (!warning || dismissedAt !== null || !config) return null;
  const load = status?.load_history.at(-1) ?? 0;
  const fps = status?.fps_history.at(-1) ?? 0;
  const hitches = status ? hitchesNow(status) : 0;
  const slow = status ? slowFrame(status) : null;
  const target = Math.round(config.render.fps);
  const cap = config.server.preview_fps_cap;
  const ready = config.ready_stack !== null && !config.render.ready_bus_paused;
  const patchServer = (next: Partial<typeof config.server>) =>
    client.setConfig({ ...config, server: { ...config.server, ...next } });
  const patchRender = (next: Partial<typeof config.render>) =>
    client.setConfig({ ...config, render: { ...config.render, ...next } });
  return (
    <div className="banner warn load-banner" role="status">
      <div className="load-banner-text">
        <strong>The engine is behind.</strong> Render load {load}% of budget,
        {" "}{fps} of {target} fps{hitches > 0 ? `, ${hitches} hitches a second` : ""}, for
        several seconds. Stutter on the rig is likely; second monitors, a cable flapping,
        or another GPU program are the usual causes.
        {slow && <> Slowest: {describeSlowFrame(slow)}.</>}
      </div>
      {admin && (
        <div className="load-banner-actions">
          {cap > 15 && (
            <button onClick={() => patchServer({ preview_fps_cap: 15 })}>
              Cap phone previews at 15 fps
            </button>
          )}
          {ready && (
            <button onClick={() => patchRender({ ready_bus_paused: true })}>
              Pause the Ready bus
            </button>
          )}
          {target > 45 && (
            <button onClick={() => patchRender({ fps: 45 })}>Render at 45 fps</button>
          )}
        </div>
      )}
      <button className="ghost load-banner-dismiss" onClick={() => setDismissedAt(Date.now())}>
        Dismiss
      </button>
    </div>
  );
}

/** Windows re-enumerating the displays under a running show. The app cannot
 *  stop a hot-plug (there is no supported way), but it can name the cause
 *  while it is happening: several changes in a few minutes is the signature
 *  of a bad USB-C/HDMI cable, each one a GPU reset and a stall. Dismissible
 *  until the next change. */
function DisplayBanner() {
  const { status } = useGate();
  const [dismissedCount, setDismissedCount] = useState(-1);
  const events = status?.display_events ?? [];
  const latest = events[0];
  const recent = latest !== undefined && latest.secs_ago < 15 * 60;
  const flapping = Boolean(status?.display_flapping);
  const tdrHour = status?.tdr_last_hour ?? 0;
  if (!latest || !(recent || flapping) || dismissedCount === events.length) return null;
  const ago = latest.secs_ago < 90 ? `${Math.round(latest.secs_ago)} s ago` : `${Math.round(latest.secs_ago / 60)} min ago`;
  const resets = status?.gpu_resets ?? 0;
  return (
    <div className={`banner ${flapping ? "error" : "warn"} display-banner`} role="status">
      <div className="load-banner-text">
        <strong>{flapping ? "A display is flapping." : "The display setup changed."}</strong>{" "}
        {latest.detail} ({ago}
        {flapping ? `, ${events.filter((e) => e.secs_ago < 600).length} changes in 10 min` : ""}
        {resets > 0 ? `; ${resets} GPU reset${resets === 1 ? "" : "s"} this run` : ""}).
        {" "}Every change resets the GPU driver and stalls the show for about half a second
        {flapping ? " — a bad USB-C or HDMI cable does exactly this. Pull the extra display for the show." : "; a second display also costs base frames all night."}
        {tdrHour > 0 && ` Windows logged ${tdrHour} display-driver reset${tdrHour === 1 ? "" : "s"} in the last hour.`}
      </div>
      <button className="ghost load-banner-dismiss" onClick={() => setDismissedCount(events.length)}>
        Dismiss
      </button>
    </div>
  );
}

/** Desktop app only: this window heartbeats for the idle-window sentry and,
 *  while it has focus, offers to close other windows of the app that have
 *  sat idle for a while either hidden (minimised) or showing the same tab as
 *  this one — the two shapes an accidental extra window takes. The offer
 *  counts down and closes them by itself unless "Keep them" is pressed,
 *  which snoozes those windows for half an hour. */
function IdleWindowsBanner({ tab }: { tab: TabId }) {
  const [label, setLabel] = useState<string | null>(null);
  const [idle, setIdle] = useState<IdleWindow[]>([]);
  const [deadline, setDeadline] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const tabRef = useRef(tab);
  tabRef.current = tab;

  useEffect(() => {
    if (!IN_TAURI) return;
    let stop: (() => void) | undefined;
    let cancelled = false;
    void import("@tauri-apps/api/webviewWindow").then(({ getCurrentWebviewWindow }) => {
      if (cancelled) return;
      const me = getCurrentWebviewWindow().label;
      setLabel(me);
      stop = startSentry(me, () => tabRef.current);
    });
    return () => {
      cancelled = true;
      stop?.();
    };
  }, []);

  useEffect(() => {
    if (!label) return;
    const tick = () => {
      setNow(Date.now());
      if (!document.hasFocus()) return;
      const found = scan(label, tabRef.current);
      setIdle((current) => {
        const same =
          current.length === found.length && current.every((c, i) => c.label === found[i].label);
        return same ? current : found;
      });
    };
    tick();
    const timer = window.setInterval(tick, 5_000);
    return () => window.clearInterval(timer);
  }, [label]);

  // Arm the countdown when an offer first appears; drop it when it clears.
  useEffect(() => {
    if (idle.length === 0) setDeadline(null);
    else setDeadline((d) => d ?? Date.now() + 60_000);
  }, [idle]);

  const closeAll = async (targets: IdleWindow[]) => {
    const { WebviewWindow } = await import("@tauri-apps/api/webviewWindow");
    for (const t of targets) {
      const w = await WebviewWindow.getByLabel(t.label);
      await w?.close().catch(() => {});
    }
    setIdle([]);
  };

  useEffect(() => {
    if (deadline !== null && now >= deadline && idle.length > 0) void closeAll(idle);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [now, deadline]);

  if (!label || idle.length === 0 || deadline === null) return null;
  const secs = Math.max(0, Math.ceil((deadline - now) / 1000));
  const names = idle
    .map((w) => `${TABS.find((t) => t.id === w.tab)?.label ?? w.tab}${w.reason === "hidden" ? " (hidden)" : " (same tab)"}`)
    .join(", ");
  return (
    <div className="banner warn idle-windows-banner" role="status">
      <div className="load-banner-text">
        <strong>{idle.length === 1 ? "An extra window is" : `${idle.length} extra windows are`} sitting idle</strong>{" "}
        — {names}; no input for {Math.round(IDLE_MS / 60_000)}+ min. Closing {idle.length === 1 ? "it" : "them"} in {secs} s.
      </div>
      <div className="load-banner-actions">
        <button onClick={() => void closeAll(idle)}>Close now</button>
        <button
          className="ghost"
          onClick={() => {
            snooze(idle.map((w) => w.label));
            setIdle([]);
          }}
        >
          Keep them
        </button>
      </div>
    </div>
  );
}

/** A monitor whose link is negotiated below what the panel asks for — what
 *  was actually found on the show machine (plans/show-feedback-2026-09.md,
 *  "USB-C evidence"): a USB-C DisplayPort link on two lanes offers ≤1920×1080
 *  to a 2560×1080 panel, steadily, with nothing flapping. Also the place the
 *  TDR count lands when the topology is quiet. Dismissible per link set. */
function LinkBanner() {
  const { status } = useGate();
  const [dismissedKey, setDismissedKey] = useState("");
  const degraded = (status?.display_links ?? []).filter((l) => l.degraded);
  const tdrHour = status?.tdr_last_hour ?? 0;
  const quietTopology = (status?.display_events ?? []).length === 0;
  const key = degraded.map((l) => `${l.name}:${l.offered_w}x${l.offered_h}`).join("|") + (tdrHour > 0 && quietTopology ? "|tdr" : "");
  if (!key || dismissedKey === key) return null;
  return (
    <div className="banner warn link-banner" role="status">
      <div className="load-banner-text">
        {degraded.map((l) => (
          <span key={l.name}>
            <strong>{l.name} is running below its native {l.native_w}×{l.native_h}</strong> — Windows offers at
            most {l.offered_w}×{l.offered_h}. That is a USB-C DisplayPort link on too few lanes: reseat and
            flip the plug, use a full-featured cable with no hub, check the monitor's USB data-priority
            setting, then power-cycle the monitor.{" "}
          </span>
        ))}
        {tdrHour > 0 && quietTopology && (
          <span>
            <strong>Windows logged {tdrHour} display-driver reset{tdrHour === 1 ? "" : "s"} in the last hour</strong>
            {" "}(System log, Display 4101) — each one stalls the show.
          </span>
        )}
      </div>
      <button className="ghost load-banner-dismiss" onClick={() => setDismissedKey(key)}>
        Dismiss
      </button>
    </div>
  );
}

export default function App() {
  const { connected, status, errors, dismissError, client, config, denied, savedPulse, admin } = useGate();
  const [tab, setTab] = useState<TabId>(tabFromHash);
  const [showConnect, setShowConnect] = useState(false);
  const [showReport, setShowReport] = useState(false);
  const [showWhyDark, setShowWhyDark] = useState(false);
  const [savedVisible, setSavedVisible] = useState(false);
  const [showMode, setShowMode] = useShowMode(config?.update.leave_show_at);
  const [menuOpen, setMenuOpen] = useState(false);
  const [newWindowBusy, setNewWindowBusy] = useState(false);
  const [newWindowError, setNewWindowError] = useState<string | null>(null);
  // The last few letters typed outside a text field, for the secret code.
  const typed = useRef({ text: "", at: 0 });

  const handleOpenNewWindow = useCallback(async () => {
    if (newWindowBusy) return;
    setNewWindowBusy(true);
    setNewWindowError(null);
    try {
      await openNewWindow(tab);
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      setNewWindowError(detail || "The native window could not be created.");
    } finally {
      setNewWindowBusy(false);
    }
  }, [newWindowBusy, tab]);

  const togglePerformanceRecording = () => {
    if (status?.performance_recording) {
      const fallback = status.performance_recording_name || defaultPerformanceName();
      const chosen = window.prompt("Save this performance as:", fallback);
      client.stopPerformanceRecording(chosen?.trim() || fallback);
    } else {
      client.startPerformanceRecording(defaultPerformanceName());
    }
  };

  // Flash "saved" whenever the backend confirms a config change (from any client).
  useEffect(() => {
    if (savedPulse === 0) return;
    setSavedVisible(true);
    const t = setTimeout(() => setSavedVisible(false), 1200);
    return () => clearTimeout(t);
  }, [savedPulse]);

  // Hash <-> tab sync, so PWA shortcuts / popped-out windows can pin a mode.
  useEffect(() => {
    const onHash = () => setTab(tabFromHash());
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  const selectTab = (t: TabId) => {
    location.hash = t;
    setTab(t);
  };
  // A patch to show in the editor (the now-playing chip, a fork just made):
  // `n` counts requests, so asking for the same patch again still lands there.
  const [patchRequest, setPatchRequest] = useState<{ id: string; n: number } | null>(null);
  const openPatch = (id: string) => {
    setPatchRequest((r) => ({ id, n: (r?.n ?? 0) + 1 }));
    selectTab("patch");
  };
  const openPatchRef = useRef(openPatch);
  openPatchRef.current = openPatch;
  // Only the client that asked for a fork hears about it: it opens the copy.
  useEffect(
    () =>
      client.onMessage((msg) => {
        if (msg.type === "patch_forked") openPatchRef.current(msg.patch.id);
      }),
    [client],
  );

  // Guests get the play surfaces only. A stale hash (bookmark, PWA shortcut,
  // typed URL) pointing at an admin tab lands on Live instead of rendering a
  // surface whose every control the backend would refuse.
  const navTabs = admin ? NAV_TABS : NAV_TABS.filter((t) => GUEST_TAB_IDS.includes(t.id));
  const visibleTab: TabId = admin || GUEST_TAB_IDS.includes(tab) ? tab : "live";

  // Global keyboard: number keys fire motion effects; R rotates the whole
  // composition. The shape keys are Live's,
  // because there they pick what a press on the array stamps.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        // Ctrl+1 and friends belong to the browser and the window, not to us.
        e.metaKey ||
        e.ctrlKey ||
        e.altKey ||
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        e.target instanceof HTMLSelectElement ||
        (e.target instanceof HTMLElement && e.target.isContentEditable)
      ) {
        return;
      }
      // The secret codes: type "doom" or "badapple" anywhere.
      if (e.key.length === 1 && !e.repeat) {
        const now = performance.now();
        const chain = now - typed.current.at < SECRET_CODE_GAP_MS ? typed.current.text : "";
        typed.current = { text: (chain + e.key.toLowerCase()).slice(-SECRET_CODE_LENGTH), at: now };
        const code = SECRET_CODES.find((c) => typed.current.text.endsWith(c));
        if (code) {
          typed.current = { text: "", at: 0 };
          location.hash = code;
          return;
        }
      }
      const fx = EFFECTS.find((f) => f.key === e.key.toLowerCase());
      if (fx) {
        const color = loadSelectedLiveColor();
        client.triggerEffect({
          kind: fx.kind,
          angle: fx.kind === "rotate" ? (e.shiftKey ? -1 : 1) : Math.random() * Math.PI * 2,
          intensity: fx.kind === "rotate" ? (e.repeat ? 1.35 : 0.45) : 1,
          hue: color.hue,
          saturation: color.saturation,
          brightness: color.brightness,
        });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [client]);

  if (denied) {
    return (
      <div className="app denied-screen">
        <h1>Not connected</h1>
        <p>{denied}</p>
        <p className="hint">
          Ask the operator, then reload this page (or re-scan the Connect QR code).
        </p>
      </div>
    );
  }

  return (
    <div
      className={`app ${showMode ? "show-mode" : ""}`}
      // Reflects the backend link in the DOM. The layout gate waits on this
      // rather than on a visible chip, which the narrow breakpoint hides.
      data-connected={connected ? "yes" : "no"}
    >
      {/* Nothing floats over the array in show mode any more: the top bar stays,
          and it already carries Report, Record and the show-mode toggle. The
          floating duplicates used to sit exactly on Live's top-right cluster. */}
      <header className="topbar">
        {/* Narrow screens only (CSS). The current tab's name rides along, because a
            bare hamburger leaves you with no idea where you already are. */}
        <button
          className="ghost topbar-menu-toggle"
          aria-label="Menu"
          aria-expanded={menuOpen}
          onClick={() => setMenuOpen((open) => !open)}
        >
          ☰ <span className="topbar-menu-here">{ALL_TABS.find((t) => t.id === visibleTab)?.label}</span>
        </button>
        <h1>Empyrean Gate</h1>
        <nav>
          {navTabs.map((t) => (
            <button
              key={t.id}
              className={visibleTab === t.id ? "active" : ""}
              onClick={() => selectTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </nav>
        <span className="spacer" />
        <span className={`saved-chip ${savedVisible ? "show" : ""}`}>✓ saved</span>
        {/* Admin only: the light report and every fix are show control. */}
        {admin && <WhyDarkButton onOpen={() => setShowWhyDark(true)} />}
        <button
          className="ghost report-btn"
          aria-label="Report"
          onClick={() => setShowReport(true)}
        >
          ⚑ <span className="btn-label">Report</span>
        </button>
        {admin && (
          <button
            className={`ghost record-btn ${status?.performance_recording ? "recording" : ""}`}
            aria-label={status?.performance_recording ? "Stop and save performance" : "Record performance"}
            onClick={togglePerformanceRecording}
          >
            {status?.performance_recording ? "■" : "●"}{" "}
            <span className="btn-label">{status?.performance_recording ? "Stop" : "Record"}</span>
          </button>
        )}
        {/* Only when there is actually an update. Show mode is meant to be
            nearly empty, so a control that is always there costs more than it
            earns — but an update you cannot see or refuse is worse. */}
        {showMode && <ShowModeUpdate />}
        <button
          className={`ghost ${showMode ? "show-exit" : ""}`}
          aria-label={showMode ? "Exit show mode" : "Show mode"}
          onClick={() => setShowMode(!showMode)}
        >
          ⛶ <span className="btn-label">{showMode ? "Exit show mode" : "Show mode"}</span>{" "}
          <span className="chip-key">{showMode ? "Esc" : "F11"}</span>
        </button>
        <button className="ghost" aria-label="Connect a device" onClick={() => setShowConnect(true)}>
          ⊕ <span className="btn-label">Connect</span>
        </button>
        {IN_TAURI && (
          <button
            className="ghost"
            aria-label="New window"
            disabled={newWindowBusy}
            onClick={() => void handleOpenNewWindow()}
          >
            ⧉ <span className="btn-label">{newWindowBusy ? "Opening…" : "New window"}</span>
          </button>
        )}
        <NowPlayingChip onOpenTab={selectTab} onOpenPatch={openPatch} />
        <AgentsChip />
        <NameChip />
        {status && <span className="gpu-name">{status.gpu_name}</span>}
        <span className={connected ? "conn ok" : "conn bad"}>
          {connected ? "connected" : "reconnecting…"}
        </span>
        <VersionChip />
      </header>

      {newWindowError && (
        <div className="banner error dismissible" onClick={() => setNewWindowError(null)}>
          <strong>Could not open another window:</strong> {newWindowError}. The show is
          still running; use <code>http://localhost:9520/#{tab}</code> in a browser if
          you need a second control surface now. <span className="hint">(click to dismiss)</span>
        </div>
      )}

      {/* Test mode drives the rig from a fixed pattern instead of the show, so it
          has to be impossible to leave on by accident. Shown on every tab and in
          show mode, on every connected device, with the exit right there. */}
      {status?.test?.active && (
        <div className="banner testmode-banner">
          <span className="testmode-dot" />
          <strong>TEST MODE</strong>
          <span className="testmode-summary">{status.test.summary}</span>
          {status.test.expires_secs > 0 && (
            <span className="hint">
              auto-exit in {Math.ceil(status.test.expires_secs / 60)} min
            </span>
          )}
          {admin && (
            <button className="ghost" onClick={() => client.setTestMode(false)}>
              Disarm
            </button>
          )}
        </div>
      )}
      {/* Game mode replaces the scene with a game world; like test mode the
          state is unmissable everywhere, but stopping is Gate-machine-only so
          the button only shows where it will actually work. The banner is
          also the JOIN path: every phone sees ▶ Play, which lands on the
          Games tab's play surface. */}
      {status?.game?.active && (
        <div className="banner game-banner">
          <span className="game-dot" />
          <strong>GAME MODE</strong>
          <span className="testmode-summary">{status.game.summary}</span>
          {/* DOOM's and Bad Apple's play surfaces are their own pages. */}
          {tab !== playPage(status.game.active) && (
            <button
              className="game-banner-play"
              onClick={() => {
                location.hash = playPage(status.game.active);
              }}
            >
              ▶ Play
            </button>
          )}
          {(client.httpBase.startsWith("http://127.0.0.1") ||
            client.httpBase.startsWith("http://localhost")) && (
            <button className="ghost" onClick={() => client.setGameMode(null)}>
              Stop
            </button>
          )}
        </div>
      )}
      <SacnContentionBanner />
      {/* Redundancy states are shown like test mode: on every tab, every
          device, because a backup silently carrying the show (or a split
          brain being averted) is exactly what an operator must not miss. */}
      {status?.peer?.transmitting && (
        <div className="banner error">
          <strong>BACKUP TRANSMITTING</strong> — the leader at{" "}
          {status.peer.peer_name || "the configured address"} is unreachable; this instance is
          carrying the show. It hands back automatically when the leader returns.
        </div>
      )}
      {status?.peer?.split_brain && !status?.peer?.transmitting && (
        <div className="banner error">
          <strong>Redundancy conflict:</strong> another machine is transmitting this instance's
          sACN identity, so output here is suppressed. {status.peer.detail}
        </div>
      )}
      {status?.peer?.role === "follower" &&
        !status?.peer?.transmitting &&
        !status?.peer?.split_brain && (
          <div className="banner peer-banner">
            <span className="peer-dot" />
            <strong>FOLLOWING</strong>
            <span className="testmode-summary">
              {status.peer.peer_name}
              {status.peer.armed ? " — armed as backup transmitter" : ""}
              {!status.peer.connected ? " — leader unreachable" : ""}
            </span>
          </div>
        )}
      {status?.peer?.role === "leader" &&
        status?.peer?.peer_name !== "" &&
        !status?.peer?.connected && (
          <div className="banner warn">
            <strong>Backup lost:</strong> the standby instance
            {status.peer.peer_name ? ` (${status.peer.peer_name})` : ""} is no longer connected —
            the show currently has no automatic failover.
          </div>
        )}
      {status?.gpu_error && (
        <div className="banner error">
          <strong>GPU error:</strong> {status.gpu_error}
        </div>
      )}
      <LoadBanner />
      <DisplayBanner />
      <LinkBanner />
      <IdleWindowsBanner tab={visibleTab} />
      {errors.map((e, i) => (
        <div key={i} className="banner warn" onClick={() => dismissError(i)}>
          {e} <span className="hint">(click to dismiss)</span>
        </div>
      ))}
      {status?.sacn_error && (
        <div className="banner warn">
          <strong>sACN output:</strong> {status.sacn_error}
        </div>
      )}
      {status?.config_error && (
        <div className="banner error">
          <strong>Settings are not being saved:</strong> {status.config_error}. Keep
          the app running and free disk space or restore write access before
          restarting.
        </div>
      )}
      {status?.power_error && (
        <div className="banner warn">
          <strong>Keep-awake failed:</strong> {status.power_error}. Verify the Gate
          machine's sleep settings before a show.
        </div>
      )}
      {status?.firewall_pending && (
        <div className="banner warn">
          Windows Firewall hasn't been authorized — phones and iPads on the LAN
          may not be able to connect, and controller scans and PRO DJ LINK decks
          may go unheard.{" "}
          {IS_LOCAL_UI ? (
            <button className="ghost" onClick={() => client.authorizeFirewall()}>
              Authorize
            </button>
          ) : (
            <strong>Open the desktop app on the Gate machine to authorize it.</strong>
          )}{" "}
          <span className="hint">
            (one admin prompt on the Gate machine; never asks again, even after
            updates — also confines Windows Update restarts to 9am–3pm)
          </span>
        </div>
      )}

      <main>
        {visibleTab === "live" && <Live />}
        {visibleTab === "ready" && <Ready />}
        {/* Keep the decoder mounted while the operator visits Live/Settings.
            An offscreen composited video continues producing frames on iPadOS;
            unmounting it would stop the Gate feed at every tab change. Guests
            never reach the Media tab, so they skip the decoder entirely. */}
        {admin && (
          <div
            className={visibleTab === "media" ? "media-tab-active" : "media-tab-background"}
            aria-hidden={visibleTab !== "media"}
            inert={visibleTab !== "media"}
            // Parked far off-screen on purpose while another tab is showing. The
            // layout gate (tests/layout.spec.ts) treats out-of-viewport geometry
            // as a bug unless it is declared here.
            data-layout-exempt={visibleTab === "media" ? undefined : ""}
          >
            <Media />
          </div>
        )}
        {visibleTab === "replay" && <Replay />}
        {visibleTab === "patch" && (
          <Suspense fallback={<div className="patch-empty">Loading editor…</div>}>
            <Patch request={patchRequest} />
          </Suspense>
        )}
        {visibleTab === "control" && <Control />}
        {visibleTab === "games" && <Games />}
        {visibleTab === "doom" && <Doom />}
        {visibleTab === "badapple" && <BadApple />}
        {visibleTab === "diagnose" && <Diagnose />}
        {visibleTab === "settings" && <Settings />}
      </main>

      {menuOpen && (
        <TopbarMenu
          tab={visibleTab}
          tabs={navTabs}
          onSelectTab={selectTab}
          onOpenPatch={openPatch}
          onClose={() => setMenuOpen(false)}
          onShowMode={() => setShowMode(true)}
          onConnect={() => setShowConnect(true)}
          onNewWindow={() => void handleOpenNewWindow()}
          newWindowBusy={newWindowBusy}
        />
      )}
      {showConnect && <ConnectModal onClose={() => setShowConnect(false)} />}
      {showReport && <ReportModal onClose={() => setShowReport(false)} />}
      {showWhyDark && admin && <WhyDarkPanel onClose={() => setShowWhyDark(false)} />}
      <CloseGuard />
      <DisconnectedOverlay disabled={visibleTab === "replay"} />
    </div>
  );
}
