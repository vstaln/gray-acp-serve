use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::server::Event;
use crate::wire;

const LEAVING: Duration = Duration::from_secs(5);

pub struct Link {
    pub id: u64,
    child: Child,
    stdin: ChildStdin,
    served: bool,
    sent: u64,
}

impl Link {
    pub fn open(
        id: u64,
        chat: &str,
        cwd: &Path,
        session: Option<&str>,
        events: &Sender<Event>,
    ) -> Result<Self, String> {
        let extra = std::env::var("GRAY_ACP_ARGS").unwrap_or_default();
        let extra: Vec<&str> = extra.split_whitespace().collect();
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
        let mut child = command
            .current_dir(cwd)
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
        let (events, chat) = (events.clone(), chat.to_string());
        std::thread::spawn(move || {
            for said in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(mut row) = serde_json::from_str::<Value>(&said) else {
                    continue;
                };
                if served {
                    row = row["row"].take();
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
        };
        if served {
            let env: HashMap<String, String> = std::env::vars_os()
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
            mut child, stdin, ..
        } = self;
        drop(stdin);
        let until = Instant::now() + LEAVING;
        while Instant::now() < until {
            if !matches!(child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn program() -> String {
    ["GRAY_ACP_GRAY_BIN", "GRAY_BIN"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|path| !path.is_empty()))
        .unwrap_or_else(|| "gray".to_string())
}
