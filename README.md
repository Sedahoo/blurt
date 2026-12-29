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

blurt turns your phone into a push-to-talk microphone for Claude Code's voice mode on Linux. Run one small program on your laptop, open the page it prints on your phone, and:

- **Hold** the big button to talk. Your voice streams into the laptop, and Space is held down for exactly as long as your thumb is on the button.
- **Tap Enter** to send the prompt.
- **Read it back.** The text in Claude Code's prompt box is mirrored to your phone, so you can check it without looking up.
- **Fix it on the phone.** Hold the prompt panel to edit the prompt with your phone's keyboard, then update it or send it.

Nothing to install on the phone, no account, no cloud. Phone and laptop just need to be on the same network (a phone hotspot works).

## Install

You need Linux on x86_64 with PipeWire 0.3.49 or newer (the default audio system on current Fedora, Ubuntu, Debian, Arch and most others).

### Download

```sh
curl -L https://github.com/Sedahoo/blurt/releases/latest/download/blurt-x86_64-linux.tar.gz | tar xz
cd blurt-x86_64-linux
./blurt
```

It's one self-contained binary with the phone page built in. It runs on Ubuntu 22.10+, Debian 12+, Fedora 36+, Arch and other distros with PipeWire 0.3.49 or newer.

### Build from source

You need a [Rust toolchain](https://rustup.rs), the PipeWire headers and clang (on Arch: `pacman -S rust clang pipewire`; on Debian/Ubuntu: `apt install libpipewire-0.3-dev libclang-dev`).

```sh
git clone https://github.com/Sedahoo/blurt
cd blurt
cargo build --release
./target/release/blurt
```

### Run it

It prints an address like `https://192.168.1.20:8443`. Open it on your phone, accept the certificate warning once (browsers only allow the microphone on HTTPS, so blurt makes its own certificate and keeps it in `~/.config/blurt`), and tap **start mic**.

Then click into the Claude Code window on your laptop and hold the button. Claude Code's voice mode records while Space is held.

Options: `--port N`, `--tail-ms N` (how long Space stays down after your last word reaches the mic, default 80), `--stats` (print buffer delay every second), `--no-keys` (press nothing, for testing).

### Turn off Wi-Fi power saving

This matters more than anything else for delay. With power saving on, the laptop's Wi-Fi naps between packets and audio arrives in bursts up to a few hundred ms late. blurt warns at startup if it's on. To turn it off until reboot:

```sh
sudo iw dev wlan0 set power_save off   # use your interface name; blurt prints it
```

To make it permanent with NetworkManager, put `[connection]` and `wifi.powersave = 2` in `/etc/NetworkManager/conf.d/wifi-powersave.conf` and restart NetworkManager.

### Prompt mirror and editing (optional, kitty)

The phone can show what's in Claude Code's prompt box by reading the focused [kitty](https://sw.kovidgoyal.net/kitty/) window. Add this to `~/.config/kitty/kitty.conf` and restart kitty (every kitty window that was open before the change needs a restart):

```
allow_remote_control socket-only
listen_on unix:@kitty-{kitty_pid}
```

The mirror follows whichever kitty window has focus. On the phone:

- **Tap** the panel to switch between the prompt and the terminal (up to the last 500 lines, scrollback included).
- **Hold** the panel to edit the prompt with your phone's keyboard. **Update** replaces the text in Claude Code's prompt; **Send** replaces it and presses Enter. blurt types the new text into the kitty window, so nothing needs to be installed inside Claude Code.

## How it works

| | |
|---|---|
| **Voice** | The page captures the mic at 48 kHz and sends a packet every 5.3 ms over a WebSocket. blurt is itself a PipeWire microphone, `Phone-Microphone`, made the default input while it runs. PipeWire's real-time thread pulls exactly the samples each cycle needs from a lock-free jitter buffer. |
| **Delay** | The buffer keeps the least delay that would have played every sample on time over the last second, plus 3 ms. After a Wi-Fi hiccup it sheds the extra delay by cutting the pauses between words, so no speech is lost. Delay is capped at 250 ms. |
| **Space** | Pressed through a kernel virtual keyboard (`/dev/uinput`), so it reaches whichever window has focus like a real key. When you let go, the phone says which audio sample your thumb lifted at. Space stays down until that sample has reached the mic, so Claude Code hears your last word. On Wayland without uinput access it falls back to `wtype`. |
| **Never stuck** | Space is released if the phone disconnects, stops sending audio for 1 s, or a newer connection takes over, and never later than 0.5 s after you let go. These rules are proved in Lean (see below). |
| **Enter** | A key tap through the same keyboard, sent after Space is released. |
| **Mirror** | Reads the focused kitty window over kitty's remote-control socket ten times a second, picks out Claude Code's input box, and pushes changes to the phone. Edits go back the same way: kitty's `send-text` deletes the old prompt and types the new one in small pieces, so Claude Code sees typing rather than a paste. |
| **Reconnect** | The server sends a heartbeat every second. The page reconnects immediately when the link dies, when Wi-Fi comes back, or when you return to the tab. |

### Measured

`bench/latency.py` acts as the phone on the laptop itself and measures the time from a packet leaving the "phone" to a recording app being able to read it. These numbers leave out Wi-Fi and the phone's own audio stack:

| | old Python version | blurt |
|---|---|---|
| steady stream | 10.9 ms, slowly rising | 8.6 ms |
| after one 250 ms Wi-Fi stall | stuck at 261 ms | back to 8 ms within about a second |
| last word when you let go | cut off | Space released 85 ms after it reaches the mic |

### Proofs

`proofs/` holds a Lean 4 model of the Space controller (`src/keyctl.rs`) and the jitter buffer (`src/ring.rs`), with proofs of the following:

- a disconnect always releases Space;
- Space comes up no later than 400 ms + tail after you let go;
- Space never comes up before your last word has been played into the mic, unless that wait times out or the recording stops;
- Space can never get stuck;
- buffering delay never exceeds its cap;
- each cut removes the most delay it can without running the audio dry.

To check them, run `cd proofs && lake build`.

## Troubleshooting

- **"Your connection is not private" on the phone.** That's the self-signed certificate. Tap *Advanced → Proceed*.
- **Space lands in the wrong window.** It goes to whatever has focus. Click into the Claude Code terminal first.
- **The prompt panel stays empty.** Turn on kitty remote control (above) and restart kitty.
- **"mic blocked".** Allow microphone access for the page in your browser's site settings and reload.
- **Audio arrives late or in bursts.** Turn off Wi-Fi power saving (above). `--stats` shows the buffer delay live.
- **No key presses at all.** Your user may lack access to `/dev/uinput`; install `wtype` or add a udev rule giving your user access to it.

## License

MIT licensed
