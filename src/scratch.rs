use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::names;

const STARTING: Duration = Duration::from_secs(60);

pub struct Scratch {
    pub place: PathBuf,
    _held: File,
}

impl Scratch {
    pub fn new() -> Option<Self> {
        let all = names::home()?.join("scratch");
        sweep(&all);
        let place = all.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&all).ok()?;
        let mut folder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(&place).ok()?;
        let held = File::create(place.join("lock")).ok()?;
        held.try_lock().ok()?;
        Some(Self { place, _held: held })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.place);
    }
}

fn sweep(all: &Path) {
    for left in fs::read_dir(all).into_iter().flatten().flatten() {
        let gone = match File::open(left.path().join("lock")) {
            Ok(lock) => lock.try_lock().is_ok(),
            Err(_) => {
                let made = left.metadata().and_then(|about| about.modified());
                made.is_ok_and(|made| made.elapsed().is_ok_and(|age| age > STARTING))
            }
        };
        if gone {
            let _ = fs::remove_dir_all(left.path());
        }
    }
}
