//! Space and Enter through a kernel virtual keyboard (/dev/uinput), so the key
//! reaches whichever window has focus exactly like a physical key. Falls back to
//! `wtype` on Wayland when /dev/uinput isn't writable.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::{Child, Command};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const KEY_ENTER: u16 = 28;
const KEY_SPACE: u16 = 57;
// _IOW('U', nr, size) = 1<<30 | size<<16 | 'U'<<8 | nr
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503; // struct uinput_setup is 92 bytes
const UI_DEV_CREATE: libc::c_ulong = 0x5501;

#[repr(C)]
struct UinputSetup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

enum Backend {
    Uinput(File),
    Wtype(Option<Child>),
    DryRun,
}

pub struct Keys {
    be: Backend,
}

impl Keys {
    pub fn new(dry_run: bool) -> Self {
        if dry_run {
            return Keys { be: Backend::DryRun };
        }
        match Self::uinput() {
            Ok(f) => Keys { be: Backend::Uinput(f) },
            Err(_) => Keys { be: Backend::Wtype(None) },
        }
    }

    pub fn backend(&self) -> &'static str {
        match self.be {
            Backend::Uinput(_) => "uinput",
            Backend::Wtype(_) => "wtype",
            Backend::DryRun => "dry run (no keys pressed)",
        }
    }

    fn uinput() -> std::io::Result<File> {
        let f = OpenOptions::new().write(true).custom_flags_nonblock().open("/dev/uinput")?;
        let fd = f.as_raw_fd();
        let mut setup = UinputSetup { bustype: 0x06, vendor: 0x1209, product: 0xb1a7, version: 1, name: [0; 80], ff_effects_max: 0 };
        setup.name[..5].copy_from_slice(b"blurt");
        let ok = unsafe {
            libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_int) == 0
                && libc::ioctl(fd, UI_SET_KEYBIT, KEY_SPACE as libc::c_int) == 0
                && libc::ioctl(fd, UI_SET_KEYBIT, KEY_ENTER as libc::c_int) == 0
                && libc::ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) == 0
                && libc::ioctl(fd, UI_DEV_CREATE) == 0
        };
        if !ok {
            return Err(std::io::Error::last_os_error());
        }
        // Give the compositor a moment to pick up the new device.
        std::thread::sleep(std::time::Duration::from_millis(200));
        Ok(f)
    }

    fn emit(f: &mut File, code: u16, value: i32) {
        let ev = |t: u16, c: u16, v: i32| {
            let mut b = [0u8; 24]; // struct input_event on 64-bit: timeval(16) type code value
            b[16..18].copy_from_slice(&t.to_ne_bytes());
            b[18..20].copy_from_slice(&c.to_ne_bytes());
            b[20..24].copy_from_slice(&v.to_ne_bytes());
            b
        };
        let mut both = [0u8; 48];
        both[..24].copy_from_slice(&ev(EV_KEY, code, value));
        both[24..].copy_from_slice(&ev(EV_SYN, 0, 0));
        let _ = f.write_all(&both);
    }

    pub fn space(&mut self, down: bool) {
        match &mut self.be {
            Backend::Uinput(f) => Self::emit(f, KEY_SPACE, down as i32),
            Backend::Wtype(child) => {
                if down {
                    // Press and keep it pressed; the terminal autorepeats a held key.
                    *child = Command::new("wtype").args(["-P", "space", "-s", "600000", "-p", "space"]).spawn().ok();
                } else {
                    let _ = Command::new("wtype").args(["-p", "space"]).status();
                    if let Some(mut c) = child.take() {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                }
            }
            Backend::DryRun => {}
        }
    }

    pub fn enter(&mut self) {
        match &mut self.be {
            Backend::Uinput(f) => {
                Self::emit(f, KEY_ENTER, 1);
                Self::emit(f, KEY_ENTER, 0);
            }
            Backend::Wtype(_) => {
                let _ = Command::new("wtype").args(["-k", "Return"]).status();
            }
            Backend::DryRun => {}
        }
    }
}

trait NonBlock {
    fn custom_flags_nonblock(&mut self) -> &mut Self;
}
impl NonBlock for OpenOptions {
    fn custom_flags_nonblock(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt;
        self.custom_flags(libc::O_NONBLOCK)
    }
}
