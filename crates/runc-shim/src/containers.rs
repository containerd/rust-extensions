/*
   Copyright The containerd Authors.

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
*/

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use tokio::sync::{
    mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender},
    OwnedRwLockWriteGuard, RwLock,
};

use crate::container::Container;

/// A container behind a lock of its own: `None` until it is created and again
/// once it is deleted.
pub type Slot = Arc<RwLock<Option<Container>>>;

/// The containers of this shim by id.
///
/// A container's lock is held across the runtime calls made for it, which can
/// take long. The lock on the map never is, so that one container's runtime
/// call doesn't hold up the others.
#[derive(Clone, Default)]
pub struct Containers(Arc<Mutex<HashMap<String, Entry>>>);

struct Entry {
    slot: Slot,
    exits: UnboundedSender<Exit>,
}

/// A child of the shim that exited. It may be any container's process, or a
/// runtime the shim ran.
#[derive(Clone, Copy, Debug)]
pub struct Exit {
    pub pid: i32,
    pub code: i32,
}

impl Containers {
    pub fn get(&self, id: &str) -> Option<Slot> {
        self.0.lock().unwrap().get(id).map(|e| e.slot.clone())
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }

    /// Queues `exit` for every container, including those being created: the
    /// pid of a process that exits right away isn't known until the runtime
    /// call that started it is over, and with it the hold on the lock.
    pub fn notify_exit(&self, exit: Exit) {
        for entry in self.0.lock().unwrap().values() {
            // Fails only for a container that is being deleted.
            let _ = entry.exits.send(exit);
        }
    }

    /// Takes `id` for a container about to be created, and locks its slot
    /// until then. Also returns the exits from here on, which end once the
    /// container is removed. `None` if the id is in use.
    pub fn reserve(&self, id: &str) -> Option<(Reservation, UnboundedReceiver<Exit>)> {
        let mut containers = self.0.lock().unwrap();
        if containers.contains_key(id) {
            return None;
        }
        let slot = Slot::default();
        let guard = slot.clone().try_write_owned().expect("a new lock is free");
        let (tx, rx) = unbounded_channel();
        let entry = Entry {
            slot: slot.clone(),
            exits: tx,
        };
        containers.insert(id.to_string(), entry);
        let reservation = Reservation {
            containers: self.clone(),
            id: id.to_string(),
            slot,
            guard: Some(guard),
        };
        Some((reservation, rx))
    }

    /// Removes `id` if it still stands for `slot`, and not for a container
    /// created since.
    pub fn remove(&self, id: &str, slot: &Slot) {
        let mut containers = self.0.lock().unwrap();
        if containers
            .get(id)
            .is_some_and(|e| Arc::ptr_eq(&e.slot, slot))
        {
            containers.remove(id);
        }
    }
}

/// An id taken for a container being created. Dropping it gives the id back,
/// also when the request is cancelled half way.
pub struct Reservation {
    containers: Containers,
    id: String,
    slot: Slot,
    guard: Option<OwnedRwLockWriteGuard<Option<Container>>>,
}

impl Reservation {
    pub fn slot(&self) -> Slot {
        self.slot.clone()
    }

    pub fn fill(mut self, container: Container) {
        if let Some(mut guard) = self.guard.take() {
            *guard = Some(container);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.guard.is_some() {
            self.containers.remove(&self.id, &self.slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slower of two Deletes must leave a container created since alone.
    #[test]
    fn remove_stale_slot() {
        let containers = Containers::default();
        let (old, _exits) = containers.reserve("c").expect("a free id");
        let old_slot = old.slot();
        containers.remove("c", &old_slot);
        let (_new, _exits) = containers.reserve("c").expect("the id is free again");

        containers.remove("c", &old_slot);
        assert!(containers.get("c").is_some());
    }
}
