//! People the relay knows something about: roles, bans, allow list, limits. Kept in memory (only those with a
//! record, never everyone who posted) and written through to the database.
use crate::store::{Res, Store, WTx};
use crate::util::{Key32, hex, now, unhex};
use hashbrown::HashMap;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Role { Viewer, Moderator, Admin, Owner }
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status { #[default] Active, Banned, Muted }

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RateOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub events_per_minute: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub req_per_minute: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub status: Status,
    pub allowed: bool,
    pub denied: bool,
    pub role: Option<Role>,
    /// may use the relay through agents
    pub mcp: bool,
    pub notes: String,
    pub tags: Vec<String>,
    pub rate_limit: Option<RateOverride>,
    pub blossom_quota: Option<u64>,
    pub nip05_name: Option<String>,
    pub invited_by: Option<String>,
    pub ban_reason: Option<String>,
    pub allow_reason: Option<String>,
    pub created_at: u64,
}

pub struct Users {
    map: RwLock<HashMap<Key32, Arc<User>>>,
    owners: Vec<Key32>,
    /// NIP-62: pubkey → everything up to this time is gone and stays gone
    vanished: RwLock<HashMap<Key32, u64>>,
    /// accepted events not yet added to the `seen` table
    touched: Mutex<HashMap<Key32, (u64, u32)>>,
}

impl Users {
    pub fn load(store: &Store, owners: Vec<Key32>) -> Users {
        let map = store.kv_list::<User>("user").into_iter().filter_map(|(k, u)| Some((unhex(&k)?, Arc::new(u)))).collect();
        let vanished = store.kv_list::<u64>("vanish").into_iter().filter_map(|(k, t)| Some((unhex(&k)?, t))).collect();
        Users { map: RwLock::new(map), owners, vanished: RwLock::new(vanished), touched: Default::default() }
    }
    pub fn get(&self, pk: &Key32) -> Option<Arc<User>> {
        self.map.read().get(pk).cloned()
    }
    pub fn all(&self) -> Vec<(Key32, Arc<User>)> {
        self.map.read().iter().map(|(k, u)| (*k, u.clone())).collect()
    }
    pub fn owners(&self) -> &[Key32] {
        &self.owners
    }
    pub fn role(&self, pk: &Key32) -> Option<Role> {
        if self.owners.contains(pk) { Some(Role::Owner) } else { self.map.read().get(pk).and_then(|u| u.role) }
    }
    /// Owners, admins and moderators.
    pub fn is_staff(&self, pk: &Key32) -> bool {
        self.role(pk).is_some_and(|r| r >= Role::Moderator)
    }
    pub fn is_member(&self, pk: &Key32) -> bool {
        self.role(pk).is_some() || self.map.read().get(pk).is_some_and(|u| u.allowed && u.status != Status::Banned && !u.denied)
    }
    pub fn vanished_at(&self, pk: &Key32) -> Option<u64> {
        self.vanished.read().get(pk).copied()
    }
    pub fn set_vanished(&self, pk: Key32, at: u64) {
        self.vanished.write().insert(pk, at);
    }
    pub fn by_nip05(&self, name: &str) -> Option<Key32> {
        self.map.read().iter().find(|(_, u)| u.nip05_name.as_deref() == Some(name) && u.status != Status::Banned).map(|(k, _)| *k)
    }

    /// Changes a record in memory and returns what to persist.
    pub fn edit(&self, pk: &Key32, f: impl FnOnce(&mut User)) -> Arc<User> {
        let mut m = self.map.write();
        let mut u = m.get(pk).map_or_else(|| User { created_at: now(), ..Default::default() }, |u| (**u).clone());
        f(&mut u);
        let u = Arc::new(u);
        m.insert(*pk, u.clone());
        u
    }
    pub fn drop(&self, pk: &Key32) {
        self.map.write().remove(pk);
        self.touched.lock().remove(pk);
    }

    pub fn touch(&self, pk: &Key32) {
        let mut t = self.touched.lock();
        let e = t.entry(*pk).or_insert((0, 0));
        *e = (now(), e.1 + 1);
    }
    pub fn take_touched(&self) -> HashMap<Key32, (u64, u32)> {
        std::mem::take(&mut *self.touched.lock())
    }
}

pub fn persist(w: &mut WTx, pk: &Key32, u: &User) -> Res<()> {
    w.kv_put("user", &hex(pk), u)
}
