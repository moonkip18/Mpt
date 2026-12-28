//! Live group presence on its own worker thread — the Rust counterpart of
//! Desky's `_loadMembersSilently` in `group_detail_screen.dart`.
//!
//! Polls the selected group every 30 s and every other group more slowly for
//! the `3 studying` dots on the switcher. Never touches the API while offline.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::models::{GroupMemberModel, GroupModel};
use crate::repositories::group::GroupRepository;
use crate::state::Shared;

#[derive(Debug)]
pub enum GroupCmd {
    /// Selection changed in the strip or switcher; refresh immediately.
    Select(Option<i64>),
    /// Account signed in or regained focus; reload groups and presence.
    Refresh,
    Shutdown,
}

const POLL_INTERVAL: Duration = Duration::from_secs(30);
const GROUP_LIST_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Non-selected groups only contribute a live dot/count, so refresh them
/// far less often than the group the strip is actually showing.
const OTHER_GROUPS_INTERVAL: Duration = Duration::from_secs(120);
/// How many studying members the strip shows, like the mock-up's 4 slots.
pub const STRIP_SLOTS: usize = 4;

pub fn spawn_group_thread(
    shared: Arc<Mutex<Shared>>,
    repo: Arc<GroupRepository>,
) -> Sender<GroupCmd> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut ctrl = GroupController::new(shared, repo);
        ctrl.run(rx);
    });
    tx
}

struct GroupController {
    shared: Arc<Mutex<Shared>>,
    repo: Arc<GroupRepository>,
    selected: Option<i64>,
    last_poll: Option<Instant>,
    last_group_list: Option<Instant>,
    last_other_counts: Option<Instant>,
    last_online: bool,
}

impl GroupController {
    fn new(shared: Arc<Mutex<Shared>>, repo: Arc<GroupRepository>) -> Self {
        Self {
            shared,
            repo,
            selected: None,
            last_poll: None,
            last_group_list: None,
            last_other_counts: None,
            last_online: true,
        }
    }

    fn run(&mut self, rx: Receiver<GroupCmd>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(GroupCmd::Shutdown) => break,
                Ok(GroupCmd::Select(id)) => {
                    self.selected = id;
                    if id.is_some() {
                        // Clear the previous group's members right away so the
                        // strip never shows the wrong people under a new name
                        // while the fetch is in flight.
                        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                        guard.groups.studying.clear();
                        guard.groups.is_loading = true;
                        drop(guard);
                    }
                    if id.is_some() && self.authenticated() && !self.offline() {
                        self.refresh_selected();
                    }
                }
                Ok(GroupCmd::Refresh) => {
                    if self.authenticated() && !self.offline() {
                        self.refresh_all();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }

            if !self.authenticated() {
                // Signed out: no network work at all. `auth::logout` resets the
                // shared group state; the next sign-in sends Refresh.
                self.last_poll = None;
                self.last_group_list = None;
                self.last_online = true;
                continue;
            }

            let now = Instant::now();
            let online = !self.offline();
            if online {
                if self.last_poll.is_none_or(|t| now.duration_since(t) >= POLL_INTERVAL) {
                    self.poll();
                }
                if self
                    .last_group_list
                    .is_none_or(|t| now.duration_since(t) >= GROUP_LIST_INTERVAL)
                {
                    self.load_groups();
                }
            } else {
                // Keep the backoff timestamps fresh while offline so we do not
                // attempt a poll on every 500 ms loop tick.
                self.last_poll = Some(now);
                self.last_group_list = Some(now);
            }
            // Coming back from offline: repopulate the strip right away.
            if online && !self.last_online {
                self.refresh_selected();
            }
            self.last_online = online;
        }
    }

    fn authenticated(&self) -> bool {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).auth.is_authenticated()
    }

    fn offline(&self) -> bool {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).offline.wants_offline()
    }

    fn load_groups(&mut self) {
        if self.offline() || !self.authenticated() {
            return;
        }
        self.last_group_list = Some(Instant::now());
        let Some(groups) = self.repo.refresh_user_groups() else {
            // Failed request: keep the last known list instead of blanking the panel.
            return;
        };
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.groups.groups = groups;
        // If the selected group disappeared (left on the phone), fall back to the first.
        let valid = guard.groups.selected_group(self.selected).map(|g| g.id);
        if valid.is_none() {
            self.selected = guard.groups.groups.first().map(|g| g.id);
        }
    }

    fn refresh_all(&mut self) {
        self.load_groups();
        self.refresh_selected();
    }

    fn refresh_selected(&mut self) {
        self.last_poll = Some(Instant::now());
        self.poll();
    }

    /// One pass: selected group's studying list, plus counts for the other
    /// groups (cached between `OTHER_GROUPS_INTERVAL` passes) so the switcher
    /// can show who is live at a glance without hammering every group.
    fn poll(&mut self) {
        if self.offline() || !self.authenticated() {
            return;
        }
        let mut groups: Vec<GroupModel> = self.shared.lock().unwrap_or_else(|e| e.into_inner()).groups.groups.clone();
        if groups.is_empty() {
            if let Some(fetched) = self.repo.refresh_user_groups() {
                self.last_group_list = Some(Instant::now());
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).groups.groups = fetched.clone();
                groups = fetched;
            }
        }
        if groups.is_empty() {
            return;
        }
        if self.selected.and_then(|id| groups.iter().find(|g| g.id == id)).is_none() {
            self.selected = groups.first().map(|g| g.id);
        }

        let selected = self.selected;
        let fetch_others = self
            .last_other_counts
            .is_none_or(|t| t.elapsed() >= OTHER_GROUPS_INTERVAL);
        let mut studying: Option<Vec<GroupMemberModel>> = None;
        let mut counts: HashMap<i64, usize> =
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).groups.active_counts.clone();

        for group in &groups {
            let is_selected = Some(group.id) == selected;
            if !is_selected && !fetch_others {
                continue;
            }
            // Today's ranks first — they carry the day's total study time.
            // The live members endpoint is the fallback when ranks are empty.
            let members = match self.repo.fetch_today_ranks(group.id) {
                Some(ranks) if !ranks.is_empty() => Some(ranks),
                other => match self.repo.fetch_members(group.id) {
                    Some(members) => Some(members),
                    None => other,
                },
            };
            // None means the network failed: leave this group's previous state
            // alone instead of flashing "no activity".
            let Some(members) = members else { continue; };

            // Count how many are actively studying right now (green dot).
            let live_count = members.iter().filter(|m| m.is_active()).count();
            counts.insert(group.id, live_count);

            if is_selected {
                // Show the top 4 by today's study time, not just those live.
                let mut top: Vec<GroupMemberModel> = members
                    .into_iter()
                    .filter(|m| m.study_ms > 0)
                    .collect();
                top.sort_by(|a, b| {
                    b.study_ms
                        .cmp(&a.study_ms)
                        .then_with(|| a.name.cmp(&b.name))
                });
                studying = Some(top);
            }
        }

        if fetch_others {
            self.last_other_counts = Some(Instant::now());
        }
        let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(studying) = studying {
            guard.groups.studying = studying;
        }
        guard.groups.active_counts = counts;
        guard.groups.is_loading = false;
        guard.groups.last_updated = Some(chrono::Local::now());
    }
}
