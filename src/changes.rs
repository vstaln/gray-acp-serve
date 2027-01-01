use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::names;

const PATIENCE: Duration = Duration::from_secs(3);
const LARGEST: u64 = 1024 * 1024;
const SHOWN: usize = 40;
const MOST: usize = 5000;

pub struct Watch {
    place: PathBuf,
    top: PathBuf,
    last: Option<String>,
    _held: File,
}

impl Watch {
    pub fn new(cwd: &Path) -> Option<Self> {
        let home = std::env::home_dir();
        if cwd.parent().is_none() || home.is_some_and(|home| home.starts_with(cwd)) {
            return None;
        }
        let place = names::home()?.join("scratch");
        sweep(&place);
        let place = place.join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&place).ok()?;
        let held = File::create(place.join("lock")).ok()?;
        held.try_lock().ok()?;
        let mut watch = Self {
            place,
            top: cwd.to_path_buf(),
            last: None,
            _held: held,
        };
        let inside = |args: &[&str]| {
            let mut git = plain_git();
            git.arg("-C").arg(cwd).arg("rev-parse").args(args);
            let said = run(&mut git, None)?;
            Some(String::from_utf8(said).ok()?.trim().to_string())
        };
        let format = inside(&["--show-object-format"]);
        let mut git = plain_git();
        git.args(["init", "-q", "--bare"]);
        git.args(format.iter().map(|f| format!("--object-format={f}")));
        run(git.arg(watch.git_dir()), None)?;
        if let Some(prefix) = inside(&["--show-prefix"]) {
            for _ in Path::new(&prefix).components() {
                watch.top.pop();
            }
            let real = |name: &str| inside(&["--path-format=absolute", "--git-path", name]);
            let info = watch.git_dir().join("objects/info");
            fs::write(info.join("alternates"), real("objects")? + "\n").ok()?;
            for name in ["index", "info/exclude"] {
                let _ = fs::copy(real(name)?, watch.git_dir().join(name));
            }
        }
        Some(watch)
    }

    fn git_dir(&self) -> PathBuf {
        self.place.join("git")
    }

    fn git(&self, args: &[&str], input: Option<&[u8]>) -> Option<Vec<u8>> {
        let mut git = plain_git();
        git.arg("--git-dir").arg(self.git_dir());
        git.arg("--work-tree").arg(&self.top);
        git.current_dir(&self.top).args(args);
        run(&mut git, input)
    }

    fn tree(&self) -> Option<String> {
        self.git(&["add", "-u", "--ignore-errors"], None);
        let new = self.git(&["ls-files", "-o", "--exclude-standard", "-z"], None)?;
        let small = |path: &&[u8]| {
            let path = self.top.join(String::from_utf8_lossy(path).as_ref());
            fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() < LARGEST)
        };
        let new: Vec<&[u8]> = new.split(|b| *b == 0).filter(small).collect();
        if new.len() > MOST {
            return None;
        }
        if !new.is_empty() {
            let from = ["--pathspec-from-file=-", "--pathspec-file-nul"];
            let args = [
                &["--literal-pathspecs", "add", "--ignore-errors"],
                &from[..],
            ];
            self.git(&args.concat(), Some(&new.join(&0)));
        }
        let tree = String::from_utf8(self.git(&["write-tree"], None)?).ok()?;
        Some(tree.trim().to_string())
    }

    pub fn mark(&mut self) -> bool {
        let start = Instant::now();
        self.last = self.tree();
        self.last.is_some() && start.elapsed() < PATIENCE
    }

    pub fn changes(&mut self) -> Vec<Value> {
        let Some(old) = self.last.take() else {
            return Vec::new();
        };
        self.last = self.tree();
        let Some(new) = self.last.as_ref().filter(|new| **new != old) else {
            return Vec::new();
        };
        let args = ["diff-tree", "-r", "-z", "--no-renames", "--raw", &old, new];
        let said = self.git(&args, None).unwrap_or_default();
        let said = String::from_utf8_lossy(&said);
        let parts: Vec<&str> = said.split('\0').collect();
        let pairs = parts.as_chunks::<2>().0.iter().take(SHOWN);
        pairs
            .filter_map(|[about, path]| self.change(about, path))
            .collect()
    }

    fn change(&self, about: &str, path: &str) -> Option<Value> {
        let about: Vec<&str> = about.split(' ').collect();
        let [_, _, old, new, ..] = about.as_slice() else {
            return None;
        };
        let text = |id: &str| match id.bytes().all(|b| b == b'0') {
            true => Some(None),
            false => {
                let said = self.git(&["cat-file", "blob", id], None)?;
                let whole = said.len() as u64 <= LARGEST && !said.contains(&0);
                whole.then(|| String::from_utf8(said).ok())?.map(Some)
            }
        };
        let path = self.top.join(path);
        if old == new {
            return None;
        }
        let (Some(old), Some(new)) = (text(old), text(new)) else {
            return Some(json!({"path": path}));
        };
        let (was, is) = (old.as_deref(), new.as_deref().unwrap_or_default());
        let same = was.unwrap_or_default().lines().zip(is.lines());
        let line = 1 + same.take_while(|(was, is)| was == is).count();
        Some(json!({"path": path, "line": line, "old": old, "new": is}))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.place);
    }
}

fn sweep(place: &Path) {
    for left in fs::read_dir(place).into_iter().flatten().flatten() {
        let lock = File::open(left.path().join("lock"));
        if lock.is_ok_and(|lock| lock.try_lock().is_ok()) {
            let _ = fs::remove_dir_all(left.path());
        }
    }
}

fn plain_git() -> Command {
    let mut git = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            git.env_remove(name);
        }
    }
    git.env("GIT_OPTIONAL_LOCKS", "0");
    for set in [
        "core.autocrlf=false",
        "core.safecrlf=false",
        "core.fsmonitor=false",
        "core.quotePath=false",
        "core.hooksPath=",
        "advice.addEmbeddedRepo=false",
    ] {
        git.args(["-c", set]);
    }
    git
}

fn run(git: &mut Command, input: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut child = git
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let said = std::thread::spawn(move || {
        let mut said = Vec::new();
        out.read_to_end(&mut said).map(|_| said)
    });
    if let Some(input) = input {
        let _ = child.stdin.take()?.write_all(input);
    }
    let until = Instant::now() + PATIENCE;
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => return said.join().ok()?.ok(),
            Some(_) => return None,
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(1)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
