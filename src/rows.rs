use std::collections::HashMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::prompt;
use crate::tools;

pub fn update(row: &Value, cwd: &Path) -> Option<Value> {
    let text = |key: &str| row[key].as_str().filter(|text| !text.is_empty());
    Some(match row["type"].as_str()? {
        "text" => chunk("agent_message_chunk", text("delta")?),
        "thinking" => chunk("agent_thought_chunk", text("delta")?),
        "say" if row["level"] == "warn" => chunk("agent_thought_chunk", text("text")?),
        "compacted" => chunk("agent_thought_chunk", "(context compacted)"),
        "usage" => json!({
            "sessionUpdate": "usage_update",
            "used": row["usage"]["total_tokens"].as_u64()?,
            "size": row["context_window"].as_u64()?,
        }),
        "tool_start" => {
            let shell = row["name"] == "bash";
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": row["id"],
                "title": if shell { json!("Command") } else { row["name"].clone() },
                "kind": if shell { "execute" } else { "other" },
                "status": "pending",
            })
        }
        "tool_call" => {
            let mut call = called(row, cwd);
            call["status"] = json!("in_progress");
            call["rawInput"] = row["args"].clone();
            call
        }
        "tool_output" => {
            let lines = row["lines"].as_array()?.iter();
            let lines = lines.filter_map(Value::as_str).collect::<Vec<_>>();
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": row["id"],
                "content": [text_content(&fenced(&lines.join("\n")))],
            })
        }
        "tool_result" => {
            let failed = row["is_error"] == true;
            let mut call = called(row, cwd);
            call["status"] = json!(if failed { "failed" } else { "completed" });
            call["content"] = result(row);
            let changes = row["changes"].as_array().cloned().unwrap_or_default();
            if !changes.is_empty() {
                let places = changes.iter().filter(|change| change["new"] != "");
                let places = places.map(|c| json!({"path": c["path"], "line": c["line"]}));
                call["locations"] = places.collect();
            }
            call["rawOutput"] = row["output"].clone();
            call
        }
        _ => return None,
    })
}

pub fn replay(item: &Value, cwd: &Path) -> Vec<Value> {
    let text = item["text"].as_str().unwrap_or_default();
    let said = |kind: &str| match text.trim() {
        "" => Vec::new(),
        _ => vec![chunk(kind, text)],
    };
    match item["kind"].as_str().unwrap_or_default() {
        "user" | "relay" => {
            let paths = item["attachments"].as_array().into_iter().flatten();
            let pictures = paths.filter_map(|path| prompt::picture(path.as_str()?));
            let pictures = pictures
                .map(|picture| json!({"sessionUpdate": "user_message_chunk", "content": picture}));
            said("user_message_chunk")
                .into_iter()
                .chain(pictures)
                .collect()
        }
        "text" => said("agent_message_chunk"),
        "thinking" => said("agent_thought_chunk"),
        "compacted" => vec![chunk("agent_thought_chunk", "(context compacted)")],
        "tool" => {
            let steps = ["tool_start", "tool_call", "tool_result"];
            let steps = steps.into_iter().filter_map(|step| {
                let mut row = item.clone();
                row["type"] = json!(step);
                update(&row, cwd)
            });
            steps.collect()
        }
        _ => Vec::new(),
    }
}

pub fn session(said: &Value, ours: &HashMap<String, String>) -> Value {
    let id = said["id"].as_str().unwrap_or_default();
    let title = said["title"].as_str().or(said["first_user_text"].as_str());
    json!({
        "sessionId": ours.get(id).map_or(id, String::as_str),
        "cwd": said["cwd"],
        "title": title.map(|title| title.lines().next().unwrap_or_default()),
        "updatedAt": said["last_message_at"].as_u64().map(moment),
    })
}

fn moment(millis: u64) -> String {
    let secs = millis / 1000;
    let (days, left) = (secs / 86400 + 719_468, secs % 86400);
    let era = days / 146_097;
    let of_era = days % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (left / 3600, left / 60 % 60, left % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub fn chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}})
}

fn called(row: &Value, cwd: &Path) -> Value {
    let name = row["name"].as_str().unwrap_or_default();
    let look = tools::look(cwd, name, &row["args"]);
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": row["id"],
        "title": look.title,
        "kind": look.kind,
        "locations": tools::locations(&look.places),
    })
}

fn result(row: &Value) -> Value {
    let output = row["output"].as_str().unwrap_or_default();
    let said = [Some(output), row["exit"].as_str()];
    let said = said.into_iter().flatten().filter(|text| !text.is_empty());
    let said = said.collect::<Vec<_>>().join("\n");
    let text = match (said.is_empty(), row["name"] == "bash") {
        (true, _) => None,
        (_, true) => Some(text_content(&fenced(&said))),
        (_, false) => Some(text_content(&said)),
    };
    let images = row["images"].as_array().into_iter().flatten();
    let images = images.filter_map(|path| prompt::picture(path.as_str()?));
    let images = images.map(|image| json!({"type": "content", "content": image}));
    let changes = row["changes"].as_array().into_iter().flatten();
    let changes = changes.filter(|change| change["new"].is_string());
    let changes = changes.map(|change| {
        json!({
            "type": "diff",
            "path": change["path"],
            "oldText": change["old"],
            "newText": change["new"],
        })
    });
    changes.chain(text).chain(images).collect()
}

pub fn fenced(text: &str) -> String {
    let mut fence = "```".to_string();
    while text.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}\n{}\n{fence}", text.trim_end_matches('\n'))
}

pub fn usage(usage: &Value) -> Value {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let (input, output) = (count("input_tokens"), count("output_tokens"));
    json!({"inputTokens": input, "outputTokens": output, "totalTokens": input + output})
}

pub fn permission(chat: &str, id: &str, question: &Value) -> Value {
    let options = question["options"].as_array().into_iter().flatten();
    let options = options.enumerate().filter(|(_, o)| o["freeform"] != true);
    let options: Vec<Value> = options
        .map(|(n, option)| {
            let name = option["label"].as_str().unwrap_or_default();
            json!({"optionId": n.to_string(), "name": name, "kind": option_kind(name)})
        })
        .collect();
    let detail = ["detail", "warning"].map(|key| question[key].as_str().unwrap_or_default());
    let detail = detail.join("\n\n");
    let mut call = json!({
        "toolCallId": id,
        "title": question["question"],
        "kind": "other",
        "status": "pending",
    });
    if !detail.trim().is_empty() {
        call["content"] = json!([text_content(detail.trim())]);
    }
    json!({"sessionId": chat, "toolCall": call, "options": options})
}

pub fn text_content(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

fn option_kind(name: &str) -> &'static str {
    let name = name.to_lowercase();
    let first = name.split_whitespace().next().unwrap_or_default();
    let no = [
        "no", "no,", "deny", "reject", "cancel", "don't", "skip", "stop", "never",
    ];
    match (no.contains(&first), name.contains("always")) {
        (true, false) => "reject_once",
        (true, true) => "reject_always",
        (false, false) => "allow_once",
        (false, true) => "allow_always",
    }
}
