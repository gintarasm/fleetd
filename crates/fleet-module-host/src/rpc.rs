//! `fleet:module/core@1` as JSON (ADR 0184): the WIT's types, spelled
//! as the WIT spells them, for a subprocess core speaking JSON-RPC.
//!
//! The rules, so a module author can read them off the WIT:
//! - a record is an object with the WIT's (kebab-case) field names;
//! - a variant is `{"<case>": payload}`, or `"<case>"` for a case without
//!   one; an enum is `"<case>"`;
//! - an `option` is the value or `null`; a `tuple` is an array;
//! - a `list<u8>` is a base64 string (standard alphabet, padded).
//!
//! Each type converts to and from the WIT bindings' own, so the host side
//! (the `host` imports and the outcome checks) is the WASM host's.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::wasm::bindings::fleet::module::types as wit;

/// Between a JSON type and its WIT binding.
pub trait Conv<T> {
    fn conv(self) -> T;
}

macro_rules! same {
    ($($t:ty),*) => {$(
        impl Conv<$t> for $t {
            fn conv(self) -> $t {
                self
            }
        }
    )*};
}
same!((), String, bool, u32, u64, i32, i64, (String, String));

impl<A: Conv<B>, B> Conv<Vec<B>> for Vec<A> {
    fn conv(self) -> Vec<B> {
        self.into_iter().map(Conv::conv).collect()
    }
}

impl<A: Conv<B>, B> Conv<Option<B>> for Option<A> {
    fn conv(self) -> Option<B> {
        self.map(Conv::conv)
    }
}

/// A `list<u8>`, as base64.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Bytes, D::Error> {
        let text = String::deserialize(d)?;
        STANDARD
            .decode(text)
            .map(Bytes)
            .map_err(|e| serde::de::Error::custom(format!("not base64: {e}")))
    }
}

impl Conv<Vec<u8>> for Bytes {
    fn conv(self) -> Vec<u8> {
        self.0
    }
}

impl Conv<Bytes> for Vec<u8> {
    fn conv(self) -> Bytes {
        Bytes(self)
    }
}

/// A WIT record: the JSON struct and both conversions. Every field must
/// be present (`null` for an empty `option`).
macro_rules! record {
    ($name:ident = $wit:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case", deny_unknown_fields)]
        pub struct $name {
            $(pub $field: $ty,)*
        }

        impl Conv<wit::$wit> for $name {
            fn conv(self) -> wit::$wit {
                wit::$wit { $($field: self.$field.conv(),)* }
            }
        }

        impl Conv<$name> for wit::$wit {
            fn conv(self) -> $name {
                $name { $($field: self.$field.conv(),)* }
            }
        }
    };
}

/// A WIT variant or enum: the JSON enum and both conversions. A case is
/// `Case(payload)` or `Case`.
macro_rules! variant {
    ($name:ident = $wit:ident { $($case:ident $(($ty:ty))?),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name {
            $($case $(($ty))?,)*
        }

        impl Conv<wit::$wit> for $name {
            fn conv(self) -> wit::$wit {
                match self {
                    $(variant!(@pat $name $case v $($ty)?) => variant!(@build wit::$wit, $case, v $($ty)?),)*
                }
            }
        }

        impl Conv<$name> for wit::$wit {
            fn conv(self) -> $name {
                match self {
                    $(variant!(@pat wit::$wit $case v $($ty)?) => variant!(@build $name, $case, v $($ty)?),)*
                }
            }
        }
    };
    (@pat $($path:ident)::+ $case:ident $v:ident $ty:ty) => { $($path)::+::$case($v) };
    (@pat $($path:ident)::+ $case:ident $v:ident) => { $($path)::+::$case };
    (@build $($path:ident)::+, $case:ident, $v:ident $ty:ty) => { $($path)::+::$case($v.conv()) };
    (@build $($path:ident)::+, $case:ident, $v:ident) => { $($path)::+::$case };
}

variant!(Value = Value {
    Str(String),
    Flag(bool),
    Int(i64),
    Items(Vec<String>),
    Pairs(Vec<(String, String)>),
});

record!(
    Param = Param {
        key: String,
        value: Value
    }
);

variant!(Caller = Caller { User, Agent(u64) });

variant!(Error = Error {
    Forbidden(String),
    Invalid(String),
    Failed(String),
    Cancelled,
});

variant!(
    AgentState = AgentState {
        Unspecified,
        Running,
        Exited,
        Lost,
    }
);

record!(Agent = Agent {
    id: u64,
    program: String,
    args: Vec<String>,
    cwd: String,
    state: AgentState,
    exit_code: Option<i32>,
    created_unix_ms: i64,
    labels: Vec<(String, String)>,
});

record!(Call = Call {
    action: String,
    params: Vec<Param>,
    cwd: String,
    caller: Caller,
});

variant!(
    FileStatus = FileStatus {
        Unspecified,
        Added,
        Modified,
        Deleted,
        Renamed,
        Copied,
        TypeChanged,
    }
);

record!(
    Hunk = Hunk {
        old_start: u32,
        old_lines: u32,
        new_start: u32,
        new_lines: u32,
        header: String,
        body: Bytes,
    }
);

record!(FileDiff = FileDiff {
    old_path: String,
    new_path: String,
    status: FileStatus,
    binary: bool,
    additions: u32,
    deletions: u32,
    hunks: Vec<Hunk>,
    hunks_omitted: bool,
    old_mode: String,
    new_mode: String,
});

record!(DiffView = DiffView {
    title: String,
    from_label: String,
    to_label: String,
    files: Vec<FileDiff>,
    files_changed: u32,
    additions: u64,
    deletions: u64,
    truncated: bool,
});

record!(TableRow = TableRow {
    cells: Vec<String>,
    agent_id: Option<u64>,
    path: String,
});

record!(TableView = TableView {
    title: String,
    columns: Vec<String>,
    rows: Vec<TableRow>,
});

record!(
    TextView = TextView {
        title: String,
        text: String,
    }
);

variant!(View = View {
    Diff(DiffView),
    Table(TableView),
    Text(TextView),
});

record!(
    Spawned = Spawned {
        agent: Agent,
        message: String,
    }
);

record!(Refused = Refused {
    reason: String,
    retry: Vec<Param>,
});

variant!(Outcome = Outcome {
    Done(String),
    Spawned(Spawned),
    View(View),
    Refused(Refused),
    Data(String),
});

record!(ExecRequest = ExecRequest {
    argv: Vec<String>,
    cwd: String,
    env: Vec<(String, String)>,
    clear_env: bool,
    stdin: Option<Bytes>,
    timeout_ms: u64,
    max_output: u64,
});

record!(ExecOutput = ExecOutput {
    exit_code: Option<i32>,
    stdout: Bytes,
    stderr: Bytes,
    timed_out: bool,
    stdout_truncated: bool,
    stderr_truncated: bool,
});

record!(
    FileData = FileData {
        data: Bytes,
        size: u64,
        mtime_unix_ms: i64,
        eof: bool,
    }
);

variant!(
    EntryKind = EntryKind {
        Other,
        File,
        Dir,
        Symlink,
    }
);

record!(
    DirEntry = DirEntry {
        name: String,
        kind: EntryKind,
        size: u64,
        mtime_unix_ms: i64,
    }
);

record!(DirListing = DirListing {
    entries: Vec<DirEntry>,
    truncated: bool,
});

record!(SpawnRequest = SpawnRequest {
    program: String,
    args: Vec<String>,
    cwd: String,
    env: Vec<(String, String)>,
    labels: Vec<(String, String)>,
});

record!(Forgotten = Forgotten {
    ids: Vec<u64>,
    refused: Vec<u64>,
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_spelled_as_the_wit_spells_them() {
        let call = Call {
            action: "pods".into(),
            params: vec![
                Param {
                    key: "s".into(),
                    value: Value::Str("x".into()),
                },
                Param {
                    key: "l".into(),
                    value: Value::Pairs(vec![("a".into(), "b".into())]),
                },
            ],
            cwd: "/w".into(),
            caller: Caller::User,
        };
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            serde_json::json!({
                "action": "pods",
                "params": [
                    {"key": "s", "value": {"str": "x"}},
                    {"key": "l", "value": {"pairs": [["a", "b"]]}},
                ],
                "cwd": "/w",
                "caller": "user",
            })
        );
        let out = ExecOutput {
            exit_code: None,
            stdout: Bytes(b"hi".to_vec()),
            stderr: Bytes::default(),
            timed_out: true,
            stdout_truncated: false,
            stderr_truncated: false,
        };
        assert_eq!(
            serde_json::to_value(&out).unwrap(),
            serde_json::json!({
                "exit-code": null,
                "stdout": "aGk=",
                "stderr": "",
                "timed-out": true,
                "stdout-truncated": false,
                "stderr-truncated": false,
            })
        );
        let state: AgentState = serde_json::from_str("\"running\"").unwrap();
        assert_eq!(state, AgentState::Running);
        let err: Error = serde_json::from_str("{\"forbidden\": \"no\"}").unwrap();
        assert_eq!(err, Error::Forbidden("no".into()));
        let cancelled: Error = serde_json::from_str("\"cancelled\"").unwrap();
        assert_eq!(cancelled, Error::Cancelled);
    }

    #[test]
    fn json_and_wit_convert_both_ways() {
        let view = View::Table(TableView {
            title: "t".into(),
            columns: vec!["a".into()],
            rows: vec![TableRow {
                cells: vec!["1".into()],
                agent_id: Some(3),
                path: String::new(),
            }],
        });
        let w: wit::View = view.clone().conv();
        let back: View = w.conv();
        assert_eq!(back, view);
    }

    #[test]
    fn bad_bytes_and_unknown_fields_are_errors() {
        assert!(serde_json::from_str::<Bytes>("\"%%%\"").is_err());
        assert!(
            serde_json::from_str::<TextView>("{\"title\":\"t\",\"text\":\"x\",\"extra\":1}")
                .is_err()
        );
        assert!(serde_json::from_str::<Outcome>("{\"no-such-outcome\":1}").is_err());
    }
}
