//! Settings, stored as plain key=value lines in %APPDATA%\LeanClip\settings.ini.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// "auto", "monitor:\\.\DISPLAY1" or "window:echovr.exe"
    pub target: String,
    /// Executable names treated as games by Auto, separated by ';'.
    pub games: String,
    /// Record nothing unless a game (or the chosen window) is open.
    pub only_games: bool,
    /// "low", "standard", "high" or "custom".
    pub preset: String,
    /// Output height; 0 = native.
    pub height: u32,
    pub fps: u32,
    pub mbps: u32,
    pub seconds: u32,
    /// Hardware (GPU) encoder; false = software (CPU) encoder.
    pub gpu: bool,
    /// H.265/HEVC instead of H.264.
    pub hevc: bool,
    /// "" = none, "default" = system default, else endpoint id.
    pub desktop_audio: String,
    /// A second output device recorded with the first ("" = none).
    pub desktop_audio2: String,
    pub mic1: String,
    pub mic2: String,
    pub desktop_vol: u32,
    pub desktop2_vol: u32,
    pub mic1_vol: u32,
    pub mic2_vol: u32,
    /// Separate audio tracks (besides the full mix), so the clip viewer can mute
    /// each one: the game, every other program playing sound, and the microphone(s).
    pub track_game: bool,
    pub track_apps: bool,
    pub track_mic: bool,
    /// Programs never offered as a game (';'-separated exe names).
    pub hidden_games: String,
    /// RNNoise noise suppression on the microphones.
    pub noise_suppress: bool,
    /// How much of the noise-suppressed signal to use, 0-100 (the rest is the raw mic).
    pub denoise_strength: u32,
    /// Settings window look: "midnight" (side menu), "arcade" (one screen) or "daylight" (light, tabs).
    pub theme: String,
    /// Record list look: 0 = name + icon, 1 = name only, 2 = icon only.
    pub target_view: u32,
    /// Programs never recorded at all, e.g. "spotify.exe" (';'-separated exe names).
    pub exclude_apps: String,
    /// RegisterHotKey modifiers (MOD_ALT=1, MOD_CONTROL=2, MOD_SHIFT=4, MOD_WIN=8) and virtual key.
    pub hk_mods: u32,
    pub hk_vk: u32,
    /// Also catch the hotkey with a low-level keyboard hook (games that block normal hotkeys).
    pub hook: bool,
    pub folder: String,
    pub cursor: bool,
    pub sound: bool,
    pub autostart: bool,
    /// Serve the clips to a phone on the home network (see phone.rs).
    pub phone: bool,
    pub phone_key: String,
}

impl Default for Config {
    fn default() -> Self {
        let videos = std::env::var("USERPROFILE").map(|p| format!("{p}\\Videos\\LeanClip")).unwrap_or_else(|_| "C:\\LeanClip".into());
        Config {
            target: "auto".into(),
            games: "echovr.exe".into(),
            only_games: false,
            preset: "custom".into(),
            height: 1440,
            fps: 144,
            mbps: 25,
            seconds: 30,
            gpu: true,
            hevc: true,
            desktop_audio: "default".into(),
            desktop_audio2: String::new(),
            mic1: String::new(),
            mic2: String::new(),
            desktop_vol: 100,
            desktop2_vol: 100,
            mic1_vol: 100,
            mic2_vol: 100,
            track_game: true,
            track_apps: true,
            track_mic: true,
            exclude_apps: String::new(),
            noise_suppress: true,
            denoise_strength: 100,
            target_view: 0,
            theme: "midnight".into(),
            hidden_games: String::new(),
            hk_mods: 1, // Alt
            hk_vk: 0x79, // F10
            hook: true,
            folder: videos,
            cursor: false,
            sound: true,
            autostart: false,
            phone: false,
            phone_key: String::new(),
        }
    }
}

fn path() -> PathBuf {
    crate::util::app_dir().join("settings.ini")
}

impl Config {
    pub fn load() -> Config {
        let mut c = Config::default();
        let Ok(text) = std::fs::read_to_string(path()) else { return c };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim().to_string();
            let n = |d: u32| v.parse::<u32>().unwrap_or(d);
            let b = v == "1" || v.eq_ignore_ascii_case("true");
            match k.trim() {
                "target" => c.target = v,
                "games" => c.games = v,
                "only_games" => c.only_games = b,
                "preset" => c.preset = v,
                "height" => c.height = n(c.height),
                "encoder" => c.gpu = !v.eq_ignore_ascii_case("cpu"),
                "codec" => c.hevc = v.eq_ignore_ascii_case("h265") || v.eq_ignore_ascii_case("hevc"),
                "hook" => c.hook = b,
                "fps" => c.fps = n(c.fps).clamp(10, 240),
                "mbps" => c.mbps = n(c.mbps).clamp(1, 150),
                "seconds" => c.seconds = n(c.seconds).clamp(5, 600),
                "desktop_audio" => c.desktop_audio = v,
                "desktop_audio2" => c.desktop_audio2 = v,
                "desktop2_vol" => c.desktop2_vol = n(100).min(400),
                "denoise_strength" => c.denoise_strength = n(100).min(100),
                "target_view" => c.target_view = n(0).min(2),
                "theme" => {
                    let t = v.to_ascii_lowercase();
                    c.theme = if t == "arcade" || t == "daylight" || t == "original" { t } else { "midnight".into() };
                }
                "mic1" => c.mic1 = v,
                "mic2" => c.mic2 = v,
                "desktop_vol" => c.desktop_vol = n(100).min(400),
                "mic1_vol" => c.mic1_vol = n(100).min(400),
                "mic2_vol" => c.mic2_vol = n(100).min(400),
                "tracks" => {
                    let has = |n: &str| v.split(',').any(|x| x.trim().eq_ignore_ascii_case(n));
                    c.track_game = has("game");
                    // "discord" / "dash" are from before app tracks existed.
                    c.track_apps = has("apps") || has("discord") || has("dash");
                    c.track_mic = has("mic");
                }
                "exclude_apps" => c.exclude_apps = v,
                "noise_suppress" => c.noise_suppress = b,
                "hidden_games" => c.hidden_games = v,
                "hk_mods" => c.hk_mods = n(c.hk_mods),
                "hk_vk" => c.hk_vk = n(c.hk_vk),
                "folder" => c.folder = v,
                "cursor" => c.cursor = b,
                "sound" => c.sound = b,
                "autostart" => c.autostart = b,
                "phone" => c.phone = b,
                "phone_key" if v.len() >= 8 => c.phone_key = v,
                _ => {}
            }
        }
        if c.phone_key.is_empty() {
            c.phone_key = crate::phone::new_key();
        }
        c.sanitize();
        c
    }

    /// Keep the replay buffer under ~3 GB (and the MP4 under its 4 GB offset limit).
    pub fn sanitize(&mut self) {
        let max_secs = (24_000 / self.mbps.max(1)).max(5);
        self.seconds = self.seconds.min(max_secs);
    }

    pub fn save(&self) {
        let b = |x: bool| if x { 1 } else { 0 };
        let s = format!(
            "target={}\ngames={}\nonly_games={}\npreset={}\nheight={}\nfps={}\nmbps={}\nseconds={}\nencoder={}\ncodec={}\nhook={}\ndesktop_audio={}\nmic1={}\nmic2={}\ndesktop_vol={}\ndesktop_audio2={}\ndesktop2_vol={}\ndenoise_strength={}\ntarget_view={}\ntheme={}\nmic1_vol={}\nmic2_vol={}\ntracks={}\nexclude_apps={}\nnoise_suppress={}\nhidden_games={}\nhk_mods={}\nhk_vk={}\nfolder={}\ncursor={}\nsound={}\nautostart={}\nphone={}\nphone_key={}\n",
            self.target, self.games, b(self.only_games), self.preset, self.height, self.fps, self.mbps, self.seconds,
            if self.gpu { "gpu" } else { "cpu" }, if self.hevc { "h265" } else { "h264" }, b(self.hook),
            self.desktop_audio, self.mic1, self.mic2, self.desktop_vol, self.desktop_audio2, self.desktop2_vol, self.denoise_strength, self.target_view, self.theme, self.mic1_vol, self.mic2_vol,
            self.tracks_value(), self.exclude_apps, b(self.noise_suppress), self.hidden_games, self.hk_mods, self.hk_vk, self.folder, b(self.cursor), b(self.sound), b(self.autostart), b(self.phone), self.phone_key
        );
        let _ = std::fs::write(path(), s);
    }

    fn tracks_value(&self) -> String {
        let mut v = Vec::new();
        for (on, n) in [(self.track_game, "game"), (self.track_apps, "apps"), (self.track_mic, "mic")] {
            if on {
                v.push(n);
            }
        }
        if v.is_empty() { "none".into() } else { v.join(",") }
    }

    pub fn exclude_list(&self) -> Vec<String> {
        self.exclude_apps.split(';').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
    }

    pub fn excludes(&self, exe: &str) -> bool {
        self.exclude_list().iter().any(|e| e.eq_ignore_ascii_case(exe))
    }

    /// Add or remove one program from the never-record list.
    pub fn set_exclude(&mut self, exe: &str, on: bool) {
        let mut l: Vec<String> = self.exclude_list().into_iter().filter(|e| !e.eq_ignore_ascii_case(exe)).collect();
        if on {
            l.push(exe.to_ascii_lowercase());
        }
        self.exclude_apps = l.join(";");
    }

    pub fn hidden_list(&self) -> Vec<String> {
        self.hidden_games.split(';').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
    }

    pub fn game_list(&self) -> Vec<String> {
        self.games.split(';').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
    }
}
