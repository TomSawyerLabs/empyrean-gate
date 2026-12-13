// A fake Advatek PixLite Mk3 (E4-S Mk3): answers the "DiscProt" discovery probe
// and serves the read-only part of the Mk3 HTTP API Empyrean uses (GET /ver,
// constantRead, configRead).
//
// Exists so discovery and routing can be exercised without hardware: the parsers
// have unit tests against synthetic bytes, but that proves nothing about whether
// the probe actually leaves the machine, whether the multicast groups are joined
// correctly, whether a reply is matched back to a source address, or whether the
// HTTP reads happen on their own.
//
// Speaks the Mk3+ protocol only. Mk1/Mk2 discovery is a broadcast on UDP 49150
// and replies unicast to the same port, so a fake sharing that port with the
// scanner has ambiguous delivery on Windows; that path stays covered by the
// parser unit tests in src-tauri/src/discovery.rs.
//
// Every device answers discovery from this machine's address, so only device 0
// is readable over HTTP (an address has one web server). It is set up like the
// rig's first box: four ports of 378 RGB pixels on universes 1, 7, 13 and 19.
//
//   bun scripts/fake-pixlite.ts [count] [http-port]
//
// Point the backend at the HTTP port with EMPYREAN_PIXLITE_HTTP_PORT (port 80,
// the real one, is often taken).

import dgram from "node:dgram";

const PORT = 49151;
const REQUEST_GROUP = "239.255.251.1";
const REPLY_GROUP = "239.255.251.2";

const count = Math.max(1, Number(process.argv[2] ?? 1));
const httpPort = Number(process.argv[3] ?? 0);

const mac = (i: number, sep = ":") =>
  ["00", "1D", "2E", "00", "00", (0x10 + i).toString(16).padStart(2, "0").toUpperCase()].join(sep);

const socket = dgram.createSocket({ type: "udp4", reuseAddr: true });

socket.on("message", (data, from) => {
  if (data.length < 12 || data.subarray(0, 8).toString() !== "DiscProt") return;
  // 0x12 0x01 is the discovery request; ignore anything else (including the
  // replies we ourselves put on the wire).
  if (data[8] !== 0x12 || data[9] !== 0x01) return;
  console.log(`probe from ${from.address}:${from.port} — answering with ${count} device(s)`);

  for (let i = 0; i < count; i++) {
    const body = JSON.stringify({
      ipAddr: `10.7.0.${10 + i}`,
      prodName: "PixLite E4-S Mk3",
      fwVer: "1.4.2",
      nickname: `Spokes ${i * 4}-${i * 4 + 3}`,
      macAddr: mac(i),
    });
    const header = Buffer.from([...Buffer.from("DiscProt"), 0x21, 0x02, 0x01, 0x01]);
    const packet = Buffer.concat([header, Buffer.from(body)]);
    socket.send(packet, PORT, REPLY_GROUP);
  }
});

socket.bind(PORT, () => {
  socket.addMembership(REQUEST_GROUP);
  socket.setMulticastLoopback(true);
  console.log(`fake PixLite listening on ${REQUEST_GROUP}:${PORT}, replying on ${REPLY_GROUP}`);
});

// Shapes from Advatek's "PixLite Mk3 API v1.7": members in the order the box sends them.
const version = {
  resp: "version",
  result: {
    apiVer: [{ maj: "v1", min: [0, 7] }],
    fwVer: "1.4.2",
    prodName: "PixLite E4-S Mk3",
    prodFamily: 1349089331,
    prodFamilyName: "PixLite Mk3",
    nickname: "Spokes 0-3",
    oem: 0,
    fwCheckBit: 0,
    authReqd: false,
    spaVer: "1.0.0",
  },
};

const constant = {
  resp: "constantRead",
  id: 1,
  result: { constant: { dev: { pixPorts: 4, macAddr: mac(0, "-") } } },
};

const config = {
  resp: "configRead",
  id: 1,
  result: {
    saved: true,
    config: {
      pix: {
        dataSrc: "sACN",
        pixType: "WS2811",
        colorType: "RGB",
        freq: 800,
        expand: false,
        inFormat: "8Bit",
        pixsSpanUni: false,
        liveIntSrc: "",
      },
      pixPort: {
        pixCount: [378, 378, 378, 378],
        startUni: [1, 7, 13, 19],
        startCh: [1, 1, 1, 1],
        nullPix: [0, 0, 0, 0],
        zigZag: [1, 1, 1, 1],
        group: [1, 1, 1, 1],
        reverse: [false, false, false, false],
        colorOrder: ["GRB", "GRB", "GRB", "GRB"],
        intensity: [100, 100, 100, 100],
      },
      auxPort: { mode: ["Off"], dataSrc: [""], uni: [1] },
    },
  },
};

const server = Bun.serve({
  port: httpPort,
  hostname: "0.0.0.0",
  async fetch(req) {
    const url = new URL(req.url);
    if (req.method === "GET" && url.pathname === "/ver") return Response.json(version);
    if (req.method === "POST" && url.pathname === "/v1.7") {
      const body = await req.text();
      // The API requires `req` to be the first member.
      if (!body.startsWith('{"req":')) {
        return Response.json({ err: { code: 1, msg: "req must be the first member" } });
      }
      const { req: kind } = JSON.parse(body);
      if (kind === "constantRead") return Response.json(constant);
      if (kind === "configRead") return Response.json(config);
      return Response.json({ err: { code: 12, msg: `unsupported in the fake: ${kind}` } });
    }
    return new Response("not found", { status: 404 });
  },
});
console.log(`fake PixLite HTTP API on port ${server.port}`);
