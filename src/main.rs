//! Lean VLC Video Player — a tiny native Win32 front-end for libVLC.

#![windows_subsystem = "windows"]

mod download;
mod settings;
mod ffmpeg;
mod theme;
mod vlc;

use std::cell::{Cell, RefCell};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use windows_sys::w;

use settings::{ExportQuality, Settings};
use theme::Theme;
use vlc::{State, Vlc};

const APP_TITLE: &str = "Lean VLC Video Player";
const MAIN_CLASS: *const u16 = w!("LeanVlcMain");
const VIDEO_CLASS: *const u16 = w!("LeanVlcVideo");

const ID_OPEN: u16 = 101;
const ID_PLAY: u16 = 102;
const ID_STOP: u16 = 103;
const ID_MUTE: u16 = 104;
const ID_SEEK: u16 = 105;
const ID_VOLUME: u16 = 106;
const ID_FULLSCREEN: u16 = 110;
const ID_SNAPSHOT: u16 = 111;
const ID_SNAPSHOT_FOLDER: u16 = 112;
const ID_CLIP_START: u16 = 113;
const ID_CLIP_END: u16 = 114;
const ID_CLIP_CLEAR: u16 = 115;
const ID_EXPORT: u16 = 116;
const ID_EXPORT_CANCEL: u16 = 117;
const ID_NEXT: u16 = 118;
const ID_PREVIOUS: u16 = 119;
/// Context-menu theme items: ID_THEME + index in `Theme::ALL`.
const ID_THEME: u16 = 120;
const ID_SETTINGS: u16 = 130;
/// + index in `ExportQuality::ALL`.
const ID_EXPORT_QUALITY: u16 = 134;
/// + index in `settings::SEEK_STEPS`.
const ID_SEEK_STEP: u16 = 138;
const ID_SNAPSHOT_DIR_CHANGE: u16 = 142;
const ID_SNAPSHOT_DIR_RESET: u16 = 143;
const ID_DOWNLOADS_FOLDER: u16 = 144;
const ID_ABOUT: u16 = 145;

// Not exported by windows-sys 0.101.
const SS_LEFT: u32 = 0x0000;
const SS_CENTERIMAGE: u32 = 0x0200;
const TBM_GETPOS: u32 = WM_USER;

const TIMER_ID: usize = 1;
const SEEK_MAX: isize = 1000;
const DEFAULT_VOLUME: i32 = 80;
const WM_APP_TOGGLE_FULLSCREEN: u32 = WM_APP + 1;

// Glyphs shared by Segoe Fluent Icons (Win11) and Segoe MDL2 Assets (Win10).
const ICON_OPEN: &str = "\u{ED25}";
const ICON_PLAY: &str = "\u{E768}";
const ICON_PAUSE: &str = "\u{E769}";
const ICON_STOP: &str = "\u{E71A}";
const ICON_VOLUME: &str = "\u{E767}";
const ICON_MUTED: &str = "\u{E74F}";
const ICON_FULLSCREEN: &str = "\u{E740}";
const ICON_SETTINGS: &str = "\u{E713}";

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// Current (text color, background color, background brush). Kept outside
    /// `APP` because controls ask for colors synchronously while we are
    /// updating them from inside an `App` method.
    static COLORS: Cell<(COLORREF, COLORREF, HBRUSH)> = const { Cell::new((0, 0, null_mut())) };
}

/// Runs `f` on the app state. Returns `None` if the state is not there yet or
/// already borrowed (a re-entrant message while we are inside a handler);
/// callers then fall back to default handling.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

/// What a command/key wants the caller to do outside the app borrow.
#[derive(PartialEq)]
enum Outcome {
    Ignored,
    Handled,
    /// Show the open-file dialog (must run without holding the app borrow,
    /// since the dialog pumps messages).
    Open,
    /// Show the save dialog for a clip export (same reason).
    Export,
}

struct Fullscreen {
    placement: WINDOWPLACEMENT,
    style: isize,
}

struct App {
    hwnd: HWND,
    video: HWND,
    btn_open: HWND,
    btn_play: HWND,
    btn_stop: HWND,
    btn_mute: HWND,
    btn_fullscreen: HWND,
    btn_settings: HWND,
    tooltip: HWND,
    seek: HWND,
    time_label: HWND,
    volume: HWND,
    font: HFONT,
    icon_font: HFONT,
    dpi: u32,
    theme: Theme,
    settings: Settings,
    bg_brush: HBRUSH,

    vlc: Vlc,
    media: Option<String>,
    media_path: Option<PathBuf>,
    /// Clip range for export, in ms.
    clip_start: Option<i64>,
    clip_end: Option<i64>,
    export: Option<(ffmpeg::Export, PathBuf)>,
    seeking: bool,
    /// Time (ms) the last frame step aimed at. `time()` is not updated while
    /// frame stepping, so consecutive back steps count from here. Reset by
    /// anything else that moves the playhead.
    frame_cursor: Option<f64>,
    volume_level: i32,
    muted: bool,
    fullscreen: Option<Fullscreen>,

    // Last values pushed to the UI, to avoid needless redraws.
    shown_play_label: &'static str,
    shown_time: String,
    shown_seek: isize,
    /// Short message shown in place of the time (e.g. "Saved ...").
    status: Option<(String, Instant)>,
}

impl App {
    unsafe fn new(hwnd: HWND, hinst: HINSTANCE, vlc: Vlc) -> Self {
        unsafe {
            let child = |class: *const u16, text: &str, style: u32, id: u16| {
                CreateWindowExW(
                    0,
                    class,
                    wide(text).as_ptr(),
                    WS_CHILD | WS_VISIBLE | style,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    id as usize as HMENU,
                    hinst,
                    null(),
                )
            };
            let button = |text: &str, id: u16| child(w!("BUTTON"), text, BS_PUSHBUTTON as u32, id);
            let trackbar = |id: u16| {
                // The selection range shows the clip to export.
                child(TRACKBAR_CLASSW, "", TBS_HORZ | TBS_NOTICKS | TBS_BOTH | TBS_ENABLESELRANGE, id)
            };

            let video = child(VIDEO_CLASS, "", WS_CLIPCHILDREN, 0);
            let btn_open = button(ICON_OPEN, ID_OPEN);
            let btn_play = button(ICON_PLAY, ID_PLAY);
            let btn_stop = button(ICON_STOP, ID_STOP);
            let btn_mute = button(ICON_VOLUME, ID_MUTE);
            let btn_fullscreen = button(ICON_FULLSCREEN, ID_FULLSCREEN);
            let btn_settings = button(ICON_SETTINGS, ID_SETTINGS);

            let tooltip = CreateWindowExW(
                WS_EX_TOPMOST,
                TOOLTIPS_CLASSW,
                null(),
                WS_POPUP | TTS_ALWAYSTIP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                hwnd,
                null_mut(),
                hinst,
                null(),
            );
            for (b, tip) in [
                (btn_open, "Open (O)"),
                (btn_play, "Play / Pause (Space)"),
                (btn_stop, "Stop (S)"),
                (btn_mute, "Mute (M)"),
                (btn_fullscreen, "Fullscreen (F)"),
                (btn_settings, "Settings"),
            ] {
                let text = wide(tip);
                let mut ti: TTTOOLINFOW = std::mem::zeroed();
                ti.cbSize = size_of::<TTTOOLINFOW>() as u32;
                ti.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
                ti.hwnd = hwnd;
                ti.uId = b as usize;
                ti.lpszText = text.as_ptr() as *mut u16;
                SendMessageW(tooltip, TTM_ADDTOOLW, 0, &ti as *const _ as LPARAM);
            }
            let seek = trackbar(ID_SEEK);
            let volume = trackbar(ID_VOLUME);
            let time_label = child(w!("STATIC"), "", SS_LEFT | SS_CENTERIMAGE, 0);

            SendMessageW(seek, TBM_SETRANGEMIN, 0, 0);
            SendMessageW(seek, TBM_SETRANGEMAX, 1, SEEK_MAX);
            SendMessageW(seek, TBM_SETPAGESIZE, 0, SEEK_MAX / 20);
            SendMessageW(volume, TBM_SETRANGEMIN, 0, 0);
            SendMessageW(volume, TBM_SETRANGEMAX, 1, 100);
            SendMessageW(volume, TBM_SETPAGESIZE, 0, 10);
            SendMessageW(volume, TBM_SETPOS, 1, DEFAULT_VOLUME as isize);

            vlc.set_hwnd(video);
            vlc.set_volume(DEFAULT_VOLUME);

            let mut app = Self {
                hwnd,
                video,
                btn_open,
                btn_play,
                btn_stop,
                btn_mute,
                btn_fullscreen,
                btn_settings,
                tooltip,
                seek,
                time_label,
                volume,
                font: null_mut(),
                icon_font: null_mut(),
                dpi: 96,
                theme: Theme::load(),
                settings: Settings::load(),
                bg_brush: null_mut(),
                vlc,
                media: None,
                media_path: None,
                clip_start: None,
                clip_end: None,
                export: None,
                seeking: false,
                frame_cursor: None,
                volume_level: DEFAULT_VOLUME,
                muted: false,
                fullscreen: None,
                shown_play_label: ICON_PLAY,
                shown_time: String::new(),
                status: None,
                shown_seek: 0,
            };
            app.set_dpi(GetDpiForWindow(hwnd));
            app.apply_theme();
            app
        }
    }

    fn buttons(&self) -> [HWND; 6] {
        [self.btn_open, self.btn_play, self.btn_stop, self.btn_mute, self.btn_fullscreen, self.btn_settings]
    }

    fn controls(&self) -> [HWND; 9] {
        [
            self.btn_open,
            self.btn_play,
            self.btn_stop,
            self.btn_mute,
            self.btn_fullscreen,
            self.btn_settings,
            self.seek,
            self.time_label,
            self.volume,
        ]
    }

    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
        unsafe {
            let font = create_font(w!("Segoe UI"), scale(12, dpi));
            let icon_font = create_font(icon_font_face(), scale(16, dpi));
            SendMessageW(self.time_label, WM_SETFONT, font as WPARAM, 1);
            for b in self.buttons() {
                SendMessageW(b, WM_SETFONT, icon_font as WPARAM, 1);
            }
            for old in [self.font, self.icon_font] {
                if !old.is_null() {
                    DeleteObject(old);
                }
            }
            self.font = font;
            self.icon_font = icon_font;
        }
    }

    /// (Re)applies the current theme; also called when the system theme changes.
    fn apply_theme(&mut self) {
        let dark = self.theme.is_dark();
        let palette = theme::palette(dark);
        unsafe {
            let brush = CreateSolidBrush(palette.background);
            COLORS.set((palette.text, palette.background, brush));
            if !self.bg_brush.is_null() {
                DeleteObject(self.bg_brush);
            }
            self.bg_brush = brush;

            theme::set_title_bar(self.hwnd, dark);
            theme::set_menu_mode(dark);
            // Only buttons get the dark visual style; the static label and the
            // trackbars are colored through WM_CTLCOLORSTATIC instead.
            for b in self.buttons() {
                theme::set_control_theme(b, dark);
            }
            theme::set_control_theme(self.tooltip, dark);
            // Trackbars cache their background brush; re-setting the range
            // makes them drop the cache and ask WM_CTLCOLORSTATIC again.
            for (tb, max) in [(self.seek, SEEK_MAX), (self.volume, 100)] {
                SendMessageW(tb, TBM_SETRANGEMAX, 1, max);
            }
            RedrawWindow(
                self.hwnd,
                null(),
                null_mut(),
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            );
        }
    }

    fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        theme.save();
        self.apply_theme();
    }

    fn layout(&self) {
        unsafe {
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd, &mut rc);
            let (w, h) = (rc.right, rc.bottom);
            let bar = if self.fullscreen.is_some() { 0 } else { self.s(72) };

            MoveWindow(self.video, 0, 0, w, (h - bar).max(0), 1);
            if bar == 0 {
                return;
            }

            let top = h - bar;
            MoveWindow(self.seek, self.s(4), top + self.s(6), w - self.s(8), self.s(26), 1);

            let (y, bw, bh, gap) = (top + self.s(36), self.s(40), self.s(30), self.s(4));
            let mut x = self.s(8);
            for b in [self.btn_open, self.btn_play, self.btn_stop] {
                MoveWindow(b, x, y, bw, bh, 1);
                x += bw + gap;
            }
            let label_x = x + self.s(8);

            // Right side: [mute] [volume] [fullscreen] [settings]
            let mut x = w - self.s(8) - bw;
            MoveWindow(self.btn_settings, x, y, bw, bh, 1);
            x -= gap + bw;
            MoveWindow(self.btn_fullscreen, x, y, bw, bh, 1);
            let vol_w = self.s(120);
            x -= self.s(8) + vol_w;
            MoveWindow(self.volume, x, y, vol_w, bh, 1);
            let mute_x = x - gap - bw;
            MoveWindow(self.btn_mute, mute_x, y, bw, bh, 1);

            // The label takes the space in between (status messages can be long).
            let label_w = (mute_x - self.s(8) - label_x).max(self.s(90));
            MoveWindow(self.time_label, label_x, y, label_w, bh, 1);
        }
    }

    fn open(&mut self, path: &Path) {
        if let Err(e) = self.vlc.open(path) {
            error_box(&e);
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        set_text(self.hwnd, &format!("{name} \u{2014} {APP_TITLE}"));
        self.media = Some(name);
        self.media_path = Some(path.to_path_buf());
        self.frame_cursor = None;
        self.clip_start = None;
        self.clip_end = None;
        self.update_clip_selection();
        self.vlc.play();
        self.vlc.set_volume(self.volume_level);
        self.vlc.set_mute(self.muted);
        self.tick();
    }

    /// Opens the next (or previous) media file in the current file's folder,
    /// in Explorer's name order.
    fn open_sibling(&mut self, forward: bool) {
        let Some(current) = self.media_path.clone() else {
            return;
        };
        match sibling_media(&current, forward) {
            Some(path) => self.open(&path),
            None => self.set_status(
                if forward { "This is the last video in the folder" } else { "This is the first video in the folder" }.into(),
            ),
        }
    }

    fn toggle_play(&mut self) -> Outcome {
        if self.media.is_none() {
            return Outcome::Open;
        }
        self.frame_cursor = None;
        match self.vlc.state() {
            State::Playing => self.vlc.set_pause(true),
            State::Paused => self.vlc.set_pause(false),
            State::Opening | State::Buffering => {}
            State::Ended | State::Error => {
                // libVLC 3 needs an explicit stop before replaying.
                self.vlc.stop();
                self.vlc.play();
            }
            State::Stopped | State::NothingSpecial => self.vlc.play(),
        }
        self.tick();
        Outcome::Handled
    }

    fn stop(&mut self) {
        self.frame_cursor = None;
        self.vlc.stop();
        self.tick();
    }

    /// Steps one frame forward (`.`) or back (`,`) and leaves the player paused.
    ///
    /// Forward uses libVLC's native `next_frame`, which is exact. libVLC 3 has
    /// no previous-frame call, so backward is a paused seek of one frame
    /// duration. That is best effort: while paused, VLC 3 only lands on
    /// reference frames (it skips B-frames after a seek), so a step back can
    /// move several frames, or need a few presses before the image changes.
    fn step_frame(&mut self, forward: bool) {
        if self.media.is_none() || !matches!(self.vlc.state(), State::Playing | State::Paused) {
            return;
        }
        let frame_ms = 1000.0 / self.vlc.fps().unwrap_or(25.0) as f64;
        if forward {
            // time() lags behind and freezes while stepping: count ourselves.
            let from = self.frame_cursor.unwrap_or_else(|| self.vlc.time() as f64);
            self.vlc.next_frame();
            self.frame_cursor = Some(from + frame_ms);
        } else if self.vlc.is_seekable() {
            self.vlc.set_pause(true);
            let from = self.frame_cursor.unwrap_or_else(|| self.vlc.time() as f64);
            let target = (from - frame_ms).max(0.0);
            self.vlc.set_time(target.round() as i64);
            self.frame_cursor = Some(target);
        }
        self.tick();
    }

    fn seek_by(&mut self, delta_ms: i64) {
        self.frame_cursor = None;
        if self.media.is_none() || !self.vlc.is_seekable() {
            return;
        }
        let len = self.vlc.length();
        let mut t = (self.vlc.time() + delta_ms).max(0);
        if len > 0 {
            t = t.min(len - 1000).max(0);
        }
        self.vlc.set_time(t);
        self.tick();
    }

    fn change_volume(&mut self, delta: i32) {
        self.volume_level = (self.volume_level + delta).clamp(0, 100);
        self.vlc.set_volume(self.volume_level);
        unsafe { SendMessageW(self.volume, TBM_SETPOS, 1, self.volume_level as isize) };
    }

    fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.vlc.set_mute(self.muted);
        set_text(self.btn_mute, if self.muted { ICON_MUTED } else { ICON_VOLUME });
    }

    fn toggle_fullscreen(&mut self) {
        unsafe {
            let hwnd = self.hwnd;
            if let Some(saved) = self.fullscreen.take() {
                SetWindowLongPtrW(hwnd, GWL_STYLE, saved.style);
                SetWindowPlacement(hwnd, &saved.placement);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                for c in self.controls() {
                    ShowWindow(c, SW_SHOW);
                }
            } else {
                let mut placement: WINDOWPLACEMENT = std::mem::zeroed();
                placement.length = size_of::<WINDOWPLACEMENT>() as u32;
                GetWindowPlacement(hwnd, &mut placement);
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);

                let mut mi: MONITORINFO = std::mem::zeroed();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);

                for c in self.controls() {
                    ShowWindow(c, SW_HIDE);
                }
                self.fullscreen = Some(Fullscreen { placement, style });
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW as isize));
                let r = mi.rcMonitor;
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                SetFocus(hwnd);
            }
        }
        // WM_SIZE fired re-entrantly above and was not handled; lay out now.
        self.layout();
    }

    fn on_command(&mut self, id: u16) -> Outcome {
        let outcome = match id {
            ID_PLAY => self.toggle_play(),
            ID_STOP => {
                self.stop();
                Outcome::Handled
            }
            ID_MUTE => {
                self.toggle_mute();
                Outcome::Handled
            }
            ID_FULLSCREEN => {
                self.toggle_fullscreen();
                Outcome::Handled
            }
            ID_NEXT | ID_PREVIOUS => {
                self.open_sibling(id == ID_NEXT);
                Outcome::Handled
            }
            ID_SNAPSHOT => {
                self.snapshot();
                Outcome::Handled
            }
            ID_SNAPSHOT_FOLDER => {
                let dir = self.snapshot_folder();
                let _ = std::fs::create_dir_all(&dir);
                open_in_explorer(self.hwnd, &dir);
                Outcome::Handled
            }
            ID_DOWNLOADS_FOLDER => {
                open_in_explorer(self.hwnd, &download::data_dir());
                Outcome::Handled
            }
            ID_SNAPSHOT_DIR_RESET => {
                self.update_settings(|s| s.snapshot_dir = None);
                self.set_status("Snapshots go to the default folder again".into());
                Outcome::Handled
            }
            id if (ID_EXPORT_QUALITY..ID_EXPORT_QUALITY + ExportQuality::ALL.len() as u16).contains(&id) => {
                self.update_settings(|s| s.export_quality = ExportQuality::ALL[(id - ID_EXPORT_QUALITY) as usize]);
                Outcome::Handled
            }
            id if (ID_SEEK_STEP..ID_SEEK_STEP + settings::SEEK_STEPS.len() as u16).contains(&id) => {
                self.update_settings(|s| s.seek_step_s = settings::SEEK_STEPS[(id - ID_SEEK_STEP) as usize]);
                Outcome::Handled
            }
            ID_CLIP_START => {
                self.set_clip_point(true);
                Outcome::Handled
            }
            ID_CLIP_END => {
                self.set_clip_point(false);
                Outcome::Handled
            }
            ID_CLIP_CLEAR => {
                self.clear_clip();
                Outcome::Handled
            }
            ID_EXPORT => Outcome::Export,
            ID_EXPORT_CANCEL => {
                self.cancel_export();
                Outcome::Handled
            }
            id if (ID_THEME..ID_THEME + Theme::ALL.len() as u16).contains(&id) => {
                self.set_theme(Theme::ALL[(id - ID_THEME) as usize]);
                Outcome::Handled
            }
            _ => Outcome::Ignored,
        };
        // Keep keyboard focus off the buttons so Space doesn't "click" them.
        unsafe { SetFocus(self.hwnd) };
        outcome
    }

    /// ←/→ step from the settings; `Ctrl` seeks six times as far.
    fn seek_step_ms(&self, ctrl: bool) -> i64 {
        self.settings.seek_step_s as i64 * 1000 * if ctrl { 6 } else { 1 }
    }

    fn snapshot_folder(&self) -> PathBuf {
        self.settings.snapshot_dir.clone().unwrap_or_else(default_snapshot_dir)
    }

    fn update_settings(&mut self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        self.settings.save();
    }

    fn on_key(&mut self, vk: u16) -> Outcome {
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        match vk {
            VK_SPACE => return self.toggle_play(),
            VK_LEFT => self.seek_by(-self.seek_step_ms(ctrl)),
            VK_RIGHT => self.seek_by(self.seek_step_ms(ctrl)),
            VK_UP => self.change_volume(5),
            VK_DOWN => self.change_volume(-5),
            VK_OEM_COMMA => self.step_frame(false),
            VK_OEM_PERIOD => self.step_frame(true),
            VK_F11 => self.toggle_fullscreen(),
            VK_ESCAPE if self.fullscreen.is_some() => self.toggle_fullscreen(),
            VK_ESCAPE if self.clip_start.is_some() || self.clip_end.is_some() => self.clear_clip(),
            VK_OEM_4 => self.set_clip_point(true),
            VK_OEM_6 => self.set_clip_point(false),
            _ => match vk as u8 {
                b'F' => self.toggle_fullscreen(),
                b'M' => self.toggle_mute(),
                b'S' => self.stop(),
                b'O' => return Outcome::Open,
                b'T' => self.set_theme(self.theme.next()),
                b'I' => self.snapshot(),
                b'E' => return Outcome::Export,
                b'N' => self.open_sibling(true),
                b'P' => self.open_sibling(false),
                _ => return Outcome::Ignored,
            },
        }
        Outcome::Handled
    }

    fn on_hscroll(&mut self, ctrl: HWND, code: i32) {
        unsafe {
            if ctrl == self.volume {
                self.volume_level = SendMessageW(self.volume, TBM_GETPOS, 0, 0) as i32;
                self.vlc.set_volume(self.volume_level);
            } else if ctrl == self.seek {
                let pos = SendMessageW(self.seek, TBM_GETPOS, 0, 0);
                if code == TB_THUMBTRACK as i32 {
                    // Dragging: preview the target time, seek on release.
                    self.seeking = true;
                    let len = self.vlc.length();
                    if len > 0 {
                        self.show_time(len * pos as i64 / SEEK_MAX as i64, len, None);
                    }
                } else if code == TB_ENDTRACK as i32 {
                    self.seeking = false;
                    if self.media.is_some() && self.vlc.is_seekable() {
                        self.vlc.set_position(pos as f32 / SEEK_MAX as f32);
                        self.frame_cursor = None;
                    }
                    self.shown_seek = pos;
                }
            }
            if code == TB_ENDTRACK as i32 {
                // Hand keyboard focus back so shortcuts and focus rects behave.
                SetFocus(self.hwnd);
            }
        }
    }

    /// Current position for clip points and snapshots: the frame-step cursor
    /// when stepping (libVLC's time does not follow frame steps), else time().
    fn current_ms(&self) -> i64 {
        self.frame_cursor.map(|c| c.round() as i64).unwrap_or_else(|| self.vlc.time())
    }

    fn set_clip_point(&mut self, start: bool) {
        if self.media.is_none() || !matches!(self.vlc.state(), State::Playing | State::Paused) {
            return;
        }
        let t = self.current_ms();
        if start {
            self.clip_start = Some(t);
            if self.clip_end.is_some_and(|e| e <= t) {
                self.clip_end = None;
            }
        } else {
            self.clip_end = Some(t);
            if self.clip_start.is_some_and(|s| s >= t) {
                self.clip_start = None;
            }
        }
        self.update_clip_selection();
        let what = if start { "Clip start" } else { "Clip end" };
        self.set_status(format!("{what} {}", fmt_ms_precise(t)));
    }

    fn clear_clip(&mut self) {
        self.clip_start = None;
        self.clip_end = None;
        self.update_clip_selection();
        self.set_status("Clip range cleared".into());
    }

    /// Clip range to export: a missing start means the beginning, a missing
    /// end the end of the media. `None` if no point is set.
    fn clip_range(&self) -> Option<(i64, i64)> {
        if self.clip_start.is_none() && self.clip_end.is_none() {
            return None;
        }
        let start = self.clip_start.unwrap_or(0);
        let end = self.clip_end.unwrap_or_else(|| self.vlc.length());
        (end > start).then_some((start, end))
    }

    fn update_clip_selection(&self) {
        let len = self.vlc.length();
        unsafe {
            match self.clip_range() {
                Some((start, end)) if len > 0 => {
                    let to_pos = |ms: i64| (ms * SEEK_MAX as i64 / len) as isize;
                    SendMessageW(self.seek, TBM_SETSELSTART, 0, to_pos(start));
                    SendMessageW(self.seek, TBM_SETSELEND, 1, to_pos(end));
                }
                _ => {
                    SendMessageW(self.seek, TBM_CLEARSEL, 1, 0);
                }
            }
        }
    }

    fn set_status(&mut self, message: String) {
        self.status = Some((message, Instant::now()));
        self.shown_time.clear();
        self.tick();
    }

    /// Default file name and folder for the export save dialog. `Err(true)`
    /// when ffmpeg is missing, `Err(false)` (with a status message) when
    /// there is nothing to export.
    fn export_request(&mut self) -> Result<(String, PathBuf), bool> {
        self.export_request_inner().ok_or(false).and_then(|r| r)
    }

    fn export_request_inner(&mut self) -> Option<Result<(String, PathBuf), bool>> {
        let path = self.media_path.clone()?;
        if self.export.is_some() {
            self.set_status("An export is already running".into());
            return None;
        }
        let Some((start, end)) = self.clip_range() else {
            self.set_status("Set the clip start [ and end ] first".into());
            return None;
        };
        if ffmpeg::find().is_none() {
            return Some(Err(true));
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let stamp = |ms: i64| fmt_ms_precise(ms).replace(':', "-");
        let name = format!("{stem} {} to {}.mp4", stamp(start), stamp(end));
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Some(Ok((name, dir)))
    }

    fn start_export(&mut self, dst: PathBuf) {
        let (Some(src), Some((start, end))) = (self.media_path.clone(), self.clip_range()) else {
            return;
        };
        if self.export.is_some() {
            return;
        }
        let Some(ffmpeg) = ffmpeg::find() else { return };
        let fps = self.vlc.fps().unwrap_or(25.0) as f64;
        let Some((cut, duration)) = ffmpeg::frame_exact_range(start, end, fps) else {
            self.set_status("The clip range holds no frame".into());
            return;
        };
        let crf = self.settings.export_quality.crf();
        match ffmpeg::Export::start(&ffmpeg, &src, &dst, cut, duration, crf) {
            Ok(job) => self.export = Some((job, dst)),
            Err(e) => self.set_status(format!("Export failed: {e}")),
        }
        self.tick();
    }

    fn cancel_export(&mut self) {
        if let Some((job, dst)) = self.export.take() {
            job.cancel();
            remove_file_retrying(&dst);
            self.set_status("Export cancelled".into());
        }
    }

    /// Polls a running export; returns the progress suffix for the label.
    fn poll_export(&mut self) -> Option<String> {
        let (job, _) = self.export.as_mut()?;
        let status = job.status();
        if let ffmpeg::Status::Running(p) = status {
            return Some(format!("Exporting {:.0}%", p * 100.0));
        }
        let (_, dst) = self.export.take()?;
        let name = dst.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let message = match status {
            ffmpeg::Status::Done if std::fs::metadata(&dst).is_ok_and(|m| m.len() > 0) => {
                format!("Exported {name}")
            }
            ffmpeg::Status::Failed(e) => {
                let _ = std::fs::remove_file(&dst);
                format!("Export failed: {e}")
            }
            _ => {
                let _ = std::fs::remove_file(&dst);
                "Export failed".into()
            }
        };
        self.status = Some((message, Instant::now()));
        None
    }

    /// Periodic UI refresh from the player state.
    fn tick(&mut self) {
        let export_progress = self.poll_export();
        let state = self.vlc.state();
        let label = match state {
            State::Playing | State::Opening | State::Buffering => ICON_PAUSE,
            _ => ICON_PLAY,
        };
        if label != self.shown_play_label {
            set_text(self.btn_play, label);
            self.shown_play_label = label;
        }

        if self.seeking {
            return;
        }
        let active = self.media.is_some() && !matches!(state, State::Stopped | State::NothingSpecial);
        let len = self.vlc.length();
        let (time, pos) = if active && len > 0 {
            let p = (self.vlc.position().clamp(0.0, 1.0) * SEEK_MAX as f32) as isize;
            (self.vlc.time(), p)
        } else {
            (0, 0)
        };
        if pos != self.shown_seek {
            unsafe { SendMessageW(self.seek, TBM_SETPOS, 1, pos) };
            self.shown_seek = pos;
        }
        if self.media.is_some() {
            self.show_time(time, len, export_progress);
        }
    }

    /// Saves the current frame as JPEG (native resolution) to
    /// `Pictures\Lean VLC Player`, named after the video and its position.
    fn snapshot(&mut self) {
        let Some(media) = &self.media else { return };
        if matches!(self.vlc.state(), State::Stopped | State::NothingSpecial | State::Ended) {
            return;
        }
        let stem = Path::new(media)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "snapshot".into());
        let stamp = fmt_ms_precise(self.current_ms()).replace(':', "-");

        let dir = self.snapshot_folder();
        let result = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|()| {
            let mut path = dir.join(format!("{stem} {stamp}.png"));
            let mut n = 2;
            while path.exists() {
                path = dir.join(format!("{stem} {stamp} ({n}).png"));
                n += 1;
            }
            self.vlc.snapshot(&path).map(|()| path)
        });
        let message = match result {
            Ok(path) => format!(
                "Saved {}",
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            ),
            Err(e) => format!("Snapshot failed: {e}"),
        };
        self.status = Some((message, Instant::now()));
        self.tick();
    }

    fn show_time(&mut self, time: i64, len: i64, suffix: Option<String>) {
        let status = match &self.status {
            Some((msg, at)) if at.elapsed() < Duration::from_millis(2500) => Some(msg.clone()),
            _ => None,
        };
        let mut text = status.unwrap_or_else(|| format!("{} / {}", fmt_ms(time), fmt_ms(len)));
        if let Some(suffix) = suffix {
            text = format!("{text}   \u{00B7}   {suffix}");
        }
        if text != self.shown_time {
            set_text(self.time_label, &text);
            self.shown_time = text;
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // A running export would leave a broken file behind.
        self.cancel_export();
        unsafe {
            for font in [self.font, self.icon_font] {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
            if !self.bg_brush.is_null() {
                DeleteObject(self.bg_brush);
            }
        }
    }
}

fn main() {
    let initial_file = std::env::args_os().nth(1).map(PathBuf::from);
    // The folder picker (and shell dialogs in general) want an STA.
    unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };

    // Debug builds: LEAN_TEST_OFFER_LIBVLC forces the download offer (VLC is
    // usually installed on a dev machine).
    let force_offer = cfg!(debug_assertions) && std::env::var_os("LEAN_TEST_OFFER_LIBVLC").is_some();
    if (force_offer || !vlc::is_available()) && !download::offer(null_mut(), &download::LIBVLC) {
        std::process::exit(1);
    }
    let vlc = match Vlc::load() {
        Ok(v) => v,
        Err(e) => {
            error_box(&e);
            std::process::exit(1);
        }
    };

    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(null());
        let cursor = LoadCursorW(null_mut(), IDC_ARROW);
        let main_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_proc),
            hInstance: hinst,
            hCursor: cursor,
            // Resource 1 = assets/app.ico (linked in by build.rs).
            hIcon: LoadIconW(hinst, make_int_resource(1)),
            hIconSm: LoadImageW(
                hinst,
                make_int_resource(1),
                IMAGE_ICON,
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
                LR_DEFAULTCOLOR,
            ) as HICON,
            hbrBackground: (COLOR_BTNFACE + 1) as usize as HBRUSH,
            lpszClassName: MAIN_CLASS,
            ..std::mem::zeroed()
        };
        let video_class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(video_proc),
            hInstance: hinst,
            hCursor: cursor,
            hbrBackground: GetStockObject(BLACK_BRUSH) as HBRUSH,
            lpszClassName: VIDEO_CLASS,
            ..std::mem::zeroed()
        };
        RegisterClassExW(&main_class);
        RegisterClassExW(&video_class);

        let dpi = GetDpiForSystem();
        let hwnd = CreateWindowExW(
            0,
            MAIN_CLASS,
            wide(APP_TITLE).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(960, dpi),
            scale(600, dpi),
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            error_box("Failed to create the main window.");
            std::process::exit(1);
        }

        let app = App::new(hwnd, hinst, vlc);
        APP.with(|cell| *cell.borrow_mut() = Some(app));
        with_app(|a| {
            a.layout();
            set_text(a.time_label, &format!("libVLC {}", a.vlc.version()));
        });

        // Never draw keyboard focus rectangles on the controls.
        SendMessageW(hwnd, WM_CHANGEUISTATE, ((UISF_HIDEFOCUS << 16) | UIS_SET) as usize, 0);
        DragAcceptFiles(hwnd, 1);
        SetTimer(hwnd, TIMER_ID, 200, None);
        ShowWindow(hwnd, SW_SHOW);

        if let Some(path) = initial_file {
            with_app(|a| a.open(&path));
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            // Global shortcuts, regardless of which control has focus.
            if msg.message == WM_KEYDOWN {
                match with_app(|a| a.on_key(msg.wParam as u16)) {
                    Some(Outcome::Handled) => continue,
                    Some(Outcome::Open) => {
                        prompt_open(hwnd);
                        continue;
                    }
                    Some(Outcome::Export) => {
                        prompt_export(hwnd);
                        continue;
                    }
                    _ => {}
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Releases libVLC.
        APP.with(|cell| cell.borrow_mut().take());
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wp & 0xFFFF) as u16;
                // Menus and dialogs pump messages: run them outside the app borrow.
                match id {
                    ID_SETTINGS => {
                        show_settings_menu(hwnd);
                        return 0;
                    }
                    ID_SNAPSHOT_DIR_CHANGE => {
                        prompt_snapshot_folder(hwnd);
                        return 0;
                    }
                    ID_ABOUT => {
                        show_about(hwnd);
                        return 0;
                    }
                    _ => {}
                }
                let outcome = if id == ID_OPEN {
                    Some(Outcome::Open)
                } else {
                    with_app(|a| a.on_command(id))
                };
                match outcome {
                    Some(Outcome::Open) => {
                        prompt_open(hwnd);
                        return 0;
                    }
                    Some(Outcome::Export) => {
                        prompt_export(hwnd);
                        return 0;
                    }
                    Some(Outcome::Handled) => return 0,
                    _ => {}
                }
            }
            WM_HSCROLL if lp != 0 => {
                with_app(|a| a.on_hscroll(lp as HWND, (wp & 0xFFFF) as i32));
                return 0;
            }
            WM_TIMER if wp == TIMER_ID => {
                with_app(|a| a.tick());
                return 0;
            }
            WM_SIZE => {
                if with_app(|a| a.layout()).is_some() {
                    return 0;
                }
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd);
                mmi.ptMinTrackSize = POINT { x: scale(480, dpi), y: scale(300, dpi) };
                return 0;
            }
            WM_DROPFILES => {
                let hdrop = wp as HDROP;
                let path = dropped_file(hdrop);
                DragFinish(hdrop);
                if let Some(path) = path {
                    with_app(|a| a.open(&path));
                    SetForegroundWindow(hwnd);
                }
                return 0;
            }
            WM_APP_TOGGLE_FULLSCREEN => {
                with_app(|a| a.toggle_fullscreen());
                return 0;
            }
            WM_DPICHANGED => {
                let r = &*(lp as *const RECT);
                with_app(|a| a.set_dpi(((wp >> 16) & 0xFFFF) as u32));
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return 0;
            }
            WM_ERASEBKGND => {
                let (_, _, brush) = COLORS.get();
                if !brush.is_null() {
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    FillRect(wp as HDC, &rc, brush);
                    return 1;
                }
            }
            // Static text and trackbars ask for their colors here; buttons
            // only for the area around their rounded corners.
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let (text, background, brush) = COLORS.get();
                if !brush.is_null() {
                    SetTextColor(wp as HDC, text);
                    SetBkColor(wp as HDC, background);
                    return brush as LRESULT;
                }
            }
            WM_CONTEXTMENU => {
                show_context_menu(hwnd, lp);
                return 0;
            }
            WM_SETTINGCHANGE => {
                // Windows broadcasts "ImmersiveColorSet" when the app theme changes.
                if lp != 0 && wide_eq(lp as *const u16, "ImmersiveColorSet") {
                    with_app(|a| {
                        if a.theme == Theme::System {
                            a.apply_theme();
                        }
                    });
                }
            }
            WM_CLOSE => {
                // Stop the video output before its window goes away.
                with_app(|a| a.vlc.stop());
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Video surface. libVLC renders into a (mouse-disabled) child of this window,
/// so clicks land here.
unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_LBUTTONDBLCLK {
            PostMessageW(GetParent(hwnd), WM_APP_TOGGLE_FULLSCREEN, 0, 0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Right-click menu (on the video or the control bar). `lp` holds screen
/// coordinates, or -1 when opened from the keyboard.
fn show_context_menu(hwnd: HWND, lp: LPARAM) {
    let Some((fullscreen, has_media, has_clip, exporting)) = with_app(|a| {
        (
            a.fullscreen.is_some(),
            a.media.is_some(),
            a.clip_range().is_some(),
            a.export.is_some(),
        )
    }) else {
        return;
    };
    let enabled = |on: bool| if on { MF_ENABLED } else { MF_GRAYED };
    unsafe {
        let Some(settings) = settings_menu() else { return };
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, ID_OPEN as usize, wide("Open...\tO").as_ptr());
        AppendMenuW(menu, MF_STRING, ID_PLAY as usize, wide("Play / Pause\tSpace").as_ptr());
        AppendMenuW(menu, MF_STRING, ID_STOP as usize, wide("Stop\tS").as_ptr());
        AppendMenuW(menu, MF_STRING | enabled(has_media), ID_NEXT as usize, wide("Next video in folder\tN").as_ptr());
        AppendMenuW(menu, MF_STRING | enabled(has_media), ID_PREVIOUS as usize, wide("Previous video in folder\tP").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, ID_SNAPSHOT as usize, wide("Save snapshot (PNG)\tI").as_ptr());
        AppendMenuW(menu, MF_STRING, ID_SNAPSHOT_FOLDER as usize, wide("Open snapshots folder").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING | enabled(has_media), ID_CLIP_START as usize, wide("Set clip start\t[").as_ptr());
        AppendMenuW(menu, MF_STRING | enabled(has_media), ID_CLIP_END as usize, wide("Set clip end\t]").as_ptr());
        AppendMenuW(menu, MF_STRING | enabled(has_clip), ID_CLIP_CLEAR as usize, wide("Clear clip range\tEsc").as_ptr());
        if exporting {
            AppendMenuW(menu, MF_STRING, ID_EXPORT_CANCEL as usize, wide("Cancel export").as_ptr());
        } else {
            AppendMenuW(menu, MF_STRING | enabled(has_clip), ID_EXPORT as usize, wide("Export clip...\tE").as_ptr());
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        let fs_flags = MF_STRING | if fullscreen { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(menu, fs_flags, ID_FULLSCREEN as usize, wide("Fullscreen\tF").as_ptr());
        AppendMenuW(menu, MF_POPUP, settings as usize, wide("Settings").as_ptr());

        let (mut x, mut y) = ((lp & 0xFFFF) as i16 as i32, ((lp >> 16) & 0xFFFF) as i16 as i32);
        if x == -1 && y == -1 {
            let mut rc: RECT = std::mem::zeroed();
            GetWindowRect(hwnd, &mut rc);
            (x, y) = (rc.left + 40, rc.top + 40);
        }
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, hwnd, null());
        DestroyMenu(menu); // also destroys the submenus
        if cmd != 0 {
            // Dispatch like a button click, outside of the menu's modal loop.
            PostMessageW(hwnd, WM_COMMAND, cmd as usize, 0);
        }
    }
}

/// Adds a submenu of radio items `first_id + i` and checks `selected`.
unsafe fn radio_submenu(parent: HMENU, title: &str, first_id: u16, labels: &[&str], selected: usize) {
    unsafe {
        let sub = CreatePopupMenu();
        for (i, label) in labels.iter().enumerate() {
            AppendMenuW(sub, MF_STRING, first_id as usize + i, wide(label).as_ptr());
        }
        let first = first_id as u32;
        CheckMenuRadioItem(sub, first, first + labels.len() as u32 - 1, first + selected as u32, MF_BYCOMMAND);
        AppendMenuW(parent, MF_POPUP, sub as usize, wide(title).as_ptr());
    }
}

/// The settings menu, shared by the gear button and the context menu.
fn settings_menu() -> Option<HMENU> {
    let (theme, settings, folder) = with_app(|a| (a.theme, a.settings.clone(), a.snapshot_folder()))?;
    let pos = |found: Option<usize>| found.unwrap_or(0);
    unsafe {
        let menu = CreatePopupMenu();
        let labels: Vec<&str> = Theme::ALL.iter().map(|t| t.label()).collect();
        radio_submenu(menu, "Theme", ID_THEME, &labels, pos(Theme::ALL.iter().position(|&t| t == theme)));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());

        let folders = CreatePopupMenu();
        AppendMenuW(folders, MF_STRING | MF_GRAYED, 0, wide(&folder.to_string_lossy()).as_ptr());
        AppendMenuW(folders, MF_SEPARATOR, 0, null());
        AppendMenuW(folders, MF_STRING, ID_SNAPSHOT_FOLDER as usize, wide("Open").as_ptr());
        AppendMenuW(folders, MF_STRING, ID_SNAPSHOT_DIR_CHANGE as usize, wide("Change...").as_ptr());
        let custom = if settings.snapshot_dir.is_some() { MF_ENABLED } else { MF_GRAYED };
        AppendMenuW(folders, MF_STRING | custom, ID_SNAPSHOT_DIR_RESET as usize, wide("Use default folder").as_ptr());
        AppendMenuW(menu, MF_POPUP, folders as usize, wide("Snapshot folder").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, null());

        let labels: Vec<&str> = ExportQuality::ALL.iter().map(|q| q.label()).collect();
        let selected = pos(ExportQuality::ALL.iter().position(|&q| q == settings.export_quality));
        radio_submenu(menu, "Clip export quality", ID_EXPORT_QUALITY, &labels, selected);

        let labels: Vec<String> = settings::SEEK_STEPS.iter().map(|s| format!("{s} s (Ctrl: {} s)", s * 6)).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let selected = pos(settings::SEEK_STEPS.iter().position(|&s| s == settings.seek_step_s));
        radio_submenu(menu, "Seek step (\u{2190} / \u{2192})", ID_SEEK_STEP, &labels, selected);
        AppendMenuW(menu, MF_SEPARATOR, 0, null());

        let downloads = if download::data_dir().is_dir() { MF_ENABLED } else { MF_GRAYED };
        AppendMenuW(menu, MF_STRING | downloads, ID_DOWNLOADS_FOLDER as usize, wide("Open downloads folder").as_ptr());
        AppendMenuW(menu, MF_STRING, ID_ABOUT as usize, wide("About Lean VLC Video Player").as_ptr());
        Some(menu)
    }
}

/// Opens the settings menu above the gear button.
fn show_settings_menu(hwnd: HWND) {
    let Some(button) = with_app(|a| a.btn_settings) else { return };
    let Some(menu) = settings_menu() else { return };
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        GetWindowRect(button, &mut rc);
        let flags = TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_BOTTOMALIGN;
        let cmd = TrackPopupMenu(menu, flags, rc.right, rc.top, 0, hwnd, null());
        DestroyMenu(menu);
        if cmd != 0 {
            PostMessageW(hwnd, WM_COMMAND, cmd as usize, 0);
        }
    }
}

fn prompt_snapshot_folder(hwnd: HWND) {
    let Some(current) = with_app(|a| a.snapshot_folder()) else { return };
    if let Some(dir) = pick_folder(hwnd, "Choose the folder for snapshots", &current) {
        with_app(|a| {
            a.update_settings(|s| s.snapshot_dir = Some(dir));
            a.set_status("Snapshot folder changed".into());
        });
    }
}

/// Classic shell folder picker (with "Make New Folder"), starting at `start`.
fn pick_folder(owner: HWND, title: &str, start: &Path) -> Option<PathBuf> {
    unsafe extern "system" fn select_start(hwnd: HWND, msg: u32, _lp: LPARAM, data: LPARAM) -> i32 {
        if msg == BFFM_INITIALIZED {
            unsafe { SendMessageW(hwnd, BFFM_SETSELECTIONW, 1, data) };
        }
        0
    }
    let title = wide(title);
    let start = wide(&start.to_string_lossy());
    unsafe {
        let mut info: BROWSEINFOW = std::mem::zeroed();
        info.hwndOwner = owner;
        info.lpszTitle = title.as_ptr();
        info.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        info.lpfn = Some(select_start);
        info.lParam = start.as_ptr() as LPARAM;
        let pidl = SHBrowseForFolderW(&info);
        if pidl.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let ok = SHGetPathFromIDListEx(pidl, buf.as_mut_ptr(), buf.len() as u32, 0) != 0;
        CoTaskMemFree(pidl as *const _);
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

fn show_about(hwnd: HWND) {
    let Some(libvlc) = with_app(|a| a.vlc.version()) else { return };
    let ffmpeg = ffmpeg::find().map(|p| p.display().to_string()).unwrap_or_else(|| "not found".into());
    let text = format!(
        "Lean VLC Video Player {}\n\nlibVLC {libvlc}\nffmpeg: {ffmpeg}\n\nSettings are stored in \
         HKEY_CURRENT_USER\\Software\\LeanVlcPlayer.",
        env!("CARGO_PKG_VERSION")
    );
    let text = wide(&text);
    unsafe { MessageBoxW(hwnd, text.as_ptr(), wide(APP_TITLE).as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

fn open_in_explorer(hwnd: HWND, dir: &Path) {
    let dir = wide(&dir.to_string_lossy());
    unsafe { ShellExecuteW(hwnd, w!("open"), dir.as_ptr(), null(), null(), SW_SHOWNORMAL) };
}

/// Compares a NUL-terminated wide string with `s`.
unsafe fn wide_eq(p: *const u16, s: &str) -> bool {
    let mut i = 0;
    for c in s.encode_utf16() {
        if unsafe { *p.add(i) } != c {
            return false;
        }
        i += 1;
    }
    unsafe { *p.add(i) == 0 }
}

/// Asks where to save the clip, then starts the export.
fn prompt_export(owner: HWND) {
    let (name, dir) = match with_app(|a| a.export_request()) {
        Some(Ok(request)) => request,
        // ffmpeg missing: offer to download it, then carry on.
        Some(Err(true)) => {
            if !download::offer(owner, &download::FFMPEG) {
                return;
            }
            match with_app(|a| a.export_request()) {
                Some(Ok(request)) => request,
                _ => return,
            }
        }
        _ => return,
    };
    match save_file_dialog(owner, &name, &dir) {
        Ok(Some(path)) => {
            with_app(|a| a.start_export(path));
        }
        Ok(None) => {}
        Err(code) => {
            with_app(|a| a.set_status(format!("Save dialog failed (error {code:#x})")));
        }
    }
}

/// `Ok(None)` when the user cancels, `Err(code)` when the dialog itself fails.
fn save_file_dialog(owner: HWND, default_name: &str, dir: &Path) -> Result<Option<PathBuf>, u32> {
    let filter = wide("MP4 video (H.264/AAC)\0*.mp4\0");
    let dir = wide(&dir.to_string_lossy());
    let mut buf: Vec<u16> = default_name.encode_utf16().collect();
    buf.resize(32 * 1024, 0);
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrInitialDir = dir.as_ptr();
        ofn.lpstrDefExt = w!("mp4");
        ofn.lpstrTitle = w!("Export clip");
        ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if GetSaveFileNameW(&mut ofn) == 0 {
            return match CommDlgExtendedError() {
                0 => Ok(None),
                code => Err(code),
            };
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]))))
}

fn prompt_open(owner: HWND) {
    if let Some(path) = open_file_dialog(owner) {
        with_app(|a| a.open(&path));
    }
}

/// File types offered in the open dialog and played by next/previous.
const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts", "flv", "ogv", "3gp", "mp3",
    "flac", "wav", "ogg", "opus", "m4a", "aac",
];

fn is_media(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.iter().any(|m| m.eq_ignore_ascii_case(e)))
}

/// The media file after (or before) `current` in its folder, sorted like
/// Explorer does ("clip 2" before "clip 10"). No wrap-around.
fn sibling_media(current: &Path, forward: bool) -> Option<PathBuf> {
    let dir = current.parent()?;
    let mut files: Vec<(Vec<u16>, PathBuf)> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| is_media(p) || p == current)
        .map(|p| (wide(&p.file_name().unwrap_or_default().to_string_lossy()), p))
        .collect();
    files.sort_by(|a, b| unsafe { StrCmpLogicalW(a.0.as_ptr(), b.0.as_ptr()) }.cmp(&0));
    let name = current.file_name()?;
    let i = files.iter().position(|(_, p)| p.file_name() == Some(name))?;
    let j = if forward { i.checked_add(1)? } else { i.checked_sub(1)? };
    files.get(j).map(|(_, p)| p.clone())
}

fn open_file_dialog(owner: HWND) -> Option<PathBuf> {
    let exts: Vec<String> = MEDIA_EXTENSIONS.iter().map(|e| format!("*.{e}")).collect();
    let filter = wide(&format!("Media files\0{}\0All files (*.*)\0*.*\0", exts.join(";")));
    let mut buf = vec![0u16; 32 * 1024];
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
}

unsafe fn dropped_file(hdrop: HDROP) -> Option<PathBuf> {
    unsafe {
        if DragQueryFileW(hdrop, u32::MAX, null_mut(), 0) == 0 {
            return None;
        }
        let len = DragQueryFileW(hdrop, 0, null_mut(), 0);
        let mut buf = vec![0u16; len as usize + 1];
        let n = DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), buf.len() as u32);
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize])))
    }
}

unsafe fn create_font(face: *const u16, pixel_height: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -pixel_height,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face,
        )
    }
}

/// "Segoe Fluent Icons" when installed (Windows 11), else "Segoe MDL2 Assets".
fn icon_font_face() -> *const u16 {
    let fluent = w!("Segoe Fluent Icons");
    unsafe {
        let hdc = GetDC(null_mut());
        let font = create_font(fluent, 16);
        let old = SelectObject(hdc, font);
        let mut face = [0u16; 64];
        let len = GetTextFaceW(hdc, face.len() as i32, face.as_mut_ptr());
        SelectObject(hdc, old);
        DeleteObject(font);
        ReleaseDC(null_mut(), hdc);
        let got = String::from_utf16_lossy(&face[..(len.max(1) - 1) as usize]);
        if got == "Segoe Fluent Icons" { fluent } else { w!("Segoe MDL2 Assets") }
    }
}

/// Default snapshot folder: `<Pictures>\Lean VLC Player` (follows a
/// redirected/OneDrive Pictures folder).
fn default_snapshot_dir() -> PathBuf {
    let pictures = unsafe {
        let mut p: *mut u16 = null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_Pictures, 0, null_mut(), &mut p);
        let dir = (hr >= 0 && !p.is_null()).then(|| {
            let len = (0..).take_while(|&i| *p.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len)))
        });
        CoTaskMemFree(p as *const _);
        dir
    };
    pictures
        .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Pictures")))
        .unwrap_or_default()
        .join("Lean VLC Player")
}

/// Deletes a file that a just-killed process may still hold open.
fn remove_file_retrying(path: &Path) {
    for _ in 0..20 {
        if std::fs::remove_file(path).is_ok() || !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `MAKEINTRESOURCE`: a resource ID passed where a name pointer is expected.
fn make_int_resource(id: u16) -> *const u16 {
    std::ptr::without_provenance(id as usize)
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn set_text(hwnd: HWND, text: &str) {
    unsafe { SetWindowTextW(hwnd, wide(text).as_ptr()) };
}

fn error_box(text: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            wide(APP_TITLE).as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// Like [`fmt_ms`] with milliseconds: `1:02.345`.
fn fmt_ms_precise(ms: i64) -> String {
    format!("{}.{:03}", fmt_ms(ms), ms.max(0) % 1000)
}

fn fmt_ms(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
