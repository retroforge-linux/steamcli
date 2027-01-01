//! Pads on Linux, read from the kernel (/dev/input/event*) and handed to input.rs as XInput gives
//! them on Windows. No udev and no library: a pad is a device with the south (A) button and a
//! stick. Each read asks for the state as it is (EVIOCGKEY, EVIOCGABS) instead of following the
//! events, so nothing is missed between two reads and a pad that goes away is an error.
//!
//! Xbox's X and Y are BTN_X and BTN_Y (0x133, 0x134), as xpad and the pads that imitate it send
//! them; Sony's and Nintendo's drivers go by position, where 0x133 is the top button.

use std::collections::HashSet;
use std::ffi::{c_int, c_ulong};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use crate::input::{A, B, BACK, DOWN, LB, LEFT, LS, Pad, RB, RIGHT, RS, START, UP, X, Y};

pub const SLOTS: usize = 4;

const EV_KEY: u8 = 0x01;
const EV_ABS: u8 = 0x03;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

const BTN_SOUTH: usize = 0x130;
const BTN_EAST: usize = 0x131;
const BTN_NORTH: usize = 0x133;
const BTN_WEST: usize = 0x134;
const BTN_TL: usize = 0x136;
const BTN_TR: usize = 0x137;
const BTN_TL2: usize = 0x138;
const BTN_TR2: usize = 0x139;
const BTN_SELECT: usize = 0x13a;
const BTN_START: usize = 0x13b;
const BTN_THUMBL: usize = 0x13d;
const BTN_THUMBR: usize = 0x13e;
const BTN_DPAD_UP: usize = 0x220;
const BTN_DPAD_DOWN: usize = 0x221;
const BTN_DPAD_LEFT: usize = 0x222;
const BTN_DPAD_RIGHT: usize = 0x223;

const ABS_X: usize = 0x00;
const ABS_Y: usize = 0x01;
const ABS_Z: usize = 0x02;
const ABS_RX: usize = 0x03;
const ABS_RY: usize = 0x04;
const ABS_RZ: usize = 0x05;
const ABS_GAS: usize = 0x09;
const ABS_BRAKE: usize = 0x0a;
const ABS_HAT0X: usize = 0x10;
const ABS_HAT0Y: usize = 0x11;
const ABS_COUNT: usize = 0x12;

const KEY_BYTES: usize = 0x300 / 8;
const O_NONBLOCK: i32 = 0o4000;

unsafe extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
}

/// _IOC(): 2 = the kernel writes the answer, 1 = it reads ours.
const fn request(dir: u32, nr: u32, size: usize) -> c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((b'E' as u32) << 8) | nr) as c_ulong
}

/// struct input_absinfo.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AbsInfo {
    value: i32,
    min: i32,
    max: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// struct ff_effect with the rumble half of its union. The union's other members hold a pointer,
/// which sets the struct's size and alignment (44 bytes on i386, 48 on 64-bit).
#[repr(C)]
#[derive(Clone, Copy)]
struct Effect {
    kind: u16,
    id: i16,
    direction: u16,
    trigger: [u16; 2],
    /// Length and delay in ms; 0 = until stopped.
    replay: [u16; 2],
    u: EffectUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
union EffectUnion {
    /// Strong (left) and weak (right) motor.
    rumble: [u16; 2],
    periodic: Periodic,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Periodic {
    wave: [u16; 9],
    custom_len: u32,
    custom_data: *const i16,
}

/// struct input_event: two longs of time, which the kernel ignores on a write.
#[repr(C)]
struct Event {
    time: [c_ulong; 2],
    kind: u16,
    code: u16,
    value: i32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Faces {
    /// BTN_NORTH is X, BTN_WEST is Y.
    Xbox,
    /// BTN_NORTH is the top button (Y's place), BTN_WEST the left one (X's).
    ByPosition,
}

/// What a device's raw state means.
struct Layout {
    faces: Faces,
    /// The axis range, for the axes the device has.
    range: [Option<(i32, i32)>; ABS_COUNT],
    right: [usize; 2],
    triggers: [usize; 2],
}

fn bit(bits: &[u8], n: usize) -> bool {
    bits.get(n / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

impl Layout {
    fn new(vendor: u16, range: [Option<(i32, i32)>; ABS_COUNT]) -> Layout {
        // Xbox pads over Bluetooth: triggers on gas and brake, the right stick on Z and RZ.
        let bluetooth = range[ABS_GAS].is_some() && range[ABS_RX].is_none();
        Layout {
            faces: match vendor {
                0x054c | 0x057e => Faces::ByPosition,
                _ => Faces::Xbox,
            },
            range,
            right: if bluetooth {
                [ABS_Z, ABS_RZ]
            } else {
                [ABS_RX, ABS_RY]
            },
            triggers: if bluetooth {
                [ABS_BRAKE, ABS_GAS]
            } else {
                [ABS_Z, ABS_RZ]
            },
        }
    }

    /// An axis as 0..=1 of its range.
    fn part(&self, abs: &[i32; ABS_COUNT], axis: usize) -> Option<f32> {
        let (min, max) = self.range[axis].filter(|(min, max)| max > min)?;
        Some(((abs[axis] as f32 - min as f32) / (max as f32 - min as f32)).clamp(0.0, 1.0))
    }

    fn stick(&self, abs: &[i32; ABS_COUNT], axis: usize) -> i16 {
        self.part(abs, axis)
            .map_or(0, |p| (p * 65535.0 - 32768.0).round() as i16)
    }

    fn pad(&self, keys: &[u8], abs: &[i32; ABS_COUNT]) -> Pad {
        let (x, y) = match self.faces {
            Faces::Xbox => (BTN_NORTH, BTN_WEST),
            Faces::ByPosition => (BTN_WEST, BTN_NORTH),
        };
        let mut buttons = 0;
        for (code, button) in [
            (BTN_SOUTH, A),
            (BTN_EAST, B),
            (x, X),
            (y, Y),
            (BTN_TL, LB),
            (BTN_TR, RB),
            (BTN_SELECT, BACK),
            (BTN_START, START),
            (BTN_THUMBL, LS),
            (BTN_THUMBR, RS),
            (BTN_DPAD_UP, UP),
            (BTN_DPAD_DOWN, DOWN),
            (BTN_DPAD_LEFT, LEFT),
            (BTN_DPAD_RIGHT, RIGHT),
        ] {
            if bit(keys, code) {
                buttons |= button;
            }
        }
        for (axis, low, high) in [(ABS_HAT0X, LEFT, RIGHT), (ABS_HAT0Y, UP, DOWN)] {
            if self.range[axis].is_some() {
                match abs[axis] {
                    v if v < 0 => buttons |= low,
                    v if v > 0 => buttons |= high,
                    _ => {}
                }
            }
        }
        let trigger = |axis: usize, button: usize| match self.part(abs, axis) {
            Some(p) => (p * 255.0).round() as u8,
            None if bit(keys, button) => 255,
            None => 0,
        };
        Pad {
            packet: 0,
            buttons,
            lt: trigger(self.triggers[0], BTN_TL2),
            rt: trigger(self.triggers[1], BTN_TR2),
            lx: self.stick(abs, ABS_X),
            // Up is positive in XInput and negative here.
            ly: !self.stick(abs, ABS_Y),
            rx: self.stick(abs, self.right[0]),
            ry: !self.stick(abs, self.right[1]),
        }
    }
}

struct Device {
    path: PathBuf,
    file: File,
    layout: Layout,
    /// The uploaded rumble effect (-1: none yet); None once the pad refused the first.
    effect: Option<i16>,
}

impl Device {
    /// The pad at `path`, or None when it isn't one.
    fn open(path: PathBuf) -> std::io::Result<Option<Device>> {
        let open = |write: bool| {
            OpenOptions::new()
                .read(true)
                .write(write)
                .custom_flags(O_NONBLOCK)
                .open(&path)
        };
        // Writing is for rumble only.
        let file = open(true).or_else(|_| open(false))?;
        let fd = file.as_raw_fd();
        let get = |nr: u32, buf: &mut [u8]| unsafe {
            ioctl(fd, request(2, nr, buf.len()), buf.as_mut_ptr()) >= 0
        };
        let mut keys = [0u8; KEY_BYTES];
        let mut axes = [0u8; 8];
        if !get(0x20 + EV_KEY as u32, &mut keys)
            || !get(0x20 + EV_ABS as u32, &mut axes)
            || !bit(&keys, BTN_SOUTH)
            || !bit(&axes, ABS_X)
            || !bit(&axes, ABS_Y)
        {
            return Ok(None);
        }
        let mut id = [0u8; 8]; // struct input_id: bus, vendor, product, version
        get(0x02, &mut id);
        let mut range = [None; ABS_COUNT];
        for (axis, r) in range.iter_mut().enumerate() {
            if bit(&axes, axis) {
                *r = axis_info(&file, axis).map(|i| (i.min, i.max));
            }
        }
        Ok(Some(Device {
            path,
            file,
            layout: Layout::new(u16::from_ne_bytes([id[2], id[3]]), range),
            effect: Some(-1),
        }))
    }

    /// The pad's state now, or None when it's gone.
    fn read(&self) -> Option<Pad> {
        let mut keys = [0u8; KEY_BYTES];
        let r = unsafe {
            ioctl(
                self.file.as_raw_fd(),
                request(2, 0x18, KEY_BYTES),
                keys.as_mut_ptr(),
            )
        };
        if r < 0 {
            return None;
        }
        let mut abs = [0; ABS_COUNT];
        for (axis, v) in abs.iter_mut().enumerate() {
            if self.layout.range[axis].is_some() {
                *v = axis_info(&self.file, axis)?.value;
            }
        }
        Some(self.layout.pad(&keys, &abs))
    }

    fn rumble(&mut self, strong: u16, weak: u16) {
        let Some(id) = self.effect else { return };
        // Only a stop, never a zero strength first: for most drivers (the kernel's ff-memless) a
        // stop right after an update does nothing, and the motors keep their last strength.
        if strong == 0 && weak == 0 {
            if id >= 0 {
                self.play(id, 0);
            }
            return;
        }
        let mut e = Effect {
            kind: FF_RUMBLE,
            id,
            direction: 0,
            trigger: [0; 2],
            replay: [0; 2],
            u: EffectUnion {
                periodic: Periodic {
                    wave: [0; 9],
                    custom_len: 0,
                    custom_data: std::ptr::null(),
                },
            },
        };
        e.u.rumble = [strong, weak];
        let r = unsafe {
            ioctl(
                self.file.as_raw_fd(),
                request(1, 0x80, size_of::<Effect>()),
                &mut e as *mut Effect,
            )
        };
        if r < 0 {
            if id < 0 {
                self.effect = None;
            } else {
                // The old strength mustn't go on in place of the new one.
                self.play(id, 0);
            }
            return;
        }
        self.effect = Some(e.id);
        self.play(e.id, 1);
    }

    /// Start (1) or stop (0) an uploaded effect.
    fn play(&mut self, id: i16, value: i32) {
        let play = Event {
            time: [0; 2],
            kind: EV_FF,
            code: id as u16,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts((&play as *const Event).cast::<u8>(), size_of::<Event>())
        };
        let _ = self.file.write_all(bytes);
    }
}

fn axis_info(file: &File, axis: usize) -> Option<AbsInfo> {
    let mut i = AbsInfo::default();
    let r = unsafe {
        ioctl(
            file.as_raw_fd(),
            request(2, 0x40 + axis as u32, size_of::<AbsInfo>()),
            &mut i as *mut AbsInfo,
        )
    };
    (r >= 0).then_some(i)
}

/// The pads in use, by slot.
#[derive(Default)]
pub struct Pads {
    slots: [Option<Device>; SLOTS],
    /// Devices that aren't pads, by number and change time (a number is used again).
    others: HashSet<(u64, i64, i64)>,
}

impl Pads {
    /// Take pads that came since the last look into the free slots.
    pub fn scan(&mut self) {
        let mut nodes: Vec<(u32, PathBuf)> = std::fs::read_dir("/dev/input")
            .map(|d| {
                d.flatten()
                    .filter_map(|e| {
                        let n = e
                            .file_name()
                            .to_str()?
                            .strip_prefix("event")?
                            .parse()
                            .ok()?;
                        Some((n, e.path()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        nodes.sort();
        for (_, path) in nodes {
            let Some(free) = self.slots.iter().position(Option::is_none) else {
                return;
            };
            if self.slots.iter().flatten().any(|d| d.path == path) {
                continue;
            }
            let Ok(m) = std::fs::metadata(&path) else {
                continue;
            };
            let key = (m.rdev(), m.ctime(), m.ctime_nsec());
            if !m.file_type().is_char_device() || self.others.contains(&key) {
                continue;
            }
            match Device::open(path) {
                Ok(Some(d)) => {
                    crate::log!("input: pad {} is {}", free + 1, d.path.display());
                    self.slots[free] = Some(d);
                }
                Ok(None) => {
                    self.others.insert(key);
                }
                // Not ours to read (yet): a pad hidden behind a virtual one, or udev isn't done.
                Err(_) => {}
            }
        }
    }

    /// The state of the pad in a slot; a pad that's gone frees its slot.
    pub fn read(&mut self, slot: usize) -> Option<Pad> {
        let pad = self.slots[slot].as_ref()?.read();
        if pad.is_none() {
            crate::log!("input: pad {} is gone", slot + 1);
            self.slots[slot] = None;
        }
        pad
    }

    pub fn rumble(&mut self, slot: usize, strong: u16, weak: u16) {
        if let Some(Some(d)) = self.slots.get_mut(slot) {
            d.rumble(strong, weak);
        }
    }
}

/// Is this Wine's process (Proton)? Windows games reach the library through Proton's
/// lsteamclient, and their own controller support (XInput) works there.
pub fn under_wine() -> bool {
    static WINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WINE.get_or_init(|| std::fs::read_to_string("/proc/self/maps").is_ok_and(|m| is_wine(&m)))
}

fn is_wine(maps: &str) -> bool {
    maps.lines().any(|l| l.ends_with("/ntdll.so"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(down: &[usize]) -> [u8; KEY_BYTES] {
        let mut k = [0; KEY_BYTES];
        for d in down {
            k[d / 8] |= 1 << (d % 8);
        }
        k
    }

    fn xbox360() -> [Option<(i32, i32)>; ABS_COUNT] {
        let mut r = [None; ABS_COUNT];
        for a in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            r[a] = Some((-32768, 32767));
        }
        r[ABS_Z] = Some((0, 255));
        r[ABS_RZ] = Some((0, 255));
        r[ABS_HAT0X] = Some((-1, 1));
        r[ABS_HAT0Y] = Some((-1, 1));
        r
    }

    #[test]
    fn sizes_are_the_kernels() {
        let long = size_of::<c_ulong>();
        assert_eq!(size_of::<Event>(), 2 * long + 8);
        assert_eq!(size_of::<Effect>(), if long == 8 { 48 } else { 44 });
        assert_eq!(std::mem::offset_of!(Effect, u), 16);
        assert_eq!(size_of::<AbsInfo>(), 24);
        assert_eq!(request(2, 0x40, 24), 0x8018_4540); // EVIOCGABS(0)
    }

    #[test]
    fn an_xbox_360_pad() {
        let l = Layout::new(0x045e, xbox360());
        let rest = l.pad(&keys(&[]), &[0; ABS_COUNT]);
        assert_eq!((rest.buttons, rest.lt, rest.rt), (0, 0, 0));
        assert_eq!((rest.lx, rest.rx), (0, 0));
        assert!(rest.ly.abs() <= 1 && rest.ry.abs() <= 1);

        let mut abs = [0; ABS_COUNT];
        abs[ABS_X] = 32767;
        abs[ABS_Y] = -32768; // up
        abs[ABS_RY] = 32767; // down
        abs[ABS_RZ] = 255;
        abs[ABS_HAT0X] = -1;
        abs[ABS_HAT0Y] = 1;
        let p = l.pad(&keys(&[BTN_SOUTH, BTN_NORTH, BTN_START, BTN_THUMBL]), &abs);
        assert_eq!(p.buttons, A | X | START | LS | LEFT | DOWN);
        assert_eq!((p.lx, p.ly, p.ry), (32767, 32767, -32768));
        assert_eq!((p.lt, p.rt), (0, 255));
    }

    #[test]
    fn a_playstation_pad_goes_by_position() {
        let mut r = xbox360();
        for a in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            r[a] = Some((0, 255));
        }
        let l = Layout::new(0x054c, r);
        let mut abs = [0; ABS_COUNT];
        for a in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
            abs[a] = 128;
        }
        let p = l.pad(&keys(&[BTN_NORTH]), &abs);
        assert_eq!(p.buttons, Y);
        assert!(p.lx.abs() < 200 && p.ly.abs() < 200);
    }

    #[test]
    fn an_xbox_pad_over_bluetooth() {
        let mut r = xbox360();
        r[ABS_RX] = None;
        r[ABS_RY] = None;
        for a in [ABS_Z, ABS_RZ] {
            r[a] = Some((0, 65535));
        }
        for a in [ABS_GAS, ABS_BRAKE] {
            r[a] = Some((0, 1023));
        }
        let mut abs = [0; ABS_COUNT];
        abs[ABS_Z] = 65535;
        abs[ABS_RZ] = 32768;
        abs[ABS_BRAKE] = 1023;
        let p = Layout::new(0x045e, r).pad(&keys(&[]), &abs);
        assert_eq!((p.rx, p.lt, p.rt), (32767, 255, 0));
        assert!(p.ry.abs() <= 1);
    }

    #[test]
    fn triggers_that_are_buttons() {
        let mut r = xbox360();
        r[ABS_Z] = None;
        r[ABS_RZ] = None;
        let p = Layout::new(0x1234, r).pad(&keys(&[BTN_TR2, BTN_DPAD_UP]), &[0; ABS_COUNT]);
        assert_eq!((p.lt, p.rt, p.buttons), (0, 255, UP));
    }

    #[test]
    fn wine_by_its_ntdll() {
        assert!(is_wine(
            "7f00-7f01 r-xp 0 08:01 5 /opt/proton/files/lib/wine/aarch64-unix/ntdll.so\n"
        ));
        assert!(!is_wine("7f00-7f01 r-xp 0 08:01 5 /usr/lib/libc.so.6\n"));
        assert!(!under_wine());
    }
}
