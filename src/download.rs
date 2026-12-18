//! In-app download of the optional runtime parts (libVLC, ffmpeg).
//!
//! Downloads a pinned release over HTTPS (WinHTTP), checks its SHA-256 (CNG)
//! while downloading, and unpacks only the needed files with Windows' own
//! `tar.exe` into `%LOCALAPPDATA%\Lean VLC Player\<package dir>`, where the
//! player looks for them. Nothing is installed system-wide.

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW, SendMessageW};
use windows_sys::core::HRESULT;

/// A downloadable runtime part.
pub struct Package {
    pub name: &'static str,
    /// What it is for, shown when offering the download.
    pub purpose: &'static str,
    pub source: &'static str,
    host: &'static str,
    path: &'static str,
    size: u64,
    sha256: &'static str,
    /// Folder under the data dir.
    dir: &'static str,
    /// Archive members to unpack, and how many leading folders to drop.
    members: &'static [&'static str],
    strip_components: u32,
    /// File that proves the package is installed.
    marker: &'static str,
}

pub static LIBVLC: Package = Package {
    name: "libVLC (VLC 3.0.24)",
    purpose: "Lean VLC Video Player plays video with libVLC, which was not found on this PC.",
    source: "videolan.org",
    host: "download.videolan.org",
    path: "/pub/videolan/vlc/3.0.24/win64/vlc-3.0.24-win64.zip",
    size: 82_765_861,
    sha256: "fcf30850371ad10c9373cc4f0f4501e7dee49e3e9ae9f20c72fb2661a1ca6323",
    dir: "libvlc-3.0.24",
    members: &["vlc-3.0.24/libvlc.dll", "vlc-3.0.24/libvlccore.dll", "vlc-3.0.24/plugins"],
    strip_components: 1,
    marker: "libvlc.dll",
};

pub static FFMPEG: Package = Package {
    name: "ffmpeg 9.1",
    purpose: "Exporting clips uses ffmpeg, which was not found on this PC.",
    source: "gyan.dev",
    host: "www.gyan.dev",
    path: "/ffmpeg/builds/packages/ffmpeg-9.1-essentials_build.zip",
    size: 119_467_219,
    sha256: "b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd",
    dir: "ffmpeg-9.1",
    members: &["ffmpeg-9.1-essentials_build/bin/ffmpeg.exe"],
    strip_components: 2,
    marker: "ffmpeg.exe",
};

/// `%LOCALAPPDATA%\Lean VLC Player`
pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Lean VLC Player")
}

/// Where the package is (or would be) unpacked.
pub fn install_dir(pkg: &Package) -> PathBuf {
    data_dir().join(pkg.dir)
}

/// Asks whether to download `pkg`, then downloads it with a progress
/// dialog. Returns true once it is installed.
pub fn offer(owner: HWND, pkg: &'static Package) -> bool {
    let question = format!(
        "{}\n\nDownload {} from {} now? ({} MB)\n\nIt is saved for your account only, in:\n{}",
        pkg.purpose,
        pkg.name,
        pkg.source,
        pkg.size / 1_000_000,
        install_dir(pkg).display()
    );
    if message(owner, &question, MB_YESNO | MB_ICONQUESTION) != IDYES {
        return false;
    }
    match run_with_progress(owner, pkg) {
        Ok(()) => true,
        Err(e) if e == CANCELLED => false,
        Err(e) => {
            message(owner, &format!("Downloading {} failed:\n\n{e}", pkg.name), 0x10 /* MB_ICONERROR */);
            false
        }
    }
}

const CANCELLED: &str = "cancelled";

fn message(owner: HWND, text: &str, flags: u32) -> i32 {
    let text = wide(text);
    unsafe { MessageBoxW(owner, text.as_ptr(), wide("Lean VLC Video Player").as_ptr(), flags) }
}

// ---------------------------------------------------------------------------
// Worker

#[derive(Default)]
struct Job {
    received: AtomicU64,
    total: AtomicU64,
    /// 0 = downloading, 1 = unpacking.
    phase: AtomicU8,
    cancel: AtomicBool,
    result: Mutex<Option<Result<(), String>>>,
}

fn install(pkg: &Package, job: &Job) -> Result<(), String> {
    let dest = install_dir(pkg);
    let parent = data_dir();
    std::fs::create_dir_all(&parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let zip = parent.join(format!("{}.zip.part", pkg.dir));

    let result = download_verified(pkg, &zip, job).and_then(|()| {
        job.phase.store(1, Ordering::Relaxed);
        unpack(pkg, &zip, &dest)
    });
    let _ = std::fs::remove_file(&zip);
    result
}

fn download_verified(pkg: &Package, file: &Path, job: &Job) -> Result<(), String> {
    #[cfg(debug_assertions)]
    if let Some((url, sha)) = debug_override(pkg) {
        return download_url(&url, file, &sha, job);
    }
    job.total.store(pkg.size, Ordering::Relaxed);
    download(pkg.host, INTERNET_DEFAULT_HTTPS_PORT, true, pkg.path, file, pkg.sha256, job)
}

/// Debug builds only: `LEAN_TEST_<DIR>_URL` / `_SHA256` (DIR upper-cased,
/// e.g. `LEAN_TEST_FFMPEG-9.1_URL`) point a package at a local test server.
#[cfg(debug_assertions)]
fn debug_override(pkg: &Package) -> Option<(String, String)> {
    let key = pkg.dir.to_uppercase();
    let url = std::env::var(format!("LEAN_TEST_{key}_URL")).ok()?;
    let sha = std::env::var(format!("LEAN_TEST_{key}_SHA256")).ok()?;
    Some((url, sha))
}

#[cfg(debug_assertions)]
fn download_url(url: &str, file: &Path, sha: &str, job: &Job) -> Result<(), String> {
    let (secure, rest) = match url.split_once("://") {
        Some(("https", r)) => (true, r),
        Some(("http", r)) => (false, r),
        _ => return Err(format!("unsupported url {url}")),
    };
    let (authority, path) = rest.split_once('/').map(|(a, p)| (a, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| "bad port".to_string())?),
        None => (authority, if secure { 443 } else { 80 }),
    };
    // `download` takes 'static strs; leaking a test URL once is fine.
    let host: &'static str = Box::leak(host.to_string().into_boxed_str());
    let path: &'static str = Box::leak(path.into_boxed_str());
    download(host, port, secure, path, file, sha, job)
}

/// GETs `https://host/path` into `file`, hashing on the fly.
fn download(host: &str, port: u16, secure: bool, path: &str, file: &Path, sha256: &str, job: &Job) -> Result<(), String> {
    let mut out = std::fs::File::create(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut hasher = Sha256::new()?;
    unsafe {
        let session = Handle(WinHttpOpen(
            wide("LeanVlcPlayer/0.1").as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ));
        let connect = Handle(WinHttpConnect(session.0, wide(host).as_ptr(), port, 0));
        let request = Handle(WinHttpOpenRequest(
            connect.0,
            wide("GET").as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            if secure { WINHTTP_FLAG_SECURE } else { 0 },
        ));
        if request.0.is_null()
            || WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0
        {
            return Err(format!("could not reach {host} (error {})", std::io::Error::last_os_error()));
        }

        let status = query_number(request.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if status != 200 {
            return Err(format!("{host} answered HTTP {status}"));
        }
        if let Some(len) = query_number(request.0, WINHTTP_QUERY_CONTENT_LENGTH) {
            job.total.store(len as u64, Ordering::Relaxed);
        }

        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if job.cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            let mut read = 0u32;
            if WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read) == 0 {
                return Err(format!("download interrupted ({})", std::io::Error::last_os_error()));
            }
            if read == 0 {
                break;
            }
            let chunk = &buf[..read as usize];
            out.write_all(chunk).map_err(|e| e.to_string())?;
            hasher.update(chunk)?;
            job.received.fetch_add(read as u64, Ordering::Relaxed);
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    let got = hasher.finish()?;
    if !got.eq_ignore_ascii_case(sha256) {
        return Err("the download is damaged or was altered (SHA-256 does not match)".into());
    }
    Ok(())
}

unsafe fn query_number(request: *mut c_void, what: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            what | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut value as *mut u32).cast(),
            &mut size,
            null_mut(),
        )
    };
    (ok != 0).then_some(value)
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

struct Sha256(*mut c_void);

impl Sha256 {
    fn new() -> Result<Self, String> {
        let mut h = null_mut();
        let rc = unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, null_mut(), 0, null(), 0, 0) };
        if rc != 0 { Err(format!("SHA-256 unavailable ({rc:#x})")) } else { Ok(Self(h)) }
    }

    fn update(&mut self, data: &[u8]) -> Result<(), String> {
        let rc = unsafe { BCryptHashData(self.0, data.as_ptr(), data.len() as u32, 0) };
        if rc != 0 { Err(format!("hashing failed ({rc:#x})")) } else { Ok(()) }
    }

    fn finish(self) -> Result<String, String> {
        let mut digest = [0u8; 32];
        let rc = unsafe { BCryptFinishHash(self.0, digest.as_mut_ptr(), 32, 0) };
        if rc != 0 {
            return Err(format!("hashing failed ({rc:#x})"));
        }
        Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl Drop for Sha256 {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}

/// Unpacks the package's members with Windows' bsdtar (which reads zip) into
/// a temporary folder, then moves that into place.
fn unpack(pkg: &Package, zip: &Path, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("unpacking");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;

    let tar = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\tar.exe"));
    let output = std::process::Command::new(tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(&tmp)
        .arg(format!("--strip-components={}", pkg.strip_components))
        .args(pkg.members)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("cannot run tar.exe: {e}"))?;
    if !output.status.success() || !tmp.join(pkg.marker).is_file() {
        let _ = std::fs::remove_dir_all(&tmp);
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("unpacking failed: {}", err.trim()));
    }

    let _ = std::fs::remove_dir_all(dest);
    std::fs::rename(&tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))
}

// ---------------------------------------------------------------------------
// Progress dialog

const TIMER_TEXT_CAP: usize = 128;

/// Runs [`install`] on a worker thread behind a TaskDialog with a progress
/// bar and a Cancel button.
fn run_with_progress(owner: HWND, pkg: &'static Package) -> Result<(), String> {
    let job = Arc::new(Job::default());
    let worker = {
        let job = job.clone();
        std::thread::spawn(move || {
            let result = install(pkg, &job);
            *job.result.lock().unwrap() = Some(result);
        })
    };

    let title = wide("Lean VLC Video Player");
    let instruction = wide(&format!("Downloading {}", pkg.name));
    let content = wide(&format!("From {}", pkg.source));
    unsafe {
        let mut config: TASKDIALOGCONFIG = std::mem::zeroed();
        config.cbSize = size_of::<TASKDIALOGCONFIG>() as u32;
        config.hwndParent = owner;
        config.dwFlags = TDF_SHOW_PROGRESS_BAR | TDF_CALLBACK_TIMER | TDF_POSITION_RELATIVE_TO_WINDOW;
        config.dwCommonButtons = TDCBF_CANCEL_BUTTON;
        config.pszWindowTitle = title.as_ptr();
        config.pszMainInstruction = instruction.as_ptr();
        config.pszContent = content.as_ptr();
        config.pfCallback = Some(progress_callback);
        config.lpCallbackData = Arc::as_ptr(&job) as isize;
        config.cxWidth = 220;
        TaskDialogIndirect(&config, null_mut(), null_mut(), null_mut());
    }

    // Closed by Cancel or by the callback once the job finished.
    if job.result.lock().unwrap().is_none() {
        job.cancel.store(true, Ordering::Relaxed);
    }
    let _ = worker.join();
    job.result.lock().unwrap().take().unwrap_or_else(|| Err(CANCELLED.into()))
}

unsafe extern "system" fn progress_callback(hwnd: HWND, msg: u32, wp: WPARAM, _lp: LPARAM, data: isize) -> HRESULT {
    let job = unsafe { &*(data as *const Job) };
    match msg as i32 {
        TDN_TIMER => {
            if job.result.lock().unwrap().is_some() {
                // Done (or failed): close the dialog.
                unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDCANCEL as WPARAM, 0) };
                return 0;
            }
            let (received, total) = (job.received.load(Ordering::Relaxed), job.total.load(Ordering::Relaxed).max(1));
            let text = if job.phase.load(Ordering::Relaxed) == 1 {
                unsafe { SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_POS as u32, 100, 0) };
                "Unpacking...".to_string()
            } else {
                let pct = (received * 100 / total) as usize;
                unsafe { SendMessageW(hwnd, TDM_SET_PROGRESS_BAR_POS as u32, pct, 0) };
                format!("{} of {} MB", received / 1_000_000, total / 1_000_000)
            };
            let mut text = wide(&text);
            text.truncate(TIMER_TEXT_CAP);
            text.push(0);
            unsafe { SendMessageW(hwnd, TDM_SET_ELEMENT_TEXT as u32, TDE_CONTENT as WPARAM, text.as_ptr() as LPARAM) };
        }
        TDN_BUTTON_CLICKED if wp == IDCANCEL as WPARAM => {
            job.cancel.store(true, Ordering::Relaxed);
        }
        _ => {}
    }
    0
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
