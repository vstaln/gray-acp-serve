use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::changes::Watch;
use crate::mcp;
use crate::scratch::Scratch;
use crate::server::Event;
use crate::wire;

const KEPT: &str = "servers.json";
const LEAVING: Duration = Duration::from_secs(5);
const LAST_ROWS: Duration = Duration::from_secs(1);

pub struct Link {
    pub id: u64,
    child: Child,
    stdin: ChildStdin,
    served: bool,
    sent: u64,
    reader: JoinHandle<()>,
    _servers: Option<Scratch>,
}

impl Link {
    pub fn open(
        id: u64,
        chat: &str,
        cwd: &Path,
        session: Option<&str>,
        servers: &Value,
        events: &Sender<Event>,
    ) -> Result<Self, String> {
        let extra = extra();
        let served = cfg!(unix) && extra.is_empty();
        let program = program();
        let mut command = Command::new(&program);
        match served {
            true => command.args(["serve", "attach"]),
            false => command.arg("--stdio").args(extra),
        };
        if let Some(session) = session.filter(|_| !served) {
            command.args(["--session", session]);
        }
        let servers = keep(servers);
        let known = servers
            .iter()
            .map(|kept| (mcp::SERVERS, kept.place.join(KEPT)));
        let known = known.collect::<Vec<_>>();
        let mut child = command
            .current_dir(cwd)
            .envs(known.clone())
            .env_remove("GRAY_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{program} did not start: {e}"))?;
        let stdin = child.stdin.take().ok_or("no input")?;
        let stdout = child.stdout.take().ok_or("no output")?;
        let stderr = child.stderr.take().ok_or("no errors")?;
        let last = std::thread::spawn(move || {
            let mut last = String::new();
            for said in BufReader::new(stderr).lines().map_while(Result::ok) {
                if wire::debug() {
                    eprintln!("[gray] {said}");
                }
                if !said.trim().is_empty() {
                    last = said;
                }
            }
            last
        });
        let (events, chat, folder) = (events.clone(), chat.to_string(), cwd.to_path_buf());
        let reader = std::thread::spawn(move || {
            let (mut watch, mut tried) = (None, false);
            for said in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(mut row) = serde_json::from_str::<Value>(&said) else {
                    continue;
                };
                if served {
                    row = row["row"].take();
                }
                match row["type"].as_str() {
                    Some("turn_start") => {
                        if !std::mem::replace(&mut tried, true) {
                            watch = Watch::new(&folder);
                        }
                        if !watch.as_mut().is_some_and(Watch::mark) {
                            watch = None;
                        }
                    }
                    Some("tool_result") => {
                        let changes = watch.as_mut().map(Watch::changes);
                        row["changes"] = json!(changes.unwrap_or_default());
                    }
                    _ => {}
                }
                if row["type"].is_string() {
                    let chat = chat.clone();
                    let _ = events.send(Event::Row {
                        chat,
                        link: id,
                        row,
                    });
                }
            }
            let why = last.join().unwrap_or_default();
            let _ = events.send(Event::Gone {
                chat,
                link: id,
                why,
            });
        });
        let mut link = Self {
            id,
            child,
            stdin,
            served,
            sent: 0,
            reader,
            _servers: servers,
        };
        if served {
            let known = known
                .into_iter()
                .map(|(name, path)| (name.into(), path.into()));
            let env: HashMap<String, String> = std::env::vars_os()
                .chain(known)
                .filter(|(name, _)| name != "GRAY_SESSION_ID")
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect();
            link.write(&json!({
                "op": "attach",
                "client": uuid::Uuid::new_v4().to_string(),
                "cwd": cwd,
                "session": session,
                "env": env,
            }));
        }
        Ok(link)
    }

    pub fn send(&mut self, row: Value) {
        self.sent += 1;
        match self.served {
            true => self.write(&json!({"k": self.sent, "row": row})),
            false => self.write(&row),
        }
    }

    fn write(&mut self, row: &Value) {
        let _ = writeln!(self.stdin, "{row}").and_then(|()| self.stdin.flush());
    }

    pub fn close(self) {
        let Self {
            mut child,
            stdin,
            reader,
            ..
        } = self;
        drop(stdin);
        if !within(LEAVING, || !matches!(child.try_wait(), Ok(None))) {
            let _ = child.kill();
            let _ = child.wait();
        }
        within(LAST_ROWS, || reader.is_finished());
    }
}

fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}

pub fn ask(cwd: &Path, mut row: Value) -> Result<Value, String> {
    let program = program();
    let mut child = Command::new(&program)
        .args(["--stdio", "--bare"])
        .args(extra())
        .current_dir(cwd)
        .env_remove("GRAY_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program} did not start: {e}"))?;
    row["id"] = json!(1);
    if let Some(stdin) = &mut child.stdin {
        let _ = writeln!(stdin, "{row}").and_then(|()| stdin.flush());
    }
    let lines = child.stdout.take().map(BufReader::new).ok_or("no output")?;
    let rows = lines.lines().map_while(Result::ok);
    let mut rows = rows.filter_map(|said| serde_json::from_str::<Value>(&said).ok());
    let said = rows.find(|row| row["type"] == "result" && row["id"] == 1);
    let _ = child.kill();
    let _ = child.wait();
    match said {
        Some(said) if said["ok"] == true => Ok(said),
        Some(said) => Err(said["error"].as_str().unwrap_or_default().to_string()),
        None => Err("Gray stopped before it answered".to_string()),
    }
}

fn keep(servers: &Value) -> Option<Scratch> {
    servers.as_array().filter(|servers| !servers.is_empty())?;
    let kept = Scratch::new()?;
    let mut file = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    let file = file.write(true).create_new(true);
    let mut file = file.open(kept.place.join(KEPT)).ok()?;
    write!(file, "{servers}").ok()?;
    Some(kept)
}

fn extra() -> Vec<String> {
    let extra = std::env::var("GRAY_ACP_ARGS").unwrap_or_default();
    extra.split_whitespace().map(str::to_string).collect()
}

fn program() -> String {
    ["GRAY_ACP_GRAY_BIN", "GRAY_BIN"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|path| !path.is_empty()))
        .unwrap_or_else(|| "gray".to_string())
}
