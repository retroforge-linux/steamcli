//! Steam's on-screen keyboard (ISteamUtils): a game asks for a line of text, or for a keyboard
//! that types into the game. Whoever runs the game shows it (gamehost's `keyboard`); with
//! nobody to show it the game hears "no", as from Steam outside Big Picture.

use crate::ifaces::{This, copy_out, text};
use crate::protocol::{Reply, Request, TextInput};
use crate::state::{Bytes, lock};
use crate::vt::Fp;
use std::ffi::c_char;
use std::sync::{Mutex, MutexGuard};

/// GamepadTextInputDismissed_t, FloatingGamepadTextInputDismissed_t.
const DISMISSED: i32 = 714;
const FLOATING_DISMISSED: i32 = 738;

/// The text the player last accepted, until the next request.
static ENTERED: Mutex<Option<String>> = Mutex::new(None);

fn entered() -> MutexGuard<'static, Option<String>> {
    ENTERED.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as *const () as Fp)
        };
    }
    match name {
        "ShowGamepadTextInput" => f!(show),
        "GetEnteredGamepadTextLength" => f!(length),
        "GetEnteredGamepadTextInput" => f!(read),
        "DismissGamepadTextInput" => f!(dismiss),
        "ShowFloatingGamepadTextInput" => f!(show_floating),
        "DismissFloatingGamepadTextInput" => f!(dismiss_floating),
        _ => None,
    }
}

fn ask(input: TextInput) -> bool {
    // The answer comes with Steam's other pushes.
    crate::lobby::start_events();
    matches!(
        crate::ipc::request(Request::TextInput { input }),
        Some(Reply::Ok)
    )
}

extern "C" fn show(
    t: This,
    mode: i32,
    lines: i32,
    description: *const c_char,
    max_chars: u32,
    existing: *const c_char,
) -> bool {
    // SteamUtils005 and 006 have no text to start from: nothing was passed there.
    let old = crate::vt::version_of(t).is_some_and(|(_, n)| n < 7);
    *entered() = None;
    ask(TextInput {
        password: mode == 1,
        multiline: lines == 1,
        description: unsafe { text(description) },
        max_chars,
        text: match old {
            true => String::new(),
            false => unsafe { text(existing) },
        },
        ..Default::default()
    })
}

/// EFloatingGamepadTextInputMode: one line, several, an email address, a number. The rectangle
/// is the text field in the game's window, which the keyboard keeps clear of.
extern "C" fn show_floating(_t: This, mode: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    ask(TextInput {
        floating: true,
        multiline: mode == 1,
        email: mode == 2,
        numeric: mode == 3,
        field: [x, y, w, h],
        ..Default::default()
    })
}

/// With the text's end: a game reads the text into a buffer of this size (Valve's example).
fn size(text: &Option<String>) -> u32 {
    text.as_ref().map_or(0, |t| t.len() as u32 + 1)
}

extern "C" fn length(_t: This) -> u32 {
    size(&entered())
}

extern "C" fn read(_t: This, buf: *mut c_char, len: u32) -> bool {
    match &*entered() {
        Some(t) => copy_out(t, buf, len as usize) > 0,
        None => false,
    }
}

extern "C" fn dismiss(_t: This) -> bool {
    close(false)
}

extern "C" fn dismiss_floating(_t: This) -> bool {
    close(true)
}

fn close(floating: bool) -> bool {
    matches!(
        crate::ipc::request(Request::TextInputClose { floating }),
        Some(Reply::Ok)
    )
}

/// The keyboard closed: the text, or `None` when the player cancelled.
pub fn closed(floating: bool, text: Option<String>) {
    if floating {
        lock().post(FLOATING_DISMISSED, vec![0]);
        return;
    }
    // A text ends at its first NUL, as a game reads it.
    let text = text.map(|t| t.split('\0').next().unwrap_or_default().to_string());
    let mut b = Bytes::new(12);
    b.u8(0, text.is_some().into()).u32(4, size(&text));
    *entered() = text;
    let mut g = lock();
    b.u32(8, g.app_id());
    g.post(DISMISSED, b.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyboard() {
        let t: This = std::ptr::null_mut();
        let mut buf = [0x55 as c_char; 16];
        let shown = |buf: &[c_char]| {
            unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
                .to_str()
                .unwrap()
                .to_string()
        };
        // Nobody shows a keyboard here: the game hears so.
        assert!(!show(t, 0, 0, c"Name".as_ptr(), 8, c"Bob".as_ptr()));
        assert!(!show_floating(t, 0, 1, 2, 3, 4));
        assert_eq!(length(t), 0);
        assert!(!read(t, buf.as_mut_ptr(), 16));

        let last = |id| {
            let mut g = lock();
            let at = g.queue.iter().rposition(|(i, _)| *i == id).unwrap();
            g.queue.remove(at).unwrap().1
        };
        closed(false, Some("Zoë".into()));
        let d = last(DISMISSED);
        assert_eq!((d.len(), d[0], d[4]), (12, 1, 5));
        // As Valve's example reads it: into a buffer of the length it's told.
        let n = length(t);
        assert_eq!(n, 5);
        assert!(read(t, buf.as_mut_ptr(), n));
        assert_eq!(shown(&buf), "Zoë");
        assert!(read(t, buf.as_mut_ptr(), 2));
        assert_eq!(shown(&buf), "Z");

        closed(false, None);
        assert_eq!(last(DISMISSED)[..8], [0; 8]);
        assert_eq!(length(t), 0);
        closed(true, None);
        assert_eq!(last(FLOATING_DISMISSED).len(), 1);

        // Every version that has the keyboard answers. (Here: a test of its own would share
        // the one text.)
        for n in 5..=11 {
            let version = format!("SteamUtils{n:03}");
            let (_, methods) = crate::vt::layout(&version).unwrap();
            for m in methods.iter().filter(|m| m.contains("GamepadText")) {
                assert!(crate::ifaces::imp("ISteamUtils", m).is_some(), "{n} {m}");
            }
            assert!(methods.contains(&"ShowGamepadTextInput"), "{n}");
            // 005 and 006 don't pass the last argument: what's there isn't read.
            if n < 7 {
                let bad = 8 as *const c_char;
                assert!(!show(
                    crate::vt::get(&version),
                    0,
                    0,
                    c"Name".as_ptr(),
                    8,
                    bad
                ));
            }
        }
    }
}
