//! All live rooms.
//!
//! Joining and removing a room both hold the map lock, so a user can never join
//! a room that is being thrown away.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use uuid::Uuid;

use crate::limits::ROOM_GIVE_UP;
use crate::outbound::Outbound;
use crate::room::Room;
use crate::storage::Storage;

pub struct Registry {
    projects: PathBuf,
    grace: Duration,
    rooms: Mutex<HashMap<Uuid, Arc<Room>>>,
}

impl Registry {
    /// `grace` is how long an empty room waits for someone to come back.
    pub fn new(projects: PathBuf, grace: Duration) -> Self {
        Self {
            projects,
            grace,
            rooms: Mutex::new(HashMap::new()),
        }
    }

    fn rooms(&self) -> MutexGuard<'_, HashMap<Uuid, Arc<Room>>> {
        self.rooms.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn join(
        &self,
        id: Uuid,
        out: Outbound,
        user_id: &str,
        name: Option<&str>,
    ) -> (Arc<Room>, Vec<Value>) {
        let mut rooms = self.rooms();
        let room = rooms.entry(id).or_insert_with(|| {
            Arc::new(Room::new(
                id,
                Storage::new(self.projects.join(id.to_string())),
            ))
        });
        let members = room.join(out, user_id, name);
        (room.clone(), members)
    }

    pub fn get(&self, id: Uuid) -> Option<Arc<Room>> {
        self.rooms().get(&id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<Room>> {
        self.rooms().values().cloned().collect()
    }

    pub async fn persist(&self) {
        for room in self.all() {
            if let Err(e) = room.document.persist().await {
                tracing::error!(project = %room.id, "saving files failed: {e}");
            }
        }
    }

    /// Runs idle checks and drops rooms that have been empty for a while.
    pub async fn sweep(&self) {
        for room in self.all() {
            room.check_idle();
            let expired = || {
                room.empty_since()
                    .is_some_and(|at| at.elapsed() >= self.grace)
            };
            if !expired() {
                continue;
            }
            let saved = room.document.persist().await;
            let mut rooms = self.rooms();
            // Someone may have joined while the files were being written.
            let Some(empty_since) = room.empty_since().filter(|_| expired()) else {
                continue;
            };
            if saved.is_ok() && !room.document.is_dirty() {
                rooms.remove(&room.id);
            } else if empty_since.elapsed() >= ROOM_GIVE_UP {
                tracing::error!(project = %room.id, "dropping a room whose files could not be saved");
                rooms.remove(&room.id);
            }
        }
        let mut rooms = self.rooms();
        // A map never gives memory back on its own.
        if rooms.capacity() > 64 && rooms.capacity() > rooms.len() * 4 {
            rooms.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::channel;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn empty_rooms_are_saved_and_removed() {
        let dir = std::env::temp_dir().join(format!("rigo-reg-{}", Uuid::new_v4()));
        let registry = Registry::new(dir.clone(), Duration::ZERO);
        let id = Uuid::new_v4();
        let (out, _queue) = channel(CancellationToken::new());
        let (room, _) = registry.join(id, out.clone(), "u", None);
        room.write_file("a.txt", "isi").await.unwrap();
        registry.sweep().await;
        assert!(registry.get(id).is_some(), "an occupied room stays");
        room.leave("u", out.id);
        registry.sweep().await;
        assert!(registry.get(id).is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join(id.to_string()).join("a.txt")).unwrap(),
            "isi"
        );
        // The registry held the only other reference.
        assert_eq!(Arc::strong_count(&room), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_room_that_cannot_be_saved_is_kept_for_a_retry() {
        let blocked = std::env::temp_dir().join(format!("rigo-file-{}", Uuid::new_v4()));
        let registry = Registry::new(blocked.clone(), Duration::ZERO);
        let id = Uuid::new_v4();
        let (out, _queue) = channel(CancellationToken::new());
        let (room, _) = registry.join(id, out.clone(), "u", None);
        room.write_file("a.txt", "isi").await.unwrap();
        std::fs::write(&blocked, "a file where the projects directory should be").unwrap();
        room.leave("u", out.id);
        registry.sweep().await;
        assert!(registry.get(id).is_some());
        std::fs::remove_file(&blocked).unwrap();
        registry.sweep().await;
        assert!(registry.get(id).is_none());
        std::fs::remove_dir_all(blocked).unwrap();
    }
}
