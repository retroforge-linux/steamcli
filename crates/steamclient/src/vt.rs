//! C++ interface objects: a pointer to a vtable of function pointers, laid
//! out exactly like the MSVC-compiled Steamworks headers of each version.
//!
//! Layouts come from [`crate::tables`] and, for older SDKs,
//! [`crate::tables_old`] (method names per slot). Each slot
//! gets our implementation when there is one, otherwise a stub that returns
//! zero (false / null / invalid handle), or for methods that return a struct
//! (CSteamID…) a stub that zeroes the caller's return buffer.
//!
//! 32-bit games call methods with `thiscall`: `this` in ECX, arguments on
//! the stack, and the method pops them. Our methods are plain C functions
//! taking `this` first, so on x86 each slot gets a small generated
//! trampoline that copies the arguments, calls ours, and pops the exact
//! number of bytes recorded in [`crate::tables32`].

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

pub type Fp = *const c_void;

type Layout = (&'static str, &'static str, &'static [&'static str]);

/// Every version with its own slot list: (version, interface name, methods).
fn layouts() -> impl Iterator<Item = &'static Layout> {
    crate::tables::LAYOUTS
        .iter()
        .chain(crate::tables_old::LAYOUTS)
}

/// ISteamController before its versions were numbered (SDK 1.31–1.33,
/// 2014–15), from the SDK header. Braid's steam_api asks for it and gives
/// up on SteamAPI_Init when it is missing ("Steam is Required"). Its own
/// kind, so no ISteamInput method (other arguments) is wired to it: every
/// slot answers 0 (false, no controller).
const CONTROLLER_UNNUMBERED: &[&str] = &[
    "Init",
    "Shutdown",
    "RunFrame",
    "GetControllerState",
    "TriggerHapticPulse",
    "SetOverrideMode",
];

/// ISteamAppTicket, from the SDK header (no flat API, so not in the tables).
/// Steam's DRM wrapper (SteamStub) asks for it with GetISteamGenericInterface
/// and checks the ticket before the game starts.
const APP_TICKET: &[&str] = &["GetAppOwnershipTicketData"];

/// Interface name and slot list for a version string, falling back to the
/// nearest known version of the same interface.
pub fn layout(version: &str) -> Option<(&'static str, &'static [&'static str])> {
    if let Some(&(_, kind, methods)) = layouts().find(|(v, _, _)| *v == version) {
        return Some((kind, methods));
    }
    if version == "STEAMCONTROLLER_INTERFACE_VERSION" {
        return Some(("ISteamController (unnumbered)", CONTROLLER_UNNUMBERED));
    }
    if version == "STEAMAPPTICKET_INTERFACE_VERSION001" {
        return Some(("ISteamAppTicket", APP_TICKET));
    }
    let (prefix, num) = split_version(version);
    // Same interface, other version: newest one not newer than asked, else
    // the oldest newer one. Steam mostly appends methods between versions.
    let same: Vec<(u32, &'static str, &'static [&'static str])> = layouts()
        .filter(|(v, _, _)| split_version(v).0 == prefix)
        .map(|(v, k, m)| (split_version(v).1, *k, *m))
        .collect();
    let pick = same
        .iter()
        .filter(|(n, _, _)| *n <= num)
        .max_by_key(|(n, _, _)| *n)
        .or_else(|| same.iter().min_by_key(|(n, _, _)| *n));
    pick.map(|(_, k, m)| (*k, *m))
}

/// Stack size not known for a slot.
pub const UNKNOWN: u16 = 0xFFFF;

/// 32-bit layout: interface name and (method, bytes the method pops) per
/// slot. Versions the 32-bit tables don't have use the 64-bit slot names
/// with sizes looked up by method name.
#[cfg_attr(not(all(target_arch = "x86", windows)), allow(dead_code))]
pub fn layout32(version: &str) -> Option<(&'static str, Vec<(&'static str, u16)>)> {
    use crate::tables32::LAYOUTS32;
    if let Some(&(_, kind, methods)) = LAYOUTS32.iter().find(|(v, _, _)| *v == version) {
        return Some((kind, methods.to_vec()));
    }
    let (kind, names) = layout(version)?;
    let sizes: HashMap<&str, u16> = LAYOUTS32
        .iter()
        .filter(|(_, k, _)| *k == kind)
        .flat_map(|(_, _, m)| m.iter().copied())
        .collect();
    Some((
        kind,
        names
            .iter()
            .map(|n| {
                (
                    *n,
                    sizes
                        .get(n)
                        .copied()
                        .or_else(|| client_bytes(kind, n))
                        .or_else(|| (kind == "ISteamAppTicket").then_some(28))
                        .unwrap_or(UNKNOWN),
                )
            })
            .collect(),
    ))
}

/// ISteamClient methods by name (older versions have other slot orders).
fn client_bytes(kind: &str, name: &str) -> Option<u16> {
    if kind != "ISteamClient" {
        return None;
    }
    Some(match name {
        "GetISteamUtils" => 8,
        n if n.starts_with("GetISteam") => 12,
        "CreateSteamPipe"
        | "RunFrame"
        | "GetIPCCallCount"
        | "BShutdownIfAllPipesClosed"
        | "DestroyAllInterfaces" => 0,
        "BReleaseSteamPipe"
        | "ConnectToGlobalUser"
        | "SetWarningMessageHook"
        | "Set_SteamAPI_CCheckCallbackRegisteredInProcess"
        | "DEPRECATED_Set_SteamAPI_CPostAPIResultInProcess"
        | "DEPRECATED_Remove_SteamAPI_CPostAPIResultInProcess" => 4,
        "CreateLocalUser" | "ReleaseUser" | "SetLocalIPBinding" => 8,
        _ => return None,
    })
}

#[cfg(all(target_arch = "x86", windows))]
mod x86 {
    use super::Fp;
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualProtect(
            addr: *mut c_void,
            size: usize,
            new_protect: u32,
            old_protect: *mut u32,
        ) -> i32;
        fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        fn FlushInstructionCache(process: *mut c_void, base: *const c_void, size: usize) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        #[cfg(test)]
        fn VirtualQuery(addr: *const c_void, buf: *mut MemoryBasicInformation, len: usize)
        -> usize;
    }

    #[cfg(test)]
    #[repr(C)]
    #[derive(Default)]
    struct MemoryBasicInformation {
        base_address: usize,
        allocation_base: usize,
        allocation_protect: u32,
        region_size: usize,
        state: u32,
        protect: u32,
        ty: u32,
    }

    const MEM_COMMIT_RESERVE: u32 = 0x3000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;
    const SIZE: usize = 48;

    /// thiscall -> cdecl(this, args...) -> `ret bytes`, one per slot (W^X: RW -> RX).
    pub fn trampolines(targets: &[(Fp, u16)]) -> Vec<Fp> {
        if targets.is_empty() {
            return Vec::new();
        }
        let Some(total_size) = targets.len().checked_mul(SIZE) else {
            return targets.iter().map(|_| super::zero as Fp).collect();
        };
        let mem = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                total_size,
                MEM_COMMIT_RESERVE,
                PAGE_READWRITE,
            )
        } as *mut u8;
        if mem.is_null() {
            return targets.iter().map(|_| super::zero as Fp).collect();
        }
        let mut out = Vec::with_capacity(targets.len());
        for (i, &(target, bytes)) in targets.iter().enumerate() {
            let code = code(target as u32, bytes);
            if code.len() > SIZE {
                unsafe { VirtualFree(mem as *mut c_void, 0, MEM_RELEASE) };
                return targets.iter().map(|_| super::zero as Fp).collect();
            }
            unsafe {
                let at = mem.add(i * SIZE);
                std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len());
                out.push(at as Fp);
            }
        }
        let mut old = 0u32;
        if unsafe { VirtualProtect(mem as *mut c_void, total_size, PAGE_EXECUTE_READ, &mut old) }
            == 0
        {
            unsafe { VirtualFree(mem as *mut c_void, 0, MEM_RELEASE) };
            return targets.iter().map(|_| super::zero as Fp).collect();
        }
        unsafe { FlushInstructionCache(GetCurrentProcess(), mem as *const c_void, total_size) };
        out
    }

    fn code(target: u32, bytes: u16) -> Vec<u8> {
        let k = bytes as u32;
        let mut c = vec![0x55, 0x89, 0xE5, 0x56, 0x57, 0x51]; // push ebp; mov ebp,esp; push esi; push edi; push ecx
        c.extend_from_slice(&[0x81, 0xEC]); // sub esp, k
        c.extend_from_slice(&k.to_le_bytes());
        c.extend_from_slice(&[0x89, 0xE7, 0x8D, 0x75, 0x08, 0xB9]); // mov edi,esp; lea esi,[ebp+8]; mov ecx, k/4
        c.extend_from_slice(&(k / 4).to_le_bytes());
        c.extend_from_slice(&[0xF3, 0xA5, 0xFF, 0x75, 0xF4, 0xB8]); // rep movsd; push [ebp-12] (this); mov eax, target
        c.extend_from_slice(&target.to_le_bytes());
        c.extend_from_slice(&[0xFF, 0xD0, 0x8D, 0x65, 0xF8, 0x5F, 0x5E, 0x5D, 0xC2]); // call eax; lea esp,[ebp-8]; pop edi; pop esi; pop ebp; ret k
        c.extend_from_slice(&bytes.to_le_bytes());
        c
    }

    #[cfg(test)]
    mod tests {
        type F = unsafe extern "thiscall" fn(*mut u8, u32, u64, f32) -> u64;

        extern "C" fn sum(this: *mut u8, a: u32, b: u64, c: f32) -> u64 {
            this as u64 + a as u64 + b + c as u64
        }

        #[test]
        fn thiscall_reaches_cdecl() {
            let t = super::trampolines(&[(sum as super::Fp, 16)]);
            let f: F = unsafe { std::mem::transmute(t[0]) };
            assert_eq!(
                unsafe { f(100 as *mut u8, 1, 1 << 40, 2.0) },
                100 + 1 + (1 << 40) + 2
            );
        }

        #[test]
        fn trampoline_pages_are_rx_not_rwx() {
            let t = super::trampolines(&[(sum as super::Fp, 16)]);
            let mut mbi = super::MemoryBasicInformation::default();
            let ret = unsafe {
                super::VirtualQuery(
                    t[0] as *const super::c_void,
                    &mut mbi,
                    std::mem::size_of::<super::MemoryBasicInformation>(),
                )
            };
            assert_ne!(ret, 0);
            assert_eq!(mbi.protect, super::PAGE_EXECUTE_READ);
        }
    }
}

fn split_version(v: &str) -> (&str, u32) {
    let digits = v.len() - v.bytes().rev().take_while(|b| b.is_ascii_digit()).count();
    (&v[..digits], v[digits..].parse().unwrap_or(0))
}

#[repr(C)]
struct Object {
    vtable: *const Fp,
    /// Handed to the game's server code (SteamGameServer...()).
    server: bool,
}

/// Whether an interface pointer is the game server's own copy.
pub fn is_server(this: *const c_void) -> bool {
    !this.is_null() && unsafe { (*this.cast::<Object>()).server }
}

/// The game server's copy of an interface: same methods, but they can tell
/// it apart (networking runs under the server's identity).
pub fn get_for_server(version: &str) -> *mut c_void {
    let base = get(version);
    if base.is_null() {
        return base;
    }
    let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let key = format!("server:{version}");
    if let Some(&p) = objects.get(&key) {
        return p as *mut c_void;
    }
    let vtable = unsafe { (*base.cast::<Object>()).vtable };
    let obj = Box::leak(Box::new(Object {
        vtable,
        server: true,
    })) as *mut Object as usize;
    objects.insert(key, obj);
    obj as *mut c_void
}

static OBJECTS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The version an interface object was made for, and its number
/// ("STEAMAPPS_INTERFACE_VERSION008" -> 8): a method shared by several versions
/// whose callback changed between them asks its `this`.
pub fn version_of(this: *const c_void) -> Option<(String, u32)> {
    let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    let (v, _) = objects.iter().find(|(_, p)| **p == this as usize)?;
    let v = v.strip_prefix("server:").unwrap_or(v).to_string();
    let n = split_version(&v).1;
    Some((v, n))
}

/// Slots of an interface steamcli doesn't know (get): more than any Steam interface has (99).
#[cfg(not(all(target_arch = "x86", windows)))]
const PLACEHOLDER_SLOTS: usize = 128;

/// The interface object for a version string (built once, kept forever).
pub fn get(version: &str) -> *mut c_void {
    let mut objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&p) = objects.get(version) {
        return p as *mut c_void;
    }
    #[cfg(not(all(target_arch = "x86", windows)))]
    let slots: Vec<Fp> = match layout(version) {
        Some((kind, methods)) => {
            crate::log!("interface {version} ({kind}, {} methods)", methods.len());
            #[cfg(not(windows))]
            let methods = &itanium_order(methods)[..];
            methods
                .iter()
                .map(|m| crate::ifaces::imp(kind, m).unwrap_or_else(|| stub(kind, m)))
                .collect()
        }
        None => {
            // A placeholder rather than nothing: an old steam_api gives up on SteamAPI_Init
            // when any interface it asks for is missing (Braid: "Steam is Required"). Every
            // slot answers 0 and names itself when called (missing.rs).
            crate::log!("interface {version}: unknown, a placeholder answers 0 to all of it");
            let kind: &'static str = Box::leak(version.to_string().into_boxed_str());
            (0..PLACEHOLDER_SLOTS)
                .map(|i| crate::missing::slot(kind, &format!("slot {i}"), zero as Fp))
                .collect()
        }
    };
    #[cfg(all(target_arch = "x86", windows))]
    let slots: Vec<Fp> = match layout32(version) {
        Some((kind, methods)) => {
            crate::log!(
                "interface {version} ({kind}, {} methods, 32-bit)",
                methods.len()
            );
            let targets: Vec<(Fp, u16)> = methods
                .iter()
                .map(|(m, bytes)| match *bytes {
                    UNKNOWN => (zero as Fp, 0),
                    b => (
                        crate::ifaces::imp(kind, m).unwrap_or_else(|| stub(kind, m)),
                        b,
                    ),
                })
                .collect();
            x86::trampolines(&targets)
        }
        None => {
            crate::log!("interface {version}: unknown");
            return std::ptr::null_mut();
        }
    };
    // Spare zero slots after the known ones, for methods a newer SDK appended.
    let mut slots = slots;
    #[cfg(not(all(target_arch = "x86", windows)))]
    slots.extend(std::iter::repeat_n(zero as Fp, 64));
    #[cfg(all(target_arch = "x86", windows))]
    slots.extend(x86::trampolines(&[(zero as Fp, 0); 64]));
    let vtable = Box::leak(slots.into_boxed_slice()).as_ptr();
    let obj = Box::leak(Box::new(Object {
        vtable,
        server: false,
    })) as *mut Object as usize;
    objects.insert(version.to_string(), obj);
    obj as *mut c_void
}

/// Methods returning a struct by value get a hidden return pointer (MSVC
/// does that for every member function returning a class). Size in bytes.
fn struct_return(kind: &str, name: &str) -> Option<usize> {
    Some(match (kind, name) {
        (
            _,
            "GetSteamID"
            | "GetAppOwner"
            | "GetFriendByIndex"
            | "GetFriendByIndex_old"
            | "GetClanByIndex"
            | "GetFriendFromSourceByIndex"
            | "GetClanOwner"
            | "GetClanOfficerByIndex"
            | "GetCoplayFriend"
            | "GetChatMemberByIndex"
            | "GetLobbyByIndex"
            | "GetLobbyMemberByIndex"
            | "GetLobbyOwner"
            | "GetSessionSteamID",
        ) => 8,
        ("ISteamGameServer", "GetPublicIP") => 20,
        ("ISteamInput" | "ISteamController", "GetDigitalActionData") => 2,
        ("ISteamInput" | "ISteamController", "GetAnalogActionData") => 13,
        ("ISteamInput" | "ISteamController", "GetMotionData") => 40,
        _ => return None,
    })
}

/// The slot order of the macOS/Linux compilers (Itanium C++ ABI): the same
/// as MSVC's except that MSVC reverses overloads of one name, e.g.
/// GetStat(float) before GetStat(int32), or ISteamUGC's
/// CreateQueryAllUGCRequest(cursor) before CreateQueryAllUGCRequest(page).
/// Reverse each run of overloads back.
#[cfg_attr(windows, allow(dead_code))]
pub fn itanium_order(methods: &[&'static str]) -> Vec<&'static str> {
    let mut v = methods.to_vec();
    for run in v.chunk_by_mut(|a, b| overloaded(a) == overloaded(b)) {
        run.reverse();
    }
    v
}

/// The C++ name behind a flat API name: overloads have one name there, and
/// the flat API tells them apart by the type they take.
fn overloaded(name: &str) -> &str {
    let name = name.strip_suffix("_old").unwrap_or(name);
    if name == "GetQueryFirstUGCKeyValueTag" {
        return "GetQueryUGCKeyValueTag";
    }
    // ISteamGameStats names these itself: AddSessionAttributeInt, String, Float...
    if name.starts_with("AddSessionAttribute") {
        return name;
    }
    [
        "Float", "Int32", "Double", "Int64", "Bool", "String", "Cursor", "Page",
    ]
    .iter()
    .find_map(|ty| name.strip_suffix(ty))
    .unwrap_or(name)
}

/// A CSteamID result off Windows: a struct, so i386 returns it through the hidden pointer the
/// caller passes (and pops it, as GCC does); x86_64 and arm64 return it in a register, as a u64.
#[cfg(not(windows))]
#[repr(C)]
pub struct SteamIdRet(pub u64);

/// macOS and Linux: struct results come back by value (small ones in
/// registers, bigger ones through x8 on ARM), so the stubs return zeroes.
#[cfg(not(windows))]
fn stub(kind: &str, name: &str) -> Fp {
    #[repr(C)]
    struct Zeros<const N: usize>([u8; N]);
    extern "C" fn zeros<const N: usize>(_this: *mut c_void) -> Zeros<N> {
        Zeros([0; N])
    }
    match struct_return(kind, name) {
        Some(20) => zeros::<20> as Fp,
        Some(40) => zeros::<40> as Fp,
        Some(13) => zeros::<13> as Fp,
        Some(8) => zeros::<8> as Fp,
        Some(2) => zeros::<2> as Fp,
        _ => crate::missing::slot(kind, name, zero as Fp),
    }
}

#[cfg(windows)]
fn stub(kind: &str, name: &str) -> Fp {
    match struct_return(kind, name) {
        Some(2) => sret::<2> as Fp,
        Some(8) => sret::<8> as Fp,
        Some(13) => sret::<13> as Fp,
        Some(20) => sret::<20> as Fp,
        Some(40) => sret::<40> as Fp,
        _ => zero as Fp,
    }
}

/// Returns 0 in every register a caller could read the result from.
pub extern "C" fn zero() -> usize {
    0
}

#[cfg(windows)]
extern "C" fn sret<const N: usize>(_this: *mut c_void, ret: *mut u8) -> *mut u8 {
    if !ret.is_null() {
        unsafe { std::ptr::write_bytes(ret, 0, N) };
    }
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_know_their_version() {
        let old = get("STEAMAPPS_INTERFACE_VERSION006");
        let new = get("STEAMAPPS_INTERFACE_VERSION008");
        assert_eq!(
            version_of(old),
            Some(("STEAMAPPS_INTERFACE_VERSION006".into(), 6))
        );
        assert_eq!(version_of(new).unwrap().1, 8);
        assert_eq!(
            version_of(get_for_server("STEAMAPPS_INTERFACE_VERSION008"))
                .unwrap()
                .1,
            8
        );
        assert_eq!(version_of(std::ptr::null()), None);
        // ISteamApps 005 (SDK 1.23-1.25) borrows 007's slots: its first 18 are the same, so
        // GetInstalledDepots (005: no app id) sits where its header has it.
        let v5 = get("STEAMAPPS_INTERFACE_VERSION005");
        assert_eq!(version_of(v5).unwrap().1, 5);
        let (_, m) = layout("STEAMAPPS_INTERFACE_VERSION005").unwrap();
        assert_eq!(m.iter().position(|n| *n == "GetInstalledDepots"), Some(17));
    }

    #[test]
    fn itanium_overload_order() {
        let (_, m) = layout("STEAMUSERSTATS_INTERFACE_VERSION013").unwrap();
        let m = itanium_order(m);
        assert_eq!(
            &m[..4],
            &[
                "GetStatInt32",
                "GetStatFloat",
                "SetStatInt32",
                "SetStatFloat"
            ]
        );
        let i = m.iter().position(|n| *n == "GetGlobalStatInt64").unwrap();
        assert_eq!(m[i + 1], "GetGlobalStatDouble");
        // ISteamUGC's two CreateQueryAllUGCRequest: by page first, as the SDK declares them
        // (Cities: Skylines crashed calling it by page into the cursor one).
        let (_, m) = layout("STEAMUGC_INTERFACE_VERSION021").unwrap();
        assert_eq!(
            &m[1..3],
            &[
                "CreateQueryAllUGCRequestCursor",
                "CreateQueryAllUGCRequestPage"
            ]
        );
        let m = itanium_order(m);
        assert_eq!(
            &m[1..3],
            &[
                "CreateQueryAllUGCRequestPage",
                "CreateQueryAllUGCRequestCursor"
            ]
        );
        // Its two GetQueryUGCKeyValueTag, whose flat names differ in the middle.
        let i = m
            .iter()
            .position(|n| *n == "GetQueryUGCKeyValueTag")
            .unwrap();
        assert_eq!(m[i + 1], "GetQueryFirstUGCKeyValueTag");
        // Four overloads, all reversed.
        let (_, m) = layout("STEAMINVENTORY_INTERFACE_V003").unwrap();
        let m = itanium_order(m);
        let i = m.iter().position(|n| *n == "SetPropertyString").unwrap();
        assert_eq!(
            &m[i..i + 4],
            &[
                "SetPropertyString",
                "SetPropertyBool",
                "SetPropertyInt64",
                "SetPropertyFloat"
            ]
        );
        // Methods the SDK itself names by type are no overloads.
        let (_, m) = layout("SteamGameStats001").unwrap();
        assert_eq!(itanium_order(m), m.to_vec());
        // Nothing else moves.
        let (_, u) = layout("SteamUser023").unwrap();
        assert_eq!(itanium_order(u), u.to_vec());
    }

    #[test]
    fn finds_layouts() {
        let (kind, m) = layout("SteamUser023").unwrap();
        assert_eq!(kind, "ISteamUser");
        assert_eq!(m[2], "GetSteamID");
        // MSVC puts overloads in reverse order.
        let (_, m) = layout("STEAMUSERSTATS_INTERFACE_VERSION013").unwrap();
        assert_eq!(&m[..2], &["GetStatFloat", "GetStatInt32"]);
        // Unknown versions fall back to a neighbour of the same interface.
        assert_eq!(layout("SteamUser020").unwrap().1[2], "GetSteamID");
        assert_eq!(layout("SteamFriends015").unwrap().0, "ISteamFriends");
        assert_eq!(layout("SteamClient017").unwrap().1.len(), 37);
        // An interface steamcli doesn't know is a placeholder, not nothing (an old steam_api
        // gives up on SteamAPI_Init otherwise).
        #[cfg(not(all(target_arch = "x86", windows)))]
        assert!(!get("STEAMMADEUP_INTERFACE_VERSION001").is_null());
        // Braid's 2015 steam_api: the controller interface had no number yet.
        let (kind, slots) = layout("STEAMCONTROLLER_INTERFACE_VERSION").unwrap();
        assert_eq!((kind, slots.len()), ("ISteamController (unnumbered)", 6));
        assert!(slots.iter().all(|m| crate::ifaces::imp(kind, m).is_none()));
        assert!(layout("NotAnInterface001").is_none());
    }

    #[test]
    fn layouts_32bit() {
        // From 32-bit steam_api.dll thunks: hidden return pointer counted.
        let (kind, m) = layout32("SteamUser021").unwrap();
        assert_eq!(kind, "ISteamUser");
        assert_eq!(m[2], ("GetSteamID", 4));
        let (_, m) = layout32("SteamNetworking006").unwrap();
        assert_eq!(m[0], ("SendP2PPacket", 24));
        let (_, m) = layout32("SteamMatchMaking009").unwrap();
        assert!(m.contains(&("GetLobbyMemberByIndex", 16)));
        // A version only the 64-bit tables have: sizes by method name.
        let (_, m) = layout32("SteamUser023").unwrap();
        assert_eq!(m[1], ("BLoggedOn", 0));
        for (v, _, methods) in crate::tables32::LAYOUTS32 {
            assert!(methods.iter().all(|(_, b)| b % 4 == 0 && *b < 256), "{v}");
        }
        assert_eq!(
            layout32("SteamClient017").unwrap().1[9],
            ("GetISteamUtils", 8)
        );
        // Every ISteamClient017 slot needs its real size: a 32-bit stub that
        // pops the wrong number of bytes breaks the game's stack (Human Fall
        // Flat crashed asking for GetISteamUnifiedMessages, slot 24).
        let (_, m) = layout32("SteamClient017").unwrap();
        for (i, (name, bytes)) in m.iter().enumerate() {
            assert!(
                *bytes != UNKNOWN,
                "SteamClient017 slot {i} ({name:?}) has no size"
            );
        }
        assert_eq!(m[24], ("GetISteamUnifiedMessages", 12));
        // Old versions have their own exact layouts (not a newer one's).
        let (_, m) = layout32("SteamUser019").unwrap();
        assert_eq!(m[2], ("GetSteamID", 4));
        let (_, m) = layout32("SteamController005").unwrap();
        assert_eq!(m[12], ("GetAnalogActionData", 20));
        let (_, m) = layout32("STEAMUSERSTATS_INTERFACE_VERSION011").unwrap();
        assert_eq!(&m[1..3], &[("GetStatFloat", 8), ("GetStatInt32", 8)]);
        // A struct return counts its hidden pointer once: GetMotionData(u64).
        let (_, m) = layout32("SteamController005").unwrap();
        assert_eq!(m[21], ("GetMotionData", 12));
        let (_, m) = layout32("SteamGameServer013").unwrap();
        assert_eq!(m[0], ("InitGameServer", 24));
        assert_eq!(m[36], ("GetPublicIP", 4));
        // Every slot of every version has a name and a known size.
        for (v, _, methods) in crate::tables32::LAYOUTS32 {
            assert!(
                methods.iter().all(|(n, b)| !n.is_empty() && *b != UNKNOWN),
                "{v}"
            );
        }
    }

    #[test]
    fn old_versions_have_their_own_layout() {
        // 64-bit games on old SDKs get their exact version, not a neighbour's.
        assert_eq!(layout("SteamUser019").unwrap().1.len(), 29);
        assert_eq!(layout("SteamFriends015").unwrap().1.len(), 72);
        assert_eq!(
            layout("STEAMUGC_INTERFACE_VERSION010").unwrap().1[1],
            "CreateQueryAllUGCRequestPage"
        );
        // Slots the first tables had wrong.
        assert_eq!(
            layout("SteamInput006").unwrap().1[31],
            "TriggerVibrationExtended"
        );
        assert_eq!(
            layout("STEAMHTMLSURFACE_INTERFACE_VERSION_005").unwrap().1[27],
            "Find"
        );
        // Both bitnesses list the same methods in the same slots.
        for (v, _, names) in crate::tables::LAYOUTS {
            if let Some((_, _, m32)) = crate::tables32::LAYOUTS32.iter().find(|(x, _, _)| x == v) {
                assert_eq!(
                    names.to_vec(),
                    m32.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
                    "{v}"
                );
            }
        }
    }

    #[test]
    fn old_sdks_have_their_own_slots() {
        let at = |version: &str, slot: usize| itanium_order(layout(version).unwrap().1)[slot];
        // Batman: Arkham Asylum (SDK 1.17). SteamAPI_Init asks SteamClient011 for the screenshots;
        // with 017's slots it got RunFrame's 0 and the game closed.
        assert_eq!(at("SteamClient011", 11), "GetISteamMasterServerUpdater");
        assert_eq!(at("SteamClient011", 18), "GetISteamRemoteStorage");
        assert_eq!(at("SteamClient011", 19), "GetISteamScreenshots");
        assert_eq!(at("SteamClient011", 24), "GetISteamHTTP");
        assert!(!get("SteamMasterServerUpdater001").is_null());
        // Its other interfaces. 011's slots put ResetAllStats where 010 has FindLeaderboard.
        let stats = "STEAMUSERSTATS_INTERFACE_VERSION010";
        assert_eq!(at(stats, 19), "ResetAllStats");
        assert_eq!(at(stats, 21), "FindLeaderboard");
        assert_eq!(at("SteamFriends009", 10), "HasFriend");
        assert_eq!(at("SteamMatchMaking008", 11), "GetLobbyByIndex");
        assert_eq!(
            at("STEAMREMOTESTORAGE_INTERFACE_VERSION004", 6),
            "FileExists"
        );
        assert_eq!(at("STEAMHTTP_INTERFACE_VERSION001", 6), "DeferHTTPRequest");
        // SDK 1.47-1.52's networking: how a game asks for its connections' callbacks, and runs them.
        assert_eq!(at("SteamNetworkingUtils003", 14), "SetConfigValue");
        assert_eq!(at("SteamNetworkingSockets009", 39), "RunCallbacks");
        // A version is in one table only, and a method with other arguments has no implementation.
        for (v, kind, methods) in crate::tables_old::LAYOUTS {
            assert_eq!(layouts().filter(|(x, _, _)| x == v).count(), 1, "{v}");
            for m in methods.iter().filter(|m| m.ends_with("_old")) {
                assert!(crate::ifaces::imp(kind, m).is_none(), "{v} {m}");
            }
        }
    }

    #[test]
    fn every_layout_slot_resolves() {
        for (v, kind, methods) in layouts() {
            assert!(!methods.is_empty(), "{v}");
            for m in *methods {
                let _ = crate::ifaces::imp(kind, m).unwrap_or_else(|| stub(kind, m));
            }
        }
    }
}
