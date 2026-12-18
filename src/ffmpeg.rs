//! Clip export through an external `ffmpeg.exe`.
//!
//! libVLC 3's transcoder is not frame-accurate around the start/stop points,
//! ffmpeg is: with `-ss` before `-i` and re-encoding it decodes from the
//! previous keyframe and drops everything before the start.

use std::io::{BufRead, BufReader, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Looks for ffmpeg.exe: `LEAN_FFMPEG`, next to the player, the in-app
/// download, then `PATH`
/// (which covers Chocolatey/Scoop shims) and the winget links folder.
pub fn find() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let path_dirs = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let winget = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Microsoft").join("WinGet").join("Links"));

    std::env::var_os("LEAN_FFMPEG")
        .map(PathBuf::from)
        .into_iter()
        .chain(
            exe_dir
                .into_iter()
                .chain(Some(crate::download::install_dir(&crate::download::FFMPEG)))
                .chain(path_dirs)
                .chain(winget)
                .map(|d| d.join("ffmpeg.exe")),
        )
        .find(|p| p.is_file())
}

/// The `(start, duration)` in ms to pass to ffmpeg so the clip holds exactly
/// the frames shown from `start_ms` up to (not including) `end_ms`.
///
/// Cutting exactly at arbitrary times is fragile: ffmpeg rounds timestamps to
/// the frame grid, which can drop or add a frame at either end. So snap to
/// whole frames, cut 1 ms before the first one and give the duration half a
/// frame of slack. `None` if the range holds no frame.
pub fn frame_exact_range(start_ms: i64, end_ms: i64, fps: f64) -> Option<(f64, f64)> {
    let frame = 1000.0 / fps;
    let first = (start_ms as f64 / frame - 1e-6).ceil();
    let end = (end_ms as f64 / frame - 1e-6).ceil(); // first frame not included
    let count = end - first;
    (count >= 1.0).then(|| ((first * frame - 1.0).max(0.0), (count - 0.5) * frame))
}

pub enum Status {
    /// Fraction done, 0.0..=1.0.
    Running(f32),
    Done,
    Failed(String),
}

/// A running `ffmpeg` export. Killed when dropped while still running.
pub struct Export {
    child: Child,
    /// Job object holding ffmpeg and anything it starts (package-manager
    /// shims such as Chocolatey's run the real ffmpeg as a child), so that
    /// cancelling, or the player exiting, stops all of it.
    job: HANDLE,
    duration_ms: i64,
    /// Output position in ms, from `-progress`.
    progress_ms: Arc<AtomicI64>,
    /// Last lines of ffmpeg's log, for error messages.
    log: Arc<Mutex<Vec<String>>>,
}

impl Export {
    /// Re-encodes `duration_ms` of `src` from `start_ms` on to an H.264/AAC
    /// MP4 at `dst`. See [`frame_exact_range`] for choosing the values.
    pub fn start(ffmpeg: &Path, src: &Path, dst: &Path, start_ms: f64, duration_ms: f64, crf: u32) -> Result<Self, String> {
        let secs = |ms: f64| format!("{:.3}", ms / 1000.0);
        let duration_ms = duration_ms.max(1.0) as i64;
        let mut child = Command::new(ffmpeg)
            .args(["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-y"])
            .args(["-ss", &secs(start_ms)])
            .arg("-i")
            .arg(src)
            .args(["-t", &secs(duration_ms as f64)])
            // Timestamps are kept as cut (no setpts): the first video frame
            // may start a little after 0, which keeps audio and video in sync.
            // First video and audio stream, if present; no subtitles/data.
            .args(["-map", "0:v:0?", "-map", "0:a:0?", "-sn", "-dn"])
            .args(["-c:v", "libx264", "-preset", "medium", "-crf", &crf.to_string(), "-pix_fmt", "yuv420p"])
            .args(["-c:a", "aac", "-b:a", "192k"])
            .args(["-movflags", "+faststart", "-progress", "pipe:1"])
            .arg(dst)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
        let job = kill_on_close_job();
        if !job.is_null() {
            unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
        }

        let progress_ms = Arc::new(AtomicI64::new(0));
        let stdout = child.stdout.take().expect("piped");
        let progress = progress_ms.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // `out_time_us` (named out_time_ms in older builds, but in µs too).
                let value = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="));
                if let Some(Ok(us)) = value.map(|v| v.trim().parse::<i64>()) {
                    progress.store(us / 1000, Ordering::Relaxed);
                }
            }
        });

        let log = Arc::new(Mutex::new(Vec::new()));
        let mut stderr = child.stderr.take().expect("piped");
        let log_lines = log.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            let mut log = log_lines.lock().unwrap();
            log.extend(text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned));
        });

        Ok(Self { child, job, duration_ms, progress_ms, log })
    }

    pub fn status(&mut self) -> Status {
        match self.child.try_wait() {
            Ok(None) => {
                let done = self.progress_ms.load(Ordering::Relaxed) as f32 / self.duration_ms as f32;
                Status::Running(done.clamp(0.0, 1.0))
            }
            Ok(Some(exit)) if exit.success() => Status::Done,
            Ok(Some(exit)) => {
                // Give the stderr reader a moment to collect the message.
                std::thread::sleep(std::time::Duration::from_millis(50));
                let log = self.log.lock().unwrap();
                Status::Failed(log.last().cloned().unwrap_or_else(|| format!("ffmpeg exited with {exit}")))
            }
            Err(e) => Status::Failed(e.to_string()),
        }
    }

    /// Stops a running export, including any child processes.
    pub fn cancel(mut self) {
        self.kill();
    }

    fn kill(&mut self) {
        if !self.job.is_null() {
            unsafe { TerminateJobObject(self.job, 1) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.kill();
        }
        if !self.job.is_null() {
            // KILL_ON_JOB_CLOSE: also ends a shim's child that outlived it.
            unsafe { CloseHandle(self.job) };
        }
    }
}

/// A job object that terminates its processes when the handle is closed.
fn kill_on_close_job() -> HANDLE {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return job;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        job
    }
}
