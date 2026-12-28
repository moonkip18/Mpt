//! Port of the group-presence part of `lib/data/repositories/group_repository.dart`.
//!
//! Only the two calls the strip needs: `/logs/group/members/v2` for who is
//! studying right now, and the day's `/logs/group/member/ranks` (main API,
//! CDN fallback) as the fallback for accounts whose members feed omits `dl`.

use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::api::{ApiClient, ApiError};
use crate::constants::{DEFAULT_COUNTRY_ID, DEFAULT_VERSION, GROUP_MEMBERS, GROUP_MEMBER_RANKS, METADATA_CDN_URL};
use crate::models::{GroupMemberModel, GroupModel};
use crate::store::Store;

pub struct GroupRepository {
    api: Arc<Mutex<ApiClient>>,
    store: Arc<Mutex<Store>>,
}

impl GroupRepository {
    pub fn new(store: &Arc<Mutex<Store>>) -> Self {
        Self {
            api: Arc::new(Mutex::new(ApiClient::new(store.clone()))),
            store: store.clone(),
        }
    }

    fn with_client<F, T>(&self, f: F) -> Result<T, ApiError>
    where
        F: FnOnce(&ApiClient) -> Result<T, ApiError>,
    {
        let client = self.api.lock().unwrap_or_else(|e| e.into_inner());
        f(&client)
    }

    /// Group list from the splash-login payload (same source as
    /// `AuthRepository.fetchUserGroups`). `None` means the request failed;
    /// `Some(empty)` means the account really has no groups.
    pub fn refresh_user_groups(&self) -> Option<Vec<GroupModel>> {
        // Read-only splash call: a transient rejection must never delete the
        // stored JWT while the UI still considers the user signed in.
        let splash = crate::repositories::auth::AuthRepository::new_api(&self.api, &self.store)
            .fetch_splash(
                crate::constants::DEFAULT_LANGUAGE,
                crate::constants::DEFAULT_TIMEZONE,
                crate::constants::DEFAULT_VERSION,
            )?;
        let raw = splash
            .get("gs")
            .or_else(|| splash.get("groups"))
            .or_else(|| splash.get("userGroups"))
            .and_then(Value::as_array);
        Some(
            raw.map(|arr| {
                arr.iter()
                    .filter_map(Value::as_object)
                    .map(|g| GroupModel::from_json(&Value::Object(g.clone())))
                    .collect()
            })
            .unwrap_or_default(),
        )
    }

    /// GET `/logs/group/members/v2?groupID=…`. Tries the full parameter set
    /// first, then the bare `groupID` fallback, like Desky's `fetchMembers`.
    /// `None` means every request failed; `Some(empty)` is a real empty answer.
    pub fn fetch_members(&self, group_id: i64) -> Option<Vec<GroupMemberModel>> {
        let id = group_id.to_string();
        let country = DEFAULT_COUNTRY_ID.to_string();
        let version = DEFAULT_VERSION.to_string();
        let mut saw_response = false;
        for query in [
            vec![
                ("groupID", id.as_str()),
                ("countryID", country.as_str()),
                ("isLooking", "false"),
                ("version", version.as_str()),
            ],
            vec![("groupID", id.as_str())],
        ] {
            if let Ok(resp) = self.with_client(|c| c.get(GROUP_MEMBERS, Some(&query), None)) {
                if let Some(list) = extract_list(&resp.data) {
                    saw_response = true;
                    let members: Vec<GroupMemberModel> =
                        list.iter().map(GroupMemberModel::from_json).collect();
                    if !members.is_empty() {
                        return Some(members);
                    }
                }
            }
        }
        if saw_response { Some(vec![]) } else { None }
    }

    /// Today's group ranks, used when `fetch_members` does not carry live
    /// presence (`dl`). Tries the main API then the metadata CDN, with no
    /// `date` so YPT uses the account's own study-day timezone (Mpt's
    /// `/logs/day` lesson). `None` means both failed; `Some(empty)` is a real
    /// no-activity answer.
    pub fn fetch_today_ranks(&self, group_id: i64) -> Option<Vec<GroupMemberModel>> {
        let id = group_id.to_string();
        let country = DEFAULT_COUNTRY_ID.to_string();
        let query = vec![
            ("type", "day"),
            ("countryID", country.as_str()),
            ("categoryID", "0"),
            ("groupID", id.as_str()),
            ("isCam", "false"),
            ("page", "1"),
        ];
        let mut saw_valid = false;
        for base in [None, Some(METADATA_CDN_URL)] {
            if let Ok(resp) = self.with_client(|c| c.get(GROUP_MEMBER_RANKS, Some(&query), base)) {
                if resp.data.get("s").and_then(Value::as_bool) == Some(false) {
                    continue;
                }
                if let Some(list) = extract_list(&resp.data) {
                    saw_valid = true;
                    let mut members: Vec<GroupMemberModel> =
                        list.iter().map(GroupMemberModel::from_json).collect();
                    members.sort_by(|a, b| b.study_ms.cmp(&a.study_ms));
                    if !members.is_empty() {
                        return Some(members);
                    }
                }
            }
        }
        if saw_valid { Some(vec![]) } else { None }
    }
}

fn extract_list(data: &Value) -> Option<&Vec<Value>> {
    if let Some(arr) = data.as_array() {
        return Some(arr);
    }
    for key in ["ms", "members", "ranks", "list", "gs"] {
        if let Some(arr) = data.get(key).and_then(Value::as_array) {
            return Some(arr);
        }
    }
    None
}
