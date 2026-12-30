//! Pictures of rooms for the client's world map, drawn from the terrain in the official colours.

use engine::world::RoomTerrain;
use util::png::encode_rgba;

fn tile_colour(t: &RoomTerrain, x: usize, y: usize) -> [u8; 4] {
    match t.at(x, y) {
        code if code & 1 != 0 => [0, 0, 0, 255],
        code if code & 2 != 0 => [35, 37, 19, 255],
        _ if x == 0 || y == 0 || x == 49 || y == 49 => [50, 50, 50, 255],
        _ => [43, 43, 43, 255],
    }
}

/// `map/<room>.png`: 150 pixels wide, three to a tile.
pub fn room(t: &RoomTerrain) -> Vec<u8> {
    let pixels = (0..150 * 150).flat_map(|i| tile_colour(t, i % 150 / 3, i / 150 / 3));
    encode_rgba(150, 150, &pixels.collect::<Vec<u8>>())
}

/// `map/zoom2/<room>.png`: the block of 4 by 4 rooms that starts at this one, a pixel to a tile. A room
/// that is not there stays empty.
pub fn block<'a>(at: impl Fn(usize, usize) -> Option<&'a RoomTerrain>) -> Vec<u8> {
    let pixel = |i: usize| {
        let (x, y) = (i % 200, i / 200);
        at(x / 50, y / 50).map_or([0; 4], |t| tile_colour(t, x % 50, y % 50))
    };
    encode_rgba(200, 200, &(0..200 * 200).flat_map(pixel).collect::<Vec<u8>>())
}
