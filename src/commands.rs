use serde_json::{json, Value};

use crate::rows;

const BUILT_IN: [&str; 7] = [
    "context", "compact", "undo", "redo", "retry", "jobs", "reload",
];

pub fn offered(said: &Value) -> Vec<Value> {
    let commands = said["commands"].as_array().into_iter().flatten();
    let wanted = commands.filter(|command| match command["source"].as_str() {
        Some("builtin") => BUILT_IN.iter().any(|name| command["name"] == *name),
        _ => command["sign_in"] != true,
    });
    wanted.map(command).collect()
}

fn command(said: &Value) -> Value {
    let name = said["name"].as_str().unwrap_or_default();
    let args = said["args"].as_array().into_iter().flatten();
    let args: Vec<&str> = args.filter_map(|arg| arg["arg"].as_str()).collect();
    let about = said["description"].as_str().filter(|d| !d.is_empty());
    let mut command = json!({"name": name, "description": about.unwrap_or(name)});
    if !args.is_empty() {
        command["input"] = json!({"hint": args.join(" | ")});
    }
    command
}

pub fn called(offered: &[Value], text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or_default();
    let name = first.strip_prefix('/');
    name.is_some_and(|name| offered.iter().any(|command| command["name"] == name))
}

pub fn said(row: &Value) -> Option<String> {
    let spec = &row["spec"];
    let text = |held: &Value| held.as_str().unwrap_or_default().to_string();
    let lines = match row["type"].as_str()? {
        "say" => {
            let text = text(&row["text"]);
            return Some(match text.contains('\n') {
                true => rows::fenced(&text) + "\n\n",
                false => format!("{text}\n\n"),
            });
        }
        "picker" => {
            let items = spec["items"].as_array()?.iter();
            let items = items.map(|item| {
                let (id, label) = (text(&item["id"]), text(&item["label"]));
                let about = text(&item["description"]);
                format!("- {} `{id}`", [label, about].join(" ").trim())
            });
            let command = text(&row["command"]);
            let argv = row["argv"].as_array().into_iter().flatten();
            let words = argv.filter_map(Value::as_str).collect::<Vec<_>>();
            let line = [&[command.as_str()], words.as_slice()].concat().join(" ");
            let hint = format!("\nTo choose one, send `{line} --pick` with its name.");
            items.chain([hint]).collect::<Vec<_>>()
        }
        "panel" => {
            let pages = spec["pages"].as_array()?.iter();
            let pages = pages.map(|page| {
                let lines = page["lines"].as_array().into_iter().flatten();
                let lines = lines.map(|line| {
                    let spans = line.as_array().into_iter().flatten();
                    spans.map(|span| text(&span["text"])).collect::<String>()
                });
                let lines = lines.collect::<Vec<_>>().join("\n");
                format!("**{}**\n{}", text(&page["title"]), rows::fenced(&lines))
            });
            pages.collect()
        }
        _ => return None,
    };
    let title = format!("**{}**\n\n", text(&spec["title"]));
    Some(title + &lines.join("\n") + "\n\n")
}
