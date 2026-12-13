//! Read-only client for the Advatek PixLite Mk3 HTTP API: just enough to learn
//! which sACN universes a box listens to, so unicast needs no hand-entered list.
//!
//! Source: Advatek's "PixLite Mk3 API v1.7" (2025-10-09). Advatek publishes it to
//! developers on request; `plans/controller-addressing.md` says where a copy lives.
//! Three calls, all reads, nothing is ever written to a box:
//!
//! 1. `GET /ver`: product, nickname, firmware, the API versions the box speaks,
//!    and whether a password guards it. Needs neither a version nor a password,
//!    so it is also how the subnet sweep recognises a PixLite.
//! 2. `constantRead` of `dev.pixPorts` and `dev.macAddr`: the port count, and the
//!    MAC, which is the box's identity wherever DHCP puts it.
//! 3. `configRead` of `pix`, `pixPort` and `auxPort`: data source, pixel ports'
//!    start universe/channel and pixel counts, aux DMX ports.
//!
//! Requests 2 and 3 go to `POST /<api-version>` (e.g. `/v1.7`) as JSON whose
//! members are strictly ordered: `req` must come first, so the body is a
//! serialized struct, never a `json!` map (which would sort the keys).

use crate::addressing::{Mac, parse_mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddrV4;
use std::time::Duration;

/// The API major version this client is written against, and the newest minor
/// version it knows. A box with a newer minor still accepts this one (the API's
/// backward-compatibility rule); an older box is spoken to at its own minor.
const API_MAJOR: &str = "v1";
const API_MINOR: u64 = 7;
/// sACN universes run 1..=63999.
const SACN_MAX_UNIVERSE: u32 = 63999;

/// The box's HTTP port: 80, per the API. `EMPYREAN_PIXLITE_HTTP_PORT` moves it for
/// the end-to-end test's fake PixLite, which cannot count on port 80 being free.
/// A set-but-unparsable value is a startup error, not a silent default.
pub fn http_port_from_env() -> u16 {
    match std::env::var("EMPYREAN_PIXLITE_HTTP_PORT") {
        Ok(v) => v.trim().parse().unwrap_or_else(|_| {
            panic!("EMPYREAN_PIXLITE_HTTP_PORT={v:?} is not a TCP port number")
        }),
        Err(_) => 80,
    }
}

/// Client for reading boxes we already know about.
pub fn read_client() -> reqwest::Client {
    client(Duration::from_millis(1500), Duration::from_secs(5))
}

/// Client for the subnet sweep: most addresses have no web server at all, so it
/// gives up quickly.
pub fn sweep_client() -> reqwest::Client {
    client(Duration::from_millis(600), Duration::from_millis(1500))
}

fn client(connect: Duration, total: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        // A system proxy would send lighting-network requests somewhere else.
        .no_proxy()
        .connect_timeout(connect)
        .timeout(total)
        .build()
        .expect("build the PixLite HTTP client")
}

/// What `GET /ver` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The path segment for API requests, e.g. "v1.7".
    pub api: String,
    /// `None` authenticates as admin with no password; `Some("oper")` when the
    /// admin has a password but the operator user is enabled without one.
    pub user: Option<&'static str>,
    pub model: String,
    pub nickname: String,
    pub firmware: String,
}

/// One pixel port's claim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortClaim {
    /// 1-based, as Advatek Assistant numbers them.
    pub port: u32,
    pub pixels: u32,
    pub first: u16,
    pub last: u16,
}

/// What a box is set up to receive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// `pix.dataSrc`: "sACN", "Art-Net" or "Aux:N". Only "sACN" pixel ports claim
    /// universes.
    pub data_source: String,
    /// Pixel ports in use (pixel count above zero), sACN only.
    pub ports: Vec<PortClaim>,
    /// Every sACN universe the box consumes: pixel ports, aux DMX outputs and the
    /// live-intensity universe. Sorted, no duplicates.
    pub universes: Vec<u16>,
}

/// Everything one read learns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxRead {
    pub version: Version,
    pub mac: Mac,
    pub settings: Settings,
}

#[derive(Serialize)]
struct Request<'a> {
    req: &'a str,
    id: u32,
    params: Params<'a>,
}

#[derive(Serialize)]
struct Params<'a> {
    path: &'a [&'a str],
}

fn request_body(req: &str, paths: &[&str]) -> Vec<u8> {
    serde_json::to_vec(&Request {
        req,
        id: 1,
        params: Params { path: paths },
    })
    .expect("serialize a PixLite request")
}

/// Parse a `/ver` response. An error means "not a PixLite Mk3 we can talk to".
pub fn parse_version(body: &[u8]) -> Result<Version, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
    let r = v.get("result").unwrap_or(&v);
    let apis = r
        .get("apiVer")
        .and_then(Value::as_array)
        .ok_or("no apiVer in the /ver reply")?;
    let range = apis
        .iter()
        .find(|a| a.get("maj").and_then(Value::as_str) == Some(API_MAJOR))
        .and_then(|a| a.get("min"))
        .and_then(Value::as_array)
        .and_then(|m| Some((m.first()?.as_u64()?, m.get(1)?.as_u64()?)))
        .ok_or_else(|| {
            format!("the box offers no {API_MAJOR} API (it offers {})", Value::Array(apis.clone()))
        })?;
    // The highest minor both sides speak; a newer box still accepts ours.
    let minor = range.1.min(API_MINOR).max(range.0);

    let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let auth = |o: &Value| o.get("authReqd").and_then(Value::as_bool).unwrap_or(false);
    let user = if !auth(r) {
        None
    } else {
        let oper = r.get("operUser");
        let oper_open = oper
            .map(|o| o.get("en").and_then(Value::as_bool).unwrap_or(false) && !auth(o))
            .unwrap_or(false);
        if oper_open {
            Some("oper")
        } else {
            return Err("password protected: Empyrean has no password to read its settings with \
                        (pin its spokes with an IP in Settings instead)"
                .into());
        }
    };
    Ok(Version {
        api: format!("{API_MAJOR}.{minor}"),
        user,
        model: s("prodName"),
        nickname: s("nickname"),
        firmware: s("fwVer"),
    })
}

/// The `result` member of an API response, or its error.
fn api_result(body: &[u8], member: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("not JSON: {e}"))?;
    if let Some(err) = v.get("err") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = err.get("msg").and_then(Value::as_str).unwrap_or("no message");
        return Err(format!("the box refused the request (error {code}: {msg})"));
    }
    v.get("result")
        .and_then(|r| r.get(member))
        .cloned()
        .ok_or_else(|| format!("no result.{member} in the reply"))
}

/// The universes a run of `pixels` (after grouping) occupies from `start_uni`
/// channel `start_ch`, as `(first, last)`. `None` for an unused port or an
/// impossible start.
pub fn port_universes(
    start_uni: u32,
    start_ch: u32,
    pixels: u32,
    group: u32,
    channels_per_pixel: u32,
    spans_universes: bool,
) -> Option<(u16, u16)> {
    if pixels == 0 || !(1..=SACN_MAX_UNIVERSE).contains(&start_uni) || !(1..=512).contains(&start_ch) {
        return None;
    }
    let cpp = channels_per_pixel.max(1);
    let data_pixels = pixels.div_ceil(group.max(1));
    let extra = if spans_universes {
        // One contiguous run of 512-channel universes.
        (start_ch - 1 + data_pixels * cpp - 1) / 512
    } else {
        // Whole pixels only: 170 RGB or 128 RGBW per universe.
        let per_universe = 512 / cpp;
        let in_first = (512 - (start_ch - 1)) / cpp;
        if data_pixels <= in_first {
            0
        } else {
            (data_pixels - in_first).div_ceil(per_universe)
        }
    };
    let last = (start_uni + extra).min(SACN_MAX_UNIVERSE);
    Some((start_uni as u16, last as u16))
}

fn int_at(v: &Value, key: &str, i: usize) -> Option<u32> {
    v.get(key)?.as_array()?.get(i)?.as_u64().map(|n| n as u32)
}

/// What the `pix`/`pixPort`/`auxPort` config members say the box listens to.
/// `pix_ports` is `constant:dev.pixPorts`.
pub fn parse_settings(config: &Value, pix_ports: u32) -> Result<Settings, String> {
    let pix = config.get("pix").ok_or("no pix settings in the reply")?;
    let port = config.get("pixPort").ok_or("no pixPort settings in the reply")?;
    let data_source = pix
        .get("dataSrc")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let expand = pix.get("expand").and_then(Value::as_bool).unwrap_or(false);
    let rgbw = pix.get("colorType").and_then(Value::as_str) == Some("RGBW");
    let sixteen_bit = pix
        .get("inFormat")
        .and_then(Value::as_str)
        .is_some_and(|f| f.starts_with("16Bit"));
    let spans = pix.get("pixsSpanUni").and_then(Value::as_bool).unwrap_or(false);
    let cpp = if rgbw { 4 } else { 3 } * if sixteen_bit { 2 } else { 1 };

    let mut settings = Settings {
        data_source: data_source.clone(),
        ..Default::default()
    };
    let mut universes = Vec::new();

    if data_source == "sACN" {
        let counts = port
            .get("pixCount")
            .and_then(Value::as_array)
            .ok_or("no pixPort.pixCount in the reply")?;
        // `dev.pixPorts` ports, doubled in expanded mode. Some firmware returns
        // longer arrays; entries past the active ports are leftovers.
        let active = (pix_ports * if expand { 2 } else { 1 }).min(counts.len() as u32);
        for i in 0..active as usize {
            let pixels = int_at(port, "pixCount", i).unwrap_or(0);
            let claim = port_universes(
                int_at(port, "startUni", i).unwrap_or(0),
                int_at(port, "startCh", i).unwrap_or(1),
                pixels,
                int_at(port, "group", i).unwrap_or(1),
                cpp,
                spans,
            );
            if let Some((first, last)) = claim {
                settings.ports.push(PortClaim {
                    port: i as u32 + 1,
                    pixels,
                    first,
                    last,
                });
                universes.extend(first..=last);
            }
        }
    }

    // Aux DMX outputs fed from sACN each take one universe.
    if let Some(aux) = config.get("auxPort") {
        let modes = aux.get("mode").and_then(Value::as_array);
        for (i, mode) in modes.into_iter().flatten().enumerate() {
            let src = aux
                .get("dataSrc")
                .and_then(Value::as_array)
                .and_then(|a| a.get(i))
                .and_then(Value::as_str)
                .unwrap_or("");
            if mode.as_str() == Some("DMX512Out")
                && src == "sACN"
                && let Some(u) = int_at(aux, "uni", i).filter(|u| (1..=SACN_MAX_UNIVERSE).contains(u))
            {
                universes.push(u as u16);
            }
        }
    }

    // A live-intensity fader on an sACN universe is one more thing the box hears.
    if pix.get("liveIntSrc").and_then(Value::as_str) == Some("sACN")
        && let Some(u) = pix
            .get("liveIntUni")
            .and_then(Value::as_u64)
            .filter(|u| (1..=SACN_MAX_UNIVERSE as u64).contains(u))
    {
        universes.push(u as u16);
    }

    universes.sort_unstable();
    universes.dedup();
    settings.universes = universes;
    Ok(settings)
}

async fn get(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let resp = client.get(url).send().await.map_err(|e| describe(&e))?;
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| describe(&e))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(body.to_vec())
}

async fn post(client: &reqwest::Client, url: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
    let resp = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| describe(&e))?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| describe(&e))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(bytes.to_vec())
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "no answer (timed out)".into()
    } else if e.is_connect() {
        "connection refused or unreachable".into()
    } else {
        e.to_string()
    }
}

/// `GET /ver`. `Err` when nothing answers or the answer is not a usable PixLite.
pub async fn version(client: &reqwest::Client, addr: SocketAddrV4) -> Result<Version, String> {
    parse_version(&get(client, &format!("http://{addr}/ver")).await?)
}

/// Whether `/ver` at `addr` answers like a PixLite Mk3, password or not. What the
/// subnet sweep asks every address.
pub async fn is_pixlite(client: &reqwest::Client, addr: SocketAddrV4) -> bool {
    match get(client, &format!("http://{addr}/ver")).await {
        Ok(body) => looks_like_pixlite(&body),
        Err(_) => false,
    }
}

fn looks_like_pixlite(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body).is_ok_and(|v| {
        v.get("result")
            .unwrap_or(&v)
            .get("apiVer")
            .is_some_and(Value::is_array)
    })
}

/// Read one box: version, identity and the universes it listens to.
pub async fn read(client: &reqwest::Client, addr: SocketAddrV4) -> Result<BoxRead, String> {
    let version = version(client, addr).await?;
    let url = match version.user {
        Some(user) => format!("http://{addr}/{}?user={user}", version.api),
        None => format!("http://{addr}/{}", version.api),
    };
    // One request at a time: the API asks clients not to pipeline.
    let constant = api_result(
        &post(client, &url, request_body("constantRead", &["dev.pixPorts", "dev.macAddr"])).await?,
        "constant",
    )?;
    let dev = constant.get("dev").ok_or("no dev constants in the reply")?;
    let mac = dev
        .get("macAddr")
        .and_then(Value::as_str)
        .and_then(parse_mac)
        .ok_or("no readable dev.macAddr in the reply")?;
    let pix_ports = dev
        .get("pixPorts")
        .and_then(Value::as_u64)
        .ok_or("no dev.pixPorts in the reply")? as u32;
    let config = api_result(
        &post(client, &url, request_body("configRead", &["pix", "pixPort", "auxPort"])).await?,
        "config",
    )?;
    Ok(BoxRead {
        version,
        mac,
        settings: parse_settings(&config, pix_ports)?,
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    //! A tiny canned-response HTTP/1.1 server standing in for a PixLite.

    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddrV4, TcpListener};
    use std::sync::{Arc, Mutex};

    pub struct FakeBox {
        pub addr: SocketAddrV4,
        /// Every request seen, as "METHOD /path body".
        pub requests: Arc<Mutex<Vec<String>>>,
    }

    /// Answers `GET /ver` with `ver`, and POSTs by their `req` member.
    pub fn serve(ver: String, constant: String, config: String) -> FakeBox {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match listener.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut length = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let body = String::from_utf8_lossy(&body).to_string();
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                seen.lock().unwrap().push(format!("{method} {path} {body}"));
                let reply = if method == "GET" && path == "/ver" {
                    ver.clone()
                } else if body.contains("\"constantRead\"") {
                    constant.clone()
                } else if body.contains("\"configRead\"") {
                    config.clone()
                } else {
                    r#"{"err":{"code":1,"msg":"unexpected"}}"#.to_string()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        FakeBox { addr, requests }
    }

    pub fn ver_json(auth: bool, oper: Option<(bool, bool)>) -> String {
        let oper = oper
            .map(|(en, a)| format!(r#","operUser":{{"en":{en},"authReqd":{a}}}"#))
            .unwrap_or_default();
        format!(
            r#"{{"resp":"version","result":{{"apiVer":[{{"maj":"v1","min":[0,9]}}],"fwVer":"1.4.2","prodName":"PixLite E4-S Mk3","prodFamily":1349089331,"prodFamilyName":"PixLite Mk3","nickname":"Spokes 0-3","oem":0,"fwCheckBit":0,"authReqd":{auth}{oper},"spaVer":"1.0.0"}}}}"#
        )
    }

    pub fn constant_json(mac: &str, ports: u32) -> String {
        format!(
            r#"{{"resp":"constantRead","id":1,"result":{{"constant":{{"dev":{{"pixPorts":{ports},"macAddr":"{mac}"}}}}}}}}"#
        )
    }

    /// Four RGB ports of 378 px from `start` in steps of 6 universes, the
    /// installed patch.
    pub fn config_json(start: u32) -> String {
        let unis: Vec<String> = (0..4).map(|i| (start + i * 6).to_string()).collect();
        format!(
            r#"{{"resp":"configRead","id":1,"result":{{"saved":true,"config":{{"pix":{{"dataSrc":"sACN","pixType":"WS2811","colorType":"RGB","freq":800,"expand":false,"inFormat":"8Bit","pixsSpanUni":false,"liveIntSrc":""}},"pixPort":{{"pixCount":[378,378,378,378],"startUni":[{}],"startCh":[1,1,1,1],"nullPix":[0,0,0,0],"zigZag":[1,1,1,1],"group":[1,1,1,1],"reverse":[false,false,false,false],"colorOrder":["GRB","GRB","GRB","GRB"],"intensity":[100,100,100,100]}},"auxPort":{{"mode":["Off"],"dataSrc":[""],"uni":[1]}}}}}}}}"#,
            unis.join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use serde_json::json;

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn the_request_body_puts_req_first() {
        let body = String::from_utf8(request_body("configRead", &["pix", "pixPort"])).unwrap();
        assert_eq!(body, r#"{"req":"configRead","id":1,"params":{"path":["pix","pixPort"]}}"#);
    }

    #[test]
    fn version_picks_the_newest_minor_both_sides_speak() {
        let v = parse_version(ver_json(false, None).as_bytes()).unwrap();
        assert_eq!(v.api, "v1.7", "the box offers up to 9; we know 7");
        assert_eq!(v.user, None);
        assert_eq!(v.model, "PixLite E4-S Mk3");
        assert_eq!(v.nickname, "Spokes 0-3");

        let older = br#"{"result":{"apiVer":[{"maj":"v1","min":[0,3]}]}}"#;
        assert_eq!(parse_version(older).unwrap().api, "v1.3");
        let newer_only = br#"{"result":{"apiVer":[{"maj":"v1","min":[8,9]}]}}"#;
        assert_eq!(parse_version(newer_only).unwrap().api, "v1.8");
    }

    #[test]
    fn version_rejects_what_is_not_a_mk3() {
        assert!(parse_version(b"<html>router login</html>").is_err());
        assert!(parse_version(br#"{"status":"ok"}"#).is_err());
        let other_api = br#"{"result":{"apiVer":[{"maj":"newApi1","min":[1,2]}]}}"#;
        assert!(parse_version(other_api).unwrap_err().contains("no v1 API"));
    }

    #[test]
    fn a_password_falls_back_to_an_open_operator_or_says_why_not() {
        let v = parse_version(ver_json(true, Some((true, false))).as_bytes()).unwrap();
        assert_eq!(v.user, Some("oper"));
        let err = parse_version(ver_json(true, Some((true, true))).as_bytes()).unwrap_err();
        assert!(err.contains("password"), "{err}");
        assert!(parse_version(ver_json(true, None).as_bytes()).is_err());
    }

    #[test]
    fn universe_spans_follow_the_api_rules() {
        // 378 RGB px, whole pixels per universe: 170 + 170 + 38 → 3 universes.
        assert_eq!(port_universes(1, 1, 378, 1, 3, false), Some((1, 3)));
        // Exactly 170 fits in one.
        assert_eq!(port_universes(10, 1, 170, 1, 3, false), Some((10, 10)));
        // Starting at channel 4 leaves room for 169 in the first universe.
        assert_eq!(port_universes(10, 4, 170, 1, 3, false), Some((10, 11)));
        // Spanning: 512-channel runs. 378 px = 1134 ch = 3 universes; 341 px = 1023 ch = 2.
        assert_eq!(port_universes(1, 1, 378, 1, 3, true), Some((1, 3)));
        assert_eq!(port_universes(1, 1, 341, 1, 3, true), Some((1, 2)));
        // RGBW: 128 per universe.
        assert_eq!(port_universes(1, 1, 256, 1, 4, false), Some((1, 2)));
        assert_eq!(port_universes(1, 1, 257, 1, 4, false), Some((1, 3)));
        // Grouping: 340 physical px in groups of 2 = 170 data px.
        assert_eq!(port_universes(5, 1, 340, 2, 3, false), Some((5, 5)));
        // Unused or impossible.
        assert_eq!(port_universes(1, 1, 0, 1, 3, false), None);
        assert_eq!(port_universes(0, 1, 10, 1, 3, false), None);
        assert_eq!(port_universes(64000, 1, 10, 1, 3, false), None);
        assert_eq!(port_universes(1, 513, 10, 1, 3, false), None);
    }

    #[test]
    fn settings_read_ports_aux_and_live_intensity() {
        let v: Value = serde_json::from_str(&config_json(7)).unwrap();
        let s = parse_settings(&v["result"]["config"], 4).unwrap();
        assert_eq!(s.data_source, "sACN");
        assert_eq!(s.ports.len(), 4);
        assert_eq!(
            s.ports[1],
            PortClaim {
                port: 2,
                pixels: 378,
                first: 13,
                last: 15
            }
        );
        assert_eq!(
            s.universes,
            vec![7, 8, 9, 13, 14, 15, 19, 20, 21, 25, 26, 27],
            "the aux port is Off, so universe 1 is not claimed"
        );

        let with_extras = json!({
            "pix": {"dataSrc": "sACN", "liveIntSrc": "sACN", "liveIntUni": 500},
            "pixPort": {"pixCount": [10], "startUni": [1], "startCh": [1], "group": [1]},
            "auxPort": {"mode": ["DMX512Out", "DMX512Out"], "dataSrc": ["sACN", "Art-Net"], "uni": [300, 301]},
        });
        assert_eq!(parse_settings(&with_extras, 1).unwrap().universes, vec![1, 300, 500]);
    }

    #[test]
    fn only_active_ports_count() {
        // Not expanded: 4 ports, even though the array carries 8.
        let v = json!({
            "pix": {"dataSrc": "sACN", "expand": false},
            "pixPort": {"pixCount": [10, 10, 10, 10, 10, 10, 10, 10],
                         "startUni": [1, 2, 3, 4, 50, 51, 52, 53]},
        });
        assert_eq!(parse_settings(&v, 4).unwrap().universes, vec![1, 2, 3, 4]);
        // Expanded: all 8.
        let mut v = v;
        v["pix"]["expand"] = json!(true);
        assert_eq!(parse_settings(&v, 4).unwrap().universes.len(), 8);
    }

    #[test]
    fn an_art_net_box_claims_no_sacn_universes() {
        let v = json!({
            "pix": {"dataSrc": "Art-Net"},
            "pixPort": {"pixCount": [100], "startUni": [1]},
        });
        let s = parse_settings(&v, 1).unwrap();
        assert_eq!(s.data_source, "Art-Net");
        assert!(s.universes.is_empty());
    }

    #[test]
    fn errors_in_a_200_reply_are_errors() {
        let e = api_result(br#"{"resp":"configRead","err":{"code":3,"msg":"bad path"}}"#, "config");
        assert!(e.unwrap_err().contains("error 3: bad path"));
    }

    #[test]
    fn reads_a_box_over_http() {
        let fake = serve(
            ver_json(false, None),
            constant_json("00-1D-2E-00-00-10", 4),
            config_json(1),
        );
        let read = rt().block_on(read(&read_client(), fake.addr)).unwrap();
        assert_eq!(read.mac, [0x00, 0x1D, 0x2E, 0x00, 0x00, 0x10]);
        assert_eq!(read.settings.universes.len(), 12);
        assert_eq!(read.version.api, "v1.7");

        let seen = fake.requests.lock().unwrap().clone();
        assert_eq!(seen[0], "GET /ver ");
        assert!(seen[1].starts_with(r#"POST /v1.7 {"req":"constantRead""#), "{seen:?}");
        assert!(seen[2].starts_with(r#"POST /v1.7 {"req":"configRead""#), "{seen:?}");
    }

    #[test]
    fn the_operator_user_goes_in_the_query() {
        let fake = serve(
            ver_json(true, Some((true, false))),
            constant_json("00-1D-2E-00-00-10", 4),
            config_json(1),
        );
        rt().block_on(read(&read_client(), fake.addr)).unwrap();
        let seen = fake.requests.lock().unwrap().clone();
        assert!(seen[1].starts_with("POST /v1.7?user=oper "), "{seen:?}");
    }

    #[test]
    fn nothing_listening_is_an_error_not_a_hang() {
        // Bind then drop: the port is (almost certainly) closed now.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let addr = SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
        assert!(rt().block_on(version(&sweep_client(), addr)).is_err());
    }
}
