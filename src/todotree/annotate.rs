//! Annotates `# KEY-123` (Jira) and `# owner/repo#123` (GitHub) headings
//! with their ticket/issue link and title.
//!
//! The config maps a Jira project key, GitHub `"owner/repo"`, or `"owner"` to
//! an instance object with `"type"` (`"jira"` or `"github"`) and `"url"`:
//!   {
//!     "ABC":          {"type": "jira", "url": "https://jira.a.example.com",
//!                      "token": "JIRA_TOKEN_A"},
//!     "XYZ":          {"type": "jira", "url": "https://example.atlassian.net",
//!                      "token": "JIRA_TOKEN_X", "email": "me@example.com"},
//!     "myorg/myrepo": {"type": "github", "url": "https://api.github.com",
//!                      "token": "GITHUB_TOKEN"},
//!     "myorg":        {"type": "github",
//!                      "url": "https://github.example.com/api/v3",
//!                      "token": "GHE_TOKEN"}
//!   }
//! "token" is the token itself, or the name of an environment variable holding
//! it; without a token no credentials are sent. For Jira with "email"
//! (Atlassian Cloud) basic auth email:token is used, else a bearer token.
//! GitHub always uses a bearer token when present.
use super::TodoError;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::fs::read_to_string;
use ureq::Agent;
use ureq::tls::TlsConfig;

/// A sample config, printed by `--annotate-example`.
pub const EXAMPLE: &str = r#"{
  "ABC":          {"type": "jira", "url": "https://jira.a.example.com",
                   "token": "JIRA_TOKEN_A"},
  "XYZ":          {"type": "jira", "url": "https://example.atlassian.net",
                   "token": "JIRA_TOKEN_X", "email": "me@example.com"},
  "myorg/myrepo": {"type": "github", "url": "https://api.github.com",
                   "token": "GITHUB_TOKEN"},
  "myorg":        {"type": "github", "url": "https://github.example.com/api/v3",
                   "token": "GHE_TOKEN"}
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Jira,
    GitHub,
}

#[derive(Debug)]
struct Instance {
    kind: Kind,
    url: String,
    token: String,
    email: String,
}

pub struct Annotator {
    conf: HashMap<String, Instance>,
    agent: Agent,
    cache: RefCell<HashMap<String, (String, String)>>,
}

fn err(msg: String) -> TodoError {
    TodoError::Input(format!("annotate: {msg}"))
}

impl Annotator {
    pub fn new(path: &str, skiptls: bool) -> Result<Self, TodoError> {
        let text = read_to_string(path)
            .map_err(|e| err(format!("cannot read {path}: {e}")))?;
        let conf = parse_config(&text).map_err(|e| {
            err(format!(
                "{path}: {e}; run 'todotree --annotate-example' for the format"
            ))
        })?;
        Ok(Annotator {
            conf,
            agent: http_agent(skiptls),
            cache: RefCell::new(HashMap::new()),
        })
    }

    /// Returns `text` with two comment lines added after each matched heading.
    pub fn annotate(&self, text: &str) -> Result<String, TodoError> {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            out.push_str(line);
            out.push('\n');
            let trimmed = line.trim();
            if let Some((key, proj)) = parse_jira_heading(trimmed) {
                let Some(inst) = lookup(&self.conf, Kind::Jira, &[proj]) else {
                    eprintln!(
                        "annotate: no jira instance configured for {key}"
                    );
                    continue;
                };
                let (url, subject) = self.jira_issue(inst, key)?;
                out.push_str(&format!("- % {url}\n"));
                out.push_str(&format!("- % {subject}\n"));
            } else if let Some((key, owner, repo, num)) =
                parse_github_heading(trimmed)
            {
                let full = format!("{owner}/{repo}");
                let Some(inst) =
                    lookup(&self.conf, Kind::GitHub, &[&full, owner])
                else {
                    eprintln!(
                        "annotate: no github instance configured for {key}"
                    );
                    continue;
                };
                let (url, title) =
                    self.github_issue(inst, key, owner, repo, num)?;
                out.push_str(&format!("- % {url}\n"));
                out.push_str(&format!("- % {title}\n"));
            }
        }
        Ok(out)
    }

    fn jira_issue(
        &self,
        inst: &Instance,
        key: &str,
    ) -> Result<(String, String), TodoError> {
        let cache_key = format!("jira:{}/{key}", inst.url);
        if let Some(entry) = self.cache.borrow().get(&cache_key) {
            return Ok(entry.clone());
        }
        let url = format!("{}/rest/api/2/issue/{key}?fields=summary", inst.url);
        let mut req = self.agent.get(&url);
        if let Some(auth) = auth_header(inst) {
            req = req.header("Authorization", auth);
        }
        let body = send_get(req, key)?;
        let subject = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["fields"]["summary"].as_str().map(str::to_string))
            .ok_or_else(|| err(format!("{key}: no subject in response")))?;
        let info = (format!("{}/browse/{key}", inst.url), subject);
        self.cache.borrow_mut().insert(cache_key, info.clone());
        Ok(info)
    }

    fn github_issue(
        &self,
        inst: &Instance,
        key: &str,
        owner: &str,
        repo: &str,
        num: &str,
    ) -> Result<(String, String), TodoError> {
        let cache_key = format!("github:{}/{key}", inst.url);
        if let Some(entry) = self.cache.borrow().get(&cache_key) {
            return Ok(entry.clone());
        }
        let url = format!("{}/repos/{owner}/{repo}/issues/{num}", inst.url);
        let mut req = self
            .agent
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "todotree");
        if let Some(auth) = auth_header(inst) {
            req = req.header("Authorization", auth);
        }
        let body = send_get(req, key)?;
        let info = parse_github_issue(key, &body)?;
        self.cache.borrow_mut().insert(cache_key, info.clone());
        Ok(info)
    }
}

fn send_get(
    req: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    key: &str,
) -> Result<String, TodoError> {
    let mut resp = req.call().map_err(|e| err(format!("{key}: {e}")))?;
    let code = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    if code != 200 {
        let b: String = body.chars().take(200).collect();
        return Err(err(format!("{key}: {code} {b}")));
    }
    Ok(body)
}

fn parse_config(text: &str) -> Result<HashMap<String, Instance>, String> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| format!("invalid JSON ({e})"))?;
    let entries = json.as_object().ok_or("expected a JSON object")?;
    let mut conf = HashMap::new();
    for (key, v) in entries {
        let field = |n: &str| v.get(n).and_then(Value::as_str).unwrap_or("");
        let kind = match v.get("type").and_then(Value::as_str) {
            Some("jira") => Kind::Jira,
            Some("github") => Kind::GitHub,
            Some(t) => {
                return Err(format!(
                    "entry \"{key}\" has invalid \"type\" \"{t}\" \
                     (expected \"jira\" or \"github\")"
                ));
            }
            None => return Err(format!("entry \"{key}\" has no \"type\"")),
        };
        let url = v
            .get("url")
            .and_then(Value::as_str)
            .ok_or(format!("entry \"{key}\" has no \"url\""))?;
        conf.insert(
            key.clone(),
            Instance {
                kind,
                url: url.trim_end_matches('/').to_string(),
                token: field("token").to_string(),
                email: field("email").to_string(),
            },
        );
    }
    Ok(conf)
}

fn lookup<'a>(
    conf: &'a HashMap<String, Instance>,
    kind: Kind,
    keys: &[&str],
) -> Option<&'a Instance> {
    keys.iter()
        .find_map(|k| conf.get(*k).filter(|i| i.kind == kind))
}

fn parse_github_issue(
    key: &str,
    body: &str,
) -> Result<(String, String), TodoError> {
    let v = serde_json::from_str::<Value>(body)
        .map_err(|_| err(format!("{key}: invalid JSON response")))?;
    let html_url = v["html_url"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| err(format!("{key}: no html_url in response")))?;
    let title = v["title"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| err(format!("{key}: no title in response")))?;
    Ok((html_url, title))
}

fn heading_body(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('#')?;
    let body = rest.trim_start();
    if body.len() == rest.len() {
        return None; // needs whitespace after '#'
    }
    Some(body.strip_prefix('~').unwrap_or(body).trim_end())
}

/// Matches `^#\s+~?([A-Z][A-Z0-9]*)-[0-9]+\s*$`; returns (key, project).
fn parse_jira_heading(line: &str) -> Option<(&str, &str)> {
    let body = heading_body(line)?;
    let (proj, num) = body.rsplit_once('-')?;
    let mut chars = proj.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit());
    valid.then_some((body, proj))
}

/// Matches `^#\s+~?owner/repo#num\s*$`; returns (key, owner, repo, num).
fn parse_github_heading(line: &str) -> Option<(&str, &str, &str, &str)> {
    let body = heading_body(line)?;
    let (repo_full, num) = body.rsplit_once('#')?;
    let (owner, repo) = repo_full.split_once('/')?;
    if repo.contains('/') {
        return None;
    }
    let valid_owner = !owner.is_empty()
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let valid_repo = !repo.is_empty()
        && repo != "."
        && repo != ".."
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let valid_num = !num.is_empty()
        && num != "0"
        && !num.starts_with('0')
        && num.chars().all(|c| c.is_ascii_digit());
    (valid_owner && valid_repo && valid_num).then_some((body, owner, repo, num))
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

fn http_agent(skiptls: bool) -> Agent {
    Agent::config_builder()
        .tls_config(TlsConfig::builder().disable_verification(skiptls).build())
        .http_status_as_error(false)
        .build()
        .into()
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
    } else if inst.kind == Kind::Jira && !inst.email.is_empty() {
        let cred = format!("{}:{token}", inst.email);
        Some(format!("Basic {}", base64(cred.as_bytes())))
    } else {
        Some(format!("Bearer {token}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn config() {
        let c = parse_config(EXAMPLE).unwrap();
        assert_eq!(c.len(), 4);
        assert_eq!(c["ABC"].kind, Kind::Jira);
        assert_eq!(c["XYZ"].email, "me@example.com");
        assert_eq!(c["myorg"].kind, Kind::GitHub);
        assert_eq!(c["myorg"].url, "https://github.example.com/api/v3");
        assert!(parse_config("{").unwrap_err().starts_with("invalid JSON"));
        assert!(parse_config("[]").unwrap_err().contains("object"));
        assert!(
            parse_config(r#"{"A":{"url":"https://x"}}"#)
                .unwrap_err()
                .contains("\"type\"")
        );
        assert!(
            parse_config(r#"{"A":{"type":"gitlab","url":"https://x"}}"#)
                .unwrap_err()
                .contains("gitlab")
        );
        assert!(
            parse_config(r#"{"A":{"type":"jira"}}"#)
                .unwrap_err()
                .contains("\"A\"")
        );
    }

    #[test]
    fn jira_headings() {
        assert_eq!(parse_jira_heading("# ABC-12"), Some(("ABC-12", "ABC")));
        assert_eq!(parse_jira_heading("#  ~X9-1  "), Some(("X9-1", "X9")));
        for bad in [
            "#ABC-1",
            "# abc-1",
            "# ABC-",
            "# ABC-1 x",
            "## ABC-1",
            "# 1A-1",
            "ABC-1",
        ] {
            assert_eq!(parse_jira_heading(bad), None, "{bad}");
        }
    }

    #[test]
    fn github_headings() {
        assert_eq!(
            parse_github_heading("# daimh/todotree#42"),
            Some(("daimh/todotree#42", "daimh", "todotree", "42"))
        );
        assert_eq!(
            parse_github_heading("#  ~my-org/my_repo.rs#1  "),
            Some(("my-org/my_repo.rs#1", "my-org", "my_repo.rs", "1"))
        );
        for bad in [
            "#owner/repo#1",
            "# owner/repo#",
            "# owner/repo#0",
            "# owner/repo#01",
            "# owner/repo#1 x",
            "## owner/repo#1",
            "# -bad/repo#1",
            "# bad-/repo#1",
            "# owner/a/b#1",
            "# owner/#1",
            "# /repo#1",
            "# owner/.#1",
            "# owner/..#1",
            "# repo#1",
            "owner/repo#1",
        ] {
            assert_eq!(parse_github_heading(bad), None, "{bad}");
        }
    }

    #[test]
    fn lookup_by_kind() {
        let mk = |kind: Kind, u: &str| Instance {
            kind,
            url: u.into(),
            token: String::new(),
            email: String::new(),
        };
        let mut conf = HashMap::new();
        conf.insert("org".into(), mk(Kind::GitHub, "by-owner"));
        conf.insert("org/repo".into(), mk(Kind::GitHub, "by-repo"));
        conf.insert("ABC".into(), mk(Kind::Jira, "jira-abc"));

        assert_eq!(
            lookup(&conf, Kind::GitHub, &["org/repo", "org"])
                .unwrap()
                .url,
            "by-repo"
        );
        assert_eq!(
            lookup(&conf, Kind::GitHub, &["org/other", "org"])
                .unwrap()
                .url,
            "by-owner"
        );
        assert!(
            lookup(&conf, Kind::GitHub, &["someone/x", "someone"]).is_none()
        );
        assert_eq!(
            lookup(&conf, Kind::Jira, &["ABC"]).unwrap().url,
            "jira-abc"
        );
        assert!(lookup(&conf, Kind::Jira, &["DEF"]).is_none());
        // Jira key must not match a GitHub entry with the same name.
        assert!(lookup(&conf, Kind::Jira, &["org"]).is_none());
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
        let mk = |kind: Kind, t: &str, e: &str| Instance {
            kind,
            url: String::new(),
            token: t.into(),
            email: e.into(),
        };
        assert_eq!(auth_header(&mk(Kind::Jira, "", "")), None);
        assert_eq!(
            auth_header(&mk(Kind::Jira, "s3cret", "")),
            Some("Bearer s3cret".into())
        );
        assert_eq!(
            auth_header(&mk(Kind::Jira, "tok", "a@b.c")),
            Some("Basic YUBiLmM6dG9r".into())
        );
        assert_eq!(auth_header(&mk(Kind::GitHub, "", "")), None);
        assert_eq!(
            auth_header(&mk(Kind::GitHub, "ghp_123", "")),
            Some("Bearer ghp_123".into())
        );
        assert_eq!(
            auth_header(&mk(Kind::GitHub, "ghp_123", "a@b.c")),
            Some("Bearer ghp_123".into())
        );
    }

    #[test]
    fn github_issue_json() {
        let (u, t) = parse_github_issue(
            "o/r#7",
            r#"{"html_url":"https://github.com/o/r/pull/7","title":"Fix bug"}"#,
        )
        .unwrap();
        assert_eq!(u, "https://github.com/o/r/pull/7");
        assert_eq!(t, "Fix bug");
        assert!(
            parse_github_issue("o/r#7", r#"{"title":"x"}"#)
                .unwrap_err()
                .to_string()
                .contains("no html_url")
        );
        assert!(
            parse_github_issue("o/r#7", r#"{"html_url":"x"}"#)
                .unwrap_err()
                .to_string()
                .contains("no title")
        );
    }

    #[test]
    fn annotate_local_servers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                let body = if req.starts_with(
                    "get /rest/api/2/issue/abc-9?fields=summary http/",
                ) {
                    assert!(req.contains("authorization: basic "));
                    r#"{"fields":{"summary":"Jira task"}}"#
                } else if req.starts_with("get /repos/org/app/issues/12 http/")
                {
                    assert!(
                        req.contains("accept: application/vnd.github+json")
                    );
                    assert!(req.contains("user-agent: todotree"));
                    assert!(req.contains("authorization: bearer tok"));
                    r#"{"html_url":"https://gh.local/org/app/issues/12","title":"Add feature"}"#
                } else {
                    panic!("unexpected request: {req}");
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        let mut conf = HashMap::new();
        conf.insert(
            "ABC".into(),
            Instance {
                kind: Kind::Jira,
                url: format!("http://{addr}"),
                token: "jtok".into(),
                email: "a@b.c".into(),
            },
        );
        conf.insert(
            "org/app".into(),
            Instance {
                kind: Kind::GitHub,
                url: format!("http://{addr}"),
                token: "tok".into(),
                email: String::new(),
            },
        );
        let ann = Annotator {
            conf,
            agent: http_agent(false),
            cache: RefCell::new(HashMap::new()),
        };
        let input = "\
# ABC-9
- @ Bob
# ~ABC-9
# org/app#12
- @ Alice
# ~org/app#12
# plain
";
        let out = ann.annotate(input).unwrap();
        server.join().unwrap();
        assert_eq!(
            out,
            format!(
                "\
# ABC-9
- % http://{addr}/browse/ABC-9
- % Jira task
- @ Bob
# ~ABC-9
- % http://{addr}/browse/ABC-9
- % Jira task
# org/app#12
- % https://gh.local/org/app/issues/12
- % Add feature
- @ Alice
# ~org/app#12
- % https://gh.local/org/app/issues/12
- % Add feature
# plain
"
            )
        );
    }
}
