//! Show-machine authorization: the one-UAC-click elevation that configures the
//! Windows policies the installation needs. Triggered by the firewall check, but
//! the elevated script applies ALL machine policy, so a fresh show machine is
//! fully configured by the single Authorize click:
//!
//! - **Firewall**: without an allow rule, Windows pops its "Allow this app to
//!   communicate on networks?" dialog for EVERY new binary that listens on our
//!   port — including each self-updated versioned exe — and a dismissed dialog
//!   silently blocks LAN clients. The fix is a PORT-scoped inbound allow rule
//!   (not program-scoped), which is version-proof.
//! - **Controller discovery (UDP 49150/49151/5568)**: replies to a broadcast or
//!   multicast probe arrive from a source we never sent a packet to directly, so
//!   Windows does not treat them as solicited and drops them by default. Without
//!   this rule a controller scan silently finds nothing on a network full of
//!   working PixLites. Same rule name as the TCP rule so the `delete` above
//!   still cleans both up.
//! - **PRO DJ LINK (UDP 50000/50001/50002)**: decks broadcast keepalives and
//!   beats, and send status to the identity we announce — none of it a reply
//!   Windows recognizes, so it is dropped the same way. Shares the UDP rule. A
//!   machine authorized before a port joined the list fails the check below,
//!   so the banner comes back and one more Authorize click adds it.
//! - **Windows Update active hours**: 15:00→09:00 (the 18 h max), so automatic
//!   update restarts can only land 09:00–15:00 — people are at the gate until
//!   well past 5am. Manual (SmartActiveHoursState=0) so Windows can't drift
//!   them back toward "overnight".
//! - **Listen notifications off + block-rule cleanup**: the "Allow this app?"
//!   dialog is program-triggered, so it pops for every new versioned exe even
//!   with the port rule in place — and dismissing it plants program-scoped
//!   BLOCK rules that override our port allow (seen live 2026-09-06: LAN
//!   clients timed out while the allow rule looked fine). Disabling
//!   NotifyOnListen means inbound is governed purely by rules — our port rule
//!   admits LAN clients, everything else is silently dropped, which is what a
//!   dedicated show machine wants. Any block rules a past dismissal already
//!   planted for an empyrean-gate exe are deleted.
//!
//! Non-Windows platforms are no-ops.

/// True when the machine policy needs the Authorize click (Windows only) — the
/// port allow rule is missing, a program-scoped block rule targets our exe, or
/// listen notifications are still enabled (so a future update could get its
/// dialog dismissed into a block rule). The UI shows the "authorize" banner.
pub fn rule_missing(port: u16) -> bool {
    #[cfg(windows)]
    {
        rule_exists_windows(port) == Some(false)
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        false
    }
}

const RULE_NAME: &str = "Empyrean Gate";

/// Inbound UDP the show machine must admit: controller discovery, sACN
/// discovery, and PRO DJ LINK, taken from the listeners' own constants so a
/// moved port moves here too. Listed singly, not as a range, so the check can
/// match each one in `LocalPort`.
const UDP_PORTS: [u16; 6] = [
    crate::discovery::LEGACY_PORT,
    crate::discovery::DISCPROT_PORT,
    crate::discovery::SACN_PORT,
    crate::rhythm::PRO_DJ_LINK_DISCOVERY_PORT,
    crate::rhythm::PRO_DJ_LINK_BEAT_PORT,
    crate::rhythm::PRO_DJ_LINK_STATUS_PORT,
];

/// None = could not determine (treat as present; never nag on uncertainty).
#[cfg(windows)]
fn rule_exists_windows(port: u16) -> Option<bool> {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &check_command(port, &exe),
        ])
        .output()
        .ok()?;
    Some(output.status.success())
}

/// The PowerShell check behind [`rule_missing`]: exits 0 only when the machine
/// policy is complete. `exe` must already have its single quotes doubled.
#[cfg_attr(not(windows), allow(dead_code))]
fn check_command(port: u16, exe: &str) -> String {
    // Query structured PowerShell objects instead of searching localized netsh
    // prose for the port digits (which could mistake 19520 for 9520 and ignored
    // direction, action, protocol, and remote-address scope).
    //
    // The allow rule alone is not enough: a dismissed "Allow this app?" dialog
    // plants program-scoped BLOCK rules that override it (block beats allow),
    // and as long as NotifyOnListen is on, the next self-update can be blocked
    // the same way. All three conditions gate the same Authorize click.
    let udp_ports = UDP_PORTS
        .iter()
        .map(|p| format!("'{p}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "if (Get-NetFirewallProfile | Where-Object {{ $_.NotifyOnListen -eq 'True' }}) {{ exit 1 }} \
         $blocked = @(Get-NetFirewallApplicationFilter | \
           Where-Object {{ $_.Program -eq '{exe}' }} | Get-NetFirewallRule | \
           Where-Object {{ $_.Enabled -eq 'True' -and $_.Action -eq 'Block' }}); \
         if ($blocked.Count -gt 0) {{ exit 1 }} \
         $rules = @(Get-NetFirewallRule -DisplayName '{name}' -ErrorAction SilentlyContinue | \
         Where-Object {{ $_.Enabled -eq 'True' -and $_.Direction -eq 'Inbound' -and \
         $_.Action -eq 'Allow' }}); \
         $tcp = $false; $udp = $false; \
         foreach ($rule in $rules) {{ \
           $p = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $rule; \
           $a = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $rule; \
           if (@($a.RemoteAddress) -notcontains 'LocalSubnet') {{ continue }} \
           $local = @($p.LocalPort); \
           if ($p.Protocol -eq 'TCP' -and $local -contains '{port}') {{ $tcp = $true }} \
           if ($p.Protocol -eq 'UDP' -and \
               @(@({udp_ports}) | Where-Object {{ $local -notcontains $_ }}).Count -eq 0) {{ $udp = $true }} \
         }}; if ($tcp -and $udp) {{ exit 0 }}; exit 1",
        name = RULE_NAME,
    )
}

/// The elevated script behind [`authorize`]: the firewall rules plus the rest
/// of the machine policy (see the module docs).
#[cfg_attr(not(windows), allow(dead_code))]
fn authorize_script(port: u16) -> String {
    let udp_ports = UDP_PORTS.map(|p| p.to_string()).join(",");
    format!(
        "netsh advfirewall firewall delete rule name=\"{name}\" | Out-Null\r\n\
         netsh advfirewall firewall add rule name=\"{name}\" dir=in action=allow \
         protocol=TCP localport={port} remoteip=localsubnet profile=any\r\n\
         $fw = $LASTEXITCODE\r\n\
         netsh advfirewall firewall add rule name=\"{name}\" dir=in action=allow \
         protocol=UDP localport={udp_ports} remoteip=localsubnet profile=any | Out-Null\r\n\
         $wu = 'HKLM\\SOFTWARE\\Microsoft\\WindowsUpdate\\UX\\Settings'\r\n\
         reg add $wu /v ActiveHoursStart /t REG_DWORD /d 15 /f | Out-Null\r\n\
         reg add $wu /v ActiveHoursEnd /t REG_DWORD /d 9 /f | Out-Null\r\n\
         reg add $wu /v SmartActiveHoursState /t REG_DWORD /d 0 /f | Out-Null\r\n\
         $eu = 'HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\EdgeUI'\r\n\
         reg add $eu /v AllowEdgeSwipe /t REG_DWORD /d 0 /f | Out-Null\r\n\
         Get-NetFirewallApplicationFilter | \
           Where-Object {{ $_.Program -like '*empyrean-gate*' }} | Get-NetFirewallRule | \
           Where-Object {{ $_.Action -eq 'Block' }} | \
           Remove-NetFirewallRule -ErrorAction SilentlyContinue\r\n\
         netsh advfirewall set allprofiles settings inboundusernotification disable | Out-Null\r\n\
         exit $fw\r\n",
        name = RULE_NAME,
    )
}

/// Create/replace the allow rule, elevating via UAC (one prompt, on the machine
/// running the backend — which is where the operator is). Blocks until the
/// elevated process finishes so the caller can re-check immediately.
pub fn authorize(port: u16) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        // The netsh commands go through a temp .ps1 run with -File. Passing them
        // inline via nested `-Command` strips the embedded quotes at the native
        // command-line level (netsh saw `name=Empyrean` + a stray `Gate` and
        // failed inside the hidden elevated window). A script file parses its
        // own contents, so quoting survives. Delete any stale rule (old port)
        // first, then add — both inside ONE elevated shell so UAC appears once.
        let script = authorize_script(port);
        // A fixed filename in a user-writable temp directory can be replaced in
        // the gap before elevation. Use an unpredictable create-new file and sync
        // it before asking the elevated process to read it.
        let path = std::env::temp_dir().join(format!(
            "empyrean-gate-firewall-{}.ps1",
            uuid::Uuid::new_v4().simple()
        ));
        let result = (|| -> anyhow::Result<std::process::ExitStatus> {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(script.as_bytes())?;
            file.sync_all()?;
            drop(file);
            Ok(std::process::Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!(
                        "$ErrorActionPreference='Stop'; \
                         $p = Start-Process powershell -Verb RunAs -Wait -PassThru \
                         -WindowStyle Hidden -ArgumentList \
                         '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{}\"'; \
                         exit $p.ExitCode",
                        path.display()
                    ),
                ])
                .status()?)
        })();
        let _ = std::fs::remove_file(&path);
        let status = result?;
        anyhow::ensure!(status.success(), "elevation was declined or failed");
        anyhow::ensure!(
            rule_exists_windows(port) == Some(true),
            "the rule did not appear after elevation"
        );
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = port;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every inbound UDP listener a show depends on. Adding a listener means
    /// adding it here and to `UDP_PORTS`; PRO DJ LINK was once missed and the
    /// decks went unheard behind a "fully authorized" firewall.
    const REQUIRED_UDP: [u16; 6] = [49150, 49151, 5568, 50000, 50001, 50002];

    #[test]
    fn the_rule_covers_every_required_udp_port() {
        for port in REQUIRED_UDP {
            assert!(UDP_PORTS.contains(&port), "UDP {port} is not in the rule");
        }
    }

    #[test]
    fn authorize_opens_the_operator_port_and_every_udp_port() {
        let script = authorize_script(9520);
        assert!(script.contains("protocol=TCP localport=9520 remoteip=localsubnet"));
        assert!(script.contains(
            "protocol=UDP localport=49150,49151,5568,50000,50001,50002 remoteip=localsubnet"
        ));
    }

    #[test]
    fn the_check_requires_the_operator_port_and_every_udp_port() {
        let check = check_command(9520, "C:\\gate.exe");
        assert!(check.contains("$local -contains '9520'"));
        assert!(check.contains("@('49150','49151','5568','50000','50001','50002')"));
        assert!(check.contains("if ($tcp -and $udp) { exit 0 }"));
    }
}
