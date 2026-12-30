//! HTTP client profiles and the manual, opt-in SOCKS5 route.
//!
//! A named route is explicit: setting a proxy on reqwest's builder disables its
//! implicit environment/system proxy detection. Without a route we leave
//! reqwest's normal auto-proxy behavior in place. That distinction matters when
//! a user turns the VPN on without enabling Windows' system proxy: only the
//! connections explicitly routed here go through it; other apps are untouched.

use std::fmt;
use std::time::{Duration, Instant};

use crate::settings::{PROXY_DEFAULT_HOST, PROXY_DEFAULT_PORT, SettingsState};

/// A validated SOCKS5 endpoint. DNS for a hostname is resolved by the proxy
/// (`socks5h`), not by the Windows resolver, so it works with a VPN that only
/// runs a local SOCKS listener and leaves system DNS alone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SocksRoute {
    pub host: String,
    pub port: u16,
}

impl SocksRoute {
    pub fn url(&self) -> String {
        // IPv6 literals require brackets. Host validation strips them at input.
        if self.host.contains(':') {
            format!("socks5h://[{}]:{}", self.host, self.port)
        } else {
            format!("socks5h://{}:{}", self.host, self.port)
        }
    }

    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn reqwest_proxy(&self) -> Result<reqwest::Proxy, String> {
        reqwest::Proxy::all(self.url()).map_err(|e| classify_failure(Some(self), &e))
    }
}

/// Only these profiles choose a route in Mpt. An updater (for example) is not
/// silently moved behind a SOCKS listener that may not be running.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Interactive sign-in pages/token exchange for a particular provider.
    Google,
    /// All YPT traffic, including queued session replay.
    Ypt,
    /// Connection check from Settings; never requires a signed-in YPT token.
    ConnectionTest {
        host: &'static str,
        port: u16,
        route: Option<SocksRoute>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    pub profile: Profile,
    pub socks: Option<SocksRoute>,
}

impl SettingsState {
    /// The route saved for YPT. Turning the switch off never clears the host
    /// or port; they are retained for the next launch or the next session.
    pub fn configured_proxy_route(&self) -> Option<SocksRoute> {
        self.proxy_enabled.then(|| SocksRoute {
            host: self.proxy_host.clone(),
            port: self.proxy_port,
        })
    }

    pub fn google_proxy_route(&self) -> Option<SocksRoute> {
        self.configured_proxy_route().filter(|_| self.google_via_proxy)
    }

    pub fn proxy_summary(&self) -> String {
        self.configured_proxy_route()
            .map(|route| format!("SOCKS5 · {}", route.authority()))
            .unwrap_or_else(|| "Off".into())
    }
}

/// The sole blocking client builder for configurable routes. The profile and
/// explicit route always travel together so a later settings change can never
/// mistakenly redirect a client that already selected the no-proxy policy.
pub fn client_for(
    profile: &Profile,
    socks: Option<&SocksRoute>,
) -> Result<reqwest::blocking::Client, String> {
    let (connect, timeout) = match *profile {
        Profile::Ypt => (Duration::from_secs(15), Duration::from_secs(15)),
        Profile::Google => (Duration::from_secs(15), Duration::from_secs(20)),
        Profile::ConnectionTest { .. } => (Duration::from_secs(6), Duration::from_secs(8)),
    };
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(connect)
        .timeout(timeout)
        .user_agent(if *profile == Profile::Google { "Mpt" } else { crate::constants::USER_AGENT });
    builder = match (profile, socks) {
        (Profile::ConnectionTest { .. }, None) => builder.no_proxy(),
        (_, Some(route)) => builder.proxy(route.reqwest_proxy()?),
        // Normal automatic routing (an open VPN's TUN, or Windows configured
        // for all apps). Explicit SOCKS only routes the connections handed this
        // route; it doesn't install or change Windows' system proxy.
        (_, None) => builder,
    };
    builder.build().map_err(|e| classify_failure(socks, &e))
}

/// Keep authentication/connect failures short and operator-facing. The full
/// reqwest error frequently includes the requested URL, proxy credentials,
/// nested platform errors and diagnostic advice: none belongs in UI copy.
pub fn classify_failure(route: Option<&SocksRoute>, err: &reqwest::Error) -> String {
    let invalid_proxy = err.is_builder();
    if err.is_timeout() {
        return "Timed out. Check the network or SOCKS5 server.".into();
    }
    if invalid_proxy {
        return "Could not set up this connection route.".into();
    }
    if route.is_some() {
        "Could not connect through SOCKS5. Check the host, port and VPN server.".into()
    } else {
        "Could not reach the server. Check your connection.".into()
    }
}

/// The check exercises a real HTTPS endpoint using the exact route it reports.
/// It is a connection check, not an auth check: YPT's /time/ endpoint is safe
/// to use before sign-in and does not send or require a YPT token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
}

impl fmt::Display for TestResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

pub fn test_connection(profile: &Profile, route: Option<&SocksRoute>) -> TestResult {
    let client = match client_for(profile, route) {
        Ok(client) => client,
        Err(message) => return TestResult { ok: false, message },
    };
    let Profile::ConnectionTest { host, port, .. } = profile else {
        return TestResult { ok: false, message: "Invalid connection check target.".into() };
    };
    let started = Instant::now();
    let url = format!("https://{host}:{port}/time/");
    let result = client.get(&url).send();
    let elapsed = started.elapsed().as_millis();
    match result {
        Ok(response) if response.status().is_success() => TestResult {
            ok: true,
            message: format!("Connected · {elapsed} ms"),
        },
        Ok(response) => TestResult {
            ok: false,
            message: format!("Server returned HTTP {}.", response.status().as_u16()),
        },
        Err(error) => TestResult { ok: false, message: classify_failure(route, &error) },
    }
}

/// A check must not announce a result for a different draft after the user
/// edits it. `generation` invalidates stale replies; they are still allowed
/// to finish in the background and are ignored.
#[derive(Clone, Debug)]
pub struct ProxyCheckState {
    pub generation: u64,
    pub testing: Option<(String, bool)>,
    pub result: Option<TestResult>,
}

impl Default for ProxyCheckState {
    fn default() -> Self {
        Self { generation: 0, testing: None, result: None }
    }
}

impl ProxyCheckState {
    pub const TARGET: (&'static str, u16) = ("pi.tgclab.com", 443);

    pub fn route_key(route: Option<&SocksRoute>) -> String {
        match route {
            Some(route) => format!("socks:{}", route.url()),
            None => "automatic:system-or-direct".into(),
        }
    }

    /// Starting a new test invalidates prior replies. Changing the draft does
    /// the same without dropping results belonging to the already-saved route.
    pub fn invalidate_if_changed(&mut self, token: &str) -> bool {
        if self.testing.as_ref().is_some_and(|(current, _)| current != token) {
            self.generation = self.generation.wrapping_add(1);
            self.testing = None;
            self.result = None;
            return true;
        }
        false
    }

    pub fn clear_result(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.testing = None;
        self.result = None;
    }

    pub fn is_testing(&self) -> bool {
        self.testing.is_some()
    }

    /// Start with the preview settings the user is about to save, including
    /// explicit Off. Returns the route/client config for the worker, so a
    /// concurrent switch change can neither alter nor invalidate what is probed.
    pub fn start(&mut self, enabled: bool, route: Option<SocksRoute>, editing_form: bool) -> Option<(u64, String, bool, Option<SocksRoute>)> {
        let token = if enabled {
            let route = route.as_ref()?;
            format!("proxy:{}", route.url())
        } else {
            Self::route_key(None)
        };
        if !editing_form && self.testing.as_ref().is_some_and(|(current, _)| *current == token) {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.testing = Some((token, editing_form));
        self.result = None; // never show the previous endpoint's green result.
        Some((generation, self.testing.as_ref().unwrap().0.clone(), editing_form, route))
    }

    pub fn finish(&mut self, generation: u64, result: TestResult) -> bool {
        if generation != self.generation || self.testing.is_none() {
            return false;
        }
        self.testing = None;
        self.result = Some(result);
        true
    }
}

pub fn test_profile(route: Option<SocksRoute>) -> (Profile, &'static str, Option<SocksRoute>) {
    let saved = route.clone();
    (Profile::ConnectionTest {
        host: ProxyCheckState::TARGET.0,
        port: ProxyCheckState::TARGET.1,
        route,
    }, "", saved)
}

pub fn default_route() -> SocksRoute {
    SocksRoute { host: PROXY_DEFAULT_HOST.into(), port: PROXY_DEFAULT_PORT }
}

/// DNS resolution and the SOCKS5 handshake both happen only inside the
/// opt-in route. `socks5h` keeps DNS at the proxy, so a split-tunnel or
/// local-listener setup never needs the Windows adapters, routing table, WinHTTP
/// proxy or system resolver to be changed by Mpt.
///
/// A manual route is intentionally applied per request pool. It is not an
/// application-wide MITM hook or a global firewall rule: the updater remains
/// direct, and the browser/token endpoints are configured separately so the
/// app's UI loading does not require YPT to be reachable over the same path.
///
/// Updating saved settings replaces the client pool on the next request. The
/// already-running timer, auth, group and offline workers all use the same
/// `ApiClient` seam, so a running timer or a queued replay picks up the new
/// route without a restart or duplicate destination resolver.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_off_never_selects_a_manual_route() {
        let mut settings = SettingsState::default();
        assert!(!settings.proxy_enabled);
        assert!(settings.configured_proxy_route().is_none());
        settings.proxy_enabled = true;
        settings.proxy_host = "127.0.0.1".into();
        settings.proxy_port = 2080;
        assert_eq!(settings.configured_proxy_route().map(|r| r.authority()).as_deref(), Some("127.0.0.1:2080"));
        assert_eq!(settings.google_proxy_route(), settings.configured_proxy_route());
        settings.google_via_proxy = false;
        assert!(settings.google_proxy_route().is_none());
        assert!(settings.configured_proxy_route().is_some());
    }

    #[test]
    fn socks_hostnames_require_remote_dns_and_ipv6_is_bracketed() {
        let named = SocksRoute { host: "vpn.example".into(), port: 2080 };
        assert_eq!(named.url(), "socks5h://vpn.example:2080");
        assert!(named.reqwest_proxy().is_ok());
        let ipv6 = SocksRoute { host: "2001:db8::1".into(), port: 1080 };
        assert_eq!(ipv6.url(), "socks5h://[2001:db8::1]:1080");
        assert_eq!(ipv6.authority(), "[2001:db8::1]:1080");
        assert!(ipv6.reqwest_proxy().is_ok());
    }

    #[test]
    fn stale_check_reply_never_replaces_a_new_test_or_cleared_result() {
        let mut state = ProxyCheckState::default();
        let route = Some(SocksRoute { host: "127.0.0.1".into(), port: 10808 });
        let (first_id, _, _, _) = state.start(true, route.clone(), true).unwrap();
        // Clicking Test again restarts the check; the earlier reply cannot
        // complete the newer request or label it with the old result.
        let (second_id, _, _, _) = state.start(true, route.clone(), true).unwrap();
        assert_ne!(second_id, first_id);
        assert!(!state.finish(first_id, TestResult { ok: true, message: "Connected".into() }));
        assert!(state.is_testing());
        assert!(state.finish(second_id, TestResult { ok: true, message: "Connected".into() }));
        let (third_id, _, _, _) = state.start(false, None, true).unwrap();
        // A late success from the SOCKS draft cannot paint the direct draft green.
        assert!(!state.finish(second_id, TestResult { ok: true, message: "Connected".into() }));
        assert!(state.is_testing());
        state.clear_result();
        assert!(!state.finish(third_id, TestResult { ok: true, message: "Connected".into() }));
        assert!(state.testing.is_none());
        assert!(state.result.is_none());
    }

    #[test]
    fn draft_change_invalidates_only_the_matching_inflight_check() {
        let mut state = ProxyCheckState::default();
        let (first_id, _, _, _) = state.start(false, None, true).unwrap();
        // A saved-settings check may have been started with the same route key.
        state.testing.as_mut().unwrap().1 = false;
        assert!(!state.invalidate_if_changed(&ProxyCheckState::route_key(None)));
        assert!(state.testing.is_some());
        state.testing.as_mut().unwrap().1 = true;
        assert!(state.invalidate_if_changed("proxy:socks5h://127.0.0.1:1999"));
        assert!(!state.finish(first_id, TestResult { ok: true, message: "stale".into() }));
    }
}
