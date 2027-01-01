use serde_json::{json, Value};

pub fn update(row: &Value) -> Option<Value> {
    let text = |key: &str| row[key].as_str().filter(|text| !text.is_empty());
    Some(match row["type"].as_str()? {
        "text" => chunk("agent_message_chunk", text("delta")?),
        "thinking" => chunk("agent_thought_chunk", text("delta")?),
        "say" if row["level"] == "warn" => chunk("agent_thought_chunk", text("text")?),
        "compacted" => chunk("agent_thought_chunk", "(context compacted)"),
        "tool_start" => json!({
            "sessionUpdate": "tool_call",
            "toolCallId": row["id"],
            "title": row["name"],
            "kind": "other",
            "status": "pending",
        }),
        "tool_call" => json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": row["id"],
            "title": title(row),
            "status": "in_progress",
        }),
        "tool_result" => json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": row["id"],
            "status": if row["is_error"] == true { "failed" } else { "completed" },
            "rawOutput": row["output"],
        }),
        _ => return None,
    })
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}})
}

fn title(row: &Value) -> Value {
    match row["args"]["command"].as_str() {
        Some(command) => json!(command),
        None => row["name"].clone(),
    }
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
