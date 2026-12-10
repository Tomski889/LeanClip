# LeanClip

A tiny instant-replay clipper for Windows 10/11, written in Rust. It sits in the tray, keeps the last N
seconds of your game in memory, and saves them as an MP4 when you press a hotkey (like ShadowPlay's
Instant Replay). It's built to cost as little RAM, CPU and GPU as possible so your in-game FPS stays up.

## Download

1. Get **LeanClip.exe** from the [latest release](https://github.com/Tomski889/LeanClip/releases/latest).
2. Put it anywhere (for example a `LeanClip` folder in Documents) and double-click it. Nothing to install.
3. Windows may say **"Windows protected your PC"**, because the app isn't signed with a paid certificate.
   Click **More info**, then **Run anyway**. You only have to do this once.
4. The first time, LeanClip asks where to save your clips. Click **Change folder...** to pick one, then **Start**,
   or just press **Start** to use `Videos\LeanClip`. You can change it later in Settings.
5. LeanClip now sits in the tray (bottom right, near the clock). Play a game and press **Alt+F10** to save
   the last 30 seconds.
6. Right-click the tray icon for **Settings** (hotkey, length, quality, audio, look) and **Your clips**.

When a newer version is out, the settings window says so at the bottom; click that line to download it.

Needs Windows 10 (1903 or newer) or Windows 11. A GPU with a video encoder (any NVIDIA GTX/RTX, recent
AMD or Intel) keeps it light; without one it falls back to the CPU encoder.

## Looks

Pick one from **Look** at the bottom of the settings window. The clips window and clip viewer follow it.

| Midnight | Arcade |
| --- | --- |
| ![Midnight](docs/midnight.png) | ![Arcade](docs/arcade.png) |
| **Daylight** | **Original** |
| ![Daylight](docs/daylight.png) | ![Original](docs/original.png) |

## How it stays light

- **Capture:** Windows Graphics Capture of a game window or a monitor. Frames stay on the GPU.
- **Convert and scale:** the GPU's video processor turns BGRA into NV12 and scales it. No shaders and no CPU copies.
- **Encode:** H.264 or H.265 with the GPU's hardware encoder through Media Foundation (NVENC on NVIDIA;
  AMF or QSV on AMD or Intel). It runs on the separate video-encode chip, not the shader
  cores the game uses. A CPU encoder is available too, but it costs game FPS. If no GPU encoder accepts
  the settings, LeanClip falls back to the CPU encoder by itself.
- **Replay buffer:** only *encoded* packets are kept, never raw frames, so the buffer holds roughly
  bitrate × seconds (about 57 MB for 30 s at 15 Mbit/s).
- **Audio:** WASAPI loopback of any output device plus up to two microphones, mixed into one AAC track
  (*All audio*) by Windows' built-in AAC encoder. Separate tracks are recorded alongside it with per-program
  capture (Windows 10 2004 or newer): one for the game, one for the microphones, and one for each other app
  playing sound (Spotify, Chrome or Edge with YouTube, Discord, Oculus Dash, up to 8 apps). LeanClip checks
  every 3 s which apps have sound playing. A separate track only starts once its source makes a sound, so
  apps that stay quiet add nothing to the clip.
  Normal players play only *All audio*; the clip viewer lets you pick tracks.
- **Saving:** a small built-in MP4 writer streams the packets straight to disk (about 40–120 ms per clip)
  and writes the index first, so clips play and upload straight away.
- **Idle:** with "Only record while a game is open" and no game running, nothing is opened at all:
  no D3D device, encoder or audio. LeanClip just checks every 2 s for a game window.
- **Settings window:** a Win32 window drawn into one off-screen buffer, in three looks picked from the Look
  list at the bottom: Midnight (violet, side menu with Recording / Audio / Hotkey & saving pages), Arcade (orange,
  everything on one screen) and Daylight (light, the same pages as tabs along the top). The look is saved as
  `theme=midnight`, `theme=arcade`, `theme=daylight` or `theme=original` (the first teal one-screen layout,
  volumes typed in as %), and the clips window and clip viewer use it too. Volume sliders set the value
  wherever you click or drag on the bar.
  All controls are drawn by LeanClip itself: cards for what to record and the quality presets, segmented
  buttons, chips for tracks, volume bars (Arcade: mixer faders), keycaps for the hotkey. The window, fonts and buffer
  are created when it opens and freed when it closes (about 5 MB while open, back to 0.3 MB after).

### Measured (RTX 3060, Windows 11, recording Echo VR at 2560x1440, encoded at 1080p60)

| State | RAM (private working set) | Commit | CPU (whole machine) | GPU |
|---|---|---|---|---|
| Idle, waiting for a game | **0.3 MB** | 1.9 MB | 0.00 % | none |
| Recording, 10 s buffer | 29.6 MB (about 20 MB is the buffer) | 137 MB | 0.6 % | 3D 0.3 %, video-encode 12 % |
| Recording a 180 FPS window at 144 FPS (720p) | 6.8 MB (10 s buffer) | | 0.9 % | |
| Recording, 30 s buffer full, 15 Mbit/s + audio | 40–65 MB (about 30–57 MB is the buffer) | 120–170 MB | 0.34 % | same |
| Idle, with the keyboard-hook hotkey fallback on | **0.2 MB** | 1.9 MB | 0.00 % | none |
| Settings window open (idle app) | 5.2–5.4 MB | 6.8–7.0 MB | 0.00 % | none |
| Settings window closed again | 0.3 MB | 3.5 MB | 0.00 % | none |

With your chosen settings (1440p, 144 fps, 25M, H.265) the buffer for 30 s is about 94 MB during busy
gameplay. A still desktop needs far less, because the encoder only spends bits on what changes.

"Commit" is mostly address space the NVIDIA driver reserves for the encoder session and never
touches, so it isn't using RAM. The private working set is the RAM actually in use, and it's what
Task Manager's Memory column shows. In a 60 s test, 0 of 3515 frames were dropped.

### RAM vs Medal

Both running at the same time while playing Rocket League, on the same PC (RTX 3060), LeanClip v0.1.3.
Four samples over 20 s; RAM is Task Manager's private memory.

| | LeanClip | Medal |
|---|---|---|
| Processes | 1 | 9 (including MedalEncoder) |
| RAM | **132–147 MB** | **593–595 MB** |
| Commit | 229–243 MB | 1,602 MB |
| CPU (whole machine) | 1.1–2.0 % | 8.4–9.7 % |
| GPU video encoder | about 36 % | about 63 % |
| Waiting for a game | 0.3 MB | |

LeanClip was recording at 1440p, 120 FPS, 30 Mbit/s with a 30 s buffer.

Most of LeanClip's figure is the replay buffer, which holds the encoded clip:
bitrate × clip length ÷ 8, so 30 Mbit/s × 30 s ≈ 110 MB. A lower bitrate or a shorter clip shrinks it.

## Build

You need Rust (stable, MSVC toolchain), which is already installed on this PC.

```bash
cargo build --release
```

The result is `target\release\LeanClip.exe`, a single exe of about 700 KB with no other files and no installer.
The app icon (a play triangle in viewfinder corners) is drawn by `build.rs` and built into the exe.

## Run

Double-click `LeanClip.exe` or the **LeanClip** shortcut on your desktop. To make the shortcut again, click
**Create desktop shortcut** in Settings, or run `LeanClip.exe --create-shortcut`. A red dot appears in the tray (click the `^` arrow in the taskbar if it's
hidden; you can drag it out so it's always visible).

| Tray icon | Meaning |
|---|---|
| Solid red dot | recording into the replay buffer |
| Red ring | not recording (waiting for a game) |
| Grey dot | paused |

- **Save a clip:** press **Alt+F10** (default). You get a "Clip saved" notification and a beep.
  Clicking the notification shows the file in Explorer.
- **Settings:** left-click the tray icon, or right-click and choose *Settings...*.
- **Your clips:** each clip shows its game's logo and name. right-click the tray icon and choose *Your clips...*, click **Your clips** in Settings, or click
  the "Clip saved" notification. It's a grid of your clips with thumbnails, length, date and size, newest first.
  Click a clip to open it in the clip viewer. Right-click a clip for *Open in Windows player*, *Show in Explorer*, *Rename*, *Copy* (then paste it straight into Discord
  or a folder) or *Delete* (it goes to the Recycle Bin). Drag a clip onto Medal, Discord or a folder to import or
  share it; it's copied, so the clip stays in LeanClip's folder.
- **Watch on your phone:** turn on *Watch clips on your phone* in Settings and press Save. Settings shows an address
  like `http://192.168.0.100:47815/k3m9x2abcd`; type it into your phone's browser to play, save or rename your clips. The phone
  must be on the same Wi-Fi as the PC. It's off by default. The random part of the address keeps other people on your
  network out, and the page can only see (and rename) the .mp4 clips in your clips folder; it can't delete anything. The first time, Windows asks whether
  LeanClip may use the network: allow it on **private** networks. Costs about 2 MB of RAM while on. The list refreshes by itself when you save a new clip, and
  F5 refreshes it too. Like Settings, the window is freed completely when you close it (about 13 MB while open with 20
  thumbnails, 0.4 MB after).
- **Clip viewer:** plays the clip with an *Audio* list on the right: *All audio*, plus *Game*, *Microphone* and
  each app that played sound (for example *Spotify* or *Chrome*). The separate tracks start switched on, so to mute
  your music just switch its app off. *All audio* is everything in one track and can't mute parts; switching it on
  switches the separate tracks off, and the other way round, so nothing plays twice. **Save copy with these tracks** writes a
  new clip next to the original, such as `RainbowSix 2026-11-11 21-04-55 (Game, Microphone).mp4`, with the same
  video and the chosen tracks mixed into one. The original is never changed. Space plays and pauses, Left and Right
  jump 5 s, Esc closes. While it's open the app uses about 60 MB more RAM (a 16 s clip with four tracks), all
  freed when it closes. `LeanClip.exe --view <clip.mp4>` opens a clip in the viewer on its own.
- **Right-click menu:** Save clip, Pause/Resume recording, Your clips, Open clips folder, Settings, Exit.
- Clips go to `Videos\LeanClip` by default and are named after the game, for example `RainbowSix 2026-11-11 21-04-55.mp4`.

Command line (talks to the copy that's already running, handy for a Stream Deck or a script):

```bash
LeanClip.exe --save
```

```bash
LeanClip.exe --settings
```

```bash
LeanClip.exe --clips
```

```bash
LeanClip.exe --exit
```

## Settings

| Setting | What it does |
|---|---|
| **Show** | How the *Record* list looks: *Name + icon* (default), *Name only* or *Icon only*. Stored as `target_view=0/1/2`. |
| **Record** | *Auto* records the first open game, otherwise the main monitor. You can also pick a monitor or any open program with a window, minimized ones included (click **Refresh** to rescan), each shown with its icon and real name, e.g. *Tom Clancy's Rainbow Six Siege*. Games are listed first. A window counts as a game if it's in *Game programs*, if Windows Game Bar has recognised it as a game, if its exe is installed in a game store folder (Steam `steamapps\common`, Epic, Ubisoft Connect, EA, GOG, Oculus/Meta `Software`, Xbox, Riot, Battle.net), if Unity, Unreal, Steam or Epic runtime files sit next to its exe, or if it fills a whole monitor (fullscreen or borderless). Launchers and apps (Steam, Medal, Discord, browsers, Meta Horizon Link...) are never treated as games. *Auto* never picks a minimized window, since it shows nothing. A chosen program is remembered by its exe name, so it works on every launch. |
| **Only record while a game is open** | With no game running, record nothing at all (about 0 MB and 0 % CPU) instead of falling back to the monitor. |
| **Game programs** | Exe names, separated by `;`, that always count as games (add a game that isn't detected here). The default is `echovr.exe`. |
| **Hide these** | Exe names, separated by `;`, never offered or auto-recorded, for anything wrongly detected as a game. |
| **Quality** | Presets: *Low Quality* (360p 24 FPS, 3M), *Standard* (720p 60 FPS, 7M), *High Quality* (1080p 60 FPS, 15M) or *Custom*. Picking a preset fills in the three boxes below; changing any of them switches to Custom. |
| **Resolution** | 360p, 480p, 720p, 1080p, 1440p (QHD 2K), 2160p (UHD 4K), or Native. Aspect ratio is kept, and there's no upscaling past the source size. |
| **FPS** | 24, 30, 60, 120 or 144. A clip can only be as smooth as the window it records: if the game (or Echo's desktop mirror) only draws 72 frames a second, the clip has 72 different frames even at a 144 setting. |
| **Bitrate** | 3M–100M, variable bitrate with a peak of 1.5×. |
| **Video encoder** | GPU (shows the GPU it uses, for example "NVIDIA GeForce RTX 3060 (NVENC)") or CPU. |
| **Codec** | H264 (plays everywhere) or H265/HEVC (about half the size for the same quality; needs HEVC support to play, which Windows gets from the free *HEVC Video Extensions*). |
| Warning line | Shown in amber when the settings go above 1080p, 60 FPS or 25M, or when the CPU encoder is chosen. |
| **Clip length** | 15 s, 30 s, 1 min, 2 min, 5 min, or a custom number of seconds (5–600). The buffer only holds that much, so shorter clips use less RAM. The line underneath shows the size: bitrate × seconds (25M × 30 s ≈ 94 MB). |
| **Desktop audio / Desktop audio 2** | Up to two output devices (recorded through loopback), the Windows default, or None. Both are mixed into *All audio*; picking the same device twice records it once. |
| **Microphone 1 / 2** | Any two input devices, or None. Every source has its own volume % (up to 400). Everything is mixed into the *All audio* track so clips play anywhere. If a chosen device isn't there (a headset that's off, Meta Link not running), LeanClip records the Windows default instead and switches back once it returns. |
| **Don't record Spotify** | Off by default. When on, Spotify is left out of *All audio* (the track every player plays), but it still gets a separate *Spotify* track that's off by default in the clip viewer, so you can switch the music back on for a clip. It switches over by itself within about 3 s when Spotify opens or closes. Other programs can be added to `exclude_apps=` in `settings.ini` (separated by `;`), but Windows can only leave out one program at a time, so the first one running wins. |
| **Mic noise suppression** | On by default, with a strength slider (0–100 %, default 100 %): lower values mix the untouched mic back in. Runs RNNoise (the pure-Rust `nnnoiseless`) on each microphone before it's mixed and encoded, so fan hum and hiss drop out of *All audio* and the *Microphone* track. It needs a few seconds to adapt after a mic opens; after that steady hiss is about 30 dB quieter (tested). The mic becomes mono and 10 ms later. Costs about 0.1–0.2 % of the machine's CPU and under 1 MB RAM, only while a mic is recording. |
| **Separate tracks** | *Game*, *Microphone* and *Each app playing sound*: extra tracks recorded next to *All audio*, for the clip viewer. All on by default. Tracks get real names: the game track is called after the game (*EchoVR*, *Rainbow Six Siege*), and apps after their program's own description, with fixed names for common ones (*Meta Link*, *Oculus Dash*, *Discord*, *Spotify*...). Older clips are renamed the same way in the viewer. LeanClip itself and the games in "Game programs" never get an app track. Stored as `tracks=game,apps,mic`. |
| **Save clip hotkey** | Click the box and press the key or combination you want (default Alt+F10). Esc cancels. The old hotkey is paused while you choose. It's registered as a global hotkey, so it works while a game has focus. If another program already uses it, you get a notification telling you so. |
| **Also catch it with a keyboard hook** | On by default. Some games block normal global hotkeys, so LeanClip also watches for the key with a tiny low-level keyboard hook. The hook only compares each key press with your hotkey and never blocks or changes keys. If both fire, one press still saves one clip. |
| **Save clips to** | Any folder. |
| Mouse cursor / sound / start with Windows | Optional extras. |

Settings are stored in `%APPDATA%\LeanClip\settings.ini`. A short log is in `%APPDATA%\LeanClip\log.txt`.

## Tips and known limits

- **Checking the real frame rate:** `%APPDATA%\LeanClip\log.txt` logs `stats at save: arrived X encoded Y dropped Z`
  when you save. *arrived* is how many frames the window drew, *encoded* is how many went into the buffer, and
  *dropped* should stay near 0. Tested with a 180 FPS test window (`cargo run --release --example fps_source`):
  a 144 FPS setting gives 143.4 FPS clips at both 720p and 1440p, and a 60 FPS setting gives 59.9 FPS. Before
  this fix, 144 FPS settings gave clips of about 60–95 FPS.

- **Echo VR:** LeanClip records the desktop mirror window (what Echo shows on your monitor), not
  the headset view. With Air Link or Link, game audio usually goes to the "Oculus Virtual Audio Device" or
  your headset output; pick that under *Desktop audio* if "Default" stays silent.
- **Voicemeeter:** if Windows' default output is a Voicemeeter input, either keep "Default" (you
  get the Voicemeeter mix) or pick the specific device you want.
- **Siege:** Auto captures the Siege window. If a clip ever comes out black (some exclusive-fullscreen
  modes), choose your monitor under *Record* or switch Siege to borderless.
- **Alt+F10** is also ShadowPlay's Instant Replay key. Turn that off in the NVIDIA overlay, or pick
  another hotkey here.
- HDR monitors are recorded as SDR.
- Changing settings that affect recording restarts capture and empties the replay buffer.
- When a game opens or closes, Auto switches target within about 2 s. The buffer starts empty again
  for the new target.
- Clips start on the keyframe just before the cut point, so a "30 s" clip is 30–32 s long.
- Tested here: Echo VR window capture, desktop audio, hotkey and command-line saving, the keyboard-hook
  fallback (with the hotkey taken by another program), GPU and CPU encoding with both H.264 and H.265,
  file validity with ffprobe/ffmpeg, the settings window and device lists, the separate Game track (with a test
  tone), app tracks (a second program's tone landed only in its own track), the clip viewer and muting an app with
  Save copy. **Not tested yet:** microphone capture, real apps (Spotify, browsers, Discord), Rainbow Six Siege, and
  monitor capture during an actual game.

## Code map

| File | What it does |
|---|---|
| `src/main.rs` | Tray icon, hotkey, game watcher, starts and restarts the pipeline, saves clips. |
| `src/video.rs` | Windows Graphics Capture, D3D11 video processor, hardware H.264 encoder (async MFT). |
| `src/audio.rs` | WASAPI loopback, mic and per-program capture, jitter buffers, mixing into the tracks. |
| `src/aac.rs` | Windows' AAC encoder and decoder. |
| `src/viewer.rs` | Clip viewer: Media Engine video, our own mix of the chosen audio tracks, Save copy. |
| `src/mp4read.rs` | Reads LeanClip's own MP4s (track list, sample positions) for the viewer and Save copy. |
| `src/ring.rs` | Replay buffer of encoded packets, trimmed a whole GOP at a time. |
| `src/mux.rs` | Minimal MP4 writer with the index at the front. |
| `src/devices.rs` | Lists monitors, game and other windows, and audio devices; decides what to record. |
| `src/settings.rs` | Settings window. |
| `src/gallery.rs` | "Your clips" window (thumbnails come from Windows' own video thumbnailer). |
| `src/gameinfo.rs` | Which windows are games, their names, and their logos (cached on disk in `%APPDATA%\LeanClip\icons`). |
| `src/ui.rs` | Shared dark-teal drawing code (anti-aliased shapes, background, fonts). |
| `examples/fps_source.rs` | A test window that redraws on every screen refresh, for checking frame rates. |
| `src/config.rs` | Reads and writes `settings.ini`. |
