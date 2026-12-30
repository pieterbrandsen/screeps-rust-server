//! Built-in pure-Rust starter bot (`RunnerMode::Native`) for M1 verification & fast local sims.

use crate::{BotView, NativeBot};
use engine::atom;
use engine::doc::{Obj, Val};
use engine::intents::UserIntents;

pub struct StarterNativeBot;

impl NativeBot for StarterNativeBot {
    fn bot_id(&self) -> &'static str {
        "starter"
    }

    fn tick(&mut self, view: &BotView<'_>, intents: &mut UserIntents) {
        let rooms = view.visible_rooms();
        for room_name in rooms {
            let Some(snap) = view.room(room_name) else {
                continue;
            };
            let mut source_id = None;
            let mut source_pos = (0i32, 0i32);
            let mut ctrl_id = None;
            let mut ctrl_pos = (0i32, 0i32);
            let mut spawn_id = None;
            let mut spawn_busy = false;
            let mut spawn_energy = 0.0;
            let mut creeps = Vec::new();

            for d in &snap.objects {
                match d.get("type").and_then(Val::as_str) {
                    Some("source") if source_id.is_none() => {
                        source_id = d.id().map(String::from);
                        source_pos = (
                            d.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                            d.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                        );
                    }
                    Some("controller") => {
                        ctrl_id = d.id().map(String::from);
                        ctrl_pos = (
                            d.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                            d.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32,
                        );
                    }
                    Some("spawn") => {
                        spawn_id = d.id().map(String::from);
                        spawn_busy = matches!(d.get("spawning"), Some(Val::Obj(_)));
                        spawn_energy = d
                            .get("store")
                            .and_then(Val::as_obj)
                            .and_then(|s| s.get("energy"))
                            .and_then(Val::as_f64)
                            .unwrap_or(0.0);
                    }
                    Some("creep") => creeps.push(d.clone()),
                    _ => {}
                }
            }

            if let Some(sid) = spawn_id {
                if !spawn_busy && creeps.len() < 4 && spawn_energy >= 200.0 {
                    let mut cc = Obj::new();
                    cc.set(atom!("name"), Val::str(format!("n{}", view.game_time())));
                    cc.set(
                        atom!("body"),
                        Val::Arr(vec![Val::str("work"), Val::str("carry"), Val::str("move")]),
                    );
                    intents
                        .objects
                        .entry(sid)
                        .or_default()
                        .insert("createCreep".into(), cc);
                }
            }

            for c in creeps {
                let Some(cid) = c.id().map(String::from) else { continue };
                let cx = c.get("x").and_then(Val::as_f64).unwrap_or(0.0) as i32;
                let cy = c.get("y").and_then(Val::as_f64).unwrap_or(0.0) as i32;
                let energy = c
                    .get("store")
                    .and_then(Val::as_obj)
                    .and_then(|s| s.get("energy"))
                    .and_then(Val::as_f64)
                    .unwrap_or(0.0);

                if energy < 50.0 {
                    if let Some(ref src) = source_id {
                        if (cx - source_pos.0).abs().max((cy - source_pos.1).abs()) <= 1 {
                            let mut h = Obj::new();
                            h.set(atom!("id"), Val::str(src.as_str()));
                            intents.objects.entry(cid).or_default().insert("harvest".into(), h);
                        } else if let Some(dir) = dir_toward(cx, cy, source_pos.0, source_pos.1) {
                            let mut m = Obj::new();
                            m.set(atom!("direction"), Val::Num(dir as f64));
                            intents.objects.entry(cid).or_default().insert("move".into(), m);
                        }
                    }
                } else if let Some(ref ctrl) = ctrl_id {
                    if (cx - ctrl_pos.0).abs().max((cy - ctrl_pos.1).abs()) <= 3 {
                        let mut u = Obj::new();
                        u.set(atom!("id"), Val::str(ctrl.as_str()));
                        intents
                            .objects
                            .entry(cid)
                            .or_default()
                            .insert("upgradeController".into(), u);
                    } else if let Some(dir) = dir_toward(cx, cy, ctrl_pos.0, ctrl_pos.1) {
                        let mut m = Obj::new();
                        m.set(atom!("direction"), Val::Num(dir as f64));
                        intents.objects.entry(cid).or_default().insert("move".into(), m);
                    }
                }
            }
        }
    }
}

fn dir_toward(fx: i32, fy: i32, tx: i32, ty: i32) -> Option<u8> {
    let dx = (tx - fx).signum();
    let dy = (ty - fy).signum();
    Some(match (dx, dy) {
        (0, -1) => 1,
        (1, -1) => 2,
        (1, 0) => 3,
        (1, 1) => 4,
        (0, 1) => 5,
        (-1, 1) => 6,
        (-1, 0) => 7,
        (-1, -1) => 8,
        _ => return None,
    })
}
