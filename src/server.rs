use std::collections::HashMap;
use std::io::Stdout;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};

use serde_json::{json, Value};
use tempfile::TempPath;

use crate::commands;
use crate::link::{self, Link};
use crate::manifest;
use crate::mcp;
use crate::models::Choice;
use crate::names;
use crate::prompt;
use crate::rows;
use crate::wire::{self, Msg};

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const NOT_FOUND: i64 = -32002;
const AUTH_REQUIRED: i64 = -32000;
const LISTED: u64 = 200;
const NO_GRAY: [&str; 3] = [
    "Gray is not installed on this computer yet",
    "Sign in to install it",
    "Install it from https://gray.alignment.id, then open a new chat",
];
const NO_PROVIDER: [&str; 3] = [
    "Gray is not connected to a provider yet",
    "Sign in to connect one",
    "Run `gray` in a terminal to connect one, then open a new chat",
];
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
    Then(Box<dyn FnOnce(&mut Server) + Send>),
}

type Refusal = (i64, String);

struct Chat {
    cwd: PathBuf,
    session: Option<String>,
    link: Option<Link>,
    usage: Value,
    stop: Value,
    failed: Option<String>,
    choice: Choice,
    commands: Vec<Value>,
    servers: Value,
    failed_servers: Value,
}

enum What {
    Prompt { command: bool, files: Vec<TempPath> },
    Setup(Value),
    Pick,
    Models,
    Commands,
}

struct Wait {
    chat: String,
    request: Value,
    what: What,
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
    warned: bool,
    signs_in: bool,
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
        warned: false,
        signs_in: false,
    };
    while let Ok(event) = inbox.recv() {
        match event {
            Event::Client(Msg::Eof) => break,
            Event::Client(Msg::Notification { method, .. }) if method == "plugin/shutdown" => break,
            Event::Client(msg) => server.client(msg),
            Event::Then(then) => then(&mut server),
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

    fn request(&mut self, id: &Value, method: &str, params: &Value) -> Result<(), Refusal> {
        let result = match method {
            "plugin/manifest" => manifest::manifest(),
            "initialize" => {
                let able = &params["clientCapabilities"];
                self.signs_in = able["auth"]["terminal"] == true;
                initialized(self.signs_in)
            }
            "authenticate" => json!({}),
            "session/list" if link::found().is_none() => json!({"sessions": []}),
            "session/new" | "session/load" | "session/resume" if link::found().is_none() => {
                self.turn_away(id, NO_GRAY);
                return Ok(());
            }
            "session/new" => {
                let sid = format!("acp-{}", uuid::Uuid::new_v4());
                self.hold(&sid, params, None)?;
                return self.set_up(id, &sid, json!({"sessionId": sid}));
            }
            "session/set_config_option" => return self.pick(id, params),
            "session/load" | "session/resume" => {
                self.reopen(id, params, method == "session/load");
                return Ok(());
            }
            "session/list" => {
                self.list(id, params);
                return Ok(());
            }
            "session/close" => {
                let sid = params["sessionId"].as_str().unwrap_or_default();
                self.cancel(sid);
                if let Some(link) = self.chats.remove(sid).and_then(|c| c.link) {
                    link.close();
                }
                self.fail(sid, "");
                json!({})
            }
            "session/prompt" => return self.prompt(id, params),
            _ => return Err((METHOD_NOT_FOUND, format!("{method} is not supported"))),
        };
        wire::respond(&mut self.out, id, result);
        Ok(())
    }

    fn hold(&mut self, sid: &str, params: &Value, session: Option<String>) -> Result<(), Refusal> {
        let chat = Chat {
            cwd: folder(params),
            session,
            link: None,
            usage: Value::Null,
            stop: Value::Null,
            failed: None,
            choice: Choice::default(),
            commands: Vec::new(),
            servers: params["mcpServers"].clone(),
            failed_servers: json!({}),
        };
        if let Some(link) = self
            .chats
            .insert(sid.to_string(), chat)
            .and_then(|c| c.link)
        {
            link.close();
        }
        self.open(sid).map(|_| ())
    }

    fn later<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut Server, T) + Send + 'static,
    ) {
        let events = self.events.clone();
        std::thread::spawn(move || {
            let done = work();
            let _ = events.send(Event::Then(Box::new(move |server| then(server, done))));
        });
    }

    fn reopen(&mut self, id: &Value, params: &Value, replay: bool) {
        let (id, cwd, params) = (id.clone(), folder(params), params.clone());
        let sid = params["sessionId"].as_str().unwrap_or_default().to_string();
        let session = names::session(&sid);
        let (at, wanted) = (cwd.clone(), session.clone());
        let work = move || link::ask(&at, json!({"type": "history", "session": wanted}));
        self.later(work, move |server, history| {
            let history = match history {
                Ok(history) => history,
                Err(why) => return wire::respond_error(&mut server.out, &id, NOT_FOUND, &why),
            };
            if replay {
                for item in history["items"].as_array().into_iter().flatten() {
                    for update in rows::replay(item, &cwd) {
                        wire::session_update(&mut server.out, &sid, update);
                    }
                }
            }
            let held = server.hold(&sid, &params, Some(session));
            if let Err((code, why)) = held.and_then(|()| server.set_up(&id, &sid, json!({}))) {
                wire::respond_error(&mut server.out, &id, code, &why);
            }
        });
    }

    fn list(&mut self, id: &Value, params: &Value) {
        let (id, wanted) = (id.clone(), params["cwd"].as_str().map(place));
        let at = std::env::current_dir().unwrap_or_default();
        let ask = json!({"type": "list_sessions", "all": true, "limit": LISTED});
        let work = move || link::ask(&at, ask);
        self.later(work, move |server, said| {
            let said = match said {
                Ok(said) => said,
                Err(why) => return wire::respond_error(&mut server.out, &id, INTERNAL, &why),
            };
            let ours = names::ours();
            let found = said["sessions"].as_array().into_iter().flatten();
            let found =
                found.filter(|s| wanted.is_none() || s["cwd"].as_str().map(place) == wanted);
            let sessions: Vec<Value> = found.map(|s| rows::session(s, &ours)).collect();
            wire::respond(&mut server.out, &id, json!({"sessions": sessions}));
        });
    }

    fn open(&mut self, sid: &str) -> Result<&mut Link, Refusal> {
        let id = self.next();
        let chat = self
            .chats
            .get_mut(sid)
            .ok_or((INVALID_PARAMS, "unknown sessionId".to_string()))?;
        if chat.link.is_none() {
            let link = Link::open(
                id,
                sid,
                &chat.cwd,
                chat.session.as_deref(),
                &chat.servers,
                &self.events,
            );
            chat.link = Some(link.map_err(|e| (INTERNAL, e))?);
        }
        chat.link.as_mut().ok_or((INTERNAL, GONE.to_string()))
    }

    fn prompt(&mut self, id: &Value, params: &Value) -> Result<(), Refusal> {
        let sid = params["sessionId"].as_str().unwrap_or_default();
        let prompt = prompt::read(&params["prompt"]).map_err(|why| (INVALID_PARAMS, why))?;
        let text = prompt.text.trim();
        if text.is_empty() && prompt.attachments.is_empty() {
            return Err((INVALID_PARAMS, "the prompt is empty".to_string()));
        }
        self.warn(sid);
        let offered = self.chats.get(sid).map(|c| c.commands.as_slice());
        let command = commands::called(offered.unwrap_or_default(), text);
        let row = match command {
            true => json!({"type": "command", "line": text}),
            false => json!({"type": "prompt", "text": text, "attachments": prompt.attachments}),
        };
        let files = prompt.held;
        self.send(sid, id.clone(), What::Prompt { command, files }, row)
    }

    fn warn(&mut self, sid: &str) {
        let servers = self.chats.get(sid).map(|chat| &chat.servers);
        let servers = servers.and_then(Value::as_array).into_iter().flatten();
        let names = servers.filter_map(|server| server["name"].as_str());
        let names = names.collect::<Vec<_>>().join(", ");
        if self.warned || names.is_empty() || manifest::installed() {
            return;
        }
        self.warned = true;
        let text = format!(
            "Gray can't use the MCP servers of this editor yet ({names}). \
             Run `gray plugin install acp-serve` once, then open a new chat.\n\n"
        );
        let update = rows::chunk("agent_thought_chunk", &text);
        wire::session_update(&mut self.out, sid, update);
    }

    fn send(
        &mut self,
        sid: &str,
        request: Value,
        what: What,
        mut row: Value,
    ) -> Result<(), Refusal> {
        let asked = self.next();
        row["id"] = json!(asked);
        self.open(sid)?.send(row);
        let wait = Wait {
            chat: sid.to_string(),
            request,
            what,
            cancelled: false,
            steered: false,
        };
        self.waits.insert(asked, wait);
        Ok(())
    }

    fn set_up(&mut self, id: &Value, sid: &str, answer: Value) -> Result<(), Refusal> {
        let row = json!({"type": "list_models"});
        self.send(sid, id.clone(), What::Setup(answer), row)
    }

    fn pick(&mut self, id: &Value, params: &Value) -> Result<(), Refusal> {
        let text = |key: &str| params[key].as_str().unwrap_or_default();
        let sid = text("sessionId");
        let chat = self.chats.get_mut(sid);
        let chat = chat.ok_or((INVALID_PARAMS, "unknown sessionId".to_string()))?;
        let row = chat.choice.pick(text("configId"), text("value"));
        let row = row.ok_or((INVALID_PARAMS, "that choice is not offered".to_string()))?;
        let options = json!({"configOptions": chat.choice.options()});
        let busy = self
            .waits
            .values()
            .any(|w| w.chat == sid && matches!(w.what, What::Prompt { .. }));
        if !busy {
            return self.send(sid, id.clone(), What::Pick, row);
        }
        wire::respond(&mut self.out, id, options);
        self.send(sid, Value::Null, What::Pick, row)
    }

    fn answered(&mut self, asked: u64, row: &Value) {
        let Some(wait) = self.waits.get(&asked) else {
            return;
        };
        if matches!(wait.what, What::Prompt { .. }) {
            return self.finish(asked, &row["error"]);
        }
        let Some(wait) = self.waits.remove(&asked) else {
            return;
        };
        let sid = wait.chat.as_str();
        let Some(chat) = self.chats.get_mut(sid) else {
            return;
        };
        if matches!(wait.what, What::Pick) && row["ok"] == true {
            chat.choice.greet(row);
        } else if row["catalog"].is_object() {
            chat.choice.learn(&row["catalog"]);
        }
        if matches!(wait.what, What::Setup(_)) && chat.choice.unset() {
            if let Some(link) = self.chats.remove(sid).and_then(|c| c.link) {
                link.close();
            }
            return self.turn_away(&wait.request, NO_PROVIDER);
        }
        let options = chat.choice.options();
        let bare = chat.choice.bare().map(str::to_string);
        match wait.what {
            What::Setup(mut answer) => {
                answer["configOptions"] = options;
                wire::respond(&mut self.out, &wait.request, answer);
                let row = json!({"type": "list_commands"});
                let _ = self.send(sid, Value::Null, What::Commands, row);
                if let Some(provider) = bare {
                    let row = json!({"type": "list_models", "live": true, "provider": provider});
                    let _ = self.send(sid, Value::Null, What::Models, row);
                }
            }
            What::Pick if row["ok"] != true => {
                let why = row["error"].as_str().unwrap_or(GONE);
                wire::respond_error(&mut self.out, &wait.request, INTERNAL, why);
                for asked in ["status", "list_models"] {
                    let _ = self.send(sid, Value::Null, What::Models, json!({"type": asked}));
                }
            }
            What::Pick if !wait.request.is_null() => {
                let options = json!({"configOptions": options});
                wire::respond(&mut self.out, &wait.request, options);
            }
            What::Commands => {
                chat.commands = commands::offered(row);
                let update = json!({
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": chat.commands,
                });
                wire::session_update(&mut self.out, sid, update);
            }
            _ => {
                if row["status"].is_object() {
                    chat.choice.greet(&row["status"]);
                }
                let update = json!({
                    "sessionUpdate": "config_option_update",
                    "configOptions": chat.choice.options(),
                });
                wire::session_update(&mut self.out, sid, update);
            }
        }
    }

    fn turn_away(&mut self, request: &Value, [why, here, elsewhere]: [&str; 3]) {
        let cure = if self.signs_in { here } else { elsewhere };
        let why = format!("{why}. {cure}.");
        wire::respond_error(&mut self.out, request, AUTH_REQUIRED, &why);
    }

    fn cancel(&mut self, sid: &str) {
        let mut ours = Vec::new();
        let prompts = |w: &Wait| w.chat == sid && matches!(w.what, What::Prompt { .. });
        for (asked, wait) in self.waits.iter_mut().filter(|(_, w)| prompts(w)) {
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
            if chat.session.as_deref() != Some(session) {
                names::keep(sid, session);
            }
            chat.session = Some(session.to_string());
        }
        match row["type"].as_str().unwrap_or_default() {
            "hello" => chat.choice.greet(&row),
            "snapshot" => chat.choice.greet(&row["hello"]),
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
                    _ => self.answered(asked, &row),
                }
            }
            "stopped" => self.fail(sid, row["text"].as_str().unwrap_or_default()),
            "say" if row["level"] == "error" => {
                let said = row["text"].as_str().unwrap_or_default();
                chat.failed = Some(said.trim_start_matches(['✗', ' ']).to_string());
            }
            "statuses" => {
                let all = row["statuses"].as_object().into_iter().flatten();
                let new = all.filter(|(key, _)| key.starts_with(mcp::FAILED));
                for (key, text) in new {
                    if chat.failed_servers[key] != *text {
                        chat.failed_servers[key] = text.clone();
                        let text = text.as_str().unwrap_or_default();
                        let update = rows::chunk("agent_thought_chunk", &format!("{text}\n\n"));
                        wire::session_update(&mut self.out, sid, update);
                    }
                }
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
                let cwd = chat.cwd.clone();
                let mut ours = self.waits.values().filter(|w| w.chat == sid);
                let said = match ours.any(|w| matches!(w.what, What::Prompt { command: true, .. }))
                {
                    true => commands::said(&row),
                    false => None,
                };
                let said = said.map(|text| rows::chunk("agent_message_chunk", &text));
                if let Some(update) = said.or_else(|| rows::update(&row, &cwd)) {
                    wire::session_update(&mut self.out, sid, update);
                }
            }
        }
    }

    fn finish(&mut self, asked: u64, error: &Value) {
        let Some(wait) = self.waits.remove(&asked) else {
            return;
        };
        if let What::Prompt { files, .. } = wait.what {
            drop(files);
        }
        let chat = self.chats.get_mut(&wait.chat);
        let (usage, stop, failed) = match chat {
            Some(chat) => (&chat.usage, &chat.stop, chat.failed.take()),
            None => (&Value::Null, &Value::Null, None),
        };
        if error == "no_provider" && !wait.cancelled {
            return self.turn_away(&wait.request, NO_PROVIDER);
        }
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

fn initialized(signs_in: bool) -> Value {
    let setup = json!({
        "id": "setup",
        "name": "Sign in to Gray",
        "description": "Choose where Gray gets its model from, and sign in there",
        "type": "terminal",
        "args": ["--setup"],
    });
    let methods = signs_in.then_some(setup);
    json!({
        "protocolVersion": 1,
        "agentInfo": {"name": "gray-acp", "title": "Gray", "version": env!("CARGO_PKG_VERSION")},
        "agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {"list": {}, "resume": {}, "close": {}},
            "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": manifest::installed(), "sse": false},
        },
        "authMethods": methods.into_iter().collect::<Vec<_>>(),
    })
}

fn folder(params: &Value) -> PathBuf {
    let cwd = params["cwd"].as_str().map(PathBuf::from);
    let cwd = cwd.filter(|cwd| cwd.is_dir());
    cwd.or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

fn place(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}
