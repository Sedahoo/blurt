#!/usr/bin/env python3
"""blurt: open https://<laptop-ip>:8443 on your phone.

- The phone's mic streams into a virtual PipeWire source ("Phone-Microphone"),
  which is made the default input while the server runs.
- Holding the big button on the page holds Space on the laptop (Claude Code
  push-to-talk). Space goes to whichever window is focused.
"""
import asyncio, json, os, re, signal, socket, ssl, subprocess, sys
from pathlib import Path

from aiohttp import web, WSMsgType

HERE = Path(__file__).resolve().parent
PORT = int(os.environ.get("BLURT_PORT", "8443"))
SINK, SOURCE = "blurt_sink", "blurt_mic"


# ---------------------------------------------------------------- audio
class Audio:
    def __init__(self):
        self.modules, self.prev_default = [], None

    def setup(self):
        sh = lambda *a: subprocess.run(a, check=True, capture_output=True, text=True).stdout.strip()
        self.prev_default = sh("pactl", "get-default-source")
        if SINK not in sh("pactl", "list", "short", "sinks"):
            self.modules.append(sh("pactl", "load-module", "module-null-sink", f"sink_name={SINK}",
                                   "sink_properties=device.description=Blurt-Sink"))
        if f"\t{SOURCE}\t" not in sh("pactl", "list", "short", "sources"):
            self.modules.append(sh("pactl", "load-module", "module-remap-source",
                                   f"master={SINK}.monitor", f"source_name={SOURCE}",
                                   "source_properties=device.description=Phone-Microphone"))
        sh("pactl", "set-default-source", SOURCE)

    def teardown(self):
        if self.prev_default and self.prev_default != SOURCE:
            subprocess.run(["pactl", "set-default-source", self.prev_default], capture_output=True)
        for m in reversed(self.modules):
            subprocess.run(["pactl", "unload-module", m], capture_output=True)
        self.modules, self.prev_default = [], None

    @staticmethod
    def player(rate):
        return subprocess.Popen(
            ["pacat", "--playback", "--raw", "--format=s16le", f"--rate={rate}", "--channels=1",
             f"--device={SINK}", "--latency-msec=40", "--client-name=blurt"],
            stdin=subprocess.PIPE)


# ---------------------------------------------------------------- space key
class SpaceKey:
    """Hold/release Space. Uses /dev/uinput if writable (most reliable), else wtype."""

    def __init__(self):
        self.held, self.proc, self.ui = False, None, None
        try:
            from evdev import UInput, ecodes
            self.ui, self.ec = UInput({ecodes.EV_KEY: [ecodes.KEY_SPACE, ecodes.KEY_ENTER]}, name="blurt"), ecodes
            self.backend = "uinput"
        except Exception:
            self.backend = "wtype"

    def down(self):
        if self.held:
            return
        self.held = True
        if self.ui:
            self.ui.write(self.ec.EV_KEY, self.ec.KEY_SPACE, 1); self.ui.syn()
        else:  # press and stay pressed; the terminal autorepeats a held key
            self.proc = subprocess.Popen(["wtype", "-P", "space", "-s", "600000", "-p", "space"])

    def up(self):
        if not self.held:
            return
        self.held = False
        if self.ui:
            self.ui.write(self.ec.EV_KEY, self.ec.KEY_SPACE, 0); self.ui.syn()
        else:
            subprocess.run(["wtype", "-p", "space"])
            if self.proc and self.proc.poll() is None:
                self.proc.kill()
            self.proc = None

    def enter(self):
        if self.ui:
            for v in (1, 0):
                self.ui.write(self.ec.EV_KEY, self.ec.KEY_ENTER, v); self.ui.syn()
        else:
            subprocess.run(["wtype", "-k", "Return"])



# ---------------------------------------------------------------- kitty mirror
class KittyMirror:
    """Reads the Claude Code window via kitty remote control and extracts the prompt box."""

    def __init__(self):
        self.sock, self.win, self.title, self.last, self.checked = None, None, "", None, 0.0

    @staticmethod
    def _sockets():
        """Every running kitty instance (each one listens on its own @kitty-<pid> socket)."""
        socks = [os.environ["KITTY_LISTEN_ON"]] if os.environ.get("KITTY_LISTEN_ON") else []
        try:
            for line in open("/proc/net/unix").read().splitlines()[1:]:
                path = line.split()[-1]
                if path.startswith("@kitty-"):
                    socks.append("unix:" + path)
        except OSError:
            pass
        return list(dict.fromkeys(socks))

    @staticmethod
    async def _kitty(sock, *args):
        p = await asyncio.create_subprocess_exec(
            "kitty", "@", "--to", sock, *args,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL)
        try:
            out, _ = await asyncio.wait_for(p.communicate(), 2)
        except asyncio.TimeoutError:
            p.kill(); return None
        return out.decode(errors="replace") if p.returncode == 0 else None

    async def pick_focused(self):
        """Follow whichever kitty window has keyboard focus, in any kitty instance.
        If no kitty window is focused (e.g. a browser is), keep the last one."""
        self.checked = asyncio.get_running_loop().time()
        for sock in self._sockets():
            out = await self._kitty(sock, "ls")
            if not out:
                continue
            for osw in json.loads(out):
                if not osw.get("is_focused"):
                    continue
                for tab in osw["tabs"]:
                    for w in tab["windows"]:
                        if w.get("is_focused"):
                            self.sock, self.win, self.title = sock, w["id"], w.get("title", "")
                            return

    @staticmethod
    def extract(screen):
        lines = [l.rstrip() for l in screen.splitlines()]
        rule = lambda l: len(l) > 10 and sum(c in "─━—-╭╮╰╯" for c in l.strip()) >= 0.9 * len(l.strip())
        idx = [i for i, l in enumerate(lines) if rule(l)]
        if len(idx) >= 2:
            body = lines[idx[-2] + 1: idx[-1]]
            body = [re.sub(r"^\s*[│|]?\s?", "", l).rstrip(" │|") for l in body]
            if body:
                body[0] = re.sub(r"^\s*[>❯›]\s?", "", body[0])
            prompt = "\n".join(body).strip()
        else:
            prompt = None
        tail = "\n".join([l for l in lines if l.strip()][-30:])
        return prompt, tail

    async def poll(self):
        if self.win is None or asyncio.get_running_loop().time() - self.checked > 1.0:
            await self.pick_focused()
        if self.win is None:
            return {"t": "mirror", "ok": False, "msg": "no kitty window found (is remote control on?)"}
        out = await self._kitty(self.sock, "get-text", "--match", f"id:{self.win}", "--extent", "screen")
        if out is None:
            self.win = None
            return {"t": "mirror", "ok": False, "msg": "can't read kitty window"}
        prompt, tail = self.extract(out)
        return {"t": "mirror", "ok": True, "title": self.title, "prompt": prompt, "tail": tail}


async def mirror_loop(app):
    m: KittyMirror = app["mirror"]
    while True:
        await asyncio.sleep(0.35)
        if not app["clients"]:
            continue
        try:
            state = await m.poll()
        except Exception as e:
            state = {"t": "mirror", "ok": False, "msg": str(e)}
        if state != m.last:
            m.last = state
            data = json.dumps(state)
            for ws in list(app["clients"]):
                try:
                    await ws.send_str(data)
                except Exception:
                    pass


# ---------------------------------------------------------------- web
async def index(_):
    return web.FileResponse(HERE / "index.html")


async def ws_handler(request):
    key: SpaceKey = request.app["key"]
    ws = web.WebSocketResponse(heartbeat=5)
    await ws.prepare(request)
    player = None
    request.app["clients"].add(ws)
    mirror = request.app["mirror"]
    if mirror.last:
        await ws.send_str(json.dumps(mirror.last))
    print("phone connected")
    try:
        async for msg in ws:
            if msg.type == WSMsgType.BINARY:
                if player and player.poll() is None:
                    try:
                        player.stdin.write(msg.data); player.stdin.flush()
                    except BrokenPipeError:
                        player = None
            elif msg.type == WSMsgType.TEXT:
                m = json.loads(msg.data)
                if m["t"] == "hello":
                    if player: player.kill()
                    player = Audio.player(int(m["rate"]))
                    print(f"mic streaming at {m['rate']} Hz")
                elif m["t"] == "down":
                    key.down()
                    asyncio.ensure_future(mirror.pick_focused())
                elif m["t"] == "up":
                    key.up()
                elif m["t"] == "enter":
                    key.enter()
    finally:
        request.app["clients"].discard(ws)
        key.up()  # never leave Space stuck
        if player: player.kill()
        print("phone disconnected")
    return ws


def ensure_cert():
    crt, keyf = HERE / "certs/cert.pem", HERE / "certs/key.pem"
    if not crt.exists():
        crt.parent.mkdir(exist_ok=True)
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "3650",
                        "-keyout", keyf, "-out", crt, "-subj", "/CN=blurt"],
                       check=True, capture_output=True)
    ctx = ssl.create_default_context(ssl.Purpose.CLIENT_AUTH)
    ctx.load_cert_chain(crt, keyf)
    return ctx


def lan_ip():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("10.255.255.255", 1)); return s.getsockname()[0]
    except OSError:
        return "127.0.0.1"
    finally:
        s.close()


def main():
    audio, key = Audio(), SpaceKey()
    audio.setup()
    app = web.Application()
    app["key"] = key
    app["clients"], app["mirror"] = set(), KittyMirror()

    async def start_bg(app):
        app["mirror_task"] = asyncio.create_task(mirror_loop(app))
    app.on_startup.append(start_bg)
    app.router.add_get("/", index)
    app.router.add_get("/ws", ws_handler)
    app.router.add_static("/assets", HERE / "assets")

    async def on_cleanup(_):
        key.up(); audio.teardown()
    app.on_cleanup.append(on_cleanup)

    print(f"\n  Open on your phone:  https://{lan_ip()}:{PORT}")
    print(f"  (accept the certificate warning once)  key backend: {key.backend}\n")
    try:
        web.run_app(app, host="0.0.0.0", port=PORT, ssl_context=ensure_cert(), print=None, shutdown_timeout=1)
    finally:
        audio.teardown()


if __name__ == "__main__":
    main()
