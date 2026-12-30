# Mpt

Minimal desktop study timer for **[Yeolpumta / YPT](https://yeolpumta.com)**, written in Rust. It signs into your existing YPT account, so sessions you run on the PC land on the same account as your phone.

Dark, hairline-ruled, one red accent.

| Screen | Preview |
| --- | --- |
| Login | ![Login](docs/screenshots/login.png) |
| Studying | ![Running](docs/screenshots/home_running.png) |
| Mini player | ![Mini player](docs/screenshots/mini.png) |

## What it does

Seven things, on purpose:

1. **Timer** — start / pause (rest) / stop, written to YPT with `POST /study/start`, `POST /study/stop` and `POST /study/study-plan/rest`. A session snapshots itself to disk, so a crash or a restart restores it instead of losing the time.
   **Pomodoro** sits beside Stopwatch: editable focus (1–360 min) and break (1–180 min) durations (default 25 / 5), automatic Focus → local break → Ready transitions, `End focus` / `End break` controls, a drawn tomato on the focus clock, five synthesized chimes with preview, sound/notification toggles and a Windows toast. Focus completions go to YPT (or the offline queue); breaks stay local. The active block latches its targets and restores them from the snapshot, so editing settings mid-block never resizes it.
2. **Subjects** — the same subject list as the account, with colours. Pick one with a click before starting; the strip shows as many chips as fit and the `›` control lists all of them, with today's time beside each. While a session is running the list is locked, so a stray click cannot move minutes to the wrong subject.
3. **Today by subject** — the right-hand panel is always visible: every subject studied today with its hours, a thin bar sized against your biggest subject, and the live remainder of a running session folded in. Sessions logged on the phone count too, not just the ones started here.
4. **Offline queue** — a stop that cannot reach YPT is saved locally and replayed later — on the next sign-in, or with the *sync now* link in the panel. A duplicate guard asks the server whether that session is already there before posting, so a lost response does not become a double entry.
5. **Google sign-in** — when `GOOGLE_CLIENT_ID` is configured at build time, a Google button appears on the login screen. It uses the Desktop OAuth loopback + PKCE flow and verifies the returned ID token against Google's JWKS (issuer, audience, expiry, nonce).
6. **Opt-in SOCKS5 proxy** — off by default. When on, only YPT requests (and optionally Google's token/JWKS requests) go through `socks5h://host:port` with remote DNS; the updater stays direct, normal system/direct routing is untouched when off, and Windows proxy/VPN settings are never modified. Route changes apply to every API client on the next request without restarting workers, and the settings sheet has host/port validation, a status line and a real HTTPS connection test.
7. **Group presence** — the lower part of the right panel shows the top 4 members of the selected group by **today's study time**, not only people who are live right now. Each member gets a procedural **studicon** character (a small drawn figure whose expression and energy grow with hours studied, with blinking eyes and a pulsing glow while they are studying), plus their name and today's time. A group switcher menu lets you pick among your groups (auto-sized to the group names, with a live count badge and a dot per other group); the panel shows `No activity today` when nobody in the group has studied yet. Presence refreshes every 30 seconds and pauses while offline.

Plus a **mini player**: the same window, shrunk to 360×148 and pinned on top, with subject, clock and the two actions that matter.

## Install

Grab one of the assets from the [releases page](https://github.com/moonkip18/Mpt/releases): `Mpt-windows-x64.zip` (portable zip), `Mpt.exe` (bare executable, also what the in-app updater downloads), or `Mpt-Setup-<version>.exe` (per-user installer). Unzip the archive anywhere and run `mpt.exe`. Settings and the session snapshot live in `%APPDATA%\Mpt`; delete that folder to reset the app. If it ever closes on its own, `%APPDATA%\Mpt\crash.log` holds the reason.

## Build

Rust 1.85 or newer (the crate uses edition 2024).

```sh
cargo build --release
```

The exe lands at `target/release/mpt.exe`. On Windows the MSVC toolchain is the path of least resistance; `cargo check` is enough if you only want to confirm the code compiles. The icon and version stamp in `assets/app.rc` are compiled only by MSVC (it owns `rc.exe`), so a GNU build simply produces a plain exe.

CI builds every push and attaches the zip to tagged releases, so you do not need a local toolchain to get a binary — see `.github/workflows/build.yml`. Every run keeps the zip under *Actions → build → Artifacts*; tagged pushes also create a release with the zip attached.

A `.env` is optional and only needed for Google sign-in:

```powershell
copy .env.example .env    # fill GOOGLE_CLIENT_ID / GOOGLE_CLIENT_SECRET
```

Release builds receive `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` from repository secrets in GitHub Actions. Without either source the Google button is hidden; e-mail and password always works.

## Where things live

| File | Job |
| --- | --- |
| `src/main.rs` | window, frame loop, resize edges, closing and sign-out teardown |
| `src/ui/` | login screen, study screen, mini player |
| `src/timer.rs` | the session state machine, on its own thread |
| `src/groups.rs` | group presence polling, on its own thread |
| `src/repositories/` | the YPT calls: auth, subjects, timer, offline queue, groups |
| `src/daily_stats.rs` | turning `/logs/day` into per-subject totals |
| `src/state.rs` | one shared snapshot the UI and the workers both read |
| `src/updater.rs` | quiet GitHub Release check, download and self-swap |
| `src/background.rs` | the quiet drifting backdrop |
| `src/store.rs` | `%APPDATA%\Mpt` — prefs, session snapshot, crash log |

Network work never runs on the UI thread: auth, the timer, group presence, and the offline queue each own a worker that reports back through the shared snapshot.

## Known limits

- YPT's API is private and undocumented, so a server change can break the client.
- Phone → PC session mirroring is read-only on purpose. Adopting a session that started on the phone and then stopping it would make YPT count those minutes twice, so you get a `PHONE LIVE` badge and live totals instead.
- No tray icon, no second-instance forwarding.
- Group presence is read-only and capped at the top 4 members of one group at a time; avatars are local drawings, not YPT's CDN images.

Unofficial client. Not affiliated with Yeolpumta.
