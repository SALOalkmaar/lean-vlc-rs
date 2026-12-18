//! Light/dark theming: follows the Windows app theme by default, or a fixed
//! choice that is persisted in `HKCU\Software\LeanVlcPlayer`.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{COLORREF, HWND};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{COLOR_BTNFACE, COLOR_BTNTEXT, GetSysColor};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::w;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    System,
    Dark,
    Light,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Dark, Theme::Light];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "Use system setting",
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Theme::System => "system",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    pub fn next(self) -> Theme {
        match self {
            Theme::System => Theme::Dark,
            Theme::Dark => Theme::Light,
            Theme::Light => Theme::System,
        }
    }

    pub fn is_dark(self) -> bool {
        match self {
            Theme::System => system_prefers_dark(),
            Theme::Dark => true,
            Theme::Light => false,
        }
    }

    /// Saved preference, defaulting to [`Theme::System`].
    pub fn load() -> Theme {
        let mut buf = [0u16; 32];
        let mut size = std::mem::size_of_val(&buf) as u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\LeanVlcPlayer"),
                w!("Theme"),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if rc != 0 {
            return Theme::System;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let value = String::from_utf16_lossy(&buf[..len]);
        Theme::ALL.into_iter().find(|t| t.key() == value).unwrap_or(Theme::System)
    }

    pub fn save(self) {
        let value: Vec<u16> = self.key().encode_utf16().chain(Some(0)).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                w!("Software\\LeanVlcPlayer"),
                w!("Theme"),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            );
        }
    }
}

/// `AppsUseLightTheme == 0` means the user picked dark mode for apps.
pub fn system_prefers_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = 4u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    rc == 0 && value == 0
}

/// Colors used for the control bar.
#[derive(Clone, Copy)]
pub struct Palette {
    pub background: COLORREF,
    pub text: COLORREF,
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette { background: rgb(32, 32, 32), text: rgb(230, 230, 230) }
    } else {
        unsafe {
            Palette { background: GetSysColor(COLOR_BTNFACE), text: GetSysColor(COLOR_BTNTEXT) }
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}

/// Dark/light title bar (Windows 10 20H1+ / 11).
pub fn set_title_bar(hwnd: HWND, dark: bool) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    let value: i32 = dark as i32;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&value as *const i32).cast(),
            4,
        );
    }
}

/// Dark visual style for common controls (buttons, scroll bars).
pub fn set_control_theme(hwnd: HWND, dark: bool) {
    unsafe {
        if dark {
            SetWindowTheme(hwnd, w!("DarkMode_Explorer"), std::ptr::null());
        } else {
            SetWindowTheme(hwnd, std::ptr::null(), std::ptr::null());
        }
    }
}

/// Popup menus follow the process-wide "preferred app mode". This uses the
/// (undocumented but stable since 1903) uxtheme ordinals 135/136, as
/// Explorer, Notepad++ and others do. Silently does nothing if unavailable.
pub fn set_menu_mode(dark: bool) {
    unsafe {
        let uxtheme = LoadLibraryW(w!("uxtheme.dll"));
        if uxtheme.is_null() {
            return;
        }
        let set_preferred_app_mode = GetProcAddress(uxtheme, 135 as *const u8);
        let flush_menu_themes = GetProcAddress(uxtheme, 136 as *const u8);
        if let (Some(set), Some(flush)) = (set_preferred_app_mode, flush_menu_themes) {
            // PreferredAppMode: 2 = ForceDark, 3 = ForceLight.
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(if dark { 2 } else { 3 });
            flush();
        }
    }
}
