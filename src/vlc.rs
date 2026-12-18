//! Minimal libVLC 3.x binding.
//!
//! `libvlc.dll` is loaded at runtime from an existing VLC installation, so no
//! VLC SDK / import library is needed to build. Only the handful of functions
//! the player actually uses are resolved.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{GetLastError, HMODULE, HWND};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::w;

type Ptr = *mut c_void;

macro_rules! vlc_api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            unsafe fn load(lib: HMODULE) -> Result<Self, String> {
                Ok(Self {
                    $($name: {
                        let sym = concat!(stringify!($name), "\0");
                        match unsafe { GetProcAddress(lib, sym.as_ptr()) } {
                            Some(f) => unsafe {
                                std::mem::transmute::<
                                    unsafe extern "system" fn() -> isize,
                                    unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                                >(f)
                            },
                            None => return Err(format!(
                                "libvlc.dll does not export {}; VLC 3.x is required.",
                                stringify!($name)
                            )),
                        }
                    },)*
                })
            }
        }
    };
}

vlc_api! {
    libvlc_new: fn(c_int, *const *const c_char) -> Ptr;
    libvlc_release: fn(Ptr);
    libvlc_get_version: fn() -> *const c_char;
    libvlc_media_new_path: fn(Ptr, *const c_char) -> Ptr;
    libvlc_media_release: fn(Ptr);
    libvlc_media_player_new: fn(Ptr) -> Ptr;
    libvlc_media_player_release: fn(Ptr);
    libvlc_media_player_set_media: fn(Ptr, Ptr);
    libvlc_media_player_set_hwnd: fn(Ptr, Ptr);
    libvlc_media_player_play: fn(Ptr) -> c_int;
    libvlc_media_player_set_pause: fn(Ptr, c_int);
    libvlc_media_player_stop: fn(Ptr);
    libvlc_media_player_get_state: fn(Ptr) -> c_int;
    libvlc_media_player_get_length: fn(Ptr) -> i64;
    libvlc_media_player_get_time: fn(Ptr) -> i64;
    libvlc_media_player_set_time: fn(Ptr, i64);
    libvlc_media_player_get_position: fn(Ptr) -> f32;
    libvlc_media_player_set_position: fn(Ptr, f32);
    libvlc_media_player_is_seekable: fn(Ptr) -> c_int;
    libvlc_media_player_get_fps: fn(Ptr) -> f32;
    libvlc_media_player_next_frame: fn(Ptr);
    libvlc_video_take_snapshot: fn(Ptr, c_uint, *const c_char, c_uint, c_uint) -> c_int;
    libvlc_audio_set_volume: fn(Ptr, c_int) -> c_int;
    libvlc_audio_set_mute: fn(Ptr, c_int);
    libvlc_video_set_mouse_input: fn(Ptr, c_uint);
    libvlc_video_set_key_input: fn(Ptr, c_uint);
}

/// `libvlc_state_t`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NothingSpecial,
    Opening,
    Buffering,
    Playing,
    Paused,
    Stopped,
    Ended,
    Error,
}

impl State {
    fn from_raw(v: c_int) -> Self {
        match v {
            1 => Self::Opening,
            2 => Self::Buffering,
            3 => Self::Playing,
            4 => Self::Paused,
            5 => Self::Stopped,
            6 => Self::Ended,
            7 => Self::Error,
            _ => Self::NothingSpecial,
        }
    }
}

/// Whether a libVLC to load can be found at all (see [`Vlc::load`]).
pub fn is_available() -> bool {
    find_vlc_dir().is_some()
}

/// One libVLC instance with one media player.
pub struct Vlc {
    api: Api,
    instance: Ptr,
    player: Ptr,
}

impl Vlc {
    pub fn load() -> Result<Self, String> {
        let dir = find_vlc_dir().ok_or_else(|| {
            "Could not find a VLC installation (libvlc.dll).\n\n\
             Install 64-bit VLC 3.x, or set LEAN_VLC_DIR to the folder containing libvlc.dll."
                .to_string()
        })?;
        let dll: Vec<u16> = dir
            .join("libvlc.dll")
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();

        unsafe {
            // DLL_LOAD_DIR makes libvlccore.dll next to libvlc.dll resolvable.
            let lib = LoadLibraryExW(
                dll.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            );
            if lib.is_null() {
                let err = GetLastError();
                let hint = if err == 193 {
                    " (architecture mismatch: this player is 64-bit, install 64-bit VLC)"
                } else {
                    ""
                };
                return Err(format!(
                    "Failed to load {}\\libvlc.dll: error {err}{hint}",
                    dir.display()
                ));
            }
            let api = Api::load(lib)?;

            let args = [
                c"--no-video-title-show",
                c"--quiet",
                c"--no-snapshot-preview",
            ];
            let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
            let instance = (api.libvlc_new)(argv.len() as c_int, argv.as_ptr());
            if instance.is_null() {
                return Err("libvlc_new failed (are the VLC plugins present?)".into());
            }
            let player = (api.libvlc_media_player_new)(instance);
            if player.is_null() {
                (api.libvlc_release)(instance);
                return Err("libvlc_media_player_new failed".into());
            }
            // Let mouse/keyboard events fall through to our own windows.
            (api.libvlc_video_set_mouse_input)(player, 0);
            (api.libvlc_video_set_key_input)(player, 0);

            Ok(Self { api, instance, player })
        }
    }

    pub fn version(&self) -> String {
        unsafe { CStr::from_ptr((self.api.libvlc_get_version)()) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn set_hwnd(&self, hwnd: HWND) {
        unsafe { (self.api.libvlc_media_player_set_hwnd)(self.player, hwnd as Ptr) }
    }

    /// Loads `path` into the player (does not start playback).
    pub fn open(&self, path: &Path) -> Result<(), String> {
        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "invalid path".to_string())?;
        unsafe {
            self.stop();
            let media = (self.api.libvlc_media_new_path)(self.instance, c_path.as_ptr());
            if media.is_null() {
                return Err(format!("Cannot open {}", path.display()));
            }
            (self.api.libvlc_media_player_set_media)(self.player, media);
            (self.api.libvlc_media_release)(media); // the player keeps its own reference
        }
        Ok(())
    }

    pub fn play(&self) {
        unsafe { (self.api.libvlc_media_player_play)(self.player) };
    }

    pub fn set_pause(&self, pause: bool) {
        unsafe { (self.api.libvlc_media_player_set_pause)(self.player, pause as c_int) }
    }

    pub fn stop(&self) {
        unsafe { (self.api.libvlc_media_player_stop)(self.player) }
    }

    pub fn state(&self) -> State {
        State::from_raw(unsafe { (self.api.libvlc_media_player_get_state)(self.player) })
    }

    /// Media length in ms (0 or -1 when unknown).
    pub fn length(&self) -> i64 {
        unsafe { (self.api.libvlc_media_player_get_length)(self.player) }
    }

    /// Current time in ms.
    pub fn time(&self) -> i64 {
        unsafe { (self.api.libvlc_media_player_get_time)(self.player) }
    }

    pub fn set_time(&self, ms: i64) {
        unsafe { (self.api.libvlc_media_player_set_time)(self.player, ms) }
    }

    /// Position in 0.0..=1.0.
    pub fn position(&self) -> f32 {
        unsafe { (self.api.libvlc_media_player_get_position)(self.player) }
    }

    pub fn set_position(&self, pos: f32) {
        unsafe { (self.api.libvlc_media_player_set_position)(self.player, pos) }
    }

    pub fn is_seekable(&self) -> bool {
        unsafe { (self.api.libvlc_media_player_is_seekable)(self.player) != 0 }
    }

    /// Shows the next video frame and leaves the player paused.
    pub fn next_frame(&self) {
        unsafe { (self.api.libvlc_media_player_next_frame)(self.player) }
    }

    /// Saves the current video frame at its native resolution. libVLC 3
    /// always writes PNG here, whatever the extension or options say.
    pub fn snapshot(&self, path: &Path) -> Result<(), String> {
        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| "invalid path".to_string())?;
        let rc = unsafe {
            (self.api.libvlc_video_take_snapshot)(self.player, 0, c_path.as_ptr(), 0, 0)
        };
        if rc == 0 { Ok(()) } else { Err("no video frame to capture".into()) }
    }

    /// Frames per second of the current video, if known.
    pub fn fps(&self) -> Option<f32> {
        let fps = unsafe { (self.api.libvlc_media_player_get_fps)(self.player) };
        (fps.is_finite() && fps > 0.0).then_some(fps)
    }

    /// Volume in percent (0..=100).
    pub fn set_volume(&self, volume: i32) {
        unsafe { (self.api.libvlc_audio_set_volume)(self.player, volume) };
    }

    pub fn set_mute(&self, mute: bool) {
        unsafe { (self.api.libvlc_audio_set_mute)(self.player, mute as c_int) }
    }
}

impl Drop for Vlc {
    fn drop(&mut self) {
        unsafe {
            (self.api.libvlc_media_player_stop)(self.player);
            (self.api.libvlc_media_player_release)(self.player);
            (self.api.libvlc_release)(self.instance);
        }
    }
}

/// Looks for libvlc.dll: `LEAN_VLC_DIR`, next to the executable (portable
/// bundle), the in-app download, the VLC registry key, then the default
/// Program Files location.
fn find_vlc_dir() -> Option<PathBuf> {
    let has_dll = |d: &Path| d.join("libvlc.dll").is_file();

    let candidates = std::env::var_os("LEAN_VLC_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain(std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)))
        .chain(Some(crate::download::install_dir(&crate::download::LIBVLC)))
        .chain(registry_install_dir())
        .chain(
            ["ProgramW6432", "ProgramFiles"]
                .iter()
                .filter_map(std::env::var_os)
                .map(|p| PathBuf::from(p).join("VideoLAN").join("VLC")),
        );

    candidates.into_iter().find(|d| has_dll(d))
}

fn registry_install_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\VideoLAN\\VLC"),
            w!("InstallDir"),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}
