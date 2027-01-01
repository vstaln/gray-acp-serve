use std::collections::HashMap;
use std::io::Stdout;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};

use serde_json::{json, Value};

use crate::link::Link;
use crate::manifest;
use crate::rows;
use crate::wire::{self, Msg};

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const GONE: &str = "Gray stopped before it answered";

pub enum Event {
    Client(Msg),
    Row {
        chat: String,
        link: u64,
        row: Value,
    },
    Gone {
        chat: String,
        link: u64,
        why: String,
    },
}

pub struct Chat {
    pub id: String,
    cwd: PathBuf,
    session: Option<String>,
    link: Option<Link>,
    usage: Value,
    stop: Value,
    failed: Option<String>,
}

struct Wait {
    chat: String,
    request: Value,
    cancelled: bool,
    steered: bool,
}

struct Asked {
    chat: String,
    ask: Value,
    questions: Vec<Value>,
    answers: Value,
}

pub struct Server {
    out: Stdout,
    events: Sender<Event>,
    chats: HashMap<String, Chat>,
    waits: HashMap<u64, Wait>,
    asked: HashMap<String, Asked>,
    count: u64,
}

pub fn serve() -> i32 {
    let (events, inbox) = mpsc::channel();
    wire::reader(events.clone());
    let mut server = Server {
        out: std::io::stdout(),
        events,
        chats: HashMap::new(),
        waits: HashMap::new(),
        asked: HashMap::new(),
        count: 0,
    };
    while let Ok(event) = inbox.recv() {
        match event {
            Event::Client(Msg::Eof) => break,
            Event::Client(Msg::Notification { method, .. }) if method == "plugin/shutdown" => break,
            Event::Client(msg) => server.client(msg),
            Event::Row { chat, link, row } if server.current(&chat, link) => server.row(&chat, row),
            Event::Gone { chat, link, why } if server.current(&chat, link) => {
                server.gone(&chat, &why)
            }
            Event::Row { .. } | Event::Gone { .. } => {}
        }
    }
    server.leave();
    0
}

impl Server {
    fn next(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    fn current(&self, chat: &str, link: u64) -> bool {
        let chat = self.chats.get(chat);
        chat.and_then(|c| c.link.as_ref())
            .is_some_and(|l| l.id == link)
    }

    fn client(&mut self, msg: Msg) {
        match msg {
            Msg::Request { id, method, params } => {
                if let Err((code, why)) = self.request(&id, &method, &params) {
                    wire::respond_error(&mut self.out, &id, code, &why);
                }
            }
            Msg::Notification { method, params } if method == "session/cancel" => {
                self.cancel(params["sessionId"].as_str().unwrap_or_default())
            }
            Msg::Response { id, result } => self.answer(id.as_str().unwrap_or_default(), &result),
            _ => {}
        }
    }

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> Result<(), (i64, String)> {
        let result = match method {
            "plugin/manifest" => manifest::manifest(),
            "initialize" => initialized(),
            "authenticate" => json!({}),
            "session/new" => {
                let cwd = params["cwd"].as_str().map(PathBuf::from);
                let cwd = cwd.filter(|cwd| cwd.is_dir());
                let cwd = cwd
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_default();
                let sid = format!("acp-{}", uuid::Uuid::new_v4());
                self.chats.insert(
                    sid.clone(),
                    Chat {
                        id: sid.clone(),
                        cwd,
                        session: None,
                        link: None,
                        usage: Value::Null,
                        stop: Value::Null,
                        failed: None,
                    },
                );
                self.open(&sid)?;
                json!({"sessionId": sid})
            }
            "session/prompt" => return self.prompt(id, params),
            _ => return Err((METHOD_NOT_FOUND, format!("{method} is not supported"))),
        };
        wire::respond(&mut self.out, id, result);
        Ok(())
    }

    fn open(&mut self, sid: &str) -> Result<&mut Link, (i64, String)> {
        let id = self.next();
        let chat = self
            .chats
            .get_mut(sid)
            .ok_or((INVALID_PARAMS, "unknown sessionId".to_string()))?;
        if chat.link.is_none() {
            let link = Link::open(id, sid, &chat.cwd, chat.session.as_deref(), &self.events);
            chat.link = Some(link.map_err(|e| (INTERNAL, e))?);
        }
        chat.link.as_mut().ok_or((INTERNAL, GONE.to_string()))
    }

    fn prompt(&mut self, id: &Value, params: &Value) -> Result<(), (i64, String)> {
        let sid = params["sessionId"].as_str().unwrap_or_default();
        let text = prompt_text(&params["prompt"]);
        if text.trim().is_empty() {
            return Err((INVALID_PARAMS, "the prompt is empty".to_string()));
        }
        let asked = self.next();
        self.open(sid)?
            .send(json!({"type": "prompt", "id": asked, "text": text}));
        self.waits.insert(
            asked,
            Wait {
                chat: sid.to_string(),
                request: id.clone(),
                cancelled: false,
                steered: false,
            },
        );
        Ok(())
    }

    fn cancel(&mut self, sid: &str) {
        let mut ours = Vec::new();
        for (asked, wait) in self.waits.iter_mut().filter(|(_, w)| w.chat == sid) {
            wait.cancelled = true;
            ours.push(*asked);
        }
        let (unqueue, interrupt) = (self.next(), self.next());
        if let Some(link) = self.chats.get_mut(sid).and_then(|c| c.link.as_mut()) {
            link.send(json!({"type": "unqueue", "id": unqueue, "requests": ours}));
            link.send(json!({"type": "interrupt", "id": interrupt}));
        }
    }

    fn row(&mut self, sid: &str, row: Value) {
        let Some(chat) = self.chats.get_mut(sid) else {
            return;
        };
        if let Some(session) = row["session_id"].as_str() {
            chat.session = Some(session.to_string());
        }
        match row["type"].as_str().unwrap_or_default() {
            "turn_start" => {
                (chat.usage, chat.stop, chat.failed) = (Value::Null, Value::Null, None);
                let wait = row["req"].as_u64().and_then(|asked| self.waits.get(&asked));
                if wait.is_some_and(|w| w.cancelled) {
                    self.cancel(sid);
                }
            }
            "turn_usage" => {
                chat.usage = row["usage"].clone();
                chat.stop = row["stop_reason"].clone();
            }
            "turn_end" => {
                let steered = self
                    .waits
                    .iter()
                    .filter(|(_, w)| w.chat == sid && w.steered);
                let steered: Vec<u64> = steered.map(|(asked, _)| *asked).collect();
                for asked in steered {
                    self.finish(asked, &Value::Null);
                }
            }
            "result" if row["queued"] == true => {}
            "result" => {
                let Some(asked) = row["id"].as_u64() else {
                    return;
                };
                match self.waits.get_mut(&asked) {
                    Some(wait) if row["steered"] == true => wait.steered = true,
                    Some(_) => self.finish(asked, &row["error"]),
                    None => {}
                }
            }
            "stopped" => self.fail(sid, row["text"].as_str().unwrap_or_default()),
            "say" if row["level"] == "error" => {
                let said = row["text"].as_str().unwrap_or_default();
                chat.failed = Some(said.trim_start_matches(['✗', ' ']).to_string());
            }
            "ask" => {
                let questions = row["questions"].as_array().cloned().unwrap_or_default();
                self.ask(Asked {
                    chat: sid.to_string(),
                    ask: row["ask_id"].clone(),
                    questions,
                    answers: json!({}),
                });
            }
            _ => {
                if row["type"] == "text" {
                    chat.failed = None;
                }
                if let Some(update) = rows::update(&row) {
                    wire::session_update(&mut self.out, sid, update);
                }
            }
        }
    }

    fn finish(&mut self, asked: u64, error: &Value) {
        let Some(wait) = self.waits.remove(&asked) else {
            return;
        };
        let chat = self.chats.get_mut(&wait.chat);
        let (usage, stop, failed) = match chat {
            Some(chat) => (&chat.usage, &chat.stop, chat.failed.take()),
            None => (&Value::Null, &Value::Null, None),
        };
        let failed = failed.or_else(|| error.as_str().map(str::to_string));
        if let Some(why) = failed.filter(|_| !wait.cancelled) {
            return wire::respond_error(&mut self.out, &wait.request, INTERNAL, &why);
        }
        let reason = match stop.as_str() {
            _ if wait.cancelled => "cancelled",
            Some("max_tokens") => "max_tokens",
            _ => "end_turn",
        };
        let mut result = json!({"stopReason": reason});
        if usage.is_object() {
            result["usage"] = rows::usage(usage);
        }
        wire::respond(&mut self.out, &wait.request, result);
    }

    fn fail(&mut self, sid: &str, why: &str) {
        if let Some(chat) = self.chats.get_mut(sid) {
            chat.failed = None;
        }
        let why = match why.trim() {
            "" => GONE,
            why => why,
        };
        let ours = self.waits.iter().filter(|(_, w)| w.chat == sid);
        for asked in ours.map(|(asked, _)| *asked).collect::<Vec<_>>() {
            self.finish(asked, &json!(why));
        }
        self.asked.retain(|_, asked| asked.chat != sid);
    }

    fn gone(&mut self, sid: &str, why: &str) {
        if let Some(link) = self.chats.get_mut(sid).and_then(|c| c.link.take()) {
            link.close();
        }
        self.fail(sid, why);
    }

    fn ask(&mut self, asked: Asked) {
        let at = asked.answers.as_object().map_or(0, |a| a.len());
        let id = format!("ask-{}", self.next());
        match asked.questions.get(at) {
            Some(question) => {
                let request = rows::permission(&asked.chat, &id, question);
                wire::request(&mut self.out, &id, "session/request_permission", request);
                self.asked.insert(id, asked);
            }
            None => self.approve(&asked),
        }
    }

    fn approve(&mut self, asked: &Asked) {
        let id = self.next();
        let link = self
            .chats
            .get_mut(&asked.chat)
            .and_then(|c| c.link.as_mut());
        if let Some(link) = link {
            link.send(json!({
                "type": "approve",
                "id": id,
                "ask_id": asked.ask,
                "answers": asked.answers,
            }));
        }
    }

    fn answer(&mut self, id: &str, result: &Value) {
        let Some(mut asked) = self.asked.remove(id) else {
            return;
        };
        let at = asked.answers.as_object().map_or(0, |a| a.len());
        let question = asked.questions[at].clone();
        let picked = result["outcome"]["optionId"].as_str();
        let picked = picked.and_then(|n| question["options"].get(n.parse::<usize>().ok()?));
        let done = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": if picked.is_some() { "completed" } else { "failed" },
        });
        wire::session_update(&mut self.out, &asked.chat, done);
        match picked {
            Some(option) => {
                let question = question["id"].as_str().unwrap_or_default();
                asked.answers[question] = json!([option["label"]]);
                self.ask(asked);
            }
            None => {
                asked.answers = json!({});
                self.approve(&asked);
            }
        }
    }

    fn leave(&mut self) {
        let busy: Vec<String> = self.waits.values().map(|w| w.chat.clone()).collect();
        for sid in busy {
            self.cancel(&sid);
        }
        for (_, chat) in self.chats.drain() {
            if let Some(link) = chat.link {
                link.close();
            }
        }
    }
}

fn initialized() -> Value {
    json!({
        "protocolVersion": 1,
        "agentInfo": {"name": "gray-acp", "title": "Gray", "version": env!("CARGO_PKG_VERSION")},
        "agentCapabilities": {
            "loadSession": false,
            "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
            "mcpCapabilities": {"http": false, "sse": false},
        },
        "authMethods": [],
    })
}

fn prompt_text(prompt: &Value) -> String {
    let blocks = prompt.as_array().into_iter().flatten();
    let parts = blocks.filter_map(|block| match block["type"].as_str()? {
        "text" => block["text"].as_str().map(str::to_string),
        "resource" => {
            let held = &block["resource"];
            let said = held["text"].as_str().or_else(|| held["uri"].as_str());
            said.map(str::to_string)
        }
        "resource_link" => {
            let uri = block["uri"].as_str()?;
            Some(match block["name"].as_str() {
                Some(name) => format!("{name} ({uri})"),
                None => uri.to_string(),
            })
        }
        _ => None,
    });
    parts.collect::<Vec<_>>().join("\n")
}
