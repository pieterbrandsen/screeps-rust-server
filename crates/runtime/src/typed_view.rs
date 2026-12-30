//! Zero-copy typed room/entity views over `HotRoomState` (inspired by `overtick-sdk`).

use engine::doc::Id;
use engine::processor::hot_room::HotRoomState;

/// Zero-copy borrowed view of one room's hot SoA state.
#[derive(Clone, Copy)]
pub struct TypedRoomView<'a> {
    state: &'a HotRoomState,
}

/// Zero-copy borrowed view of a single creep row inside [`TypedRoomView`].
#[derive(Clone, Copy)]
pub struct CreepView<'a> {
    state: &'a HotRoomState,
    idx: usize,
}

/// Zero-copy borrowed view of a single source row inside [`TypedRoomView`].
#[derive(Clone, Copy)]
pub struct SourceView<'a> {
    state: &'a HotRoomState,
    idx: usize,
}

impl<'a> TypedRoomView<'a> {
    #[inline]
    pub fn new(state: &'a HotRoomState) -> Self {
        Self { state }
    }

    #[inline]
    pub fn creep_count(&self) -> usize {
        self.state.creeps.len()
    }

    #[inline]
    pub fn source_count(&self) -> usize {
        self.state.sources.len()
    }

    #[inline]
    pub fn creeps(&self) -> impl Iterator<Item = CreepView<'a>> {
        let state = self.state;
        (0..state.creeps.len()).map(move |idx| CreepView { state, idx })
    }

    #[inline]
    pub fn sources(&self) -> impl Iterator<Item = SourceView<'a>> {
        let state = self.state;
        (0..state.sources.len()).map(move |idx| SourceView { state, idx })
    }

    #[inline]
    pub fn controller_level(&self) -> u8 {
        self.state.controller.as_ref().map(|c| c.level).unwrap_or(0)
    }
}

impl<'a> CreepView<'a> {
    #[inline] pub fn id(&self) -> Id { self.state.creeps.ids[self.idx] }
    #[inline] pub fn x(&self) -> u8 { self.state.creeps.x[self.idx] }
    #[inline] pub fn y(&self) -> u8 { self.state.creeps.y[self.idx] }
    #[inline] pub fn energy(&self) -> f32 { self.state.creeps.energy[self.idx] }
    #[inline] pub fn energy_cap(&self) -> f32 { self.state.creeps.energy_cap[self.idx] }
    #[inline] pub fn fatigue(&self) -> f32 { self.state.creeps.fatigue[self.idx] }
    #[inline] pub fn spawning(&self) -> bool { self.state.creeps.spawning[self.idx] }
}

impl<'a> SourceView<'a> {
    #[inline] pub fn id(&self) -> Id { self.state.sources.ids[self.idx] }
    #[inline] pub fn x(&self) -> u8 { self.state.sources.x[self.idx] }
    #[inline] pub fn y(&self) -> u8 { self.state.sources.y[self.idx] }
    #[inline] pub fn energy(&self) -> f32 { self.state.sources.energy[self.idx] }
    #[inline] pub fn next_regen(&self) -> u64 { self.state.sources.next_regen[self.idx] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::atom;
    use engine::doc::{Doc, Obj, Val};
    use engine::world::RoomSnapshot;

    #[test]
    fn typed_room_view_reads_soa_zero_copy() {
        let mut c = Obj::new();
        c.set(atom!("_id"), Val::str("c1"));
        c.set(atom!("type"), Val::str("creep"));
        c.set(atom!("x"), Val::Num(10.0));
        c.set(atom!("y"), Val::Num(20.0));
        c.set(atom!("storeCapacity"), Val::Num(50.0));
        let snap = RoomSnapshot::new("W0N0".into(), vec![Doc::new(1, c)]);
        let mut hot = HotRoomState::new();
        hot.load_from_snapshot(&snap);
        let view = TypedRoomView::new(&hot);
        assert_eq!(view.creep_count(), 1);
        let first = view.creeps().next().unwrap();
        assert_eq!(first.id().as_str(), "c1");
        assert_eq!((first.x(), first.y()), (10, 20));
        assert_eq!(first.energy_cap(), 50.0);
    }
}
