//! `fleet mcp` (ADR 0188): a stdio MCP server, one per agent, that offers
//! the actions open to agents as tools. It is a client like `fleet action`:
//! it connects as whoever runs it (inside an agent's session, or with its
//! `FLEET_AGENT_TOKEN`, that agent) and sends `ListActions` and `RunAction`,
//! so the daemon applies the agent's scope, quotas and role as for any
//! other call. Only actions whose callers include agents are listed or
//! callable, whoever runs it.
//!
//! The transport is MCP's stdio one: one JSON-RPC message per line on
//! stdin, answers on stdout, nothing else on stdout. The tools are read
//! from the daemon on each `tools/list` and `tools/call`, so a module
//! enabled or disabled meanwhile shows on the next list.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use fleet_client::{Connection, Error, Result};
use fleet_proto::action_result::Outcome;
use fleet_proto::param_value::Value;
use fleet_proto::{
    ActionCallers, ActionSpec, ParamKind, ParamSpec, ParamValue, RunAction, StringList, StringMap,
    request, response,
};
use serde_json::{Map, Value as Json, json};

use crate::action;

/// The MCP revisions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// What the server needs from the daemon.
pub trait Daemon {
    /// The actions the caller may call (`ListActions`).
    fn list(&mut self) -> Result<Vec<ActionSpec>>;
    /// Runs one (`RunAction`).
    fn run(&mut self, req: RunAction) -> Result<Outcome>;
}

/// The daemon over its socket. It connects on first use, and a list that
/// finds the connection lost (a daemon restart) connects again, so an
/// agent's server outlives `fleet daemon restart`. A `RunAction` is never
/// sent twice: it may have run before the connection broke.
pub struct Socket {
    sock: PathBuf,
    token: Option<String>,
    conn: Option<Connection>,
}

impl Socket {
    pub fn new(sock: PathBuf, token: Option<String>) -> Self {
        Socket {
            sock,
            token,
            conn: None,
        }
    }

    /// `f` on the connection; with `retry`, once more on a new connection
    /// if it fails with an I/O error.
    fn with<T>(
        &mut self,
        retry: bool,
        mut f: impl FnMut(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        for again in [retry, false] {
            let conn = match &mut self.conn {
                Some(c) => c,
                None => self.conn.insert(Connection::unix_as(
                    &self.sock,
                    "fleet-mcp",
                    self.token.as_deref(),
                )?),
            };
            match f(conn) {
                Err(Error::Io(e)) => {
                    self.conn = None;
                    if !again {
                        return Err(Error::Io(e));
                    }
                }
                other => return other,
            }
        }
        unreachable!("the second try returns")
    }
}

impl Daemon for Socket {
    fn list(&mut self) -> Result<Vec<ActionSpec>> {
        self.with(true, action::list)
    }

    fn run(&mut self, req: RunAction) -> Result<Outcome> {
        let kind = request::Kind::RunAction(Box::new(req));
        match self.with(false, |c| c.call(kind.clone()))? {
            response::Kind::ActionResult(r) => r
                .outcome
                .ok_or_else(|| Error::Protocol("an action result without an outcome".into())),
            _ => Err(Error::Protocol("unexpected reply to run action".into())),
        }
    }
}

/// Runs `fleet mcp` until stdin closes; the exit code.
pub fn run(sock: PathBuf, token: Option<String>) -> u8 {
    if token.is_none() {
        // A client that starts its servers in their own session with a
        // scrubbed env would make this the user (ADR 0188 §1).
        eprintln!(
            "fleet: mcp: FLEET_AGENT_TOKEN is not set: tools run as the agent whose \
             session this is, or as the user outside one; pass it in the MCP config's env"
        );
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut server = Server::new(Socket::new(sock, token), cwd);
    let stdin = std::io::stdin().lock();
    let stdout = std::io::stdout().lock();
    match serve(&mut server, stdin, stdout) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("fleet: mcp: {e}");
            1
        }
    }
}

/// Answers each line of `input` on `output` until `input` ends.
pub fn serve<D: Daemon>(
    server: &mut Server<D>,
    input: impl BufRead,
    mut output: impl Write,
) -> std::io::Result<()> {
    let mut input = input;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if input.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        // Not UTF-8 is not JSON: a parse error, not the end.
        let line = String::from_utf8_lossy(&buf);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(answer) = server.handle_line(&line) {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
}

/// The MCP server over a [`Daemon`].
pub struct Server<D> {
    daemon: D,
    /// Where relative `path` params are resolved: the agent's folder.
    cwd: PathBuf,
}

impl<D: Daemon> Server<D> {
    pub fn new(daemon: D, cwd: PathBuf) -> Self {
        Server { daemon, cwd }
    }

    /// The answer to one line, or `None` for notifications only. A batch
    /// (2025-03-26) is answered with an array.
    pub fn handle_line(&mut self, line: &str) -> Option<Json> {
        match serde_json::from_str::<Json>(line) {
            Ok(Json::Array(batch)) if !batch.is_empty() => {
                let answers: Vec<Json> = batch
                    .iter()
                    .filter_map(|m| self.handle_message(m))
                    .collect();
                (!answers.is_empty()).then_some(Json::Array(answers))
            }
            Ok(msg) => self.handle_message(&msg),
            Err(e) => Some(error(Json::Null, -32700, &format!("parse error: {e}"))),
        }
    }

    fn handle_message(&mut self, msg: &Json) -> Option<Json> {
        match msg {
            Json::Object(m) => self.handle(m),
            _ => Some(error(Json::Null, -32600, "a message is a JSON object")),
        }
    }

    fn handle(&mut self, msg: &Map<String, Json>) -> Option<Json> {
        // A notification (no id) or a response to us: never answered.
        let id = msg.get("id")?.clone();
        let Some(method) = msg.get("method").and_then(Json::as_str) else {
            if msg.contains_key("result") || msg.contains_key("error") {
                return None;
            }
            return Some(error(id, -32600, "a request needs a method"));
        };
        let params = msg.get("params").cloned().unwrap_or(Json::Null);
        Some(match method {
            "initialize" => ok(id, initialize(&params)),
            "ping" => ok(id, json!({})),
            "tools/list" => match self.tools() {
                Ok(tools) => ok(id, json!({ "tools": tools })),
                Err(e) => error(id, -32603, &e.to_string()),
            },
            "tools/call" => match self.call(&params) {
                Ok(result) => ok(id, result),
                Err(Call::Unknown(m)) => error(id, -32602, &m),
                Err(Call::Failed(m)) => ok(id, tool_error(&m)),
            },
            other => error(id, -32601, &format!("no method {other:?}")),
        })
    }

    /// The actions open to agents (the daemon lists only those to an
    /// agent; the user's own `fleet mcp` drops the rest here).
    fn agent_actions(&mut self) -> Result<Vec<ActionSpec>> {
        Ok(self
            .daemon
            .list()?
            .into_iter()
            .filter(|a| a.callers() == ActionCallers::UserAndAgents)
            .collect())
    }

    fn tools(&mut self) -> Result<Vec<Json>> {
        Ok(self.agent_actions()?.iter().map(tool).collect())
    }

    fn call(&mut self, params: &Json) -> std::result::Result<Json, Call> {
        let name = params
            .get("name")
            .and_then(Json::as_str)
            .ok_or_else(|| Call::Unknown("tools/call needs a tool name".into()))?;
        let empty = Map::new();
        let args = match params.get("arguments") {
            None | Some(Json::Null) => &empty,
            Some(Json::Object(m)) => m,
            Some(_) => return Err(Call::Unknown("arguments is an object".into())),
        };
        let actions = self
            .agent_actions()
            .map_err(|e| Call::Failed(e.to_string()))?;
        let Some(spec) = actions.iter().find(|a| a.name == name) else {
            return Err(Call::Unknown(format!("no tool {name:?}")));
        };
        let params = params_from_json(spec, args, &self.cwd).map_err(Call::Failed)?;
        let req = RunAction {
            name: name.to_owned(),
            params,
            cwd: self.cwd.to_string_lossy().into_owned(),
        };
        match self.daemon.run(req) {
            Ok(outcome) => Ok(tool_result(spec, &outcome)),
            Err(e) => Err(Call::Failed(e.to_string())),
        }
    }
}

/// Why a `tools/call` failed: a protocol error (no such tool) or a tool
/// error the agent reads (bad arguments, refused, forbidden).
enum Call {
    Unknown(String),
    Failed(String),
}

fn ok(id: Json, result: Json) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Json, code: i64, message: &str) -> Json {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn initialize(params: &Json) -> Json {
    let asked = params.get("protocolVersion").and_then(Json::as_str);
    let version = asked
        .filter(|v| PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "fleet", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "fleetd's module actions that agents may call, run as you \
                         (your scope, quotas and role apply).",
    })
}

fn text(s: &str) -> Json {
    json!({ "type": "text", "text": s })
}

fn tool_error(message: &str) -> Json {
    json!({ "content": [text(message)], "isError": true })
}

fn tool_result(spec: &ActionSpec, outcome: &Outcome) -> Json {
    let body = match outcome {
        Outcome::Data(d) => d.json.trim_end().to_owned(),
        Outcome::Done(d) if d.message.is_empty() => "done".into(),
        Outcome::Done(d) => d.message.clone(),
        Outcome::Spawned(_) => action::outcome_json(outcome).to_string(),
        Outcome::View(v) => action::render_view(v),
        Outcome::Refused(r) => {
            let mut m = format!("refused: {}", r.reason);
            // Only what the agent may set: a user-only override is the
            // user's to give.
            let (mine, users): (HashMap<_, _>, HashMap<_, _>) = r
                .retry
                .clone()
                .into_iter()
                .partition(|(k, _)| spec.params.iter().any(|p| &p.key == k && !p.user_only));
            if !mine.is_empty() {
                m.push_str(&format!(
                    "\nto do it anyway, call again adding: {}",
                    action::params_json(&mine)
                ));
            } else if !users.is_empty() {
                m.push_str("\nonly the user can override this");
            }
            return tool_error(&m);
        }
    };
    json!({ "content": [text(&body)], "isError": false })
}

/// The MCP tool for `spec`.
pub fn tool(spec: &ActionSpec) -> Json {
    let mut t = json!({
        "name": spec.name,
        "inputSchema": input_schema(spec),
        "annotations": { "destructiveHint": spec.destructive },
    });
    if !spec.title.is_empty() {
        t["title"] = spec.title.clone().into();
        t["annotations"]["title"] = spec.title.clone().into();
    }
    if !spec.description.is_empty() {
        t["description"] = spec.description.clone().into();
    }
    t
}

/// `spec`'s params as a JSON Schema object. A user-only param is left out:
/// an agent may not set it.
pub fn input_schema(spec: &ActionSpec) -> Json {
    let mut props = Map::new();
    let mut required = Vec::new();
    for p in spec.params.iter().filter(|p| !p.user_only) {
        props.insert(p.key.clone(), param_schema(p));
        if p.required {
            required.push(Json::from(p.key.clone()));
        }
    }
    let mut s = json!({
        "type": "object",
        "properties": props,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        s["required"] = required.into();
    }
    s
}

const DURATION_HELP: &str = "a duration: 250ms, 30s, 5m, 1h, or whole seconds";

/// One param's JSON Schema.
pub fn param_schema(p: &ParamSpec) -> Json {
    let mut s = match p.kind() {
        ParamKind::ParamBool => json!({ "type": "boolean" }),
        ParamKind::ParamInt => json!({ "type": "integer" }),
        // A plain string everywhere (some tool-calling APIs refuse type
        // unions); a number is accepted too (see `value_from_json`).
        ParamKind::ParamDuration => json!({ "type": "string" }),
        ParamKind::ParamArgv => json!({ "type": "array", "items": { "type": "string" } }),
        ParamKind::ParamLabels => {
            json!({ "type": "object", "additionalProperties": { "type": "string" } })
        }
        ParamKind::ParamChoice => json!({ "type": "string", "enum": p.choices }),
        ParamKind::Unspecified
        | ParamKind::ParamAgent
        | ParamKind::ParamString
        | ParamKind::ParamText
        | ParamKind::ParamPath
        | ParamKind::ParamNode => json!({ "type": "string" }),
    };
    if !p.title.is_empty() {
        s["title"] = p.title.clone().into();
    }
    let mut help = p.help.clone();
    let note = match p.kind() {
        ParamKind::ParamDuration => Some(DURATION_HELP),
        ParamKind::ParamPath => Some("relative paths are from your folder"),
        ParamKind::ParamAgent => Some("an agent's id or name"),
        _ => None,
    };
    if let Some(note) = note {
        if help.is_empty() {
            help = note.into();
        } else {
            help = format!("{help} ({note})");
        }
    }
    if !help.is_empty() {
        s["description"] = help.into();
    }
    if !p.placeholder.is_empty() {
        s["examples"] = json!([p.placeholder]);
    }
    if let Some(d) = p.default.as_ref().filter(|d| d.value.is_some()) {
        s["default"] = match (p.kind(), &d.value) {
            // Milliseconds on the wire; a bare number here means seconds.
            (ParamKind::ParamDuration, Some(Value::Int(ms))) => format!("{ms}ms").into(),
            _ => action::value_json(d),
        };
    }
    s
}

/// The `RunAction` params for a tool call's `arguments` (the inverse of
/// [`input_schema`]). `null` is the same as leaving a param out; a
/// user-only param is refused like an unknown one.
pub fn params_from_json(
    spec: &ActionSpec,
    args: &Map<String, Json>,
    cwd: &Path,
) -> std::result::Result<HashMap<String, ParamValue>, String> {
    let mut out = HashMap::new();
    for (key, v) in args {
        let p = spec
            .params
            .iter()
            .find(|p| &p.key == key && !p.user_only)
            .ok_or_else(|| format!("{} has no param {key:?}", spec.name))?;
        if v.is_null() {
            continue;
        }
        let value = value_from_json(p, v, cwd).map_err(|want| format!("{key:?} is {want}"))?;
        out.insert(key.clone(), ParamValue { value: Some(value) });
    }
    Ok(out)
}

fn value_from_json(p: &ParamSpec, v: &Json, cwd: &Path) -> std::result::Result<Value, String> {
    let string = || v.as_str().map(str::to_owned).ok_or("a string".to_string());
    Ok(match p.kind() {
        ParamKind::ParamBool => Value::Bool(v.as_bool().ok_or("true or false")?),
        ParamKind::ParamInt => Value::Int(v.as_i64().ok_or("an integer")?),
        ParamKind::ParamDuration => match v {
            Json::String(s) => Value::Int(action::parse_duration(s)?),
            Json::Number(n) => {
                let secs = n.as_i64().ok_or(DURATION_HELP)?;
                Value::Int(secs.checked_mul(1000).ok_or("too long")?)
            }
            _ => return Err(DURATION_HELP.into()),
        },
        ParamKind::ParamPath => Value::String(action::absolute(cwd, &string()?)),
        ParamKind::ParamArgv => {
            let words = v.as_array().ok_or("a list of strings")?;
            let items = words
                .iter()
                .map(|w| w.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or("a list of strings")?;
            Value::List(StringList { items })
        }
        ParamKind::ParamLabels => {
            let map = v.as_object().ok_or("an object of strings")?;
            let entries = map
                .iter()
                .map(|(k, w)| w.as_str().map(|w| (k.clone(), w.to_owned())))
                .collect::<Option<HashMap<_, _>>>()
                .ok_or("an object of strings")?;
            Value::Map(StringMap { entries })
        }
        ParamKind::ParamAgent => match v {
            Json::Number(n) if n.is_u64() => Value::String(n.to_string()),
            _ => Value::String(string().map_err(|_| "an agent's id or name".to_string())?),
        },
        ParamKind::ParamChoice
        | ParamKind::Unspecified
        | ParamKind::ParamString
        | ParamKind::ParamText
        | ParamKind::ParamNode => Value::String(string()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_proto::{ActionData, ActionDone, ActionRefused};

    fn p(key: &str, kind: ParamKind) -> ParamSpec {
        ParamSpec {
            key: key.into(),
            kind: kind as i32,
            ..Default::default()
        }
    }

    fn spec(name: &str, callers: ActionCallers, params: Vec<ParamSpec>) -> ActionSpec {
        ActionSpec {
            name: name.into(),
            title: format!("{name} title"),
            description: format!("{name} does it"),
            params,
            callers: callers as i32,
            ..Default::default()
        }
    }

    type Answer = Box<dyn FnMut(&RunAction) -> Result<Outcome>>;

    /// A daemon that lists `actions` and records the calls.
    struct Fake {
        actions: Vec<ActionSpec>,
        runs: Vec<RunAction>,
        answer: Answer,
    }

    impl Daemon for Fake {
        fn list(&mut self) -> Result<Vec<ActionSpec>> {
            Ok(self.actions.clone())
        }
        fn run(&mut self, req: RunAction) -> Result<Outcome> {
            let out = (self.answer)(&req);
            self.runs.push(req);
            out
        }
    }

    fn server(answer: impl FnMut(&RunAction) -> Result<Outcome> + 'static) -> Server<Fake> {
        let actions = vec![
            spec(
                "m.open",
                ActionCallers::UserAndAgents,
                vec![
                    ParamSpec {
                        required: true,
                        ..p("slug", ParamKind::ParamString)
                    },
                    ParamSpec {
                        user_only: true,
                        ..p("force", ParamKind::ParamBool)
                    },
                ],
            ),
            spec("m.mine", ActionCallers::User, vec![]),
        ];
        Server::new(
            Fake {
                actions,
                runs: vec![],
                answer: Box::new(answer),
            },
            PathBuf::from("/work/here"),
        )
    }

    fn send(s: &mut Server<Fake>, msg: Json) -> Json {
        s.handle_line(&msg.to_string()).expect("an answer")
    }

    fn call(s: &mut Server<Fake>, name: &str, args: Json) -> Json {
        send(
            s,
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call",
                   "params":{"name":name,"arguments":args}}),
        )
    }

    #[test]
    fn initialize_agrees_a_version_and_notifications_get_no_answer() {
        let mut s = server(|_| unreachable!());
        let r = send(
            &mut s,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                   "params":{"protocolVersion":"2025-03-26","capabilities":{},
                             "clientInfo":{"name":"t","version":"1"}}}),
        );
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = send(
            &mut s,
            json!({"jsonrpc":"2.0","id":2,"method":"initialize",
                   "params":{"protocolVersion":"1999-01-01"}}),
        );
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
        let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(s.handle_line(&note.to_string()).is_none());
        let r = send(&mut s, json!({"jsonrpc":"2.0","id":3,"method":"nope"}));
        assert_eq!(r["error"]["code"], -32601);
        let r = s.handle_line("{not json").unwrap();
        assert_eq!(r["error"]["code"], -32700);
        assert_eq!(
            send(&mut s, json!({"jsonrpc":"2.0","id":"p","method":"ping"}))["result"],
            json!({})
        );
    }

    #[test]
    fn tools_list_shows_only_agent_callable_actions_without_user_only_params() {
        let mut s = server(|_| unreachable!());
        let r = send(
            &mut s,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        );
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["m.open"]);
        let t = &tools[0];
        assert_eq!(t["title"], "m.open title");
        assert_eq!(t["description"], "m.open does it");
        assert_eq!(t["inputSchema"]["required"], json!(["slug"]));
        assert!(t["inputSchema"]["properties"]["slug"].is_object());
        assert!(t["inputSchema"]["properties"].get("force").is_none());
    }

    #[test]
    fn a_user_only_action_is_not_callable() {
        let mut s = server(|_| unreachable!("never sent"));
        let r = call(&mut s, "m.mine", json!({}));
        assert_eq!(r["error"]["code"], -32602, "{r}");
        assert!(s.daemon.runs.is_empty());
        let r = call(&mut s, "m.unknown", json!({}));
        assert_eq!(r["error"]["code"], -32602, "{r}");
    }

    #[test]
    fn a_tool_call_is_a_run_action_from_the_agents_folder() {
        let mut s = server(|_| {
            Ok(Outcome::Done(ActionDone {
                message: "made it".into(),
            }))
        });
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        assert_eq!(r["result"]["isError"], false, "{r}");
        assert_eq!(r["result"]["content"][0]["text"], "made it");
        let run = &s.daemon.runs[0];
        assert_eq!(run.name, "m.open");
        assert_eq!(run.cwd, "/work/here");
        assert_eq!(run.params["slug"].value, Some(Value::String("x".into())));
    }

    #[test]
    fn refusals_forbidden_and_bad_arguments_are_tool_errors() {
        let retry = |key: &str| ActionRefused {
            reason: "dirty".into(),
            retry: HashMap::from([(
                key.into(),
                ParamValue {
                    value: Some(Value::String("y".into())),
                },
            )]),
        };
        let mut answers = vec![
            Ok(Outcome::Refused(retry("slug"))),
            // `force` is user-only: never offered to the agent.
            Ok(Outcome::Refused(retry("force"))),
            Err(Error::Server("forbidden: quota max_children = 0".into())),
            Ok(Outcome::Data(ActionData {
                json: "{\"a\":1}\n".into(),
            })),
        ]
        .into_iter();
        let mut s = server(move |_| answers.next().unwrap());
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            t.contains("refused: dirty") && t.contains("adding: {\"slug\":\"y\"}"),
            "{t}"
        );
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            !t.contains("force") && t.contains("only the user can override"),
            "{t}"
        );
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(t.contains("forbidden: quota max_children"), "{t}");
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        assert_eq!(r["result"]["content"][0]["text"], "{\"a\":1}");
        // Bad arguments never reach the daemon.
        let r = call(&mut s, "m.open", json!({"slug":5}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        let r = call(&mut s, "m.open", json!({"nope":"x"}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        // A user-only param is not the agent's to send, whoever runs this.
        let r = call(&mut s, "m.open", json!({"slug":"x","force":true}));
        assert_eq!(r["result"]["isError"], true, "{r}");
        let t = r["result"]["content"][0]["text"].as_str().unwrap();
        assert!(t.contains("no param \"force\""), "{t}");
        assert_eq!(s.daemon.runs.len(), 4);
    }

    #[test]
    fn spawned_and_view_outcomes_are_text() {
        use fleet_proto::{ActionSpawned, AgentInfo, TextView, View, view};
        let mut answers = vec![
            Ok(Outcome::Spawned(Box::new(ActionSpawned {
                agent: Some(AgentInfo {
                    id: 42,
                    ..Default::default()
                }),
                message: "in a worktree".into(),
            }))),
            Ok(Outcome::View(View {
                kind: Some(view::Kind::Text(TextView {
                    text: "hello".into(),
                    ..Default::default()
                })),
            })),
        ]
        .into_iter();
        let mut s = server(move |_| answers.next().unwrap());
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        let t: Json =
            serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(t["spawned"]["id"], 42);
        assert_eq!(t["spawned"]["message"], "in a worktree");
        let r = call(&mut s, "m.open", json!({"slug":"x"}));
        assert_eq!(r["result"]["content"][0]["text"], "hello\n");
        assert_eq!(r["result"]["isError"], false);
    }

    #[test]
    fn bad_messages_get_errors_and_batches_get_arrays() {
        let mut s = server(|_| unreachable!());
        // A request without a method is answered; a response to us is not.
        let r = send(&mut s, json!({"jsonrpc":"2.0","id":6}));
        assert_eq!(
            (r["id"].clone(), r["error"]["code"].clone()),
            (json!(6), json!(-32600))
        );
        assert!(
            s.handle_line(r#"{"jsonrpc":"2.0","id":6,"result":{}}"#)
                .is_none()
        );
        let r = s.handle_line("[1]").unwrap();
        assert_eq!(r[0]["error"]["code"], -32600);
        let batch = json!([
            {"jsonrpc":"2.0","method":"notifications/initialized"},
            {"jsonrpc":"2.0","id":1,"method":"ping"},
            {"jsonrpc":"2.0","id":2,"method":"tools/list"},
        ]);
        let r = s.handle_line(&batch.to_string()).unwrap();
        assert_eq!(r.as_array().unwrap().len(), 2, "{r}");
        assert_eq!(r[1]["id"], 2);
        let only_notes = json!([{"jsonrpc":"2.0","method":"notifications/initialized"}]);
        assert!(s.handle_line(&only_notes.to_string()).is_none());
    }

    /// Every kind: the schema's type admits `sample`, and `sample` maps
    /// back to `want`.
    #[test]
    fn param_schemas_map_from_param_spec_and_back() {
        use ParamKind::*;
        let cwd = Path::new("/a/b");
        let s = |v: &str| Value::String(v.into());
        let cases: Vec<(ParamSpec, Json, &str, Value)> = vec![
            (p("s", ParamString), json!("x"), "string", s("x")),
            (
                p("t", ParamText),
                json!("long\ntext"),
                "string",
                s("long\ntext"),
            ),
            (p("b", ParamBool), json!(true), "boolean", Value::Bool(true)),
            (p("i", ParamInt), json!(-4), "integer", Value::Int(-4)),
            (
                p("d", ParamDuration),
                json!("5m"),
                "string",
                Value::Int(300_000),
            ),
            (
                p("d2", ParamDuration),
                json!("3"),
                "string",
                Value::Int(3000),
            ),
            (
                ParamSpec {
                    choices: vec!["a".into(), "b".into()],
                    ..p("c", ParamChoice)
                },
                json!("b"),
                "string",
                s("b"),
            ),
            (p("p", ParamPath), json!("../c"), "string", s("/a/c")),
            (p("p2", ParamPath), json!("/abs"), "string", s("/abs")),
            (p("a", ParamAgent), json!("12"), "string", s("12")),
            (p("a2", ParamAgent), json!("coder"), "string", s("coder")),
            (
                p("v", ParamArgv),
                json!(["sleep", "1"]),
                "array",
                Value::List(StringList {
                    items: vec!["sleep".into(), "1".into()],
                }),
            ),
            (
                p("l", ParamLabels),
                json!({"k":"v"}),
                "object",
                Value::Map(StringMap {
                    entries: HashMap::from([("k".into(), "v".into())]),
                }),
            ),
            (p("n", ParamNode), json!("local"), "string", s("local")),
        ];
        for (param, sample, ty, want) in cases {
            let schema = param_schema(&param);
            let types = match &schema["type"] {
                Json::String(t) => vec![t.as_str()],
                Json::Array(ts) => ts.iter().map(|t| t.as_str().unwrap()).collect(),
                other => panic!("{other}"),
            };
            assert!(types.contains(&ty), "{}: {schema}", param.key);
            let spec = spec("m.x", ActionCallers::UserAndAgents, vec![param.clone()]);
            let args = Map::from_iter([(param.key.clone(), sample)]);
            let got = params_from_json(&spec, &args, cwd).unwrap();
            assert_eq!(got[&param.key].value, Some(want), "{}", param.key);
        }
        let choice = ParamSpec {
            choices: vec!["a".into()],
            ..p("c", ParamChoice)
        };
        assert_eq!(param_schema(&choice)["enum"], json!(["a"]));
        // Numbers are taken for durations (seconds) and agents (ids) too.
        let lenient = spec(
            "m.x",
            ActionCallers::UserAndAgents,
            vec![p("d", ParamDuration), p("a", ParamAgent)],
        );
        let got =
            params_from_json(&lenient, json!({"d":3,"a":12}).as_object().unwrap(), cwd).unwrap();
        assert_eq!(got["d"].value, Some(Value::Int(3000)));
        assert_eq!(got["a"].value, Some(s("12")));
        // Wrong JSON types are refused, `null` is "not given".
        let spec = spec(
            "m.x",
            ActionCallers::UserAndAgents,
            vec![p("b", ParamBool), p("v", ParamArgv), p("d", ParamDuration)],
        );
        for bad in [
            json!({"b":"yes"}),
            json!({"v":["a",1]}),
            json!({"d":"soon"}),
        ] {
            assert!(
                params_from_json(&spec, bad.as_object().unwrap(), cwd).is_err(),
                "{bad}"
            );
        }
        let none = params_from_json(&spec, json!({"b":null}).as_object().unwrap(), cwd);
        assert!(none.unwrap().is_empty());
    }

    #[test]
    fn defaults_titles_and_help_carry_into_the_schema() {
        let d = ParamSpec {
            title: "Wait".into(),
            help: "How long".into(),
            default: Some(ParamValue {
                value: Some(Value::Int(1500)),
            }),
            ..p("wait", ParamKind::ParamDuration)
        };
        let s = param_schema(&d);
        assert_eq!(s["title"], "Wait");
        assert_eq!(s["default"], "1500ms");
        assert!(s["description"].as_str().unwrap().starts_with("How long ("));
        let spec = spec("m.x", ActionCallers::UserAndAgents, vec![d]);
        let back = params_from_json(
            &spec,
            &Map::from_iter([("wait".into(), s["default"].clone())]),
            Path::new("/"),
        )
        .unwrap();
        assert_eq!(back["wait"].value, Some(Value::Int(1500)));
        let b = ParamSpec {
            default: Some(ParamValue {
                value: Some(Value::Bool(false)),
            }),
            ..p("reuse", ParamKind::ParamBool)
        };
        assert_eq!(param_schema(&b)["default"], false);
    }

    #[test]
    fn serve_answers_line_by_line() {
        let mut s = server(|_| unreachable!());
        let mut input = Vec::new();
        input.extend_from_slice(
            concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
                "\n\n",
            )
            .as_bytes(),
        );
        // Not UTF-8: a parse error, and the server goes on.
        input.extend_from_slice(b"\xff\xfe\n");
        input.extend_from_slice(
            concat!(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                "\n",
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                "\n",
            )
            .as_bytes(),
        );
        let mut out = Vec::new();
        serve(&mut s, &input[..], &mut out).unwrap();
        let lines: Vec<Json> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1]["error"]["code"], -32700);
        assert_eq!(lines[2]["id"], 2);
    }
}
