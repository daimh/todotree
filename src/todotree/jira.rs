//! Annotates `# KEY-123` headings with the Jira ticket link and subject.
//!
//! The config maps a Jira project key to its instance; "*" is the fallback:
//!   {
//!     "ABC": {"url": "https://jira.a.example.com", "token": "..."},
//!     "XYZ": {"url": "https://jira.b.example.com", "token": "...",
//!             "email": "me@example.com"},
//!     "*":   {"url": "https://jira.c.example.com", "token": "JIRA_TOKEN_C"}
//!   }
//! "token" is the token itself, or the name of an environment variable holding
//! it; without a token no credentials are sent. With "email" (Atlassian Cloud)
//! basic auth email:token is used, else a bearer token.
use super::TodoError;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::fs::read_to_string;
use ureq::Agent;
use ureq::tls::TlsConfig;

/// A sample config, printed by `--jira-example`.
pub const EXAMPLE: &str = r#"{
  "ABC": {"url": "https://jira.a.example.com", "token": "JIRA_TOKEN_A"},
  "XYZ": {"url": "https://example.atlassian.net", "token": "JIRA_TOKEN_X",
          "email": "me@example.com"},
  "*":   {"url": "https://jira.c.example.com"}
}
"#;

#[derive(Debug)]
struct Instance {
    url: String,
    token: String,
    email: String,
}

pub struct Jira {
    conf: HashMap<String, Instance>,
    agent: Agent,
    cache: RefCell<HashMap<String, String>>,
}

fn err(msg: String) -> TodoError {
    TodoError::Input(format!("jira: {msg}"))
}

impl Jira {
    pub fn new(path: &str, skiptls: bool) -> Result<Self, TodoError> {
        let text = read_to_string(path)
            .map_err(|e| err(format!("cannot read {path}: {e}")))?;
        let conf = parse_config(&text).map_err(|e| {
            err(format!(
                "{path}: {e}; run 'todotree --jira-example' for the format"
            ))
        })?;
        let agent: Agent = Agent::config_builder()
            .tls_config(
                TlsConfig::builder().disable_verification(skiptls).build(),
            )
            .http_status_as_error(false)
            .build()
            .into();
        Ok(Jira {
            conf,
            agent,
            cache: RefCell::new(HashMap::new()),
        })
    }

    /// Returns `text` with two comment lines added after each ticket heading.
    pub fn annotate(&self, text: &str) -> Result<String, TodoError> {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            out.push_str(line);
            out.push('\n');
            let Some((key, proj)) = parse_heading(line.trim()) else {
                continue;
            };
            let Some(inst) = self.conf.get(proj).or_else(|| self.conf.get("*"))
            else {
                eprintln!("jira: no instance configured for {key}");
                continue;
            };
            let subject = self.subject(inst, key)?;
            out.push_str(&format!("- % {}/browse/{key}\n", inst.url));
            out.push_str(&format!("- % {subject}\n"));
        }
        Ok(out)
    }

    fn subject(&self, inst: &Instance, key: &str) -> Result<String, TodoError> {
        let cache_key = format!("{}/{key}", inst.url);
        if let Some(s) = self.cache.borrow().get(&cache_key) {
            return Ok(s.clone());
        }
        let url = format!("{}/rest/api/2/issue/{key}?fields=summary", inst.url);
        let mut req = self.agent.get(&url);
        if let Some(auth) = auth_header(inst) {
            req = req.header("Authorization", auth);
        }
        let mut resp = req.call().map_err(|e| err(format!("{key}: {e}")))?;
        let code = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        if code != 200 {
            let b: String = body.chars().take(200).collect();
            return Err(err(format!("{key}: {code} {b}")));
        }
        let subject = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["fields"]["summary"].as_str().map(str::to_string))
            .ok_or_else(|| err(format!("{key}: no subject in response")))?;
        self.cache.borrow_mut().insert(cache_key, subject.clone());
        Ok(subject)
    }
}

fn parse_config(text: &str) -> Result<HashMap<String, Instance>, String> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| format!("invalid JSON ({e})"))?;
    let entries = json.as_object().ok_or("expected a JSON object")?;
    let mut conf = HashMap::new();
    for (key, v) in entries {
        let field = |n: &str| v.get(n).and_then(Value::as_str).unwrap_or("");
        let url = v
            .get("url")
            .and_then(Value::as_str)
            .ok_or(format!("entry \"{key}\" has no \"url\""))?;
        conf.insert(
            key.clone(),
            Instance {
                url: url.trim_end_matches('/').to_string(),
                token: field("token").to_string(),
                email: field("email").to_string(),
            },
        );
    }
    Ok(conf)
}

/// Matches `^#\s+~?([A-Z][A-Z0-9]*)-[0-9]+\s*$`; returns (key, project).
fn parse_heading(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix('#')?;
    let body = rest.trim_start();
    if body.len() == rest.len() {
        return None; // needs whitespace after '#'
    }
    let body = body.strip_prefix('~').unwrap_or(body).trim_end();
    let (proj, num) = body.rsplit_once('-')?;
    let mut chars = proj.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit());
    valid.then_some((body, proj))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A set environment variable named by `token` wins, else it is the token.
fn resolve_token(token: &str) -> String {
    let is_name = token
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if is_name
        && let Ok(v) = env::var(token)
        && !v.is_empty()
    {
        return v;
    }
    token.to_string()
}

fn auth_header(inst: &Instance) -> Option<String> {
    let token = resolve_token(&inst.token);
    if token.is_empty() {
        None
    } else if inst.email.is_empty() {
        Some(format!("Bearer {token}"))
    } else {
        let cred = format!("{}:{token}", inst.email);
        Some(format!("Basic {}", base64(cred.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config() {
        let c = parse_config(EXAMPLE).unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c["XYZ"].email, "me@example.com");
        assert!(parse_config("{").unwrap_err().starts_with("invalid JSON"));
        assert!(parse_config("[]").unwrap_err().contains("object"));
        assert!(parse_config(r#"{"A":{}}"#).unwrap_err().contains("\"A\""));
    }

    #[test]
    fn headings() {
        assert_eq!(parse_heading("# ABC-12"), Some(("ABC-12", "ABC")));
        assert_eq!(parse_heading("#  ~X9-1  "), Some(("X9-1", "X9")));
        for bad in [
            "#ABC-1",
            "# abc-1",
            "# ABC-",
            "# ABC-1 x",
            "## ABC-1",
            "# 1A-1",
            "ABC-1",
        ] {
            assert_eq!(parse_heading(bad), None, "{bad}");
        }
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"a@b.c:tok"), "YUBiLmM6dG9r");
    }

    #[test]
    fn auth() {
        let mk = |t: &str, e: &str| Instance {
            url: String::new(),
            token: t.into(),
            email: e.into(),
        };
        assert_eq!(auth_header(&mk("", "")), None);
        assert_eq!(
            auth_header(&mk("s3cret", "")),
            Some("Bearer s3cret".into())
        );
        assert_eq!(
            auth_header(&mk("tok", "a@b.c")),
            Some("Basic YUBiLmM6dG9r".into())
        );
    }
}
