//! Persisted user settings in `HKCU\Software\LeanVlcPlayer` (the theme has
//! its own value, see [`crate::theme::Theme`]).

use std::path::PathBuf;
use std::ptr::null_mut;

use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::w;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportQuality {
    High,
    Medium,
    Small,
}

impl ExportQuality {
    pub const ALL: [ExportQuality; 3] = [ExportQuality::High, ExportQuality::Medium, ExportQuality::Small];

    pub fn label(self) -> &'static str {
        match self {
            ExportQuality::High => "High (CRF 18)",
            ExportQuality::Medium => "Medium (CRF 23)",
            ExportQuality::Small => "Small file (CRF 28)",
        }
    }

    /// x264 constant rate factor.
    pub fn crf(self) -> u32 {
        match self {
            ExportQuality::High => 18,
            ExportQuality::Medium => 23,
            ExportQuality::Small => 28,
        }
    }
}

/// Seek steps for ←/→ in seconds; `Ctrl` seeks six times as far.
pub const SEEK_STEPS: [u32; 3] = [5, 10, 30];

#[derive(Clone, Debug)]
pub struct Settings {
    /// `None`: the default, `<Pictures>\Lean VLC Player`.
    pub snapshot_dir: Option<PathBuf>,
    pub export_quality: ExportQuality,
    pub seek_step_s: u32,
}

impl Settings {
    pub fn load() -> Settings {
        let export_quality = match get("ExportQuality").as_deref() {
            Some("medium") => ExportQuality::Medium,
            Some("small") => ExportQuality::Small,
            _ => ExportQuality::High,
        };
        let seek_step_s = get("SeekStep")
            .and_then(|s| s.parse().ok())
            .filter(|s| SEEK_STEPS.contains(s))
            .unwrap_or(SEEK_STEPS[0]);
        let snapshot_dir = get("SnapshotFolder").filter(|s| !s.is_empty()).map(PathBuf::from);
        Settings { snapshot_dir, export_quality, seek_step_s }
    }

    pub fn save(&self) {
        set(
            "ExportQuality",
            match self.export_quality {
                ExportQuality::High => "high",
                ExportQuality::Medium => "medium",
                ExportQuality::Small => "small",
            },
        );
        set("SeekStep", &self.seek_step_s.to_string());
        match &self.snapshot_dir {
            Some(dir) => set("SnapshotFolder", &dir.to_string_lossy()),
            None => unsafe {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, w!("Software\\LeanVlcPlayer"), w!("SnapshotFolder"));
            },
        }
    }
}

fn get(name: &str) -> Option<String> {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\LeanVlcPlayer"),
            name.as_ptr(),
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
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn set(name: &str, value: &str) {
    let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let value: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!("Software\\LeanVlcPlayer"),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        );
    }
}
