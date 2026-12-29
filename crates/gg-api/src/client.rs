//! Client connection to a running game's tool API.

use std::io::{self, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::codes;
use crate::wire::revisions;
use crate::{
    Answer, Challenge, Failure, Hello, Prove, Request, Session, Side, Status, Welcome, is_nonce,
    nonce, proof, proves, read_line, unanswered,
};

/// A connection to a running game's API, for tools: a request at a time, each waiting for its
/// answer.
pub struct Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    /// The next request's ID.
    next: u64,
    welcome: Welcome,
    /// Set once an answer was late or the connection broke. A line may be cut short after that, so
    /// every call fails then.
    broken: bool,
}

impl Client {
    /// Connects to the game `session` names and says hello as client `name`, the author of its
    /// edits, waiting at most `timeout` to connect and for each answer.
    ///
    /// Hello is a mutual challenge ([Hello](crate#hello)). No request goes to the game until it
    /// proves it holds the session's token.
    ///
    /// Fails with:
    ///
    /// - `api.connect` if nothing listens there, as once the game has ended, or if the OS gives no
    ///   random numbers;
    /// - `api.unproven` if what listens doesn't prove it holds the session's token, as when the
    ///   game ended and another process took its port;
    /// - `api.old_engine` if the game's engine predates the challenge;
    /// - and the codes [`call`](Self::call) fails with.
    pub fn connect(session: &Session, name: &str, timeout: Duration) -> Result<Self, Failure> {
        Self::connect_granted(session, name, None, timeout)
    }

    /// Like [`connect`](Self::connect), kept to the capabilities `grant` names ([`Hello::grant`]),
    /// or every one for `None`.
    ///
    /// Fails as `connect` does, and with `grant.unknown` for an unknown capability.
    pub fn connect_granted(
        session: &Session,
        name: &str,
        grant: Option<Vec<String>>,
        timeout: Duration,
    ) -> Result<Self, Failure> {
        let ours = nonce().map_err(|error| {
            Failure::new(
                codes::API_CONNECT,
                format!("can't draw hello's nonce: {error}"),
            )
        })?;
        let mut client = Self::open(session, timeout)?;
        let hello = Hello {
            nonce: ours.clone(),
            client: Some(name.to_owned()),
            grant,
        };
        // A game that predates the challenge refuses any `hello` without a token this way. Sending
        // the token instead would hand it to whatever listens.
        let challenge: Challenge = match client.call_as("hello", hello) {
            Err(refused) if refused.code == codes::API_UNAUTHORIZED.as_str() => {
                let message = format!(
                    "{} (process {}) refused hello's challenge, so its engine is older than this \
                     tool's; rebuild the game against this engine ({})",
                    session.app, session.pid, refused.message
                );
                return Err(Failure::new(codes::API_OLD_ENGINE, message));
            }
            challenge => challenge?,
        };
        let token = &session.token;
        let theirs = &challenge.nonce;
        if !(is_nonce(theirs) && proves(token, Side::Game, &ours, theirs, &challenge.proof)) {
            let message = format!(
                "what listens at {} doesn't prove it holds {} (process {})'s token, so it was sent \
                 nothing more; the session file may be stale, its game ended and its port taken by \
                 another process",
                session.address, session.app, session.pid
            );
            return Err(Failure::new(codes::API_UNPROVEN, message));
        }
        let proof = proof(token, Side::Client, &ours, theirs);
        let welcome: Welcome = client.call_as("prove", Prove { proof })?;
        client.welcome = Welcome {
            protocol: welcome.protocol.or(session.protocol),
            ..welcome
        };
        Ok(client)
    }

    /// Connects to the game `session` names, before hello.
    fn open(session: &Session, timeout: Duration) -> Result<Self, Failure> {
        let stream = TcpStream::connect_timeout(&session.address, timeout).map_err(|error| {
            let message = format!(
                "can't connect to {} (process {}) at {}: {error}; it has ended, unless it's still \
                 starting",
                session.app, session.pid, session.address
            );
            Failure::new(codes::API_CONNECT, message)
        })?;
        let io = |error: io::Error| Failure::new(codes::API_CONNECT, error.to_string());
        stream.set_nodelay(true).map_err(io)?;
        stream.set_read_timeout(Some(timeout)).map_err(io)?;
        let writer = stream.try_clone().map_err(io)?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next: 0,
            welcome: Welcome {
                app: session.app.clone(),
                pid: session.pid,
                engine: session.engine.clone(),
                log: session.log.clone(),
                keys: false,
                protocol: session.protocol,
            },
            broken: false,
        })
    }

    /// What the game said as the connection opened.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Waits at most `timeout` for each answer from then on; `None` waits as long as the game
    /// takes.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) -> Result<(), Failure> {
        let stream = self.reader.get_ref();
        stream
            .set_read_timeout(timeout)
            .map_err(|error| Failure::new(codes::API_CONNECT, error.to_string()))
    }

    /// Sends request `method` with `params`, `null` for a method that takes nothing, and returns
    /// its result's JSON as the game wrote it.
    ///
    /// Fails with:
    ///
    /// - the game's error. An `api.unknown_method` or `api.bad_params` from a game whose
    ///   [`PROTOCOL`](crate::PROTOCOL) isn't this client's names both revisions, which may explain
    ///   it ([Wire](crate#wire));
    /// - `api.timeout` if its answer is late;
    /// - `api.closed` if the connection closes first, as when the game ends;
    /// - `api.protocol` for an answer that isn't one.
    ///
    /// After `api.timeout` or `api.closed`, every call fails with `api.closed`. An unanswered or
    /// late request the game took may still apply. Either error's message says so for a method that
    /// [`changes`](crate::changes) the game.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, None, false)
    }

    /// Like [`call`](Self::call), with the request given `key` ([`Request::key`]).
    ///
    /// Sending it again with the same key, as after `api.timeout`, gets its answer rather than
    /// doing it again.
    ///
    /// Fails as `call` does.
    pub fn call_keyed(
        &mut self,
        method: &str,
        params: Value,
        key: Option<&str>,
    ) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, key, false)
    }

    /// Sends request `method` again with `params` and `key`, as [`call_keyed`](Self::call_keyed)
    /// sent it.
    ///
    /// It gets the answer the game kept for it, and nothing is done again.
    ///
    /// Fails as `call` does, and with `api.forgotten` if the game no longer keeps the key.
    pub fn call_again(
        &mut self,
        method: &str,
        params: Value,
        key: &str,
    ) -> Result<Box<RawValue>, Failure> {
        self.send(method, params, Some(key), true)
    }

    fn send(
        &mut self,
        method: &str,
        params: Value,
        key: Option<&str>,
        again: bool,
    ) -> Result<Box<RawValue>, Failure> {
        let closed = || Failure::new(codes::API_CLOSED, "the connection to the game closed");
        if self.broken {
            return Err(closed());
        }
        let id = self.next;
        self.next += 1;
        let request = Request {
            id,
            method: method.to_owned(),
            params,
            key: key.map(str::to_owned),
            again,
        };
        let mut line = serde_json::to_string(&request).expect("a request always serializes");
        line.push('\n');
        if self.writer.write_all(line.as_bytes()).is_err() {
            self.broken = true;
            return Err(closed());
        }
        let line = match read_line(&mut self.reader) {
            Ok(Some(line)) => line,
            Ok(None) => {
                self.broken = true;
                let message = format!(
                    "the connection to the game closed before it answered `{method}`{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_CLOSED, message));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                self.broken = true;
                let message = format!(
                    "the game didn't answer `{method}` in time; it may be hung or busy{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_TIMEOUT, message));
            }
            Err(error) => {
                self.broken = true;
                let message = format!(
                    "the connection to the game broke before it answered `{method}`: {error}{}",
                    unanswered(method)
                );
                return Err(Failure::new(codes::API_CLOSED, message));
            }
        };
        let protocol = |what: String| Failure::new(codes::API_PROTOCOL, what);
        let answer: Answer = serde_json::from_str(&line)
            .map_err(|error| protocol(format!("an answer that isn't one: {error}: {line}")))?;
        if answer.id != id {
            let message = format!("the answer to request {}, where {id}'s came", answer.id);
            return Err(protocol(message));
        }
        match (answer.result, answer.error) {
            (_, Some(mut failure)) => {
                let unknown = [codes::API_UNKNOWN_METHOD, codes::API_BAD_PARAMS]
                    .iter()
                    .any(|&code| code == *failure.code);
                if unknown && let Some(revisions) = revisions(self.welcome.protocol) {
                    failure.message += &revisions;
                }
                Err(failure)
            }
            (Some(result), None) => Ok(result),
            (None, None) => Err(protocol(format!("an answer without a result: {line}"))),
        }
    }

    /// Like [`call`](Self::call), with `params` as JSON and the result read as a `T`.
    ///
    /// Fails as `call` does, and with `api.protocol` for a result that isn't a `T`.
    pub fn call_as<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: impl Serialize,
    ) -> Result<T, Failure> {
        let params = serde_json::to_value(params).expect("parameters always serialize");
        let result = self.call(method, params)?;
        serde_json::from_str(result.get()).map_err(|error| {
            let message = format!("`{method}` answered what isn't its result: {error}");
            Failure::new(codes::API_PROTOCOL, message)
        })
    }
}

/// Runs `body` with `call` on one world.
///
/// It calls `status` first, then `pause` if the game plays, neither paused nor stopped. Then it
/// runs `body`, and calls `resume` if and only if it paused the game, or may have: a `pause` that
/// goes unanswered may yet apply.
///
/// After `api.timeout` or `api.closed`, a [`Client`]'s calls all fail, so `call` sends that
/// `resume` by another one.
///
/// Fails as `body` does, in preference to a failed `resume`. The message then says that the game
/// may still be paused.
pub fn while_paused<T>(
    mut call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    body: impl FnOnce(
        &mut dyn FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    ) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let status: Status = serde_json::from_str(call("status", Value::Null)?.get())
        .map_err(|error| Failure::new(codes::API_PROTOCOL, format!("`status` answered {error}")))?;
    if status.paused || status.stopped {
        return body(&mut call);
    }
    let done = match call("pause", Value::Null) {
        Ok(_) => body(&mut call),
        Err(failure)
            if [codes::API_TIMEOUT, codes::API_CLOSED]
                .iter()
                .any(|&code| code == *failure.code) =>
        {
            Err(failure)
        }
        Err(refused) => return Err(refused),
    };
    match (done, call("resume", Value::Null)) {
        (Err(mut failure), Err(resume)) => {
            failure.message += &format!(
                "; the game may still be paused, as `resume` failed too: {}",
                resume.message
            );
            Err(failure)
        }
        (done, resumed) => done.and_then(|done| resumed.map(|_| done)),
    }
}

#[cfg(test)]
mod tests {
    use gg_diag::Code;
    use serde_json::json;

    use super::*;

    /// A `pause` that goes unanswered may yet apply, so `resume` follows it, but no refused one.
    /// If `resume` fails after `body`, the failure says that the game may stay paused.
    #[test]
    fn a_game_that_may_stay_paused_is_resumed_or_told_of() {
        let run = |failing: &[(&str, Code)]| {
            let mut asked = Vec::new();
            let call = |method: &str, _: Value| {
                asked.push(method.to_owned());
                if let Some((_, code)) = failing.iter().find(|(failing, _)| *failing == method) {
                    return Err(Failure::new(*code, format!("no {method}")));
                }
                let answer = json!({
                    "ticks": 0, "paused": false, "stopped": false, "frames": 0,
                    "entities": 0, "view": null, "scene": null, "unsaved": false,
                });
                Ok(RawValue::from_string(answer.to_string()).expect("JSON"))
            };
            let failure = while_paused(call, |call| call("capture", Value::Null)).err();
            (asked, failure.expect("a failure"))
        };
        let (asked, failure) = run(&[("pause", codes::API_TIMEOUT)]);
        assert_eq!(asked, ["status", "pause", "resume"]);
        assert_eq!(failure.message, "no pause");
        let (asked, _) = run(&[("pause", codes::API_BAD_PARAMS)]);
        assert_eq!(asked, ["status", "pause"]);
        let late = codes::API_TIMEOUT;
        let (asked, failure) = run(&[("capture", late), ("resume", codes::API_CLOSED)]);
        assert_eq!(asked, ["status", "pause", "capture", "resume"]);
        assert_eq!(failure.code, late.as_str());
        assert_eq!(
            failure.message,
            "no capture; the game may still be paused, as `resume` failed too: no resume"
        );
    }
}
