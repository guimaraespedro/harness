//! Helpers the adapters share for reading MCP config (read-only).

use harness_core::{McpConfigSource, McpContext, McpScope, McpServerConfig, McpTransport};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Read a JSON (or JSON-with-comments) file. `None` = the file doesn't exist.
pub fn read_json(path: &Path) -> Option<Result<Value, String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) if e.kind() == std::io::ErrorKind::IsADirectory => return None,
        Err(e) => return Some(Err(format!("can't read it: {e}"))),
    };
    Some(parse_jsonc(&text).map_err(|e| format!("not valid JSON: {e}")))
}

/// Parse JSON that may contain `//` and `/* */` comments and trailing commas (the format
/// Gemini CLI and OpenCode accept).
pub fn parse_jsonc(text: &str) -> serde_json::Result<Value> {
    match serde_json::from_str(text) {
        Ok(v) => Ok(v),
        Err(e) => serde_json::from_str(&strip_jsonc(text)).map_err(|_| e),
    }
}

/// Remove comments and trailing commas, leaving strings alone.
pub fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => {
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        out.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if chars[i - 1] == '"' {
                        break;
                    }
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
            }
            ',' => {
                // Drop the comma if the next significant character closes a container.
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if !matches!(chars.get(j), Some('}') | Some(']')) {
                    out.push(c);
                }
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// A JSON object of strings (`env`, `headers`). Non-string values are skipped.
pub fn string_map(v: Option<&Value>) -> BTreeMap<String, String> {
    v.and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| match v {
                    Value::String(s) => Some((k.clone(), s.clone())),
                    Value::Number(n) => Some((k.clone(), n.to_string())),
                    Value::Bool(b) => Some((k.clone(), b.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn string_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub fn str_field<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Apply `f` to every string in a transport (command, args, env values, url, headers).
pub fn map_strings(t: McpTransport, f: impl Fn(&str) -> String) -> McpTransport {
    let map = |m: BTreeMap<String, String>| m.into_iter().map(|(k, v)| (k, f(&v))).collect();
    match t {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => McpTransport::Stdio {
            command: f(&command),
            args: args.iter().map(|a| f(a)).collect(),
            env: map(env),
            cwd: cwd.map(|c| f(&c.to_string_lossy()).into()),
        },
        McpTransport::Http { url, headers } => McpTransport::Http {
            url: f(&url),
            headers: map(headers),
        },
        McpTransport::Sse { url, headers } => McpTransport::Sse {
            url: f(&url),
            headers: map(headers),
        },
        t @ McpTransport::Invalid { .. } => t,
    }
}

/// Replace `${VAR}`, `${VAR:-default}` and (if `bare`) `$VAR` with values from the
/// environment. Unknown variables without a default are left as written, so the problem
/// shows up in the server's error.
pub fn expand_vars(s: &str, ctx: &McpContext, bare: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(inner) = after.strip_prefix('{') {
            if let Some(end) = inner.find('}') {
                let expr = &inner[..end];
                let (name, default) = match expr.split_once(":-") {
                    Some((n, d)) => (n, Some(d)),
                    None => (expr, None),
                };
                match (ctx.env.get(name), default) {
                    (Some(v), _) => out.push_str(v),
                    (None, Some(d)) => out.push_str(d),
                    (None, None) => out.push_str(&rest[pos..pos + 2 + end + 1]),
                }
                rest = &inner[end + 1..];
                continue;
            }
        } else if bare {
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if len > 0 {
                let name = &after[..len];
                match ctx.env.get(name) {
                    Some(v) => out.push_str(v),
                    None => out.push_str(&rest[pos..pos + 1 + len]),
                }
                rest = &after[len..];
                continue;
            }
        }
        out.push('$');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Read the servers of one JSON config section into a source. `parse` turns one entry
/// into a server (or `None` to skip it).
pub fn json_source(
    tool: &str,
    file: &Path,
    scope: McpScope,
    servers: Option<&Value>,
    mut parse: impl FnMut(&str, &Map<String, Value>) -> Option<McpServerConfig>,
) -> McpConfigSource {
    let mut src = McpConfigSource::new(tool, file, scope);
    match servers {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            for (name, entry) in m {
                match entry.as_object() {
                    Some(e) => src.servers.extend(parse(name, e)),
                    None => src.servers.push(McpServerConfig {
                        name: name.clone(),
                        transport: McpTransport::Invalid {
                            reason: "entry is not an object".into(),
                        },
                        enabled: true,
                    }),
                }
            }
        }
        Some(_) => src.error = Some("the MCP servers section is not an object".into()),
    }
    src
}

/// Folders from `cwd` up to and including `stop` (or the filesystem root if `stop` isn't
/// an ancestor), outermost first.
pub fn dirs_down_to(cwd: &Path, stop: Option<&Path>) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    for d in cwd.ancestors() {
        v.push(d.to_path_buf());
        if Some(d) == stop {
            break;
        }
    }
    v.reverse();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> McpContext {
        McpContext {
            home: "/home/u".into(),
            cwd: "/p".into(),
            env: [("TOKEN".to_string(), "abc".to_string())]
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn jsonc_comments_and_trailing_commas() {
        let v = parse_jsonc(
            r#"{
              // a comment
              "a": "http://x/*not a comment*/", /* block */
              "b": [1, 2,],
            }"#,
        )
        .unwrap();
        assert_eq!(v["a"], "http://x/*not a comment*/");
        assert_eq!(v["b"], serde_json::json!([1, 2]));
    }

    #[test]
    fn expands_variables() {
        let c = ctx();
        assert_eq!(expand_vars("Bearer ${TOKEN}", &c, false), "Bearer abc");
        assert_eq!(expand_vars("${NOPE:-dflt}/x", &c, false), "dflt/x");
        assert_eq!(expand_vars("${NOPE}", &c, false), "${NOPE}");
        assert_eq!(expand_vars("$TOKEN-1", &c, false), "$TOKEN-1");
        assert_eq!(expand_vars("$TOKEN-1", &c, true), "abc-1");
        assert_eq!(expand_vars("cost $5", &c, true), "cost $5");
    }

    #[test]
    fn dirs_outermost_first() {
        assert_eq!(
            dirs_down_to(Path::new("/a/b/c"), Some(Path::new("/a"))),
            [PathBuf::from("/a"), "/a/b".into(), "/a/b/c".into()]
        );
        assert_eq!(dirs_down_to(Path::new("/a/b"), None).len(), 3);
    }
}
