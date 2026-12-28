#!/usr/bin/env python3
"""End-to-end latency benchmark for blurt, run on the laptop itself.

Pretends to be the phone: streams 48 kHz audio over the same TLS WebSocket at
real-time pace, with a click every second. Each click's width encodes its id.
At the same time it records from the virtual mic (pw-record) and measures, for
every click, the time from "sent by the phone" to "readable by a recording
app". The network is localhost, so this measures the laptop-side pipeline
only; Wi-Fi adds its own delay on top.

  python3 bench/latency.py --port 8443 --proto new --scenario steady
  python3 bench/latency.py --port 8443 --proto new --scenario stalls
  python3 bench/latency.py --port 8443 --proto new --release-test --server-log blurt.log

--scenario once freezes sending a single time, for 250 ms at 2 s.
--scenario stalls freezes the phone's sending for 250 ms every 1.5 s and then
delivers the backlog at once, the way Wi-Fi power saving does.
"""
import argparse, asyncio, json, re, ssl, statistics, struct, subprocess, threading, time

RATE, FRAMES = 48000, 256
PKT_NS = FRAMES * 1_000_000_000 // RATE


class Recorder:
    def __init__(self):
        self.p = subprocess.Popen(
            ["pw-record", "--raw", "--target", "blurt_mic", "--rate", str(RATE), "--channels", "1",
             "--format", "s16", "--latency", "128", "-"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self.chunks = []  # (monotonic ns when read, bytes)
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        while True:
            b = self.p.stdout.read1(4096)
            if not b:
                return
            self.chunks.append((time.monotonic_ns(), b))

    def stop(self):
        self.p.terminate()

    def events(self, thresh=12000):
        """Loud runs in the recording: (arrival ns of first sample, arrival ns of last, width)."""
        out, run, pos, pend = [], None, 0, b""
        for t, b in self.chunks:
            data = pend + b
            usable = len(data) // 2 * 2
            pend = data[usable:]
            n = usable // 2
            vals = struct.unpack(f"<{n}h", data[:usable])
            for i, v in enumerate(vals):
                # The chunk was read at t; its last sample is the newest, so sample i
                # became available (n - 1 - i) frames before t.
                ti = t - (n - 1 - i) * 1_000_000_000 // RATE
                if abs(v) >= thresh:
                    if run is None:
                        run = [ti, ti, 0]
                    run[1] = ti
                    run[2] += 1
                elif run is not None:
                    out.append(tuple(run)); run = None
            pos += n
        return out


async def stream(port, proto, scenario, seconds, release_test, hold=False):
    sslctx = ssl.create_default_context(); sslctx.check_hostname = False; sslctx.verify_mode = ssl.CERT_NONE
    import aiohttp
    sent = {}  # click id -> ns when generated
    marks = {}
    async with aiohttp.ClientSession() as s:
        async with s.ws_connect(f"wss://127.0.0.1:{port}/ws", ssl=sslctx, max_msg_size=0) as ws:
            await ws.send_str(json.dumps({"t": "hello", "rate": RATE}))
            if hold:
                await ws.send_str(json.dumps({"t": "down"}))
            t0 = time.monotonic_ns() + 300_000_000
            frame, i, cid = 0, 0, 0
            backlog = []
            npk = seconds * RATE // FRAMES
            while i < npk:
                due = t0 + i * PKT_NS
                now = time.monotonic_ns()
                if due > now:
                    await asyncio.sleep((due - now) / 1e9)
                samples = [0] * FRAMES
                sec = i * FRAMES / RATE
                if release_test:
                    # Hold from 1 s; "speak" loudly from 1.5 s to 2.5 s; let go at 2.5 s.
                    if i == RATE // FRAMES:
                        await ws.send_str(json.dumps({"t": "down"})); marks["down"] = time.monotonic_ns()
                    if 1.5 <= sec < 2.5:
                        samples = [20000 if (frame + k) % 48 < 24 else -20000 for k in range(FRAMES)]
                elif i % (RATE // FRAMES) == 10 and sec > 0.5:   # one click a second
                    width = 24 * (cid + 1)
                    samples[:width] = [30000] * width
                    sent[cid] = time.monotonic_ns(); cid += 1
                if proto == "new":
                    pkt = struct.pack("<I", frame & 0xFFFFFFFF) + struct.pack(f"<{FRAMES}h", *samples)
                else:
                    pkt = struct.pack(f"<{FRAMES}h", *samples)
                frame += FRAMES
                stalled = (scenario == "stalls" and (sec % 1.5) < 0.25 and sec > 0.7) or (scenario == "once" and 2.0 <= sec < 2.25)
                backlog.append(pkt)
                if not stalled:
                    for b in backlog:
                        await ws.send_bytes(b)
                    backlog.clear()
                if release_test and sec >= 2.5 and "up" not in marks:
                    await ws.send_str(json.dumps({"t": "up", "f": frame}))
                    marks["up"] = time.monotonic_ns()
                i += 1
            await asyncio.sleep(0.8)
    return sent, marks


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8443)
    ap.add_argument("--proto", choices=["new", "old"], default="new")
    ap.add_argument("--scenario", choices=["steady", "stalls", "once"], default="steady")
    ap.add_argument("--seconds", type=int, default=10)
    ap.add_argument("--release-test", action="store_true")
    ap.add_argument("--hold", action="store_true", help="hold Space for the whole run (needs a --no-keys server)")
    ap.add_argument("--server-log")
    a = ap.parse_args()

    rec = Recorder()
    time.sleep(0.6)
    sent, marks = asyncio.run(stream(a.port, a.proto, a.scenario, 4 if a.release_test else a.seconds, a.release_test, a.hold))
    rec.stop()
    ev = rec.events()

    if a.release_test:
        log = open(a.server_log).read()
        ups = [int(x) for x in re.findall(r"space up \(dry run\) mono_ns=(\d+)", log)]
        voice = max(ev, key=lambda e: e[2]) if ev else None
        if not ups or not voice:
            print("release test: missing data", bool(ups), bool(voice)); return
        last_audio = voice[1]
        print(f"thumb lifted (phone sent 'up')      : t = 0.0 ms")
        print(f"last spoken sample reached the mic  : t = {(last_audio - marks['up'])/1e6:+.1f} ms")
        print(f"Space released                      : t = {(ups[-1] - marks['up'])/1e6:+.1f} ms")
        ok = ups[-1] >= last_audio
        print("result: Space released AFTER the last word arrived" if ok else "result: Space released BEFORE the last word arrived (words cut off)")
        return

    lat = []
    for t_first, _, width in ev:
        cid = round(width / 24) - 1
        if cid in sent:
            lat.append((cid, (t_first - sent[cid]) / 1e6))
    lat.sort()
    print(f"{a.proto} server, {a.scenario}: {len(lat)}/{len(sent)} clicks received")
    print("  per click (ms): " + " ".join(f"{l:.1f}" for _, l in lat))
    if lat:
        v = [l for _, l in lat]
        print(f"  median {statistics.median(v):.1f} ms   min {min(v):.1f}   max {max(v):.1f}   last {v[-1]:.1f}")


if __name__ == "__main__":
    main()
