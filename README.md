<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
    <img src="assets/logo.svg" alt="blurt" width="360">
  </picture>
</p>

<p align="center"><b>Hold your phone and talk to your terminal.</b></p>

<p align="center">
  <a href="https://sedahoo.github.io/blurt/">Website</a> ·
  <a href="#install">Install</a> ·
  <a href="#how-it-works">How it works</a>
</p>

---

blurt turns your phone into a push-to-talk microphone for Claude Code's voice mode on Linux. Run one Python file on your laptop, open the page it prints on your phone, and:

- **Hold** the big button to talk. Your voice streams into the laptop, and Space is held down for exactly as long as your thumb is on the button.
- **Tap Enter** to send the prompt.
- **Read it back.** The text in Claude Code's prompt box is mirrored to your phone, so you can check it without looking up.

Nothing to install on the phone, no account, no cloud. Phone and laptop just need to be on the same network (a phone hotspot works).

## Install

You need Linux with PipeWire (`pactl`, `pacat`), Python 3, and `openssl`.

```sh
git clone https://github.com/Sedahoo/blurt
cd blurt
pip install -r requirements.txt
# Arch: sudo pacman -S python-aiohttp python-evdev
python3 server.py
```

It prints an address like `https://192.168.1.20:8443`. Open it on your phone, accept the certificate warning once (browsers only allow the microphone on HTTPS, so blurt makes its own certificate), and tap **start mic**.

Then click into the Claude Code window on your laptop and hold the button. Claude Code's voice mode records while Space is held.

### Prompt mirror (optional, kitty)

The phone can show what's in Claude Code's prompt box by reading the focused [kitty](https://sw.kovidgoyal.net/kitty/) window. Add this to `~/.config/kitty/kitty.conf` and restart kitty (every kitty window that was open before the change needs a restart):

```
allow_remote_control socket-only
listen_on unix:@kitty-{kitty_pid}
```

The mirror follows whichever kitty window has focus. Tap the panel on the phone to switch between the prompt and the last 30 lines of the terminal.

## How it works

| | |
|---|---|
| **Voice** | The page captures the mic and streams 16-bit PCM over a WebSocket. The server plays it into a PipeWire null sink and exposes its monitor as a new input, `Phone-Microphone`, which becomes the default source while blurt runs (and is restored afterwards). |
| **Space** | Pressed through a virtual keyboard (`/dev/uinput` via python-evdev), so it reaches whichever window has focus like a real key. On Wayland without uinput access it falls back to `wtype`. If the phone disconnects or the page is hidden, Space is released, so it never gets stuck. |
| **Enter** | A single key tap through the same keyboard. |
| **Mirror** | `kitty @ get-text` on the focused window, parsed for Claude Code's input box, pushed to the phone a few times a second. |

Everything is one file: [`server.py`](server.py), plus the phone page [`index.html`](index.html).

## Troubleshooting

- **"Your connection is not private" on the phone.** That's the self-signed certificate. Tap *Advanced → Proceed*.
- **Space lands in the wrong window.** It goes to whatever has focus. Click into the Claude Code terminal first.
- **The prompt panel stays empty.** Turn on kitty remote control (above) and restart kitty.
- **"mic blocked".** Allow microphone access for the page in your browser's site settings and reload.
- **No key presses at all.** Your user may lack access to `/dev/uinput`; install `wtype` or add a udev rule giving your user access to it.

## License

MIT. Not affiliated with Anthropic.
