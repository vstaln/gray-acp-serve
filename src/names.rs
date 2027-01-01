use std::collections::HashMap;
use std::path::PathBuf;

pub fn home() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|path| !path.is_empty());
    let home = set("GRAY_HOME").map(PathBuf::from);
    let user = || set("HOME").or_else(|| set("USERPROFILE"));
    let home = home.or_else(|| Some(PathBuf::from(user()?).join(".gray")))?;
    Some(home.join("acp-serve"))
}

fn folder() -> Option<PathBuf> {
    Some(home()?.join("sessions"))
}

fn known(sid: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
    sid.starts_with("acp-") && sid.chars().all(plain)
}

pub fn keep(sid: &str, session: &str) {
    if let Some(folder) = folder().filter(|_| known(sid)) {
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(folder.join(sid), session);
    }
}

pub fn session(sid: &str) -> String {
    let kept = folder().filter(|_| known(sid));
    let kept = kept.and_then(|folder| std::fs::read_to_string(folder.join(sid)).ok());
    kept.unwrap_or_else(|| sid.to_string())
}

pub fn ours() -> HashMap<String, String> {
    let kept = folder().and_then(|folder| std::fs::read_dir(folder).ok());
    let names = kept.into_iter().flatten().flatten();
    let pairs = names.filter_map(|name| {
        let session = std::fs::read_to_string(name.path()).ok()?;
        Some((session, name.file_name().into_string().ok()?))
    });
    pairs.collect()
}
