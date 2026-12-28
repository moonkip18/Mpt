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
        }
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
