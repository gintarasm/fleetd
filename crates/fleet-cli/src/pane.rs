//! `fleet pane` (ADR 0187): open a module's terminal pane and attach this
//! terminal to it until it exits or Ctrl-\ closes it. The pane lives only
//! as long as this connection; it is not an agent. The GUI's pane slot is
//! M5.2; this is for testing a module's `pane = [...]` actions.

use std::io::{self, Read};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Instant;

use clap::Args as ClapArgs;
use fleet_client::{Connection, Error, Result, Sender};
use fleet_proto::{
    ClosePane, Frame, ListActions, OpenPane, PaneInput, PaneResize, event, request, response,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use crate::action::parse_params;
use crate::attach::{
    DetachScanner, PENDING_INPUT_TIMEOUT, TerminalGuard, terminal_size, write_stdout,
};

#[derive(ClapArgs, Debug)]
pub struct Args {
    /// The pane action, as `<module>.<action>`; with none, list them
    name: Option<String>,
    /// Params as key=value, as for `fleet action run`
    params: Vec<String>,
}

/// Runs `fleet pane`; the exit code: the pane's own, 0 when closed with
/// Ctrl-\, 128 + the signal that ended it, 2 for an error.
pub fn run(mut client: Connection, args: Args) -> Result<u8> {
    let outcome = match args.name {
        None => list(&mut client).map(|panes| {
            for p in panes {
                println!("{}\t{}", p.name, p.title);
            }
            0
        }),
        Some(name) => open(client, &name, &args.params),
    };
    match outcome {
        Ok(code) => Ok(code),
        Err(e) if e.is_forbidden() => Err(e),
        Err(e) => {
            eprintln!("fleet: {e}");
            Ok(2)
        }
    }
}

fn list(client: &mut Connection) -> Result<Vec<fleet_proto::ActionSpec>> {
    match client.call(request::Kind::ListActions(ListActions {}))? {
        response::Kind::ActionList(l) => Ok(l.panes),
        _ => Err(Error::Protocol("unexpected reply to list actions".into())),
    }
}

fn open(mut client: Connection, name: &str, params: &[String]) -> Result<u8> {
    let panes = list(&mut client)?;
    let Some(spec) = panes.iter().find(|a| a.name == name) else {
        return Err(Error::Server(format!(
            "no pane action {name:?} (see `fleet pane`)"
        )));
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let params = parse_params(spec, params, Vec::new(), &cwd).map_err(Error::Server)?;
    let (cols, rows) = terminal_size();
    let opened = match client.call(request::Kind::OpenPane(Box::new(OpenPane {
        name: name.to_owned(),
        params,
        cwd: cwd.to_string_lossy().into_owned(),
        cols,
        rows,
    })))? {
        response::Kind::PaneOpened(o) => o,
        _ => return Err(Error::Protocol("unexpected reply to open pane".into())),
    };
    attach(client, opened.pane_id)
}

enum Ev {
    Frame(Frame),
    Closed(String),
    Stdin(Vec<u8>),
    StdinEof,
    Winch,
    Terminate(i32),
}

/// Streams pane `pane` to this terminal and this terminal's input to it;
/// the exit code.
fn attach(client: Connection, pane: u64) -> Result<u8> {
    let (events, inbox) = mpsc::channel::<Ev>();
    let mut signals = Signals::new([SIGWINCH, SIGINT, SIGTERM, SIGHUP])?;
    let (mut frames, mut sender) = client.split();
    let guard = TerminalGuard::enter()?;
    let tx = events.clone();
    thread::spawn(move || {
        loop {
            let ev = match frames.read_frame() {
                Ok(Some(f)) => Ev::Frame(f),
                Ok(None) => Ev::Closed("connection to fleetd closed".into()),
                Err(e) => Ev::Closed(e.to_string()),
            };
            let last = matches!(ev, Ev::Closed(_));
            if tx.send(ev).is_err() || last {
                return;
            }
        }
    });
    let tx = events.clone();
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 4096];
        loop {
            let ev = match stdin.read(&mut buf) {
                Ok(0) | Err(_) => Ev::StdinEof,
                Ok(n) => Ev::Stdin(buf[..n].to_vec()),
            };
            let last = matches!(ev, Ev::StdinEof);
            if tx.send(ev).is_err() || last {
                return;
            }
        }
    });
    thread::spawn(move || {
        for sig in signals.forever() {
            let ev = if sig == SIGWINCH {
                Ev::Winch
            } else {
                Ev::Terminate(sig)
            };
            if events.send(ev).is_err() {
                return;
            }
        }
    });

    let mut detach = DetachScanner::default();
    let mut input = Vec::new();
    let mut flush_at: Option<Instant> = None;
    let mut errors = Vec::new();
    let code = loop {
        let ev = match flush_at {
            Some(at) if Instant::now() >= at => {
                input.clear();
                detach.flush(&mut input);
                send_input(&mut sender, pane, &input)?;
                flush_at = None;
                continue;
            }
            Some(at) => match inbox.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(ev) => ev,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break 0,
            },
            None => match inbox.recv() {
                Ok(ev) => ev,
                Err(_) => break 0,
            },
        };
        match ev {
            Ev::Frame(Frame::Event(e)) => match e.kind {
                Some(event::Kind::PaneOutput(o)) if o.pane_id == pane => write_stdout(&o.data)?,
                Some(event::Kind::PaneClosed(c)) if c.pane_id == pane => {
                    break u8::try_from(c.exit_code).unwrap_or(1);
                }
                _ => {}
            },
            // Errors for our input and resizes, shown once raw mode ends.
            Ev::Frame(Frame::Response(r)) => {
                if let Some(response::Kind::Error(e)) = r.kind {
                    errors.push(e.message);
                }
            }
            Ev::Frame(_) => {}
            Ev::Closed(msg) => {
                drop(guard);
                return Err(Error::Protocol(msg));
            }
            Ev::Stdin(data) => {
                input.clear();
                let closed = detach.scan(&data, &mut input);
                send_input(&mut sender, pane, &input)?;
                if closed {
                    let _ = sender.send(request::Kind::ClosePane(ClosePane { pane_id: pane }));
                    break 0;
                }
                flush_at = match (detach.has_pending(), flush_at) {
                    (false, _) => None,
                    (true, Some(at)) => Some(at),
                    (true, None) => Some(Instant::now() + PENDING_INPUT_TIMEOUT),
                };
            }
            // The pane goes on (`fleet pane x < file`): it ends on its own.
            Ev::StdinEof => {
                input.clear();
                detach.flush(&mut input);
                send_input(&mut sender, pane, &input)?;
            }
            Ev::Terminate(sig) => break 128 + sig as u8,
            Ev::Winch => {
                let (cols, rows) = terminal_size();
                sender.send(request::Kind::PaneResize(PaneResize {
                    pane_id: pane,
                    cols,
                    rows,
                }))?;
            }
        }
    };
    // Exiting closes the connection, which kills the pane.
    drop(guard);
    errors.dedup();
    for e in errors {
        eprintln!("fleet: {e}");
    }
    Ok(code)
}

fn send_input(sender: &mut Sender, pane: u64, data: &[u8]) -> Result<()> {
    if !data.is_empty() {
        sender.send(request::Kind::PaneInput(PaneInput {
            pane_id: pane,
            data: data.to_vec(),
        }))?;
    }
    Ok(())
}
