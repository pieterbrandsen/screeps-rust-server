//! The key that signs what a player gets at a sign-in. It is kept beside the world, so that players stay signed in
//! when the server starts again.

use std::io::{Result, Write};
use std::path::Path;

const FILE: &str = "sign-in.key";
const LENGTH: usize = 32;

/// The key of the world in `dir`. A new world gets a new one: its players can have the ids of others in the world before.
pub fn of(dir: Option<&Path>, world_is_saved: bool) -> Result<Vec<u8>> {
    if let Some(dir) = dir.filter(|_| world_is_saved) {
        if let Some(key) = std::fs::read(dir.join(FILE)).ok().filter(|key| key.len() == LENGTH) {
            return Ok(key);
        }
    }
    let mut key = vec![0; LENGTH];
    util::sys::os_random_bytes(&mut key)?;
    if let Some(Err(e)) = dir.map(|dir| keep(dir, &key)) {
        eprintln!("warning: players have to sign in again after a restart, because the key was not kept: {e}");
    }
    Ok(key)
}

/// Only the server's own user may read it: whoever has the key can act as any player.
fn keep(dir: &Path, key: &[u8]) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let new = dir.join(format!("{FILE}.new"));
    // Left behind by a stop halfway, it would keep its old rights.
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(key)?;
    file.sync_all()?;
    std::fs::rename(new, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_world_keeps_its_key_and_a_new_one_gets_another() {
        let dir = std::env::temp_dir().join(format!("krebs-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = of(Some(&dir), false).unwrap();
        assert_eq!((first.len(), first == vec![0; LENGTH]), (LENGTH, false));
        assert_eq!(of(Some(&dir), true).unwrap(), first);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(dir.join(FILE)).unwrap().permissions()) & 0o777, 0o600);
        let other = of(Some(&dir), false).unwrap();
        assert_ne!(other, first);
        std::fs::write(dir.join(FILE), "short").unwrap();
        let mended = of(Some(&dir), true).unwrap();
        assert_eq!((mended.len(), mended == other), (LENGTH, false));
        assert_eq!(of(Some(&dir), true).unwrap(), mended);
        assert_ne!(of(None, false).unwrap(), of(None, false).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
