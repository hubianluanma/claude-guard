use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const USAGE: &str = "\
Usage: claude-guard [config-path]

Without arguments, looks for config in this order:
  1. config next to the binary
  2. config in the current directory

See config.example for keys. Restart after changing config or the word list.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub upstream: String,
    pub host: String,
    pub port: u16,
    pub words_path: PathBuf,
    pub case_sensitive: bool,
    pub word_boundary: bool,
}

pub enum Cli {
    Help,
    Run(Settings),
}

pub fn parse_cli() -> Result<Cli, String> {
    let mut args = env::args().skip(1);
    let explicit = match args.next() {
        Some(arg) if arg == "-h" || arg == "--help" => return Ok(Cli::Help),
        Some(arg) if arg.starts_with('-') => {
            return Err(format!("unknown argument {arg}\n{USAGE}"));
        }
        Some(arg) => {
            if args.next().is_some() {
                return Err(USAGE.to_string());
            }
            Some(arg)
        }
        None => None,
    };
    let path = find_config(explicit)?;
    Ok(Cli::Run(load_file(&path)?))
}

pub fn usage() -> &'static str {
    USAGE
}

fn find_config(explicit: Option<String>) -> Result<PathBuf, String> {
    if let Some(raw) = explicit {
        let path = PathBuf::from(&raw);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!("config file not found: {raw}"));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("config");
            if beside.is_file() {
                return Ok(beside);
            }
        }
    }
    let cwd = PathBuf::from("config");
    if cwd.is_file() {
        return Ok(cwd);
    }
    Err("config not found. Place config next to the binary, or run claude-guard /path/to/config\nSee config.example".into())
}

pub fn load_file(path: &Path) -> Result<Settings, String> {
    let text = fs::read_to_string(path)
        .map_err(|err| format!("failed to read config {}: {err}", path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut values: HashMap<String, String> = HashMap::new();
    for (lineno, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "{}:{} missing '='; use KEY=VALUE, lines starting with # are comments",
                path.display(),
                lineno + 1
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("{}:{} empty config key", path.display(), lineno + 1));
        }
        values.insert(key.to_string(), value.trim().to_string());
    }

    for key in values.keys() {
        if !matches!(
            key.as_str(),
            "UPSTREAM" | "HOST" | "PORT" | "WORDS" | "CASE_SENSITIVE" | "WORD_BOUNDARY"
        ) {
            return Err(format!(
                "unknown config key {key}. Allowed: UPSTREAM, HOST, PORT, WORDS, CASE_SENSITIVE, WORD_BOUNDARY"
            ));
        }
    }

    let upstream = values
        .get("UPSTREAM")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{} missing UPSTREAM", path.display()))?;
    let upstream = normalize_upstream(upstream)?;

    let host = values
        .get("HOST")
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = match values.get("PORT") {
        Some(raw) => raw
            .parse::<u16>()
            .map_err(|_| format!("PORT is not a valid port: {raw}"))?,
        None => 8787,
    };
    let case_sensitive = match values.get("CASE_SENSITIVE") {
        Some(raw) => parse_bool("CASE_SENSITIVE", raw)?,
        None => false,
    };
    let word_boundary = match values.get("WORD_BOUNDARY") {
        Some(raw) => parse_bool("WORD_BOUNDARY", raw)?,
        None => true,
    };

    let words_raw = values
        .get("WORDS")
        .filter(|v| !v.is_empty())
        .map(String::as_str)
        .unwrap_or("sensitive_words.txt");
    let words_path = {
        let words = PathBuf::from(words_raw);
        if words.is_absolute() {
            words
        } else {
            path.parent().unwrap_or(Path::new(".")).join(words)
        }
    };

    Ok(Settings {
        upstream,
        host,
        port,
        words_path,
        case_sensitive,
        word_boundary,
    })
}

fn normalize_upstream(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("UPSTREAM must start with http:// or https://".into());
    }
    let host = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if host.is_empty() {
        return Err("UPSTREAM is missing a hostname".into());
    }
    Ok(trimmed.to_string())
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(format!("{key} must be true or false, got {raw}")),
    }
}

pub fn bind_addr(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_config(body: &str) -> (PathBuf, PathBuf) {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("claude-guard-cfg-{nanos}-{n}"));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        fs::write(&path, body).unwrap();
        (dir, path)
    }

    #[test]
    fn loads_relative_words_next_to_config() {
        let (dir, path) = temp_config(
            "\
# comment
UPSTREAM=http://10.0.0.8:3000/
HOST=127.0.0.1
PORT=9000
WORDS=words.txt
CASE_SENSITIVE=yes
WORD_BOUNDARY=off
",
        );
        let settings = load_file(&path).unwrap();
        assert_eq!(settings.upstream, "http://10.0.0.8:3000");
        assert_eq!(settings.port, 9000);
        assert!(settings.case_sensitive);
        assert!(!settings.word_boundary);
        assert_eq!(settings.words_path, dir.join("words.txt"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unknown_key_and_missing_upstream() {
        let (dir, path) = temp_config("UPSTREAM=http://127.0.0.1:1\nFOO=1\n");
        assert!(load_file(&path).unwrap_err().contains("FOO"));
        let _ = fs::remove_dir_all(&dir);

        let (dir, path) = temp_config("HOST=127.0.0.1\n");
        assert!(load_file(&path).unwrap_err().contains("UPSTREAM"));
        let _ = fs::remove_dir_all(dir);
    }
}
