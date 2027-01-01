use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const READS: &str = "cat head tail less more bat nl wc file stat od xxd hexdump jq awk sed view";
const SEARCHES: &str = "rg grep egrep fgrep zgrep find fd ag ls tree";
const QUIET: &str = "echo printf true : set export sleep pwd sort uniq cut tr column tac";
const EDITS: &str = "tee patch cp touch install ln";

pub struct Look {
    pub title: String,
    pub kind: &'static str,
    pub places: Vec<(PathBuf, Option<u64>)>,
}

pub fn look(cwd: &Path, name: &str, args: &Value) -> Look {
    let Some(command) = args["command"].as_str().filter(|_| name == "bash") else {
        let lower = name.to_lowercase();
        let kind = match &lower {
            n if n.contains("search") => "search",
            n if n.contains("fetch") => "fetch",
            _ => "other",
        };
        return Look {
            title: name.replace(['_', '-'], " "),
            kind,
            places: Vec::new(),
        };
    };
    let steps = steps(command);
    if let [step] = steps.as_slice() {
        if let ["kit", tool, ..] = step.each().as_slice() {
            let said = command.trim().trim_start_matches("kit").trim();
            let plain = tool.trim_start_matches("mcp__").replacen("__", ": ", 1);
            return Look {
                title: quoted(&said.replacen(tool, &plain, 1)),
                kind: if *tool == "search" { "search" } else { "other" },
                places: Vec::new(),
            };
        }
    }
    let (mut at, mut kinds, mut places) = (cwd.to_path_buf(), Vec::new(), Vec::new());
    for step in &steps {
        if let ["cd", dir] = step.each().as_slice() {
            at = at.join(dir);
            continue;
        }
        let Some(kind) = step.kind() else { continue };
        let line = step.words.iter().find_map(|word| first_line(word));
        let named = step.words.iter().skip(1).filter(|w| !w.starts_with('-'));
        let skipped = match step.words.first().map(String::as_str) {
            Some("cp" | "mv" | "install" | "ln") => named.clone().count().saturating_sub(1),
            _ => 0,
        };
        let named = named.skip(skipped).map(|word| (at.join(word), line));
        places.extend(named.filter(|(path, _)| kind == "delete" || path.is_file()));
        places.extend(step.writes.iter().map(|word| (at.join(word), None)));
        kinds.push(kind);
    }
    let order = [
        "execute", "delete", "move", "edit", "fetch", "search", "read",
    ];
    let kind = order.into_iter().find(|kind| kinds.contains(kind));
    let kind = kind.unwrap_or("execute");
    let mut seen = Vec::new();
    places.retain(|place| {
        let new = !seen.contains(&place.0);
        seen.push(place.0.clone());
        new
    });
    let names = places.iter().map(|(path, line)| {
        let name = path.strip_prefix(cwd).unwrap_or(path).display();
        match line {
            Some(line) => format!("{name}:{line}"),
            None => name.to_string(),
        }
    });
    let names = names.collect::<Vec<_>>().join(", ");
    let said = bare(cwd, command);
    let title = match (kind, names.as_str()) {
        ("read", names) if !names.is_empty() => format!("Read {names}"),
        ("edit", names) if !names.is_empty() => format!("Edit {names}"),
        ("delete", names) if !names.is_empty() => format!("Delete {names}"),
        ("execute", _) => said.to_string(),
        _ => quoted(said),
    };
    Look {
        title,
        kind,
        places,
    }
}

pub fn locations(places: &[(PathBuf, Option<u64>)]) -> Value {
    let places = places.iter().filter(|(path, _)| path.exists());
    let places = places.map(|(path, line)| match line {
        Some(line) => json!({"path": path, "line": line}),
        None => json!({"path": path}),
    });
    places.collect()
}

fn quoted(text: &str) -> String {
    format!("`{}`", text.replace('`', "'"))
}

fn bare<'a>(cwd: &Path, command: &'a str) -> &'a str {
    let command = command.trim();
    let split = command
        .strip_prefix("cd ")
        .and_then(|rest| rest.split_once("&&"));
    match split {
        Some((dir, rest)) if cwd.join(dir.trim().trim_matches(['"', '\''])) == cwd => rest.trim(),
        _ => command,
    }
}

fn first_line(word: &str) -> Option<u64> {
    word.strip_suffix('p')?.split(',').next()?.parse().ok()
}

#[derive(Default)]
struct Step {
    words: Vec<String>,
    writes: Vec<String>,
}

impl Step {
    fn each(&self) -> Vec<&str> {
        self.words.iter().map(String::as_str).collect()
    }

    fn kind(&self) -> Option<&'static str> {
        let words = self.each();
        let words = match words.first() {
            Some(&("sudo" | "time" | "command")) => &words[1..],
            _ => &words[..],
        };
        let program = words.first()?.rsplit('/').next()?;
        let known = |list: &str| list.split(' ').any(|name| name == program);
        let flag = |short: &str| words.iter().any(|word| word.starts_with(short));
        Some(match (program, words.get(1).copied()) {
            _ if !self.writes.is_empty() && known(READS) => "edit",
            _ if !self.writes.is_empty() && known(QUIET) => "edit",
            ("rm" | "rmdir", _) | ("git", Some("rm")) => "delete",
            ("mv", _) | ("git", Some("mv")) => "move",
            ("curl" | "wget", _) => "fetch",
            ("sed" | "perl", _) if flag("-i") => "edit",
            ("git", Some("apply")) => "edit",
            ("git", Some("grep" | "ls-files")) => "search",
            ("git", Some("show" | "diff" | "log" | "status" | "blame")) => "read",
            ("find", _) if flag("-exec") || flag("-delete") => "execute",
            _ if known(EDITS) => "edit",
            _ if known(READS) => "read",
            _ if known(SEARCHES) => "search",
            _ if known(QUIET) => return None,
            _ => "execute",
        })
    }
}

fn steps(command: &str) -> Vec<Step> {
    let (mut steps, mut step, mut word) = (Vec::new(), Step::default(), String::new());
    let (mut quote, mut writing, mut started) = (None, false, false);
    let mut ends: Vec<String> = Vec::new();
    let mut rest = command.chars().peekable();
    let close = |word: &mut String, started: &mut bool, step: &mut Step, writing: &mut bool| {
        if !std::mem::take(started) {
            return;
        }
        let word = std::mem::take(word);
        if !std::mem::take(writing) {
            step.words.push(word);
        } else if !word.starts_with("/dev/") {
            step.writes.push(word);
        }
    };
    while let Some(c) = rest.next() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (Some('"') | None, '\\') => {
                let next = rest.next().filter(|next| *next != '\n');
                started |= next.is_some();
                word.extend(next);
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => (quote, started) = (Some(c), true),
            (None, '<') if rest.next_if_eq(&'<').is_some() => {
                close(&mut word, &mut started, &mut step, &mut writing);
                if rest.next_if_eq(&'<').is_some() {
                    continue;
                }
                rest.next_if_eq(&'-');
                while rest.next_if_eq(&' ').is_some() {}
                let mut end = String::new();
                while let Some(c) = rest.next_if(|c| !c.is_whitespace() && !";&|<>".contains(*c)) {
                    end.push(c);
                }
                ends.push(end.replace(['\'', '"', '\\'], ""));
            }
            (None, '>') => {
                if word.chars().all(|c| c.is_ascii_digit()) {
                    (word, started) = (String::new(), false);
                }
                close(&mut word, &mut started, &mut step, &mut writing);
                rest.next_if_eq(&'>');
                if rest.next_if_eq(&'&').is_some() {
                    while rest.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {}
                } else {
                    writing = true;
                }
            }
            (None, '<') => close(&mut word, &mut started, &mut step, &mut writing),
            (None, ';' | '&' | '|' | '\n' | '(' | ')') => {
                close(&mut word, &mut started, &mut step, &mut writing);
                steps.push(std::mem::take(&mut step));
                if c == '\n' {
                    for end in ends.drain(..) {
                        loop {
                            let mut line = String::new();
                            while let Some(c) = rest.next_if(|c| *c != '\n') {
                                line.push(c);
                            }
                            if line.trim() == end || rest.next().is_none() {
                                break;
                            }
                        }
                    }
                }
            }
            (None, '#') if !started => while rest.next_if(|c| *c != '\n').is_some() {},
            (None, c) if c.is_whitespace() => {
                close(&mut word, &mut started, &mut step, &mut writing)
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    close(&mut word, &mut started, &mut step, &mut writing);
    steps.push(step);
    steps.retain(|step| !step.words.is_empty() || !step.writes.is_empty());
    steps
}
