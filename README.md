# Mpt

Minimal desktop study timer for **[Yeolpumta / YPT](https://yeolpumta.com)**, written in Rust. It signs into your existing YPT account, so sessions you run on the PC land on the same account as your phone.

Dark, hairline-ruled, one red accent.

| Screen | Preview |
| --- | --- |
| Login | ![Login](docs/screenshots/login.png) |
| Studying | ![Running](docs/screenshots/home_running.png) |
| Mini player | ![Mini player](docs/screenshots/mini.png) |

## What it does

Five things, on purpose:

1. **Timer** — start / pause (rest) / stop, written to YPT with `POST /study/start`, `POST /study/stop` and `POST /study/study-plan/rest`. A session snapshots itself to disk, so a crash or a restart restores it instead of losing the time.
2. **Subjects** — the same subject list as the account, with colours. Pick one with a click before starting; the strip shows as many chips as fit and the `›` control lists all of them, with today's time beside each. While a session is running the list is locked, so a stray click cannot move minutes to the wrong subject.
3. **Today by subject** — the right-hand panel is always visible: every subject studied today with its hours, a thin bar sized against your biggest subject, and the live remainder of a running session folded in. Sessions logged on the phone count too, not just the ones started here.
4. **Offline queue** — a stop that cannot reach YPT is saved locally and replayed later — on the next sign-in, or with the *sync now* link in the panel. A duplicate guard asks the server whether that session is already there before posting, so a lost response does not become a double entry.
5. **Group presence** — the lower part of the right panel shows the top 4 members of the selected group by **today's study time**, not only people who are live right now. Each member gets a procedural **studicon** character (a small drawn figure whose expression and energy grow with hours studied, with blinking eyes and a pulsing glow while they are studying), plus their name and today's time. A group switcher menu lets you pick among your groups (auto-sized to the group names, with a live count badge and a dot per other group); the panel shows `No activity today` when nobody in the group has studied yet. Presence refreshes every 30 seconds and pauses while offline.

Plus a **mini player**: the same window, shrunk to 360×148 and pinned on top, with subject, clock and the two actions that matter.

## What's new in 1.2.3

- A small, unobtrusive **settings dot** (a faint gear in the title bar's empty area) now consolidates every app-level setting in one place: the seasonal snow feature (on and permanent by default, toggleable at any time), snowfall density, the study-day rollover hour, the YPT language and timezone, and offline mode. Changes save automatically and take effect immediately, with eased, damped control animations.
- Interactive snow inspired by Snowhush: the pointer is a physical force in the app's snow world. Moving the cursor drags a wake through falling flakes, carves through settled drifts, throws up powder grains and pushes displaced snow to either side — while snowflakes are now original embedded six-fold crystal textures and settled banks use a baked granular snow tile, so they read as real snow rather than dots. The whole feature is enabled by default and can be switched off from the settings dot (which also removes the Santa hats and stops the extra snow repaints).
- A quiet Christmas theme: slow, gentle snowfall that lives in the app's own drifting backdrop (painted behind the UI, sharing its depth and dimming rather than sitting on top as an overlay), plus small Santa hats on the studicon characters.
- The snow is dynamic, not static: organic six-armed snowflakes fall in three depth layers with a gentle two-tone drift and slow tumble — no artificial glow. They land on the surfaces of the app and gradually accumulate into soft, scalloped mounds along the bottom lines and edges, the hairlines and dividers, the clock and header numbers, the study buttons, subject chips, stat bars and every section of the app. Accumulation ramps in slowly over the first couple of minutes so snow builds up progressively instead of appearing at once; piles slump, avalanche, slough off ledge ends and cascade onto whatever is below before settling into a cosy equilibrium. Near flakes pass in front of the UI so you can watch them land, while far flakes drift behind it for depth.
- Fixed a startup crash in the snow accumulation heightmap (an out-of-bounds index when a flake landed at the far right edge).
- Everything holiday-related is isolated in `src/holiday.rs` behind a `HOLIDAY_ENABLED` compile-time flag and a persisted `SNOW_ENABLED` runtime switch — flip the flag off (or delete the module and its `holiday::` call sites) to remove the theme cleanly in a future release. Its snowflake and grain textures are embedded in the binary; no external downloads or new dependencies.
- Improved in-app auto-update: checks GitHub for a newer release on every launch (and again when returning to the app after a cooldown). Clicking the update label shows an inline progress bar with live percentage and download speed; when the download finishes, a **Restart** button replaces it and applies the update on click.

## Earlier in 1.2.2

- Fixed offline auto-replay: the connectivity probe now makes a real authenticated request, so a dropped connection no longer exits offline mode prematurely and burns through the retry cap on queued sessions.
- Enqueues from the timer thread now refresh the offline worker's shared queue immediately, so queued stops show up in the panel and trigger replay without waiting for the next launch.
- Signing out now clears the offline queue and the active session snapshot, so switching accounts can never replay one account's sessions onto another.
- Pausing no longer wipes the other subjects' totals from the day's panel when a stop response omits daily totals.
- Group presence no longer deletes the stored sign-in token on a transient rejection, and its read-only splash call now reuses the shared store.
- Google sign-in responses are valid HTTP, and Escape cancels a pending Google sign-in instead of blocking the auth worker for 180 seconds.
- The in-app updater fixes a version-comparison typo and verifies the downloaded executable against GitHub's SHA-256 digest before applying it.
- Settings defaults are consistent across the app, the day-reset hour is honoured in daily-log queries, persistence writes are atomic, mutex poisoning no longer cascades across threads, and the header/panel totals and date always agree.

## Earlier in 1.2.1

- Queued offline sessions now replay automatically once the connection returns, even when offline mode was only inferred from a dropped connection (and the queue is probed again when the window regains focus).
- Signing out resets the boot/settle state, so the next account waits for its own timer bootstrap.
- Group presence now stops all polling while signed out, keeps the last known group list when a refresh fails, shows a `Loading…` state while switching groups, and refreshes non-selected groups less often (selected group every 30 s, others every 2 min).
- Offline sync stops the pass on a dead network instead of timing out once per queued session, and skips sessions that hit the 10-attempt retry cap.
- The in-app updater only offers strictly newer versions, so a lower release tag can never trigger a downgrade.
- Removed the unused avatar cache/prefetch and CDN avatar helper path; studicons are drawn locally.
- Added unit tests for daily stats, offline queue persistence/retry, timer snapshot restore, API client request/error handling and updater version comparison.

## Earlier in 1.2

- Group presence reached the study screen with the studicon avatar strip, live indicators, group switcher dropdown and an empty-state placeholder.
- Sign-out no longer blocks the UI thread while stopping a live session.
- Offline queue persistence, token expiry handling, timer rest/rollover/snapshot edge cases and update rollback were hardened.
- Visual polish: smooth hover/menu transitions, faster long-name ellipsizing, and the mini player shares the same ellipsis helper.

## How the numbers stay honest

`/logs/day` returns both per-subject totals (`ss`) and the raw session list (`ls`). Summing both double counts every subject. Mpt parses the payload once, in `src/daily_stats.rs`:

- Each list is summed on its own, then the larger total wins per subject — so a session YPT stored in only one of them still shows, and one stored in both is still counted once.
- A dated request that comes back empty is retried without `date`, because YPT buckets the day in the account's timezone, which may not be the machine's.
- The panel refreshes every 30 s, on window focus, and after every stop.
- The running session is added as a *delta* (`elapsed − last synced`), so a pause that already reached the server is never counted again.
- The panel therefore matches the phone, plus the seconds not yet sent.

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

Without it the Google button is hidden; e-mail and password always works.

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
