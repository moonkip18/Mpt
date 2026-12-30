//! Port of `lib/core/config/env_config.dart`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Default)]
pub struct EnvConfig {
    map: HashMap<String, String>,
    initialized: bool,
}

impl EnvConfig {
    fn new() -> Self {
        let mut map = HashMap::new();
        if let Some(file) = find_env_file() {
            if let Ok(lines) = std::fs::read_to_string(&file) {
                for line in lines.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        continue;
                    }
                    if let Some(idx) = trimmed.find('=') {
                        if idx > 0 {
                            let key = trimmed[..idx].trim().to_string();
                            let value = trimmed[idx + 1..].trim().to_string();
                            map.insert(key, value);
                        }
                    }
                }
            }
        }
        Self { map, initialized: true }
    }

    pub fn get(key: &str) -> Option<String> {
        let env = env_instance();
        env.map.get(key).cloned()
    }

    pub fn get_google_client_id(&self) -> String {
        google_credential(compile_time_google_client_id(), "GOOGLE_CLIENT_ID", &self.map)
    }

    pub fn get_google_client_secret(&self) -> String {
        google_credential(compile_time_google_client_secret(), "GOOGLE_CLIENT_SECRET", &self.map)
    }

    pub fn get_discord_client_id(&self) -> String {
        let from_dart_define = sanitize_snowflake(option_env!("DISCORD_CLIENT_ID"));
        if let Some(v) = from_dart_define {
            return v;
        }
        if let Some(v) = sanitize_snowflake(self.map.get("DISCORD_CLIENT_ID").map(|s| s.as_str())) {
            return v;
        }
        if let Ok(v) = std::env::var("DISCORD_CLIENT_ID") {
            if let Some(v2) = sanitize_snowflake(Some(&v)) {
                return v2;
            }
        }
        String::new()
    }
}

/// Compile-time credentials are keyed by name: a build that embeds both
/// GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET must never return the client ID
/// when the secret is requested (or the reverse).
fn compile_time_google_client_id() -> Option<&'static str> {
    option_env!("GOOGLE_CLIENT_ID")
}

fn compile_time_google_client_secret() -> Option<&'static str> {
    option_env!("GOOGLE_CLIENT_SECRET")
}

/// Resolution order: compile-time value for this exact key, then `.env`
/// (already loaded into `map`), then the process environment.
fn google_credential(
    compile_time: Option<&str>,
    key: &str,
    map: &HashMap<String, String>,
) -> String {
    if let Some(v) = compile_time.map(str::trim).filter(|v| !v.is_empty()) {
        return v.to_string();
    }
    if let Some(v) = map.get(key).map(|s| s.trim()).filter(|v| !v.is_empty()) {
        return v.to_string();
    }
    if let Ok(v) = std::env::var(key) {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    String::new()
}

fn sanitize_snowflake(value: Option<&str>) -> Option<String> {
    let value = value?;
    let cleaned = value.trim().trim_matches('"').trim_matches('\'').to_string();
    let digits = cleaned.chars().all(|c| c.is_ascii_digit()) && cleaned.len() >= 17 && cleaned.len() <= 20;
    if digits {
        Some(cleaned)
    } else {
        None
    }
}

static ENV: OnceLock<EnvConfig> = OnceLock::new();

pub fn env_instance() -> &'static EnvConfig {
    ENV.get_or_init(EnvConfig::new)
}

fn find_env_file() -> Option<PathBuf> {
    // 1. Relative ./.env
    if let Ok(cwd) = std::env::current_dir() {
        let direct = cwd.join(".env");
        if direct.is_file() {
            return Some(direct);
        }
    }
    // 2. Search upwards from current directory (5 levels)
    if let Ok(mut dir) = std::env::current_dir() {
        for _ in 0..5 {
            let candidate = dir.join(".env");
            if candidate.is_file() {
                return Some(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
    }
    // 3. Search upwards from executable directory (6 levels)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(mut dir) = exe.parent().map(PathBuf::from) {
            for _ in 0..6 {
                let candidate = dir.join(".env");
                if candidate.is_file() {
                    return Some(candidate);
                }
                if !dir.pop() {
                    break;
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_with(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn google_credentials_are_resolved_per_key_from_the_env_map() {
        let map = map_with(&[
            ("GOOGLE_CLIENT_ID", "id-from-file"),
            ("GOOGLE_CLIENT_SECRET", "secret-from-file"),
        ]);
        assert_eq!(google_credential(None, "GOOGLE_CLIENT_ID", &map), "id-from-file");
        assert_eq!(google_credential(None, "GOOGLE_CLIENT_SECRET", &map), "secret-from-file");
    }

    #[test]
    fn compile_time_value_only_applies_to_its_own_credential() {
        let map = map_with(&[
            ("GOOGLE_CLIENT_ID", "id-from-file"),
            ("GOOGLE_CLIENT_SECRET", "secret-from-file"),
        ]);
        // A build that embedded only the client ID must still read the secret
        // from the .env map instead of echoing the client ID back.
        assert_eq!(google_credential(Some("id-compiled"), "GOOGLE_CLIENT_ID", &map), "id-compiled");
        assert_eq!(google_credential(None, "GOOGLE_CLIENT_SECRET", &map), "secret-from-file");
        // And both embedded values resolve independently.
        assert_eq!(google_credential(Some("id-compiled"), "GOOGLE_CLIENT_ID", &map), "id-compiled");
        assert_eq!(google_credential(Some("secret-compiled"), "GOOGLE_CLIENT_SECRET", &map), "secret-compiled");
    }

    #[test]
    fn blank_values_fall_through_to_later_sources() {
        let map = map_with(&[("GOOGLE_CLIENT_ID", "   "), ("GOOGLE_CLIENT_SECRET", "")]);
        assert_eq!(google_credential(Some("  "), "GOOGLE_CLIENT_ID", &map), "");
        assert_eq!(google_credential(None, "GOOGLE_CLIENT_SECRET", &map), "");
        // An unknown key with no sources never panics and yields an empty value.
        assert_eq!(google_credential(None, "MPT_TEST_UNSET_CREDENTIAL", &map), "");
    }

    #[test]
    fn id_and_secret_getters_use_distinct_compile_time_variables() {
        let config = EnvConfig::default();
        let id = config.get_google_client_id();
        let secret = config.get_google_client_secret();
        if let Some(compiled_id) = option_env!("GOOGLE_CLIENT_ID").filter(|v| !v.trim().is_empty()) {
            assert_eq!(id, compiled_id.trim());
        }
        if let Some(compiled_secret) = option_env!("GOOGLE_CLIENT_SECRET").filter(|v| !v.trim().is_empty()) {
            assert_eq!(secret, compiled_secret.trim());
        }
        assert!(!id.contains("GOOGLE_CLIENT_SECRET"));
    }
}
