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
/// How many studying members the red strip shows, like the mock-up's 4 slots.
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
            last_online: true,
        }
    }

    fn run(&mut self, rx: Receiver<GroupCmd>) {
        loop {
            match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(GroupCmd::Shutdown) => break,
                Ok(GroupCmd::Select(id)) => {
                    self.selected = id;
                    self.refresh_selected();
                }
                Ok(GroupCmd::Refresh) => {
                    self.refresh_all();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }

            let now = Instant::now();
            if self.last_poll.is_none_or(|t| now.duration_since(t) >= POLL_INTERVAL) {
                self.poll();
            }
            if self
                .last_group_list
                .is_none_or(|t| now.duration_since(t) >= GROUP_LIST_INTERVAL)
            {
                self.load_groups();
            }
            // Coming back from offline: repopulate the strip right away.
            let online = !self.offline();
            if online && !self.last_online {
                self.refresh_selected();
            }
            self.last_online = online;
        }
    }

    fn offline(&self) -> bool {
        self.shared.lock().unwrap().offline.wants_offline()
    }

    fn load_groups(&mut self) {
        self.last_group_list = Some(Instant::now());
        if self.offline() {
            return;
        }
        let groups = self.repo.refresh_user_groups();
        let mut guard = self.shared.lock().unwrap();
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
    /// groups so the switcher can show who is live at a glance.
    fn poll(&mut self) {
        if self.offline() {
            return;
        }
        let mut groups: Vec<GroupModel> = self.shared.lock().unwrap().groups.groups.clone();
        if groups.is_empty() {
            groups = self.repo.refresh_user_groups();
            self.last_group_list = Some(Instant::now());
            self.shared.lock().unwrap().groups.groups = groups.clone();
        }
        if groups.is_empty() {
            return;
        }
        if self.selected.and_then(|id| groups.iter().find(|g| g.id == id)).is_none() {
            self.selected = groups.first().map(|g| g.id);
        }

        let selected = self.selected;
        let mut studying: Vec<GroupMemberModel> = Vec::new();
        let mut counts: HashMap<i64, usize> = HashMap::new();

        for group in &groups {
            // Fetch today's ranks first — these have the total study time for
            // today. The live members endpoint often lacks the `dl.sm` field.
            let mut members = self.repo.fetch_today_ranks(group.id);
            if members.is_empty() {
                // Fallback to the live members endpoint if ranks failed.
                members = self.repo.fetch_members(group.id);
            }

            // Count how many are actively studying right now (green dot).
            let live_count = members.iter().filter(|m| m.is_active()).count();
            counts.insert(group.id, live_count);

            if Some(group.id) == selected {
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
                studying = top;
            }
        }

        // Fetch avatars on this worker too, so the UI frame only reads disk.
        let mut seen = std::collections::HashSet::new();
        for member in &studying {
            let url = member.avatar_url();
            if seen.insert(url.clone()) {
                self.repo.prefetch_avatar(&url);
            }
        }

        let mut guard = self.shared.lock().unwrap();
        guard.groups.studying = studying;
        guard.groups.active_counts = counts;
        guard.groups.is_loading = false;
        guard.groups.last_updated = Some(chrono::Local::now());
    }
}
