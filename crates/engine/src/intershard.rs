//! Multi-shard foundation: `InterShardMemory` store, portal structures, and
//! cross-shard creep transfer queue between independent `World` instances.

use crate::atom;
use crate::constants::{CREEP_LIFE_TIME, INTER_SHARD_MEMORY_LIMIT};
use crate::doc::{Doc, DocRef, Obj, Val};
use crate::runner::{RunJob, RunOutput};
use crate::tick::{TickEngine, TickSummary};
use crate::world::{RoomSnapshot, World};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use util::jsstr::JsStr;

/// Error returned by `InterShardMemoryStore` operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterShardError {
    /// Payload exceeds the Screeps 100 KB (`102_400` byte) cap.
    SizeLimitExceeded { bytes: usize, limit: usize },
    /// Shard name was empty.
    EmptyShardName,
    /// User ID was empty.
    EmptyUserId,
}

/// Thread-safe, shard-partitioned `InterShardMemory` store.
///
/// Enforces local-writer / remote-reader semantics: a shard writes only to its
/// own `(shard, user_id)` slot via [`set_local`] and reads other shards via
/// [`get_remote`]. Each slot is strictly capped at
/// [`INTER_SHARD_MEMORY_LIMIT`] bytes (100 KB).
#[derive(Clone, Default)]
pub struct InterShardMemoryStore {
    inner: Arc<Mutex<HashMap<(String, String), JsStr>>>,
}

impl InterShardMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the local shard's memory for `user_id` (`""` if unset).
    pub fn get_local(&self, shard: &str, user_id: &str) -> String {
        let g = self.inner.lock().unwrap();
        g.get(&(shard.to_string(), user_id.to_string()))
            .map(JsStr::to_utf8_lossy)
            .unwrap_or_default()
    }

    /// Writes `data` into the local shard's memory for `user_id`.
    ///
    /// Rejects payloads larger than [`INTER_SHARD_MEMORY_LIMIT`] bytes without
    /// modifying the previously stored value.
    pub fn set_local(&self, shard: &str, user_id: &str, data: &str) -> Result<(), InterShardError> {
        if shard.is_empty() {
            return Err(InterShardError::EmptyShardName);
        }
        if user_id.is_empty() {
            return Err(InterShardError::EmptyUserId);
        }
        if data.len() > INTER_SHARD_MEMORY_LIMIT {
            return Err(InterShardError::SizeLimitExceeded {
                bytes: data.len(),
                limit: INTER_SHARD_MEMORY_LIMIT,
            });
        }
        let mut g = self.inner.lock().unwrap();
        g.insert(
            (shard.to_string(), user_id.to_string()),
            JsStr::from_utf8(data),
        );
        Ok(())
    }

    /// Reads another shard's memory for `user_id` (`""` if unset).
    pub fn get_remote(&self, target_shard: &str, user_id: &str) -> String {
        self.get_local(target_shard, user_id)
    }

    /// Returns a snapshot of all remote shards' memory values for `user_id`
    /// (excluding `local_shard`), suitable for lock-free injection into a V8
    /// isolate tick.
    pub fn snapshot_remote_map(&self, local_shard: &str, user_id: &str) -> HashMap<String, String> {
        let g = self.inner.lock().unwrap();
        let mut out = HashMap::new();
        for ((shard, uid), val) in g.iter() {
            if uid == user_id && shard != local_shard {
                out.insert(shard.clone(), val.to_utf8_lossy());
            }
        }
        out
    }

    /// Copies the user's `world.users[uid].inter_shard_memory` into the hub
    /// store, rejecting oversized values cleanly (leaving the previous slot
    /// intact).
    pub fn sync_from_world(
        &self,
        shard: &str,
        world: &World,
    ) -> Vec<(String, InterShardError)> {
        let mut errs = Vec::new();
        for (uid, user) in &world.users {
            let s = user.inter_shard_memory.to_utf8_lossy();
            if !s.is_empty() {
                if let Err(e) = self.set_local(shard, uid, &s) {
                    errs.push((uid.clone(), e));
                }
            }
        }
        errs
    }
}

/// Destination of a cross-shard (or inter-room) portal structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortalDestination {
    pub shard: String,
    pub room: String,
}

/// Constructs a Screeps `portal` structure document with `structureType: "portal"`,
/// `destination: { shard, room }`, and optional `decayTime`.
#[allow(clippy::too_many_arguments)]
pub fn make_portal_doc(
    id: &str,
    seq: u64,
    room: &str,
    x: i32,
    y: i32,
    dest_shard: &str,
    dest_room: &str,
    decay_time: Option<u64>,
) -> DocRef {
    let mut dest = Obj::new();
    dest.set(atom!("shard"), Val::str(dest_shard));
    dest.set(atom!("room"), Val::str(dest_room));

    let mut obj = Obj::new();
    obj.set(atom!("_id"), Val::str(id));
    obj.set(atom!("type"), Val::str("portal"));
    obj.set(atom!("structureType"), Val::str("portal"));
    obj.set(atom!("room"), Val::str(room));
    obj.set(atom!("x"), Val::Num(x as f64));
    obj.set(atom!("y"), Val::Num(y as f64));
    obj.set(atom!("destination"), Val::Obj(dest));
    if let Some(dt) = decay_time {
        obj.set(atom!("decayTime"), Val::Num(dt as f64));
    }
    Doc::new(seq, obj)
}

/// Extracts `{ shard, room }` from a portal document, if present.
pub fn portal_destination(doc: &DocRef) -> Option<PortalDestination> {
    if doc.get("type").and_then(Val::as_str) != Some("portal") {
        return None;
    }
    let dest = doc.get("destination").and_then(Val::as_obj)?;
    let shard = dest.get("shard").and_then(Val::as_str)?;
    let room = dest.get("room").and_then(Val::as_str)?;
    if shard.is_empty() || room.is_empty() {
        return None;
    }
    Some(PortalDestination {
        shard: shard.to_string(),
        room: room.to_string(),
    })
}

/// Remaining ticks before a portal decays (`None` if unstable/permanent).
pub fn portal_ticks_to_decay(doc: &DocRef, game_time: u64) -> Option<u64> {
    let dt = doc.get("decayTime").and_then(Val::as_f64)?;
    if !dt.is_finite() {
        return None;
    }
    Some((dt.max(0.0) as u64).saturating_sub(game_time))
}

/// Returns `true` if `doc` is a portal whose `decayTime` has elapsed.
pub fn portal_is_expired(doc: &DocRef, game_time: u64) -> bool {
    if doc.get("type").and_then(Val::as_str) != Some("portal") {
        return false;
    }
    match doc.get("decayTime").and_then(Val::as_f64) {
        Some(dt) if dt.is_finite() => (dt as u64) <= game_time,
        _ => false,
    }
}

/// Queued creep transfer emitted when a creep steps onto a cross-shard portal.
#[derive(Clone, Debug)]
pub struct CrossShardCreepTransfer {
    pub from_shard: String,
    pub to_shard: String,
    pub from_room: String,
    pub to_room: String,
    pub user_id: String,
    pub creep_doc: Obj,
}

/// Thread-safe FIFO queue of in-flight cross-shard creep transfers.
#[derive(Clone, Default)]
pub struct CrossShardTransferQueue {
    inner: Arc<Mutex<VecDeque<CrossShardCreepTransfer>>>,
}

impl CrossShardTransferQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, transfer: CrossShardCreepTransfer) {
        let mut g = self.inner.lock().unwrap();
        g.push_back(transfer);
    }

    /// Drains all transfers destined for `target_shard` in FIFO order, leaving
    /// transfers for other shards intact.
    pub fn drain_for_shard(&self, target_shard: &str) -> Vec<CrossShardCreepTransfer> {
        let mut g = self.inner.lock().unwrap();
        let mut ready = Vec::new();
        let mut keep = VecDeque::with_capacity(g.len());
        while let Some(item) = g.pop_front() {
            if item.to_shard == target_shard {
                ready.push(item);
            } else {
                keep.push_back(item);
            }
        }
        *g = keep;
        ready
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Shared coordinator connecting multiple independent shard `World` instances.
#[derive(Clone, Default)]
pub struct MultiShardHub {
    pub memory: InterShardMemoryStore,
    pub transfers: CrossShardTransferQueue,
}

impl MultiShardHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Steps one shard: installs incoming transfers, runs `TickEngine::step`,
    /// extracts outgoing portal transfers, expires decayed portals, and syncs
    /// `InterShardMemory` into the shared hub.
    pub fn step_shard<R>(
        &self,
        shard_name: &str,
        engine: &mut TickEngine,
        world: &mut World,
        run_job: R,
    ) -> TickSummary
    where
        R: Fn(&World, &RunJob) -> RunOutput + Sync,
    {
        let gt_before = world.game_time();
        install_incoming_transfers(world, shard_name, &self.transfers, gt_before);
        let summary = engine.step(world, Vec::new(), run_job);
        let gt_after = world.game_time();
        extract_portal_transfers(world, shard_name, gt_before, &self.transfers);
        expire_portals(world, gt_after);
        let _ = self.memory.sync_from_world(shard_name, world);
        summary
    }
}

/// Scans `world` for creeps standing on active cross-shard portals
/// (`destination.shard != shard_name`), removes them from their source room,
/// and enqueues them onto `queue`.
///
/// Returns the number of creeps transferred.
pub fn extract_portal_transfers(
    world: &mut World,
    shard_name: &str,
    game_time: u64,
    queue: &CrossShardTransferQueue,
) -> usize {
    let mut room_names: Vec<String> = world.rooms.keys().cloned().collect();
    room_names.sort();

    let mut total_moved = 0usize;
    for rname in room_names {
        let Some(snap) = world.rooms.get(&rname).cloned() else {
            continue;
        };

        // Collect active cross-shard portal positions in this room.
        let mut portals: HashMap<(i32, i32), PortalDestination> = HashMap::new();
        for doc in &snap.objects {
            if doc.get("type").and_then(Val::as_str) != Some("portal") {
                continue;
            }
            if portal_is_expired(doc, game_time) {
                continue;
            }
            let Some(dest) = portal_destination(doc) else {
                continue;
            };
            if dest.shard == shard_name {
                continue;
            }
            let x = doc.get("x").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
            let y = doc.get("y").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
            portals.insert((x, y), dest);
        }
        if portals.is_empty() {
            continue;
        }

        let mut kept: Vec<DocRef> = Vec::with_capacity(snap.objects.len());
        let mut removed_ids: Vec<String> = Vec::new();
        let mut room_moved = 0usize;

        for doc in &snap.objects {
            if doc.get("type").and_then(Val::as_str) == Some("creep") {
                let x = doc.get("x").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
                let y = doc.get("y").and_then(Val::as_f64).unwrap_or(-1.0) as i32;
                if let Some(dest) = portals.get(&(x, y)) {
                    // Do not immediately bounce a creep back through the arrival
                    // portal before it has stepped off the tile.
                    if doc.get("portalArrived").and_then(Val::as_bool) == Some(true) {
                        kept.push(doc.clone());
                        continue;
                    }
                    let user_id = doc
                        .get("user")
                        .and_then(Val::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(id) = doc.id() {
                        removed_ids.push(id.to_string());
                    }
                    queue.push(CrossShardCreepTransfer {
                        from_shard: shard_name.to_string(),
                        to_shard: dest.shard.clone(),
                        from_room: rname.clone(),
                        to_room: dest.room.clone(),
                        user_id,
                        creep_doc: doc.obj.clone(),
                    });
                    room_moved += 1;
                    continue;
                }
            }
            kept.push(doc.clone());
        }

        if room_moved > 0 {
            for id in &removed_ids {
                world.index.object_room.remove(id);
            }
            let mut next = RoomSnapshot::new(rname.clone(), kept);
            next.last_active = game_time;
            next.event_log = world.rooms.get(&rname).and_then(|r| r.event_log.clone());
            world.rooms.insert(rname, Arc::new(next));
            world.access.dirty = true;
            total_moved += room_moved;
        }
    }
    total_moved
}

/// Drains incoming creep transfers for `shard_name` and spawns each creep into
/// its destination room with matching `name`, `body`, `user`, `store`, `hits`,
/// and `hitsMax`, assigning a fresh `_id` and `seq` from `world.ids`.
///
/// Returns the number of creeps installed.
pub fn install_incoming_transfers(
    world: &mut World,
    shard_name: &str,
    queue: &CrossShardTransferQueue,
    game_time: u64,
) -> usize {
    let incoming = queue.drain_for_shard(shard_name);
    let mut installed = 0usize;

    for xfer in incoming {
        let Some(prev) = world.rooms.get(&xfer.to_room).cloned() else {
            continue;
        };

        // Prefer spawning onto a portal tile if the destination room has one.
        let mut spawn_pos = (25i32, 25i32);
        for doc in &prev.objects {
            if doc.get("type").and_then(Val::as_str) == Some("portal") {
                let px = doc.get("x").and_then(Val::as_f64).unwrap_or(25.0) as i32;
                let py = doc.get("y").and_then(Val::as_f64).unwrap_or(25.0) as i32;
                spawn_pos = (px, py);
                break;
            }
        }

        let id = world.ids.next_id();
        let seq = world.ids.next_seq();
        let mut obj = xfer.creep_doc;
        obj.set(atom!("_id"), Val::str(id.as_str()));
        obj.set(atom!("room"), Val::str(xfer.to_room.as_str()));
        obj.set(atom!("x"), Val::Num(spawn_pos.0 as f64));
        obj.set(atom!("y"), Val::Num(spawn_pos.1 as f64));
        obj.set(atom!("spawning"), Val::Bool(false));
        obj.set(atom!("fatigue"), Val::Num(0.0));
        obj.set(atom!("portalArrived"), Val::Bool(true));
        // Ensure ageTime is valid against the destination shard's independent clock.
        let needs_age = match obj.get("ageTime").and_then(Val::as_f64) {
            Some(at) if at.is_finite() && (at as u64) > game_time => false,
            _ => true,
        };
        if needs_age {
            obj.set(atom!("ageTime"), Val::Num((game_time + CREEP_LIFE_TIME.get()) as f64));
        }

        let mut docs = prev.objects.clone();
        docs.push(Doc::new(seq, obj));
        let mut next = RoomSnapshot::new(xfer.to_room.clone(), docs);
        next.last_active = game_time;
        next.event_log = prev.event_log.clone();
        world.rooms.insert(xfer.to_room.clone(), Arc::new(next));
        world
            .index
            .object_room
            .insert(id.to_string(), xfer.to_room.clone());
        if !xfer.user_id.is_empty() {
            world
                .index
                .presence
                .entry(xfer.user_id)
                .or_default()
                .insert(xfer.to_room);
        }
        world.access.dirty = true;
        installed += 1;
    }

    installed
}

/// Removes expired portal structures (`decayTime <= game_time`) from all rooms.
///
/// Returns the number of portals removed.
pub fn expire_portals(world: &mut World, game_time: u64) -> usize {
    let mut room_names: Vec<String> = world.rooms.keys().cloned().collect();
    room_names.sort();

    let mut total_removed = 0usize;
    for rname in room_names {
        let Some(snap) = world.rooms.get(&rname).cloned() else {
            continue;
        };
        let mut kept: Vec<DocRef> = Vec::with_capacity(snap.objects.len());
        let mut removed_ids: Vec<String> = Vec::new();
        for doc in &snap.objects {
            if portal_is_expired(doc, game_time) {
                if let Some(id) = doc.id() {
                    removed_ids.push(id.to_string());
                }
                continue;
            }
            kept.push(doc.clone());
        }
        if !removed_ids.is_empty() {
            for id in &removed_ids {
                world.index.object_room.remove(id);
            }
            total_removed += removed_ids.len();
            let mut next = RoomSnapshot::new(rname.clone(), kept);
            next.last_active = game_time;
            next.event_log = world.rooms.get(&rname).and_then(|r| r.event_log.clone());
            world.rooms.insert(rname, Arc::new(next));
            world.access.dirty = true;
        }
    }
    total_removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intents::UserIntents;
    use crate::mapgen::{generate_world, MapGenOptions};
    use crate::policy::{Compat, Policy};
    use crate::world::UserState;

    fn make_creep_doc(
        world: &mut World,
        room: &str,
        user: &str,
        name: &str,
        x: i32,
        y: i32,
        parts: &[&str],
    ) -> (String, DocRef) {
        let id = world.ids.next_id().to_string();
        let seq = world.ids.next_seq();
        let mut obj = Obj::new();
        obj.set(atom!("_id"), Val::str(id.as_str()));
        obj.set(atom!("type"), Val::str("creep"));
        obj.set(atom!("name"), Val::str(name));
        obj.set(atom!("user"), Val::str(user));
        obj.set(atom!("room"), Val::str(room));
        obj.set(atom!("x"), Val::Num(x as f64));
        obj.set(atom!("y"), Val::Num(y as f64));
        obj.set(atom!("hits"), Val::Num((parts.len() * 100) as f64));
        obj.set(atom!("hitsMax"), Val::Num((parts.len() * 100) as f64));
        obj.set(atom!("fatigue"), Val::Num(0.0));
        obj.set(atom!("spawning"), Val::Bool(false));
        obj.set(atom!("store"), Val::Obj(Obj::new()));
        obj.set(atom!("ageTime"), Val::Num((world.game_time() + 1500) as f64));
        let mut body = Vec::with_capacity(parts.len());
        for p in parts {
            let mut bp = Obj::new();
            bp.set(atom!("type"), Val::str(*p));
            bp.set(atom!("hits"), Val::Num(100.0));
            body.push(Val::Obj(bp));
        }
        obj.set(atom!("body"), Val::Arr(body));
        (id, Doc::new(seq, obj))
    }

    fn setup_shard(seed: u64, start_tick: u64) -> (World, String) {
        let mut policy = Policy::new(seed, Compat::Private);
        policy.vclock.game_time = start_tick;
        let mut world = World::new(policy);
        let rooms = generate_world(
            &mut world,
            &MapGenOptions {
                width: 1,
                height: 1,
                seed,
                portals: false,
                threads: 1,
            },
        )
        .unwrap();
        let room = rooms[0].clone();
        let mut u = UserState::new("u1".into(), "alice".into(), 20, world.policy.vclock.now_ms());
        Arc::make_mut(&mut u.code_modules).insert("main".into(), "// bot".into());
        world.users.insert("u1".into(), u);
        world.index.presence.entry("u1".into()).or_default().insert(room.clone());
        (world, room)
    }

    fn body_part_names(doc: &DocRef) -> Vec<String> {
        let Some(Val::Arr(arr)) = doc.get("body") else {
            return Vec::new();
        };
        arr.iter()
            .filter_map(|v| v.as_obj()?.get("type")?.as_str().map(String::from))
            .collect()
    }

    #[test]
    fn intershard_memory_local_write_remote_read_and_100kb_cap() {
        let store = InterShardMemoryStore::new();

        // shard0 writes valid payload (< 100 KB); shard1 reads via get_remote("shard0").
        let payload = format!(r#"{{"route":"r1","bytes":{}}}"#, "x".repeat(1000));
        assert!(payload.len() < INTER_SHARD_MEMORY_LIMIT);
        assert_eq!(store.set_local("shard0", "u1", &payload), Ok(()));
        assert_eq!(store.get_local("shard0", "u1"), payload);
        assert_eq!(store.get_remote("shard0", "u1"), payload);
        assert_eq!(store.get_local("shard1", "u1"), "");

        // Snapshot seen by shard1 includes shard0 but not shard1 itself.
        let snap1 = store.snapshot_remote_map("shard1", "u1");
        assert_eq!(snap1.get("shard0").map(String::as_str), Some(payload.as_str()));
        assert!(!snap1.contains_key("shard1"));

        // Exact 100 KB cap succeeds.
        let exact = "a".repeat(INTER_SHARD_MEMORY_LIMIT);
        assert_eq!(store.set_local("shard0", "u1", &exact), Ok(()));
        assert_eq!(store.get_remote("shard0", "u1").len(), INTER_SHARD_MEMORY_LIMIT);

        // Over 100 KB (102_401 bytes) is rejected and preserves previous valid value.
        let oversized = "b".repeat(INTER_SHARD_MEMORY_LIMIT + 1);
        assert_eq!(
            store.set_local("shard0", "u1", &oversized),
            Err(InterShardError::SizeLimitExceeded {
                bytes: INTER_SHARD_MEMORY_LIMIT + 1,
                limit: INTER_SHARD_MEMORY_LIMIT,
            })
        );
        assert_eq!(store.get_remote("shard0", "u1").len(), INTER_SHARD_MEMORY_LIMIT);
        assert_eq!(store.get_remote("shard0", "u1"), exact);
    }

    #[test]
    fn dual_shard_portal_transfer_independent_clocks_and_expiry() {
        let hub = MultiShardHub::new();

        // Independent tick clocks: shard0 starts at tick 100, shard1 starts at tick 5_000.
        let (mut w0, r0) = setup_shard(1, 100);
        let (mut w1, r1) = setup_shard(2, 5_000);
        let mut e0 = TickEngine::new(1, None);
        let e1 = TickEngine::new(1, None);

        // Place matching portal edge linking shard0:r0 -> shard1:r1 (decays at tick 150 on shard0).
        let p0_id = w0.ids.next_id().to_string();
        let p0_seq = w0.ids.next_seq();
        let portal0 = make_portal_doc(&p0_id, p0_seq, &r0, 25, 25, "shard1", &r1, Some(150));
        assert_eq!(portal_ticks_to_decay(&portal0, 100), Some(50));
        assert_eq!(
            portal_destination(&portal0),
            Some(PortalDestination {
                shard: "shard1".into(),
                room: r1.clone(),
            })
        );

        // Place a scout/claimer next to the portal on shard0 at (24, 25).
        let body = &["move", "move", "claim"];
        let (creep_id, creep_doc) = make_creep_doc(&mut w0, &r0, "u1", "Scout_1", 24, 25, body);
        {
            let mut docs = w0.rooms.get(&r0).unwrap().objects.clone();
            docs.push(portal0);
            docs.push(creep_doc);
            w0.rooms.insert(r0.clone(), Arc::new(RoomSnapshot::new(r0.clone(), docs)));
            w0.index.object_room.insert(p0_id.clone(), r0.clone());
            w0.index.object_room.insert(creep_id.clone(), r0.clone());
        }

        // Write arrival portal on shard1 at (20, 20).
        let p1_id = w1.ids.next_id().to_string();
        let p1_seq = w1.ids.next_seq();
        let portal1 = make_portal_doc(&p1_id, p1_seq, &r1, 20, 20, "shard0", &r0, Some(5_500));
        {
            let mut docs = w1.rooms.get(&r1).unwrap().objects.clone();
            docs.push(portal1);
            w1.rooms.insert(r1.clone(), Arc::new(RoomSnapshot::new(r1.clone(), docs)));
            w1.index.object_room.insert(p1_id.clone(), r1.clone());
        }

        // shard0 publishes snapshot and steps the creep EAST (direction 3) onto the portal at (25, 25).
        let creep_id_move = creep_id.clone();
        hub.step_shard("shard0", &mut e0, &mut w0, |_w, job| {
            let mut out = RunOutput {
                user_id: job.user_id.clone(),
                inter_shard_memory: Some(JsStr::from_utf8(r#"{"outbox":[{"creep":"Scout_1"}]}"#)),
                ..Default::default()
            };
            let mut intents = UserIntents::new();
            let mut mv = Obj::new();
            mv.set(atom!("direction"), Val::Num(3.0)); // RIGHT: (24,25) -> (25,25)
            intents.objects.entry(creep_id_move.clone()).or_default().insert("move".into(), mv);
            out.intents = intents;
            out
        });

        // Verify shard0 clock advanced independently, snapshot is readable from shard1,
        // and creep was removed from shard0 and queued for shard1.
        assert_eq!(w0.game_time(), 101);
        assert_eq!(w1.game_time(), 5_000);
        assert_eq!(
            hub.memory.get_remote("shard0", "u1"),
            r#"{"outbox":[{"creep":"Scout_1"}]}"#
        );
        assert_eq!(hub.transfers.len(), 1);
        assert!(
            !w0.rooms[&r0]
                .objects
                .iter()
                .any(|d| d.get("name").and_then(Val::as_str) == Some("Scout_1")),
            "creep must be removed from shard0 after stepping onto portal"
        );

        // Step shard1 (simulate a global reset by recreating TickEngine before stepping).
        drop(e1);
        let mut e1_reset = TickEngine::new(1, None);
        hub.step_shard("shard1", &mut e1_reset, &mut w1, |_w, job| RunOutput {
            user_id: job.user_id.clone(),
            ..Default::default()
        });

        assert_eq!(w1.game_time(), 5_001);
        assert_eq!(hub.transfers.len(), 0);
        let arrived = w1.rooms[&r1]
            .objects
            .iter()
            .find(|d| d.get("name").and_then(Val::as_str) == Some("Scout_1"))
            .expect("creep must spawn on shard1");
        assert_eq!(arrived.get("user").and_then(Val::as_str), Some("u1"));
        assert_eq!(
            body_part_names(arrived),
            vec!["move".to_string(), "move".to_string(), "claim".to_string()]
        );
        assert_eq!(arrived.get("x").and_then(Val::as_f64), Some(20.0));
        assert_eq!(arrived.get("y").and_then(Val::as_f64), Some(20.0));

        // Reset safety: stepping shard1 again does NOT duplicate Scout_1.
        hub.step_shard("shard1", &mut e1_reset, &mut w1, |_w, job| RunOutput {
            user_id: job.user_id.clone(),
            ..Default::default()
        });
        let scout_count = w1.rooms[&r1]
            .objects
            .iter()
            .filter(|d| d.get("name").and_then(Val::as_str) == Some("Scout_1"))
            .count();
        assert_eq!(scout_count, 1);

        // Independent expiry: advance shard0 past decayTime 150 -> portal removed.
        w0.policy.vclock.game_time = 150;
        let expired = expire_portals(&mut w0, 150);
        assert_eq!(expired, 1);
        assert!(
            !w0.rooms[&r0]
                .objects
                .iter()
                .any(|d| d.get("type").and_then(Val::as_str) == Some("portal")),
            "expired portal must be removed"
        );
        // shard1's portal (decayTime 5_500) is unaffected.
        assert!(
            w1.rooms[&r1]
                .objects
                .iter()
                .any(|d| d.get("type").and_then(Val::as_str) == Some("portal")),
            "shard1 portal must remain active"
        );
    }
}
