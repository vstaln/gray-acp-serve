use std::io::Write;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use tempfile::TempPath;
use url::Url;

const PICTURES: [(&str, &str); 5] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
];

#[derive(Default)]
pub struct Prompt {
    pub text: String,
    pub attachments: Vec<PathBuf>,
    pub held: Vec<TempPath>,
}

pub fn read(blocks: &Value) -> Result<Prompt, String> {
    let mut prompt = Prompt::default();
    let mut files = String::new();
    let mut last = "";
    for block in blocks.as_array().into_iter().flatten() {
        let text = |key: &str| block[key].as_str().unwrap_or_default();
        let kind = text("type");
        match kind {
            "text" => {
                if last == "text" {
                    prompt.text.push('\n');
                }
                prompt.text.push_str(text("text"));
            }
            "image" => prompt.keep(text("data"), text("mimeType"))?,
            "resource_link" => prompt.point(text("uri")),
            "resource" => {
                let held = &block["resource"];
                let uri = held["uri"].as_str().unwrap_or_default();
                if let Some(body) = held["text"].as_str() {
                    prompt.point(uri);
                    files.push_str(&attached(&place(uri).0, body));
                } else {
                    let data = held["blob"].as_str().unwrap_or_default();
                    prompt.keep(data, held["mimeType"].as_str().unwrap_or_default())?;
                }
            }
            _ => return Err(format!("Gray can't read {kind} in a message")),
        }
        last = kind;
    }
    prompt.text.push_str(&files);
    Ok(prompt)
}

impl Prompt {
    fn point(&mut self, uri: &str) {
        let (shown, path) = place(uri);
        self.text.push_str(&format!("`{shown}`"));
        if let Some(path) = path.filter(|path| media_type(path).is_some()) {
            self.attachments.push(path);
        }
    }

    fn keep(&mut self, data: &str, media: &str) -> Result<(), String> {
        let kind = match media {
            "application/pdf" => Some("pdf"),
            _ => PICTURES.iter().find(|(_, m)| *m == media).map(|(e, _)| *e),
        };
        let kind = kind.ok_or(format!("Gray can't read a file of the type {media:?}"))?;
        let bytes = STANDARD.decode(data);
        let bytes = bytes.map_err(|e| format!("an attached file is damaged: {e}"))?;
        let file = tempfile::Builder::new()
            .prefix("gray-acp-")
            .suffix(&format!(".{kind}"))
            .tempfile();
        let saved = file.and_then(|mut file| {
            file.write_all(&bytes)?;
            Ok(file.into_temp_path())
        });
        let path = saved.map_err(|e| format!("an attached file could not be saved: {e}"))?;
        self.attachments.push(path.to_path_buf());
        self.held.push(path);
        Ok(())
    }
}

fn place(uri: &str) -> (String, Option<PathBuf>) {
    let Ok(url) = Url::parse(uri) else {
        return (uri.to_string(), None);
    };
    let path = match url.scheme() {
        "file" => url.to_file_path().ok(),
        _ if url.has_host() && url.scheme() != "zed" => None,
        _ => url
            .query_pairs()
            .find(|(key, _)| key == "path")
            .map(|(_, path)| PathBuf::from(path.as_ref())),
    };
    let Some(path) = path else {
        return (uri.to_string(), None);
    };
    let lines = url
        .fragment()
        .map(|at| at.replace('L', "").replace(':', "-"));
    let lines = lines.filter(|at| at.chars().all(|c| c.is_ascii_digit() || c == '-'));
    let shown = match lines {
        Some(lines) => format!("{}:{lines}", path.display()),
        None => path.display().to_string(),
    };
    (shown, Some(path))
}

fn attached(name: &str, body: &str) -> String {
    let mut fence = "```".to_string();
    while body.contains(&fence) {
        fence.push('`');
    }
    format!(
        "\n\nAttached `{name}`:\n{fence}\n{}\n{fence}",
        body.trim_end_matches('\n')
    )
}

pub fn media_type(path: &Path) -> Option<&'static str> {
    let kind = path.extension()?.to_str()?.to_lowercase();
    let known = PICTURES.iter().find(|(e, _)| *e == kind);
    known.map(|(_, media)| *media)
}

pub fn picture(path: &str) -> Option<Value> {
    let media = media_type(Path::new(path))?;
    let data = STANDARD.encode(std::fs::read(path).ok()?);
    Some(json!({"type": "image", "mimeType": media, "data": data}))
}
