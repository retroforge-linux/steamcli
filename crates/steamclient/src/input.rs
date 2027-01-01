//! ISteamInput (and the older ISteamController): game actions from Xbox-style
//! pads. The pads are read through XInput, on Linux from the kernel (evdev.rs,
//! Linux games only: under Proton no pad is reported); which button does which action
//! comes from the game's Steam Input bindings (a controller_mappings VDF:
//! the player's configuration, the one the game ships, or the game's
//! official one), which SteamInRust finds like Steam's client does.
//!
//! Without bindings no controller is reported, so the game uses its own
//! controller support, as it would without Steam Input. Gyro, trackpads,
//! mouse-style modes, haptics other than rumble and the binding panel
//! (Steam's overlay configurator) aren't available.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, text};
use crate::protocol::{Reply, Request};
use crate::state::{Bytes, lock};
use crate::vt::Fp;
use std::collections::HashMap;
use std::ffi::c_char;
#[cfg(windows)]
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "Init" => f!(init),
        "Shutdown" | "SetInputActionManifestFilePath" | "BNewDataAvailable" | "BWaitForData" => {
            f!(yes)
        }
        "RunFrame" => f!(run_frame),
        "GetConnectedControllers" => f!(connected),
        "GetActionSetHandle" => f!(set_handle),
        "ActivateActionSet" => f!(activate_set),
        "GetCurrentActionSet" => f!(current_set),
        "ActivateActionSetLayer" => f!(activate_layer),
        "DeactivateActionSetLayer" => f!(deactivate_layer),
        "DeactivateAllActionSetLayers" => f!(deactivate_layers),
        "GetActiveActionSetLayers" => f!(active_layers),
        "GetDigitalActionHandle" => f!(digital_handle),
        "GetDigitalActionData" => f!(ret::digital_data),
        "GetDigitalActionOrigins" => f!(digital_origins),
        "GetAnalogActionHandle" => f!(analog_handle),
        "GetAnalogActionData" => f!(ret::analog_data),
        "GetAnalogActionOrigins" => f!(analog_origins),
        "GetStringForDigitalActionName" | "GetStringForAnalogActionName" => f!(action_name),
        "GetStringForActionOrigin" => f!(origin_name),
        "TriggerVibration" => f!(vibrate),
        "TriggerVibrationExtended" => f!(vibrate),
        "GetInputTypeForHandle" => f!(input_type),
        "GetControllerForGamepadIndex" => f!(for_index),
        "GetGamepadIndexForController" => f!(index_of),
        "GetActionOriginFromXboxOrigin" => f!(from_xbox_origin),
        "TranslateActionOrigin" => f!(translate_origin),
        _ => None,
    }
}

/// What ISteamController does differently: its own numbers for the buttons.
pub fn old_imp(name: &str) -> Option<Fp> {
    Some(match name {
        "GetDigitalActionOrigins" => old::digital_origins as Fp,
        "GetAnalogActionOrigins" => old::analog_origins as Fp,
        "GetStringForActionOrigin" => old::origin_name as Fp,
        "GetActionOriginFromXboxOrigin" => old::from_xbox_origin as Fp,
        _ => return None,
    })
}

extern "C" fn yes() -> bool {
    true
}

// ------------------------------------------------------------------ XInput

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Pad {
    pub packet: u32,
    pub buttons: u16,
    pub lt: u8,
    pub rt: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

type GetState = unsafe extern "system" fn(u32, *mut Pad) -> u32;
type SetState = unsafe extern "system" fn(u32, *mut [u16; 2]) -> u32;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

/// XInput is Windows-only: Linux reads the pads itself (evdev.rs), macOS has none.
#[cfg(not(windows))]
static XINPUT: LazyLock<Option<(GetState, SetState)>> = LazyLock::new(|| None);

#[cfg(windows)]
static XINPUT: LazyLock<Option<(GetState, SetState)>> = LazyLock::new(|| {
    for dll in ["xinput1_4.dll", "xinput1_3.dll", "xinput9_1_0.dll"] {
        let w: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        let m = unsafe { LoadLibraryW(w.as_ptr()) };
        if m.is_null() {
            continue;
        }
        let (g, s) = unsafe {
            (
                GetProcAddress(m, c"XInputGetState".as_ptr().cast()),
                GetProcAddress(m, c"XInputSetState".as_ptr().cast()),
            )
        };
        if !g.is_null() && !s.is_null() {
            return Some(unsafe {
                (
                    std::mem::transmute::<*mut c_void, GetState>(g),
                    std::mem::transmute::<*mut c_void, SetState>(s),
                )
            });
        }
    }
    None
});

pub(crate) const A: u16 = 0x1000;
pub(crate) const B: u16 = 0x2000;
pub(crate) const X: u16 = 0x4000;
pub(crate) const Y: u16 = 0x8000;
pub(crate) const UP: u16 = 0x0001;
pub(crate) const DOWN: u16 = 0x0002;
pub(crate) const LEFT: u16 = 0x0004;
pub(crate) const RIGHT: u16 = 0x0008;
pub(crate) const START: u16 = 0x0010;
pub(crate) const BACK: u16 = 0x0020;
pub(crate) const LS: u16 = 0x0040;
pub(crate) const RS: u16 = 0x0080;
pub(crate) const LB: u16 = 0x0100;
pub(crate) const RB: u16 = 0x0200;

// ---------------------------------------------------------------- bindings

/// One group (a source's mode): its digital inputs and analog game actions.
#[derive(Default, Debug)]
struct Group {
    mode: String,
    /// (input name, actions bound to it).
    inputs: Vec<(String, Vec<String>)>,
    /// (input name, how long it's held, actions of its long press).
    long: Vec<(String, Duration, Vec<String>)>,
    /// Analog actions the whole group drives.
    analog: Vec<String>,
    /// A mouse-like stick's speed, 1 = Steam's 100%.
    sensitivity: f32,
}

/// Held this long is a long press where the layout gives no time.
const LONG_PRESS: Duration = Duration::from_millis(500);

#[derive(Default, Debug)]
pub struct Bindings {
    groups: HashMap<String, Group>,
    /// Action set or layer name → (source, group id) when it's active.
    presets: HashMap<String, Vec<(String, String)>>,
    layers: Vec<String>,
}

/// The actions of an input's activators: pressed, and held (with the time it takes).
fn game_actions(input: &vdf::Obj) -> (Vec<String>, Option<(Duration, Vec<String>)>) {
    let (mut press, mut long) = (Vec::new(), None);
    for (kind, act) in input
        .obj("activators")
        .map(|a| a.iter().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        let Some(act) = act.as_obj() else { continue };
        let Some(bindings) = act.obj("bindings") else {
            continue;
        };
        let mut out = Vec::new();
        for (k, v) in bindings.iter() {
            let Some(b) = v.as_str().filter(|_| k == "binding") else {
                continue;
            };
            let mut words = b.split(',').next().unwrap_or_default().split_whitespace();
            if words.next() == Some("game_action") {
                if let (Some(_set), Some(action)) = (words.next(), words.next()) {
                    out.push(action.to_string());
                }
            }
        }
        if !kind.eq_ignore_ascii_case("Long_Press") {
            press.append(&mut out);
        } else if !out.is_empty() {
            let time = act
                .obj("settings")
                .and_then(|s| s.u64("long_press_time"))
                .map_or(LONG_PRESS, Duration::from_millis);
            long = Some((time, out));
        }
    }
    (press, long)
}

impl Bindings {
    pub fn parse(text: &str) -> Option<Bindings> {
        let doc = vdf::parse(text).ok()?;
        let m = doc.obj("controller_mappings")?;
        let mut b = Bindings::default();
        for (k, v) in m.iter() {
            let Some(o) = v.as_obj() else { continue };
            match k {
                "group" => {
                    let id = o.str("id").unwrap_or_default().to_string();
                    let mut g = Group {
                        mode: o.str("mode").unwrap_or_default().to_string(),
                        sensitivity: o
                            .obj("settings")
                            .and_then(|s| s.u64("sensitivity"))
                            .map_or(1.0, |percent| percent as f32 / 100.0),
                        ..Default::default()
                    };
                    if let Some(inputs) = o.obj("inputs") {
                        for (name, input) in inputs.iter() {
                            if let Some(input) = input.as_obj() {
                                let (acts, long) = game_actions(input);
                                if !acts.is_empty() {
                                    g.inputs.push((name.to_string(), acts));
                                }
                                if let Some((time, acts)) = long {
                                    g.long.push((name.to_string(), time, acts));
                                }
                            }
                        }
                    }
                    if let Some(ga) = o.obj("gameactions") {
                        g.analog.extend(
                            ga.iter()
                                .filter_map(|(_, a)| a.as_str())
                                .map(str::to_string),
                        );
                    }
                    b.groups.insert(id, g);
                }
                "preset" => {
                    let name = o.str("name").unwrap_or_default().to_string();
                    let list = o
                        .obj("group_source_bindings")
                        .map(|g| {
                            g.iter()
                                .filter_map(|(gid, v)| {
                                    let mut w = v.as_str()?.split_whitespace();
                                    let source = w.next()?.to_string();
                                    (w.next() == Some("active")).then(|| (source, gid.to_string()))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    b.presets.insert(name, list);
                }
                "action_layers" => b.layers.extend(o.iter().map(|(n, _)| n.to_string())),
                _ => {}
            }
        }
        (!b.presets.is_empty()).then_some(b)
    }

    /// Active (source, group) for a set plus layers (a layer's sources win).
    fn active(&self, set: &str, layers: &[String]) -> Vec<(&str, &Group)> {
        let mut by_source: HashMap<&str, &Group> = HashMap::new();
        let first = self
            .presets
            .get(set)
            .or_else(|| self.presets.values().next());
        for preset in first
            .into_iter()
            .chain(layers.iter().filter_map(|l| self.presets.get(l)))
        {
            for (source, gid) in preset {
                if let Some(g) = self.groups.get(gid) {
                    by_source.insert(source.as_str(), g);
                }
            }
        }
        by_source.into_iter().collect()
    }
}

/// Is `input` of a group on `source` pressed?
fn pressed(p: &Pad, source: &str, mode: &str, input: &str) -> bool {
    let stick = |x: i16, y: i16| (x as f32 / 32767.0, y as f32 / 32767.0);
    let dir = |(x, y): (f32, f32), input: &str| match input {
        "dpad_north" => y > 0.5,
        "dpad_south" => y < -0.5,
        "dpad_east" => x > 0.5,
        "dpad_west" => x < -0.5,
        "edge" => (x * x + y * y).sqrt() > 0.9,
        _ => false,
    };
    let b = |m: u16| p.buttons & m != 0;
    match (source, input) {
        ("button_diamond", "button_a") => b(A),
        ("button_diamond", "button_b") => b(B),
        ("button_diamond", "button_x") => b(X),
        ("button_diamond", "button_y") => b(Y),
        ("dpad", "dpad_north") => b(UP),
        ("dpad", "dpad_south") => b(DOWN),
        ("dpad", "dpad_east") => b(RIGHT),
        ("dpad", "dpad_west") => b(LEFT),
        ("switch", "button_escape") => b(START),
        ("switch", "button_menu") => b(BACK),
        ("switch", "left_bumper") => b(LB),
        ("switch", "right_bumper") => b(RB),
        ("joystick" | "left_joystick", "click") => b(LS),
        ("right_joystick", "click") => b(RS),
        ("joystick" | "left_joystick", i) if mode != "trigger" => dir(stick(p.lx, p.ly), i),
        ("right_joystick", i) => dir(stick(p.rx, p.ry), i),
        ("left_trigger", "click") => p.lt > 216,
        ("right_trigger", "click") => p.rt > 216,
        ("left_trigger", "edge") => p.lt > 30,
        ("right_trigger", "edge") => p.rt > 30,
        _ => false,
    }
}

/// An input with a long press of its own: a short press counts when it's let go, for TAP (so that
/// every action read in that frame sees it), a long one once it's been held.
#[derive(Default)]
struct Hold {
    since: Option<Instant>,
    tapped: Option<Instant>,
}

const TAP: Duration = Duration::from_millis(50);

impl Hold {
    /// (short press, long press) now.
    fn update(&mut self, down: bool, time: Duration, now: Instant) -> (bool, bool) {
        if down {
            let since = *self.since.get_or_insert(now);
            self.tapped = None;
            return (false, now - since >= time);
        }
        if self.since.take().is_some_and(|since| now - since < time) {
            self.tapped = Some(now);
        }
        (self.tapped.is_some_and(|t| now - t < TAP), false)
    }
}

/// Mouse movement per second with the stick all the way over, at 100%.
const MOUSE_SPEED: f32 = 330.0;
const CAMERA_SPEED: f32 = 720.0;

/// (EInputSourceMode, x, y) of a source driving an analog action; `dt` is the
/// time in seconds since the action was last read, for the mouse-like modes.
fn analog_value(p: &Pad, source: &str, g: &Group, dt: f32) -> (i32, f32, f32) {
    let dead = |(x, y): (f32, f32)| {
        let m = (x * x + y * y).sqrt();
        if m < 0.15 {
            (0.0, 0.0)
        } else {
            let k = ((m - 0.15) / 0.85).min(1.0) / m;
            (x * k, y * k)
        }
    };
    let v = |x: i16, y: i16| dead((x as f32 / 32767.0, y as f32 / 32767.0));
    let (x, y) = match source {
        "joystick" | "left_joystick" => v(p.lx, p.ly),
        "right_joystick" => v(p.rx, p.ry),
        "left_trigger" => (p.lt as f32 / 255.0, 0.0),
        "right_trigger" => (p.rt as f32 / 255.0, 0.0),
        "dpad" => (
            ((p.buttons & RIGHT != 0) as i32 - (p.buttons & LEFT != 0) as i32) as f32,
            ((p.buttons & UP != 0) as i32 - (p.buttons & DOWN != 0) as i32) as f32,
        ),
        _ => (0.0, 0.0),
    };
    let moved = |speed: f32| (x * speed * dt, -y * speed * dt);
    match g.mode.as_str() {
        "trigger" => (10, x, 0.0),
        // Movement like a mouse's, for the time since the last read.
        "joystick_camera" => {
            let (x, y) = moved(CAMERA_SPEED);
            (8, x, y)
        }
        // For an absolute_mouse action, and the mode is the action's.
        "joystick_mouse" => {
            let (x, y) = moved(MOUSE_SPEED * g.sensitivity);
            (4, x, y)
        }
        "dpad" => (1, x, y),
        _ => (6, x, y),
    }
}

/// EInputActionOrigin for an Xbox One pad input (Steam Input's numbering).
fn origin(source: &str, input: &str) -> i32 {
    let source = if source == "joystick" {
        "left_joystick"
    } else {
        source
    };
    match (source, input) {
        ("button_diamond", "button_a") => 114,
        ("button_diamond", "button_b") => 115,
        ("button_diamond", "button_x") => 116,
        ("button_diamond", "button_y") => 117,
        ("switch", "left_bumper") => 118,
        ("switch", "right_bumper") => 119,
        ("switch", "button_escape") => 120,
        ("switch", "button_menu") => 121,
        ("left_trigger", "click") => 123,
        ("left_trigger", _) => 122,
        ("right_trigger", "click") => 125,
        ("right_trigger", _) => 124,
        ("left_joystick", "click") => 127,
        ("left_joystick", "dpad_north") => 128,
        ("left_joystick", "dpad_south") => 129,
        ("left_joystick", "dpad_west") => 130,
        ("left_joystick", "dpad_east") => 131,
        ("left_joystick", _) => 126,
        ("right_joystick", "click") => 133,
        ("right_joystick", "dpad_north") => 134,
        ("right_joystick", "dpad_south") => 135,
        ("right_joystick", "dpad_west") => 136,
        ("right_joystick", "dpad_east") => 137,
        ("right_joystick", _) => 132,
        ("dpad", "dpad_north") => 138,
        ("dpad", "dpad_south") => 139,
        ("dpad", "dpad_west") => 140,
        ("dpad", "dpad_east") => 141,
        ("dpad", _) => 142,
        _ => 0,
    }
}

fn origin_text(o: i32) -> &'static str {
    match o {
        114 => "A Button",
        115 => "B Button",
        116 => "X Button",
        117 => "Y Button",
        118 => "Left Bumper",
        119 => "Right Bumper",
        120 => "Menu Button",
        121 => "View Button",
        122 => "Left Trigger",
        123 => "Left Trigger Click",
        124 => "Right Trigger",
        125 => "Right Trigger Click",
        126 => "Left Stick",
        127 => "Left Stick Click",
        132 => "Right Stick",
        133 => "Right Stick Click",
        138 => "D-Pad Up",
        139 => "D-Pad Down",
        140 => "D-Pad Left",
        141 => "D-Pad Right",
        142 => "D-Pad",
        128..=131 | 134..=137 => "Stick Direction",
        _ => "",
    }
}

// ------------------------------------------------------------------- state

#[derive(Default)]
struct Input {
    bindings: Option<Bindings>,
    loading: bool,
    /// Interned names: handle = index + 1.
    sets: Vec<String>,
    actions: Vec<String>,
    /// Per controller: active set and layers.
    active: HashMap<u64, (u64, Vec<u64>)>,
    pads: [Option<Pad>; 4],
    polled: Option<Instant>,
    scanned: Option<Instant>,
    /// Inputs with a long press, by controller, source and input.
    holds: HashMap<(u64, String, String), Hold>,
    /// Per controller and analog action: when it was read, and the time since the read before.
    read: HashMap<(u64, u64), (Instant, f32)>,
    #[cfg(target_os = "linux")]
    linux: crate::evdev::Pads,
}

impl Input {
    /// Seconds since this action was last read. Reads within 2 ms are the same frame's and get
    /// the same answer; after a pause (the game was in a menu) the stick starts from nothing.
    fn since_read(&mut self, handle: u64, action: u64, now: Instant) -> f32 {
        let e = self.read.entry((handle, action)).or_insert((now, 0.0));
        let gone = now - e.0;
        if gone >= Duration::from_millis(2) {
            let dt = if gone < Duration::from_millis(250) {
                gone.as_secs_f32()
            } else {
                0.0
            };
            *e = (now, dt);
        }
        e.1
    }
}

static I: LazyLock<Mutex<Input>> = LazyLock::new(|| Mutex::new(Input::default()));

fn st() -> MutexGuard<'static, Input> {
    I.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ask SteamInRust for the bindings once (in the background).
fn load() {
    {
        let mut s = st();
        if s.bindings.is_some() || s.loading {
            return;
        }
        s.loading = true;
    }
    std::thread::spawn(|| {
        let (text, source) = match crate::ipc::request(Request::InputConfig) {
            Some(Reply::InputConfig { bindings, source }) => (bindings, source),
            _ => (String::new(), String::new()),
        };
        let parsed = Bindings::parse(&text);
        match &parsed {
            Some(b) => crate::log!(
                "input: bindings from {source}: {} group(s), {} set(s)/layer(s)",
                b.groups.len(),
                b.presets.len()
            ),
            None => crate::log!(
                "input: no Steam Input bindings for a pad; the game keeps its own controller support"
            ),
        }
        let mut s = st();
        s.loading = false;
        s.bindings = Some(parsed.unwrap_or_default());
    });
}

fn has_bindings(s: &Input) -> bool {
    s.bindings.as_ref().is_some_and(|b| !b.presets.is_empty())
}

/// Read the pads (connected ones every call, empty slots once a second:
/// asking an empty slot is slow).
fn poll(s: &mut Input) {
    if s.polled
        .is_some_and(|t| t.elapsed() < Duration::from_millis(2))
    {
        return;
    }
    s.polled = Some(Instant::now());
    #[cfg(target_os = "linux")]
    if crate::evdev::under_wine() {
        return;
    }
    #[cfg(not(target_os = "linux"))]
    let Some((get, _)) = *XINPUT else { return };
    let rescan = s
        .scanned
        .is_none_or(|t| t.elapsed() > Duration::from_secs(1));
    if rescan {
        s.scanned = Some(Instant::now());
        #[cfg(target_os = "linux")]
        s.linux.scan();
    }
    #[cfg(target_os = "linux")]
    for i in 0..crate::evdev::SLOTS {
        let had = s.pads[i].is_some();
        s.pads[i] = s.linux.read(i);
        if had && s.pads[i].is_none() {
            // A virtual pad made anew: look for it at once.
            s.scanned = None;
        }
    }
    #[cfg(not(target_os = "linux"))]
    for i in 0..4 {
        if s.pads[i].is_none() && !rescan {
            continue;
        }
        let mut p = Pad::default();
        s.pads[i] = (unsafe { get(i as u32, &mut p) } == 0).then_some(p);
    }
}

fn intern(list: &mut Vec<String>, name: &str) -> u64 {
    match list.iter().position(|n| n == name) {
        Some(i) => i as u64 + 1,
        None => {
            list.push(name.to_string());
            list.len() as u64
        }
    }
}

const ALL: u64 = u64::MAX;

/// The pad, the active set's name and active layers for a controller.
fn context(s: &mut Input, handle: u64) -> Option<(Pad, String, Vec<String>)> {
    poll(s);
    let pad = s
        .pads
        .get(handle.checked_sub(1)? as usize)
        .copied()
        .flatten()?;
    let (set, layers) = s
        .active
        .get(&handle)
        .or_else(|| s.active.get(&ALL))
        .cloned()
        .unwrap_or((1, Vec::new()));
    let name = |h: u64| {
        s.sets
            .get(h.saturating_sub(1) as usize)
            .cloned()
            .unwrap_or_default()
    };
    Some((pad, name(set), layers.into_iter().map(name).collect()))
}

// ----------------------------------------------------------------- exports

extern "C" fn init(_t: This) -> bool {
    load();
    true
}

extern "C" fn run_frame(_t: This) {
    poll(&mut st());
}

extern "C" fn connected(_t: This, out: *mut u64) -> i32 {
    load();
    let mut s = st();
    if !has_bindings(&s) {
        return 0;
    }
    poll(&mut s);
    let mut n = 0;
    for (i, p) in s.pads.iter().enumerate() {
        if p.is_some() {
            if !out.is_null() {
                unsafe { out.add(n).write_unaligned(i as u64 + 1) };
            }
            n += 1;
        }
    }
    n as i32
}

extern "C" fn set_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().sets, &n)
}

extern "C" fn activate_set(_t: This, handle: u64, set: u64) {
    let mut s = st();
    if handle == ALL {
        s.active.retain(|_, (cur, _)| {
            *cur = set;
            true
        });
    }
    s.active.entry(handle).or_default().0 = set;
}

extern "C" fn current_set(_t: This, handle: u64) -> u64 {
    st().active.get(&handle).map(|a| a.0).unwrap_or(0)
}

extern "C" fn activate_layer(_t: This, handle: u64, layer: u64) {
    let mut s = st();
    let layers = &mut s.active.entry(handle).or_insert((1, Vec::new())).1;
    if !layers.contains(&layer) {
        layers.push(layer);
    }
}

extern "C" fn deactivate_layer(_t: This, handle: u64, layer: u64) {
    if let Some(a) = st().active.get_mut(&handle) {
        a.1.retain(|l| *l != layer);
    }
}

extern "C" fn deactivate_layers(_t: This, handle: u64) {
    if let Some(a) = st().active.get_mut(&handle) {
        a.1.clear();
    }
}

extern "C" fn active_layers(_t: This, handle: u64, out: *mut u64) -> i32 {
    let s = st();
    let layers = s
        .active
        .get(&handle)
        .map(|a| a.1.clone())
        .unwrap_or_default();
    for (i, l) in layers.iter().enumerate() {
        if !out.is_null() {
            unsafe { out.add(i).write_unaligned(*l) };
        }
    }
    layers.len() as i32
}

extern "C" fn digital_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().actions, &n)
}

extern "C" fn analog_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().actions, &n)
}

/// InputDigitalActionData_t: bState, bActive.
extern "C" fn digital_data(_t: This, ret: *mut u8, handle: u64, action: u64) -> *mut u8 {
    let mut s = st();
    let name = s
        .actions
        .get(action.saturating_sub(1) as usize)
        .cloned()
        .unwrap_or_default();
    let (mut state, mut active) = (false, false);
    if let Some((pad, set, layers)) = context(&mut s, handle) {
        let Input {
            bindings, holds, ..
        } = &mut *s;
        let now = Instant::now();
        let mut hold = |source: &str, g: &Group, input: &str, time: Duration| {
            holds
                .entry((handle, source.to_string(), input.to_string()))
                .or_default()
                .update(pressed(&pad, source, &g.mode, input), time, now)
        };
        if let Some(b) = bindings.as_ref() {
            for (source, g) in b.active(&set, &layers) {
                for (input, acts) in &g.inputs {
                    if acts.contains(&name) {
                        active = true;
                        state |= match g.long.iter().find(|(i, ..)| i == input) {
                            Some((_, time, _)) => hold(source, g, input, *time).0,
                            None => pressed(&pad, source, &g.mode, input),
                        };
                    }
                }
                for (input, time, acts) in &g.long {
                    if acts.contains(&name) {
                        active = true;
                        state |= hold(source, g, input, *time).1;
                    }
                }
            }
        }
    }
    if !ret.is_null() {
        unsafe { ret.copy_from_nonoverlapping([state as u8, active as u8].as_ptr(), 2) };
    }
    ret
}

/// InputAnalogActionData_t: eMode, x, y, bActive, with no padding behind them.
const ANALOG_DATA: usize = 13;

extern "C" fn analog_data(_t: This, ret: *mut u8, handle: u64, action: u64) -> *mut u8 {
    let mut s = st();
    let name = s
        .actions
        .get(action.saturating_sub(1) as usize)
        .cloned()
        .unwrap_or_default();
    let mut b = Bytes::new(ANALOG_DATA);
    if let Some((pad, set, layers)) = context(&mut s, handle) {
        let dt = s.since_read(handle, action, Instant::now());
        if let Some(bind) = s.bindings.as_ref() {
            // The strongest source wins when several drive the action.
            let best = bind
                .active(&set, &layers)
                .into_iter()
                .filter(|(_, g)| g.analog.contains(&name))
                .map(|(src, g)| analog_value(&pad, src, g, dt))
                .max_by(|a, b| (a.1.abs() + a.2.abs()).total_cmp(&(b.1.abs() + b.2.abs())));
            if let Some((mode, x, y)) = best {
                b.i32(0, mode)
                    .u32(4, x.to_bits())
                    .u32(8, y.to_bits())
                    .u8(12, 1);
            }
        }
    }
    if !ret.is_null() {
        unsafe { ret.copy_from_nonoverlapping(b.0.as_ptr(), ANALOG_DATA) };
    }
    ret
}

/// Origins bound to an action in a set (at most 8, like k_unMaxOrigins).
fn origins(set: u64, action: u64, analog: bool, out: *mut i32) -> i32 {
    let s = st();
    let (Some(b), Some(set), Some(name)) = (
        s.bindings.as_ref(),
        s.sets.get(set.saturating_sub(1) as usize),
        s.actions.get(action.saturating_sub(1) as usize),
    ) else {
        return 0;
    };
    let mut list = Vec::new();
    for (source, g) in b.active(set, &[]) {
        if analog && g.analog.contains(name) {
            list.push(origin(source, ""));
        }
        if !analog {
            list.extend(
                g.inputs
                    .iter()
                    .map(|(i, a)| (i, a))
                    .chain(g.long.iter().map(|(i, _, a)| (i, a)))
                    .filter(|(_, a)| a.contains(name))
                    .map(|(i, _)| origin(source, i)),
            );
        }
    }
    list.retain(|o| *o != 0);
    list.dedup();
    list.truncate(8);
    for (i, o) in list.iter().enumerate() {
        if !out.is_null() {
            unsafe { out.add(i).write_unaligned(*o) };
        }
    }
    list.len() as i32
}

extern "C" fn digital_origins(_t: This, _handle: u64, set: u64, action: u64, out: *mut i32) -> i32 {
    origins(set, action, false, out)
}

extern "C" fn analog_origins(_t: This, _handle: u64, set: u64, action: u64, out: *mut i32) -> i32 {
    origins(set, action, true, out)
}

extern "C" fn action_name(_t: This, action: u64) -> *const c_char {
    let n = st()
        .actions
        .get(action.saturating_sub(1) as usize)
        .cloned()
        .unwrap_or_default();
    lock().intern(&n)
}

extern "C" fn origin_name(_t: This, o: i32) -> *const c_char {
    lock().intern(origin_text(o))
}

extern "C" fn vibrate(_t: This, handle: u64, left: u16, right: u16) {
    #[cfg(not(target_os = "linux"))]
    let Some((_, set)) = *XINPUT else { return };
    let slots: Vec<u32> = if handle == ALL {
        (0..4).collect()
    } else {
        vec![handle.saturating_sub(1) as u32]
    };
    for i in slots {
        #[cfg(target_os = "linux")]
        st().linux.rumble(i as usize, left, right);
        #[cfg(not(target_os = "linux"))]
        unsafe {
            set(i, &mut [left, right])
        };
    }
}

/// ESteamInputType: 3 = Xbox One controller.
extern "C" fn input_type(_t: This, handle: u64) -> i32 {
    let mut s = st();
    poll(&mut s);
    if s.pads
        .get(handle.saturating_sub(1) as usize)
        .copied()
        .flatten()
        .is_some()
    {
        3
    } else {
        0
    }
}

extern "C" fn for_index(_t: This, i: i32) -> u64 {
    if (0..4).contains(&i) { i as u64 + 1 } else { 0 }
}

extern "C" fn index_of(_t: This, handle: u64) -> i32 {
    if (1..=4).contains(&handle) {
        handle as i32 - 1
    } else {
        -1
    }
}

/// EXboxOrigin → EInputActionOrigin: the same 28 inputs in the same order.
extern "C" fn from_xbox_origin(_t: This, _handle: u64, x: i32) -> i32 {
    if (0..28).contains(&x) { 114 + x } else { 0 }
}

/// EControllerActionOrigin: an Xbox One pad's 28 inputs start at 92 there, 114 in
/// EInputActionOrigin. The whole D-pad came later and has no number in the older SDKs.
mod old {
    use super::This;
    use std::ffi::c_char;

    const SHIFT: i32 = 114 - 92;

    pub(super) fn number(o: i32) -> i32 {
        if (114..142).contains(&o) {
            o - SHIFT
        } else {
            0
        }
    }

    fn shift(n: i32, out: *mut i32) -> i32 {
        if !out.is_null() {
            for i in 0..n as usize {
                unsafe { *out.add(i) = number(*out.add(i)) };
            }
        }
        n
    }

    pub extern "C" fn digital_origins(t: This, h: u64, set: u64, a: u64, out: *mut i32) -> i32 {
        shift(super::digital_origins(t, h, set, a, out), out)
    }

    pub extern "C" fn analog_origins(t: This, h: u64, set: u64, a: u64, out: *mut i32) -> i32 {
        shift(super::analog_origins(t, h, set, a, out), out)
    }

    pub extern "C" fn origin_name(t: This, o: i32) -> *const c_char {
        super::origin_name(t, o + SHIFT)
    }

    pub extern "C" fn from_xbox_origin(t: This, h: u64, x: i32) -> i32 {
        number(super::from_xbox_origin(t, h, x))
    }
}

extern "C" fn translate_origin(_t: This, _kind: i32, o: i32) -> i32 {
    o
}

/// Struct results: hidden return pointer with MSVC; on macOS and Linux
/// these small structs come back in registers.
#[cfg(windows)]
mod ret {
    pub(super) use super::{analog_data, digital_data};
}

#[cfg(not(windows))]
mod ret {
    use super::This;
    #[repr(C)]
    pub struct Small<const N: usize>([u8; N]);
    pub extern "C" fn digital_data(t: This, handle: u64, action: u64) -> Small<2> {
        let mut v = Small([0; 2]);
        super::digital_data(t, v.0.as_mut_ptr(), handle, action);
        v
    }
    pub extern "C" fn analog_data(
        t: This,
        handle: u64,
        action: u64,
    ) -> Small<{ super::ANALOG_DATA }> {
        let mut v = Small([0; super::ANALOG_DATA]);
        super::analog_data(t, v.0.as_mut_ptr(), handle, action);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r##""controller_mappings"
{
	"version"		"3"
	"controller_type"		"controller_xboxone"
	"actions" { "InGame" { "title" "#Set" } "Menu" { "title" "#Menu" } }
	"action_layers" { "Aim" { "title" "#Aim" } }
	"group" { "id" "0" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame jump, Jump, " } } } } } }
	"group" { "id" "1" "mode" "joystick_move" "gameactions" { "InGame" "Move" } }
	"group" { "id" "2" "mode" "trigger" "inputs" { "click" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame fire, , " } } } } } "gameactions" { "InGame" "Throttle" } }
	"group" { "id" "3" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action Menu select, , " } } } } } }
	"preset" { "id" "0" "name" "InGame" "group_source_bindings" { "0" "button_diamond active" "1" "left_joystick active" "2" "right_trigger active" } }
	"preset" { "id" "1" "name" "Menu" "group_source_bindings" { "3" "button_diamond active" } }
	"preset" { "id" "2" "name" "Aim" "group_source_bindings" { "3" "button_diamond active" } }
}"##;

    #[test]
    fn maps_pad_to_actions() {
        let b = Bindings::parse(CONFIG).unwrap();
        assert_eq!(b.layers, vec!["Aim"]);
        let pad = Pad {
            buttons: A,
            rt: 255,
            lx: 32767,
            ..Default::default()
        };
        let act = b.active("InGame", &[]);
        let jump = act.iter().any(|(s, g)| {
            g.inputs
                .iter()
                .any(|(i, a)| a.contains(&"jump".to_string()) && pressed(&pad, s, &g.mode, i))
        });
        let fire = act.iter().any(|(s, g)| {
            g.inputs
                .iter()
                .any(|(i, a)| a.contains(&"fire".to_string()) && pressed(&pad, s, &g.mode, i))
        });
        assert!(jump && fire);
        let (mode, x, _) = act
            .iter()
            .find(|(_, g)| g.analog.contains(&"Move".to_string()))
            .map(|(s, g)| analog_value(&pad, s, g, 0.01))
            .unwrap();
        assert_eq!(mode, 6);
        assert!(x > 0.99);
        // The layer replaces button_diamond: A now selects.
        let layered = b.active("InGame", &["Aim".to_string()]);
        assert!(layered.iter().any(|(s, g)| {
            *s == "button_diamond"
                && g.inputs
                    .iter()
                    .any(|(_, a)| a.contains(&"select".to_string()))
        }));
        assert_eq!(origin("right_trigger", "click"), 125);
    }

    /// Steam's own names and forms, from Half-Life 2's layout: the left stick is "joystick", the
    /// camera a stick that moves like a mouse, and one bumper has a press and a long press.
    const SHIPPED: &str = r##""controller_mappings"
{
	"group" { "id" "28" "mode" "joystick_move" "inputs" { "click" { "activators" { "Full_Press" { "bindings" { "binding" "game_action GameControls smart_sprint, , " } } } } } "gameactions" { "GameControls" "Move" } }
	"group" { "id" "27" "mode" "joystick_mouse" "gameactions" { "GameControls" "Camera" } "settings" { "sensitivity" "606" } }
	"group" { "id" "12" "mode" "switches" "inputs" { "right_bumper" { "activators" {
		"Full_Press" { "bindings" { "binding" "game_action GameControls lastinv, , " } }
		"Long_Press" { "bindings" { "binding" "game_action GameControls phys_swap, , " } "settings" { "long_press_time" "200" } } } } } }
	"preset" { "id" "0" "name" "GameControls" "group_source_bindings" { "12" "switch active" "28" "joystick active" "27" "right_joystick active" } }
}"##;

    #[test]
    fn the_left_stick_is_called_joystick() {
        let b = Bindings::parse(SHIPPED).unwrap();
        let act = b.active("GameControls", &[]);
        let (source, g) = act.iter().find(|(s, _)| *s == "joystick").unwrap();
        let pad = Pad {
            buttons: LS,
            ly: 32767,
            ..Default::default()
        };
        assert!(pressed(&pad, source, &g.mode, "click"));
        let (mode, _, y) = analog_value(&pad, source, g, 0.0);
        assert!(mode == 6 && y > 0.99);
        assert_eq!(origin(source, "click"), 127);
        assert_eq!(origin(source, ""), 126);
    }

    #[test]
    fn a_stick_as_a_mouse_moves_by_time() {
        let b = Bindings::parse(SHIPPED).unwrap();
        let act = b.active("GameControls", &[]);
        let (source, g) = act.iter().find(|(s, _)| *s == "right_joystick").unwrap();
        let pad = Pad {
            rx: 32767,
            ry: 0,
            ..Default::default()
        };
        let (mode, one, _) = analog_value(&pad, source, g, 0.01);
        let (_, two, _) = analog_value(&pad, source, g, 0.02);
        assert_eq!(mode, 4);
        assert!((one - 6.06 * MOUSE_SPEED * 0.01).abs() < 0.1);
        assert!((two - 2.0 * one).abs() < 0.01);
        // Up is negative, like a mouse's.
        let up = Pad {
            ry: 32767,
            ..Default::default()
        };
        assert!(analog_value(&up, source, g, 0.01).2 < 0.0);
    }

    #[test]
    fn reads_of_one_frame_get_the_same_time() {
        let mut s = Input::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(s.since_read(1, 1, t), 0.0);
        let dt = s.since_read(1, 1, t + ms(16));
        assert!((dt - 0.016).abs() < 0.0005);
        assert_eq!(s.since_read(1, 1, t + ms(17)), dt);
        assert_eq!(s.since_read(1, 1, t + ms(2000)), 0.0);
    }

    #[test]
    fn a_long_press_is_not_a_press_too() {
        let b = Bindings::parse(SHIPPED).unwrap();
        let act = b.active("GameControls", &[]);
        let (_, g) = act.iter().find(|(s, _)| *s == "switch").unwrap();
        let (_, time, acts) = &g.long[0];
        assert_eq!(
            (*time, acts),
            (Duration::from_millis(200), &vec!["phys_swap".to_string()])
        );
        assert_eq!(g.inputs[0].1, vec!["lastinv"]);

        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut h = Hold::default();
        assert_eq!(h.update(true, *time, t), (false, false));
        assert_eq!(h.update(false, *time, t + ms(100)), (true, false));
        assert_eq!(h.update(false, *time, t + ms(101)), (true, false));
        assert_eq!(h.update(false, *time, t + ms(200)), (false, false));
        assert_eq!(h.update(true, *time, t + ms(300)), (false, false));
        assert_eq!(h.update(true, *time, t + ms(500)), (false, true));
        assert_eq!(h.update(false, *time, t + ms(510)), (false, false));
    }

    /// The places of the Steamworks enums, in the order of EXboxOrigin.
    #[test]
    fn buttons_have_steams_numbers() {
        let stick = |s| {
            [
                "",
                "click",
                "dpad_north",
                "dpad_south",
                "dpad_west",
                "dpad_east",
            ]
            .map(|i| (s, i))
        };
        let mut all = ["button_a", "button_b", "button_x", "button_y"]
            .map(|i| ("button_diamond", i))
            .to_vec();
        all.extend(
            [
                "left_bumper",
                "right_bumper",
                "button_escape",
                "button_menu",
            ]
            .map(|i| ("switch", i)),
        );
        all.extend(
            ["left_trigger", "right_trigger"]
                .iter()
                .flat_map(|s| [(*s, ""), (*s, "click")]),
        );
        all.extend(stick("left_joystick"));
        all.extend(stick("right_joystick"));
        all.extend(["dpad_north", "dpad_south", "dpad_west", "dpad_east"].map(|i| ("dpad", i)));
        assert_eq!(all.len(), 28);
        for (n, (source, input)) in all.into_iter().enumerate() {
            let (t, n) = (std::ptr::null_mut(), n as i32);
            assert_eq!(origin(source, input), 114 + n, "{source} {input}");
            assert_eq!(from_xbox_origin(t, 1, n), 114 + n);
            assert_eq!(old::from_xbox_origin(t, 1, n), 92 + n);
            assert!(!origin_text(114 + n).is_empty());
        }
        assert_eq!(origin("dpad", ""), 142);
        assert_eq!(from_xbox_origin(std::ptr::null_mut(), 1, 28), 0);
    }

    #[test]
    fn analog_data_is_thirteen_bytes() {
        let mut out = [0xaa; 16];
        analog_data(std::ptr::null_mut(), out.as_mut_ptr(), 1, 1);
        assert_eq!(out[13..], [0xaa; 3]);
    }
}
