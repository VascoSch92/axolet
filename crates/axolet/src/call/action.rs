//! What a tool says it will do. Only for display: the original arguments
//! are what the user can edit and what the agent logs and executes.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Default)]
pub(crate) enum Action {
    File(File),
    Shell(Shell),
    Fetch(Fetch),
    Delegate(Delegate),
    /// A tool with its own schema, such as an MCP tool.
    #[default]
    Unknown,
    /// The arguments don't match the known tool's schema.
    Invalid,
}

impl Action {
    pub fn parse(tool: &str, args: &str) -> Self {
        let parsed = match tool {
            "fs" => serde_json::from_str(args).map(Self::File),
            "shell" => serde_json::from_str(args).map(Self::Shell),
            "fetch" => serde_json::from_str(args).map(Self::Fetch),
            "agent" => serde_json::from_str(args).map(Self::Delegate),
            _ => return Self::Unknown,
        };
        match parsed {
            Ok(Self::Delegate(d)) if d.task.trim().is_empty() => Self::Invalid,
            Ok(Self::Fetch(f)) if f.question.trim().is_empty() => Self::Invalid,
            Ok(action) => action,
            Err(_) => Self::Invalid,
        }
    }
}

/// Mirror the argument types of the built-in tools. In particular, only a
/// missing or null version means a new file.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum File {
    #[serde(rename = "read_file")]
    Read {
        path: String,
        first_line: Option<u64>,
        lines: Option<u64>,
    },
    #[serde(rename = "edit_file")]
    Edit {
        path: String,
        old_text: String,
        new_text: String,
    },
    #[serde(rename = "write_file")]
    Write {
        path: String,
        content: String,
        version: Option<u64>,
    },
    ListDir {
        path: String,
    },
    SearchText {
        path: String,
        text: String,
    },
}

#[derive(Deserialize)]
pub(crate) struct Shell {
    pub command: String,
    pub cwd: String,
    #[serde(rename = "secrets")]
    _secrets: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
pub(crate) struct Fetch {
    pub url: String,
    pub question: String,
}

#[derive(Deserialize)]
pub(crate) struct Delegate {
    pub task: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incorrect_or_missing_fields_are_not_described_as_valid_actions() {
        for (tool, args) in [
            ("fs", r#"{"op":"write_file","path":"a"}"#),
            (
                "fs",
                r#"{"op":"write_file","path":"a","content":"b","version":1,"version":null}"#,
            ),
            ("fs", r#"{"op":"read_file","path":"a","lines":"10"}"#),
            ("fs", r#"{"op":"edit_file","path":"a","new_text":"b"}"#),
            ("fs", r#"{"op":"search_text","path":"a"}"#),
            ("shell", r#"{"command":"ls"}"#),
            ("fetch", r#"{"url":"https://example.com"}"#),
            ("agent", r#"{"task":42}"#),
            ("agent", r#"{"task":"   "}"#),
            ("fetch", r#"{"url":"https://example.com","question":" "}"#),
        ] {
            assert!(
                matches!(Action::parse(tool, args), Action::Invalid),
                "{tool} {args}"
            );
        }
    }
}
