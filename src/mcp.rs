use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents};
use rmcp::service::{NotificationContext, Peer, RoleClient, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{ClientHandler, ServiceExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Notify, Semaphore};

use crate::manifest;

pub const SERVERS: &str = "GRAY_ACP_MCP";
pub const FAILED: &str = "editor-mcp-";
const CONNECTING: Duration = Duration::from_secs(60);
const FIRST_LOOK: Duration = Duration::from_secs(15);
const CALL_SECS: u64 = 600;

type Said<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Handler {
    changed: Arc<Notify>,
}

impl ClientHandler for Handler {
    async fn on_tool_list_changed(&self, _: NotificationContext<RoleClient>) {
        self.changed.notify_one();
    }
}

struct Offer {
    server: String,
    tool: String,
    peer: Peer<RoleClient>,
    about: Value,
}

struct Hub {
    offers: Mutex<HashMap<String, Offer>>,
    ready: Semaphore,
}

pub fn serve() -> i32 {
    let path = std::env::var_os(SERVERS);
    let said = path.and_then(|path| std::fs::read(path).ok());
    let servers = said.and_then(|said| serde_json::from_slice::<Vec<Value>>(&said).ok());
    let runtime = tokio::runtime::Runtime::new();
    match runtime {
        Ok(runtime) => {
            runtime.block_on(listen(servers.unwrap_or_default()));
            runtime.shutdown_timeout(Duration::from_secs(1));
            0
        }
        Err(_) => 1,
    }
}

async fn listen(servers: Vec<Value>) {
    let count = servers.len() as u32;
    let hub = Arc::new(Hub {
        offers: Mutex::new(HashMap::new()),
        ready: Semaphore::new(0),
    });
    for server in servers {
        tokio::spawn(hold(hub.clone(), server));
    }
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(asked) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if asked["method"] == "plugin/shutdown" {
            break;
        }
        if asked["id"].is_null() || asked["method"].is_null() {
            continue;
        }
        let hub = hub.clone();
        tokio::spawn(async move {
            let params = &asked["params"];
            let mut answer = json!({"jsonrpc": "2.0", "id": asked["id"]});
            match asked["method"].as_str().unwrap_or_default() {
                "plugin/manifest" => answer["result"] = manifest::manifest(),
                "plugin/tools" => {
                    let ready = hub.ready.acquire_many(count);
                    let _ = tokio::time::timeout(FIRST_LOOK, ready).await;
                    answer["result"] = json!({"tools": hub.tools()});
                }
                "tool/call" => answer["result"] = hub.call(params).await,
                method => {
                    answer["error"] = json!({
                        "code": -32601,
                        "message": format!("{method} is not supported"),
                    });
                }
            }
            println!("{answer}");
        });
    }
}

async fn hold(hub: Arc<Hub>, server: Value) {
    let name = server["name"].as_str().unwrap_or("server").to_string();
    let changed = Arc::new(Notify::new());
    let handler = Handler {
        changed: changed.clone(),
    };
    let opened = tokio::time::timeout(CONNECTING, connect(handler, &server)).await;
    let opened = opened.unwrap_or_else(|_| Err("it did not answer in a minute".into()));
    let why = match opened {
        Ok(service) => loop {
            match service.list_all_tools().await {
                Ok(tools) => hub.offer(&name, service.peer(), tools),
                Err(e) => break e.to_string(),
            }
            hub.ready.add_permits(1);
            println!("{}", json!({"method": "host/tools_changed", "params": {}}));
            changed.notified().await;
        },
        Err(e) => e.to_string(),
    };
    hub.ready.add_permits(1);
    let why = match server["url"].as_str() {
        Some(url) => why.replace(url, "its address"),
        None => why,
    };
    let why = why.rsplit("error: ").next().unwrap_or_default();
    let text = format!("{name} from your editor is not available: {why}");
    let key = format!("{FAILED}{name}");
    let params = json!({"key": key, "text": text});
    println!(
        "{}",
        json!({"id": key, "method": "host/status", "params": params})
    );
}

async fn connect(handler: Handler, server: &Value) -> Said<RunningService<RoleClient, Handler>> {
    let text = |key: &str| server[key].as_str().unwrap_or_default();
    let pairs = |key: &str| {
        let pairs = server[key].as_array().into_iter().flatten();
        pairs.filter_map(|pair| Some((pair["name"].as_str()?, pair["value"].as_str()?)))
    };
    if let Some(url) = server["url"].as_str() {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs("headers") {
            headers.insert(name.parse::<HeaderName>()?, value.parse::<HeaderValue>()?);
        }
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .build()?;
        let config = StreamableHttpClientTransportConfig::with_uri(url);
        let transport = StreamableHttpClientTransport::with_client(client, config);
        return Ok(handler.serve(transport).await?);
    }
    let args = server["args"].as_array().into_iter().flatten();
    let mut command = tokio::process::Command::new(program(text("command")));
    command.args(args.filter_map(Value::as_str));
    command.env_remove(SERVERS).envs(pairs("env"));
    let (child, _) = TokioChildProcess::builder(command)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", text("command")))?;
    Ok(handler.serve(child).await?)
}

fn program(name: &str) -> PathBuf {
    let paths = std::env::var_os("PATH").filter(|_| cfg!(windows));
    let paths = paths.iter().flat_map(std::env::split_paths);
    let ends = ["", ".exe", ".cmd", ".bat"];
    let mut found = paths.flat_map(|dir| ends.map(|end| dir.join(format!("{name}{end}"))));
    let found = found.find(|path| path.extension().is_some() && path.is_file());
    found.unwrap_or_else(|| PathBuf::from(name))
}

impl Hub {
    fn offer(&self, server: &str, peer: &Peer<RoleClient>, tools: Vec<rmcp::model::Tool>) {
        let Ok(mut offers) = self.offers.lock() else {
            return;
        };
        offers.retain(|_, offer| offer.server != server);
        for tool in tools {
            let plain = |c: char| match c.is_ascii_alphanumeric() {
                true => c,
                false => '_',
            };
            let name = format!("mcp__{server}__{}", tool.name);
            let name: String = name.chars().map(plain).take(64).collect();
            let mut about = json!({
                "name": name,
                "description": tool.description.as_deref().unwrap_or_default(),
                "parameters": *tool.input_schema,
                "timeout_secs": CALL_SECS,
            });
            if !about["parameters"]["properties"].is_object() {
                about["parameters"] = json!({"type": "object", "properties": {}});
            }
            let offer = Offer {
                server: server.to_string(),
                tool: tool.name.to_string(),
                peer: peer.clone(),
                about,
            };
            offers.entry(name).or_insert(offer);
        }
    }

    fn tools(&self) -> Vec<Value> {
        let offers = self.offers.lock();
        let offers = offers.iter().flat_map(|offers| offers.values());
        let mut tools: Vec<Value> = offers.map(|offer| offer.about.clone()).collect();
        tools.sort_by_key(|tool| tool["name"].to_string());
        tools
    }

    async fn call(&self, params: &Value) -> Value {
        let name = params["name"].as_str().unwrap_or_default();
        let found = self.offers.lock().ok().and_then(|offers| {
            let offer = offers.get(name)?;
            Some((offer.tool.clone(), offer.peer.clone()))
        });
        let Some((tool, peer)) = found else {
            return json!({"content": format!("{name} is not available"), "is_error": true});
        };
        let mut call = CallToolRequestParams::new(tool);
        call.arguments = params["args"].as_object().cloned();
        match peer.call_tool(call).await {
            Ok(result) => answer(result),
            Err(e) => json!({"content": e.to_string(), "is_error": true}),
        }
    }
}

fn answer(result: CallToolResult) -> Value {
    let (mut said, mut images) = (Vec::new(), Vec::new());
    for block in result.content {
        match block {
            ContentBlock::Text(text) => said.push(text.text),
            ContentBlock::Image(image) => {
                images.push(json!({"mime": image.mime_type, "data_base64": image.data}))
            }
            ContentBlock::Resource(held) => match held.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => {
                    said.push(format!("{uri}\n{text}"))
                }
                _ => said.push("(a file that can't be shown as text)".to_string()),
            },
            ContentBlock::ResourceLink(link) => said.push(link.uri.clone()),
            _ => said.push("(content that can't be shown as text)".to_string()),
        }
    }
    if said.is_empty() {
        said.extend(result.structured_content.map(|held| held.to_string()));
    }
    json!({
        "content": said.join("\n\n"),
        "images": images,
        "is_error": result.is_error == Some(true),
    })
}
