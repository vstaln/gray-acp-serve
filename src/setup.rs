use std::path::PathBuf;
use std::process::Command;

use dialoguer::theme::ColorfulTheme;
use dialoguer::{Confirm, FuzzySelect, Input, Password};
use serde_json::{json, Value};

use crate::link;

const ANOTHER: &str = "Another server, by its address";

const INSTALL: &str = match cfg!(windows) {
    true => "irm https://gray.alignment.id/install.ps1 | iex",
    false => "curl -fsSL https://gray.alignment.id/install.sh | sh",
};

type Said<T> = Result<T, String>;

pub fn serve() -> i32 {
    println!("\nSign in to Gray\n");
    println!("Gray needs a provider to get its model from. Press Esc to leave.\n");
    loop {
        match ready().and_then(|ready| if ready { choose() } else { Ok(None) }) {
            Ok(Some(model)) => {
                println!("\nGray is ready with {model}.");
                return 0;
            }
            Ok(None) => return 1,
            Err(why) => {
                println!("\n{why}\n");
                if typed("Press Enter to try again").is_err() {
                    return 1;
                }
            }
        }
    }
}

fn ready() -> Said<bool> {
    if link::found().is_some() {
        return Ok(true);
    }
    println!("Gray itself is not on this computer yet. Its installer does this:\n");
    println!("  {INSTALL}\n");
    let install = Confirm::with_theme(&ColorfulTheme::default())
        .with_prompt("Install Gray now?")
        .default(true)
        .wait_for_newline(true)
        .interact_opt();
    if install.map_err(|e| e.to_string())? != Some(true) {
        return Ok(false);
    }
    let shell = match cfg!(windows) {
        true => ["powershell", "-NoProfile", "-Command", INSTALL].as_slice(),
        false => ["sh", "-c", INSTALL].as_slice(),
    };
    run(&json!(shell))?;
    match link::found() {
        Some(_) => Ok(true),
        None => Err("Gray was not installed".to_string()),
    }
}

fn choose() -> Said<Option<String>> {
    let catalog = ask(json!({"type": "list_models"}))?["catalog"].take();
    let listed = |key: &str| catalog[key].as_array().cloned().unwrap_or_default();
    let mut all = listed("providers");
    all.retain(|p| p["connected"] == true);
    let connected = all.len();
    all.extend(listed("offers"));
    let mut names: Vec<String> = all.iter().map(|p| name(p).to_string()).collect();
    for name in &mut names[..connected] {
        name.push_str(" (connected)");
    }
    names.push(ANOTHER.to_string());
    let Some(at) = pick("Provider", &names)? else {
        return Ok(None);
    };
    let provider = match all.get(at) {
        Some(provider) if at < connected => Some(provider["id"].clone()),
        Some(offer) => {
            if let Some(page) = offer["key_url"].as_str() {
                println!("  Get a key at {page}");
            }
            if offer["needs"] == "sign_in" {
                println!("  A browser window may open. Finish signing in there.");
            }
            connect(json!({"provider": offer["id"]}), name(offer))?
        }
        None => {
            let address = typed("Address, such as http://localhost:8080/v1")?;
            if address.is_empty() {
                return choose();
            }
            connect(json!({"base_url": address}), &address)?
        }
    };
    match provider {
        Some(provider) => model(&provider),
        None => choose(),
    }
}

fn connect(mut to: Value, name: &str) -> Said<Option<Value>> {
    to["type"] = json!("connect");
    loop {
        println!("  Connecting to {name}…");
        let said = match ask(to.clone()) {
            Err(why) if to["key"].is_string() => {
                println!("  {why}");
                json!({"needs": "key"})
            }
            said => said?,
        };
        match said["needs"].as_str() {
            None => return Ok(Some(said["provider"].clone())),
            Some("key") => {
                let key = Password::with_theme(&ColorfulTheme::default())
                    .with_prompt(format!("Key for {name}, hidden as you paste it"))
                    .allow_empty_password(true)
                    .interact()
                    .map_err(|e| e.to_string())?;
                if key.trim().is_empty() {
                    return Ok(None);
                }
                to["key"] = json!(key);
            }
            Some(_) => run(&said["run"])?,
        }
    }
}

fn model(provider: &Value) -> Said<Option<String>> {
    let row = json!({"type": "list_models", "live": true, "provider": provider});
    let catalog = ask(row)?["catalog"].take();
    let mut providers = catalog["providers"].as_array().into_iter().flatten();
    let ours = providers.find(|p| p["id"] == *provider);
    let models = ours.and_then(|p| p["models"].as_array().cloned());
    let models = models.unwrap_or_default();
    let names: Vec<String> = models.iter().map(|m| name(m).to_string()).collect();
    let model = match names.is_empty() {
        true => Some(typed(
            "This provider lists no models. Model name, or empty to go back",
        )?)
        .filter(|model| !model.is_empty())
        .map(Value::from),
        false => pick("Model for new chats", &names)?.map(|at| models[at]["id"].clone()),
    };
    let Some(model) = model else {
        return choose();
    };
    ask(json!({"type": "set_model", "provider": provider, "model": model}))?;
    Ok(model.as_str().map(str::to_string))
}

fn run(command: &Value) -> Said<()> {
    let words = command.as_array().into_iter().flatten();
    let words: Vec<&str> = words.filter_map(Value::as_str).collect();
    let (program, rest) = words.split_first().ok_or("Gray named no command to run")?;
    let ended = Command::new(program).args(rest).status();
    match ended.map_err(|e| format!("{program} did not start: {e}"))? {
        ended if ended.success() => Ok(()),
        _ => Err("That did not finish".to_string()),
    }
}

fn typed(title: &str) -> Said<String> {
    Input::with_theme(&ColorfulTheme::default())
        .with_prompt(title)
        .allow_empty(true)
        .interact_text()
        .map_err(|e| e.to_string())
}

fn pick(title: &str, names: &[String]) -> Said<Option<usize>> {
    FuzzySelect::with_theme(&ColorfulTheme::default())
        .with_prompt(format!("{title}, type to search"))
        .items(names)
        .default(0)
        .max_length(12)
        .interact_opt()
        .map_err(|e| e.to_string())
}

fn name(row: &Value) -> &str {
    let name = row["name"].as_str().filter(|name| !name.is_empty());
    name.or_else(|| row["id"].as_str()).unwrap_or_default()
}

fn ask(row: Value) -> Said<Value> {
    let home = std::env::home_dir().filter(|home| home.is_dir());
    link::ask(&home.unwrap_or_else(|| PathBuf::from(".")), row)
}
