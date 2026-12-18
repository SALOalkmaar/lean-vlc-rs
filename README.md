# Lean VLC Video Player

A small, native Windows video player written in Rust. It is a plain Win32 window,
and libVLC does the decoding and rendering.

- No GUI framework: just `windows-sys`.
- No VLC SDK needed to build. `libvlc.dll` is loaded at runtime from an installed **64-bit VLC 3.x**,
  or downloaded by the player itself (see below).
- Release binary is about 400 KB.

## Build & run

```powershell
cargo build --release
.\target\release\lean-vlc-player.exe "C:\path\to\video.mp4"
```

How the player finds `libvlc.dll`, in this order:
1. The `LEAN_VLC_DIR` environment variable
2. Next to the exe (portable: copy `libvlc.dll`, `libvlccore.dll` and `plugins\` there)
3. The in-app download: `%LOCALAPPDATA%\Lean VLC Player\libvlc-3.0.24`
4. The `HKLM\SOFTWARE\VideoLAN\VLC\InstallDir` registry key
5. `%ProgramFiles%\VideoLAN\VLC`

## Missing libVLC or ffmpeg: in-app download

There is no installer. When something is missing, the player offers to download it:

- **libVLC**, at startup when no VLC is found: VLC 3.0.24 (64-bit) from videolan.org, 83 MB.
- **ffmpeg**, when you export a clip (`E`) and no ffmpeg is found: ffmpeg 9.1 essentials from
  gyan.dev, 119 MB.

The download shows its progress and can be cancelled. The version and SHA-256 of each download
are fixed in [src/download.rs](src/download.rs) and checked before anything is unpacked. Only the
needed files are unpacked (with Windows' own `tar.exe`) into `%LOCALAPPDATA%\Lean VLC Player\`,
for your account only. To remove them, delete that folder.

## Controls

The buttons show icons (Segoe Fluent Icons, or Segoe MDL2 Assets on Windows 10), with tooltips.

| Action              | Button / mouse          | Key                    |
|---------------------|-------------------------|------------------------|
| Open file           | folder icon, drag & drop | `O`                   |
| Next / previous video in the folder | right-click menu | `N` / `P`     |
| Play / pause        | play/pause icon         | `Space`                |
| Stop                | stop icon               | `S`                    |
| Seek                | seek bar                | `←` / `→` 5 s (`Ctrl` 30 s; see Settings) |
| Frame forward / back (pauses) | —             | `.` / `,`              |
| Volume              | volume slider           | `↑` / `↓`              |
| Mute                | speaker icon            | `M`                    |
| Fullscreen          | fullscreen icon, double-click the video | `F` / `F11`, `Esc` to exit |
| Settings            | gear icon, or right-click → Settings | —         |
| Theme               | Settings → Theme        | `T` (cycles)           |
| Snapshot (PNG)      | right-click → Save snapshot | `I`                |
| Clip start / end    | right-click → Set clip start/end | `[` / `]`     |
| Clear clip range    | right-click → Clear clip range | `Esc`           |
| Export clip (MP4)   | right-click → Export clip | `E`                  |

Right-click the video or the control bar to open a context menu.

**Snapshot (`I`):** saves the current frame as a lossless PNG at the video's native
resolution, for example for YouTube thumbnails. Files go to `Pictures\Lean VLC Player`
(changeable in Settings) and are named after the video and its position, for example
`TOTAL 0-03.401.png`.

**Next / previous (`N` / `P`):** opens the next or previous media file in the same folder,
in Explorer's name order (`clip 2` before `clip 10`). It stops at the first and last file.

**Frame stepping:** `.` is exact (libVLC's `next_frame`). libVLC 3 has no previous-frame
function, so `,` is a paused seek one frame back. That is best effort: VLC 3 only lands on
reference frames when paused, so a step back can jump several frames, or need a few
presses before the image changes.

## Clip export

Set the start with `[` and the end with `]` (shown as a selection on the seek bar; a missing
start or end means the beginning or the end of the video), then press `E` and choose where to
save. The clip is re-encoded to MP4 (H.264, CRF 18 by default + AAC 192 kbit/s) in the background, with the
progress next to the time. Right-click → *Cancel export* stops it.

The export uses **ffmpeg** (not libVLC: VLC 3's transcoder is not frame-exact). It is exact to the
frame: the clip holds the frames shown from the start point up to the end point. The player
finds `ffmpeg.exe` via `LEAN_FFMPEG`, next to the exe, in the in-app download folder, on `PATH`,
or in the winget links folder. If none is found, the player offers to download it.

Tip: set the points while paused and step with `.` for the right frame. Right after pausing
with Space, libVLC reports the position a few frames early.

## Theme

- **Use system setting** (default): follows Windows' app mode and changes along with it live.
- **Dark** / **Light**: fixed choice.

The choice is saved in `HKCU\Software\LeanVlcPlayer\Theme`.

## Settings

The gear icon at the bottom right (or right-click → *Settings*) opens the settings menu:

| Setting | Choices (default first) |
|---|---|
| Theme | Use system setting, Dark, Light |
| Snapshot folder | shows the current folder; *Open*, *Change...*, *Use default folder* |
| Clip export quality | High (CRF 18), Medium (CRF 23), Small file (CRF 28) |
| Seek step (`←` / `→`) | 5 s, 10 s, 30 s; `Ctrl` seeks six times as far |

It also has *Open downloads folder* (for the in-app downloads) and *About*, which shows the
player, libVLC and ffmpeg versions. Settings are saved right away in
`HKCU\Software\LeanVlcPlayer`.

## Layout

- `src/vlc.rs`: a minimal dynamic libVLC 3 binding (loading the DLL, the functions it uses, finding VLC)
- `src/main.rs`: the window, controls, shortcuts, context menu and fullscreen
- `src/theme.rs`: system/dark/light theme (title bar, controls, menus) and saving the choice
- `src/settings.rs`: the other settings (snapshot folder, export quality, seek step)
- `src/ffmpeg.rs`: finding ffmpeg and running a frame-exact clip export in the background
- `src/download.rs`: the in-app download of libVLC and ffmpeg (WinHTTP, SHA-256 check, unpacking)
- `build.rs`: embeds the manifest (Common Controls v6 and per-monitor DPI) and links `assets/app.res` (the icon)
- `assets/`: app icon (`app.ico`, an orange "VLC" variant of the Lean PDF Reader icon), `make_icon.py` to regenerate it, and `app.rc`/`app.res`
