//! Port of `lib/features/settings/settings_notifier.dart`.

use crate::constants::{DEFAULT_LANGUAGE, DEFAULT_TIMEZONE};
use crate::store::Store;

const LANGUAGE_KEY: &str = "mpt_language";
const DAY_RESET_KEY: &str = "mpt_day_reset_hour";
const TIMEZONE_KEY: &str = "mpt_timezone";
const SNOW_ENABLED_KEY: &str = "mpt_snow_enabled";
const SNOW_INTENSITY_KEY: &str = "mpt_snow_intensity";
const SNOW_OPACITY_KEY: &str = "mpt_snow_opacity";

/// Default snow density on a 0..100 scale (full field of flakes).
pub const DEFAULT_SNOW_INTENSITY: i64 = 100;
/// Default snow opacity on a 0..100 scale (clearly visible, not washed out).
pub const DEFAULT_SNOW_OPACITY: i64 = 85;

#[derive(Clone, Debug, PartialEq)]
pub struct SettingsState {
    /// YPT expects a language for API payloads; the UI itself is English only.
    pub selected_language: String,
    /// Local hour at which the study day rolls over (YPT default is 05:00).
    pub day_reset_hour: i64,
    /// IANA zone sent to YPT when a study day or session is computed.
    pub timezone: String,
    /// Holiday snowfall / interaction; on and permanent by default, toggleable.
    pub snow_enabled: bool,
    /// Snowfall density, 0..100, exposed as a percentage in the settings panel.
    pub snow_intensity: i64,
    /// Snowflake opacity, 0..100, exposed as a percentage in the settings panel.
    pub snow_opacity: i64,
    /// Stopwatch or a fixed-length focus phase followed by a local break.
    pub timer_mode: TimerMode,
    pub focus_minutes: i64,
    pub break_minutes: i64,
    pub alarm_sound_enabled: bool,
    pub alarm_notification_enabled: bool,
    pub alarm_sound: AlarmSound,
    /// Off = Windows/direct routing. On = only YPT uses this endpoint; Windows
    /// and every other app keep their normal connection and DNS settings.
    pub proxy_enabled: bool,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub google_via_proxy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TimerMode {
    Stopwatch,
    Pomodoro,
}

impl TimerMode {
    pub const ALL: [Self; 2] = [Self::Pomodoro, Self::Stopwatch];

    pub fn id(self) -> &'static str {
        match self {
            Self::Stopwatch => "stopwatch",
            Self::Pomodoro => "pomodoro",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.id() == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlarmSound {
    DeskyChime,
    SoftBell,
    DoublePulse,
    RhythmicAlert,
    MinimalBeep,
}

impl AlarmSound {
    pub const ALL: [Self; 5] = [
        Self::DeskyChime,
        Self::SoftBell,
        Self::DoublePulse,
        Self::RhythmicAlert,
        Self::MinimalBeep,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::DeskyChime => "desky_chime",
            Self::SoftBell => "soft_bell",
            Self::DoublePulse => "double_pulse",
            Self::RhythmicAlert => "rhythmic_alert",
            Self::MinimalBeep => "minimal_beep",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|sound| sound.id() == id).unwrap_or(Self::DeskyChime)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::DeskyChime => "Chime",
            Self::SoftBell => "Soft bell",
            Self::DoublePulse => "Double pulse",
            Self::RhythmicAlert => "Arpeggio",
            Self::MinimalBeep => "Minimal beep",
        }
    }
}

pub const PROXY_DEFAULT_HOST: &str = "127.0.0.1";
pub const PROXY_DEFAULT_PORT: u16 = 10808;
pub const FOCUS_MINUTES: std::ops::RangeInclusive<i64> = 1..=360;
pub const BREAK_MINUTES: std::ops::RangeInclusive<i64> = 1..=180;

/// Read the user's current Google back-channel route from the shared store.
/// The saved route is off by default; executor/browser traffic is unaffected.
pub fn read_proxy_route(store: &std::sync::Arc<std::sync::Mutex<Store>>) -> Option<crate::network::SocksRoute> {
    let __store = store.lock().ok()?;
    let settings = SettingsState::from_store(&__store);
    settings.google_proxy_route()
}

fn parse_port(value: Option<String>) -> Option<u16> {
    value.and_then(|s| s.trim().parse::<u16>().ok()).filter(|port| *port > 0)
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            selected_language: DEFAULT_LANGUAGE.into(),
            day_reset_hour: crate::utils::study_date::DEFAULT_RESET_HOUR as i64,
            timezone: DEFAULT_TIMEZONE.into(),
            snow_enabled: true,
            snow_intensity: DEFAULT_SNOW_INTENSITY,
            snow_opacity: DEFAULT_SNOW_OPACITY,
            timer_mode: TimerMode::Stopwatch,
            focus_minutes: 25,
            break_minutes: 5,
            alarm_sound_enabled: false,
            alarm_notification_enabled: false,
            alarm_sound: AlarmSound::DeskyChime,
            proxy_enabled: false,
            proxy_host: PROXY_DEFAULT_HOST.into(),
            proxy_port: PROXY_DEFAULT_PORT,
            google_via_proxy: true,
        }
    }
}

impl SettingsState {
    pub fn from_store(store: &Store) -> Self {
        Self {
            selected_language: store
                .prefs_get_string(LANGUAGE_KEY)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "en".into()),
            day_reset_hour: store
                .prefs_get_int(DAY_RESET_KEY)
                .unwrap_or(crate::utils::study_date::DEFAULT_RESET_HOUR as i64),
            timezone: store
                .prefs_get_string(TIMEZONE_KEY)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| DEFAULT_TIMEZONE.into()),
            // Absent key means "never touched": keep the feature on permanently.
            snow_enabled: store.prefs_get_bool(SNOW_ENABLED_KEY).unwrap_or(true),
            snow_intensity: store
                .prefs_get_int(SNOW_INTENSITY_KEY)
                .map(|v| v.clamp(0, 100))
                .unwrap_or(DEFAULT_SNOW_INTENSITY),
            snow_opacity: store
                .prefs_get_int(SNOW_OPACITY_KEY)
                .map(|v| v.clamp(0, 100))
                .unwrap_or(DEFAULT_SNOW_OPACITY),
            timer_mode: store
                .prefs_get_string("mpt_timer_mode")
                .and_then(|id| TimerMode::from_id(&id))
                .unwrap_or(TimerMode::Stopwatch),
            focus_minutes: store
                .prefs_get_int("mpt_pomo_focus_minutes")
                .map(|m| m.clamp(FOCUS_MINUTES.start().to_owned(), FOCUS_MINUTES.end().to_owned()))
                .unwrap_or(25),
            break_minutes: store
                .prefs_get_int("mpt_pomo_rest_minutes")
                .map(|m| m.clamp(BREAK_MINUTES.start().to_owned(), BREAK_MINUTES.end().to_owned()))
                .unwrap_or(5),
            alarm_sound_enabled: store.prefs_get_bool("mpt_alarm_sound_enabled").unwrap_or(false),
            alarm_notification_enabled: store
                .prefs_get_bool("mpt_alarm_notif_enabled")
                .unwrap_or(false),
            alarm_sound: store
                .prefs_get_string("mpt_alarm_sound_id")
                .map(|id| AlarmSound::from_id(&id))
                .unwrap_or(AlarmSound::DeskyChime),
            proxy_enabled: store.prefs_get_bool("mpt_socks5_enabled").unwrap_or(false),
            proxy_host: store
                .prefs_get_string("mpt_socks5_host")
                .map(|h| h.trim().to_string())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| PROXY_DEFAULT_HOST.into()),
            proxy_port: parse_port(store.prefs_get_string("mpt_socks5_port"))
                .or_else(|| store.prefs_get_int("mpt_socks5_port").and_then(|p| u16::try_from(p).ok()))
                .filter(|port| *port > 0)
                .unwrap_or(PROXY_DEFAULT_PORT),
            google_via_proxy: store.prefs_get_bool("mpt_google_via_proxy").unwrap_or(true),
        }
    }

    /// Validate the editable fields, including disabled-but-draftable proxy
    /// values. Preserve host/port when the switch is off so re-enabling is easy.
    pub fn from_editor(
        base: &Self,
        mode: TimerMode,
        focus: &str,
        pause: &str,
        proxy_host: &str,
        proxy_port: &str,
        proxy_enabled: bool,
    ) -> Result<Self, String> {
        let focus = focus.trim().parse::<i64>().ok().filter(|m| FOCUS_MINUTES.contains(m))
            .ok_or("Focus must be a whole number from 1 to 360.")?;
        let pause = pause.trim().parse::<i64>().ok().filter(|m| BREAK_MINUTES.contains(m))
            .ok_or("Rest must be a whole number from 1 to 180.")?;
        let mut next = base.clone();
        next.timer_mode = mode;
        next.focus_minutes = focus;
        next.break_minutes = pause;
        next.proxy_enabled = proxy_enabled;
        if proxy_enabled || !proxy_port.trim().is_empty() {
            let port = proxy_port.trim().parse::<u16>().ok().filter(|p| *p > 0)
                .ok_or("SOCKS5 port must be a whole number from 1 to 65535.")?;
            next.proxy_port = port;
        }
        if proxy_enabled || !proxy_host.trim().is_empty() {
            let host = proxy_host.trim();
            if host.is_empty()
                || host.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '@' | ':' | '[' | ']' | '?' | '#'))
                || host.starts_with('.') || host.ends_with('.')
            {
                return Err("Enter a SOCKS5 host name or IP address, without a port.".into());
            }
            next.proxy_host = host.to_ascii_lowercase();
        }
        Ok(next)
    }

    /// Persist the display-independent alarm preferences changed from the
    /// running Pod's tray. Timer and proxy routing never change from here.
    pub fn save_alarm_choices(&self, store: &mut Store) {
        store.prefs_set_bool("mpt_alarm_sound_enabled", self.alarm_sound_enabled);
        store.prefs_set_bool("mpt_alarm_notif_enabled", self.alarm_notification_enabled);
        store.prefs_set_string("mpt_alarm_sound_id", self.alarm_sound.id());
        store.flush();
    }

    pub fn save_timer_mode(store: &mut Store, mode: TimerMode) {
        store.prefs_set_string("mpt_timer_mode", mode.id());
        store.flush();
    }

    pub fn save_google_via_proxy(&self, store: &mut Store) {
        store.prefs_set_bool("mpt_google_via_proxy", self.google_via_proxy);
        store.flush();
    }

    /// Persist everything in a validated settings draft before any live worker
    /// sees it, so a restored Pod always matches what the settings panel says.
    pub fn save(&self, store: &mut Store) {
        for (key, value) in [
            ("mpt_timer_mode", self.timer_mode.id().to_string()),
            ("mpt_socks5_host", self.proxy_host.clone()),
        ] {
            store.prefs_set_string(&key, &value);
        }
        for (key, value) in [
            ("mpt_pomo_focus_minutes", self.focus_minutes),
            ("mpt_pomo_rest_minutes", self.break_minutes),
            ("mpt_socks5_port", self.proxy_port as i64),
        ] {
            store.prefs_set_int(key, value);
        }
        for (key, value) in [
            ("mpt_alarm_sound_enabled", self.alarm_sound_enabled),
            ("mpt_alarm_notif_enabled", self.alarm_notification_enabled),
            ("mpt_socks5_enabled", self.proxy_enabled),
            ("mpt_google_via_proxy", self.google_via_proxy),
        ] {
            store.prefs_set_bool(key, value);
        }
        store.prefs_set_string("mpt_alarm_sound_id", self.alarm_sound.id());
        store.flush();
    }

    pub fn save_language(store: &mut Store, code: &str) {
        if code.is_empty() {
            return;
        }
        store.prefs_set_string(LANGUAGE_KEY, code);
        store.flush();
    }

    pub fn save_day_reset_hour(store: &mut Store, hour: i64) {
        if !(0..=23).contains(&hour) {
            return;
        }
        store.prefs_set_int(DAY_RESET_KEY, hour);
        store.flush();
    }

    pub fn saved_timezone(store: &Store) -> Option<String> {
        store.prefs_get_string(TIMEZONE_KEY).filter(|s| !s.is_empty())
    }

    pub fn save_timezone(store: &mut Store, timezone: &str) {
        if timezone.is_empty() {
            return;
        }
        store.prefs_set_string(TIMEZONE_KEY, timezone);
        store.flush();
    }

    pub fn save_snow_enabled(store: &mut Store, enabled: bool) {
        store.prefs_set_bool(SNOW_ENABLED_KEY, enabled);
        store.flush();
    }

    pub fn save_snow_intensity(store: &mut Store, intensity: i64) {
        store.prefs_set_int(SNOW_INTENSITY_KEY, intensity.clamp(0, 100));
        store.flush();
    }

    pub fn save_snow_opacity(store: &mut Store, opacity: i64) {
        store.prefs_set_int(SNOW_OPACITY_KEY, opacity.clamp(0, 100));
        store.flush();
    }
}
