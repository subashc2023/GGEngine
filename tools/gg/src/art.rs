//! `gg art`: workers, headless Blenders that run code sent to them, and looks (ARCHITECTURE.md's
//! Art). The work is gg-art's; this module parses and shows it, for the command and `gg mcp`'s
//! `art` tool alike.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gg_api::{Failure, Look, Project};
use gg_art::worker::{self, Script, State};
use serde_json::{Map, Value, json};

use crate::{Parsed, bad};

/// How long `gg art run` waits for a script, unless given `--timeout`.
const RUN_TIMEOUT_S: u64 = 3600;

/// What `gg art` does.
#[derive(Debug)]
pub enum Art {
    /// Starts `count` workers, tagged `tag`.
    Up { count: u32, tag: Option<String> },
    /// Lists the workers.
    Ls,
    /// Stops the workers on these ports, or every one.
    Down(Vec<u16>),
    /// Runs a script on the worker on `port`, else an idle one, else one started for it alone
    /// and stopped after, unless `keep`.
    Run {
        script: Script,
        args: Value,
        port: Option<u16>,
        timeout: Duration,
        keep: bool,
    },
    /// The look named `name`, or every look, of the project whose asset root is `assets`.
    Look {
        name: Option<String>,
        assets: Option<PathBuf>,
    },
}

const USAGE: &str = "art up [N] [--tag NAME] | art ls | art down [PORT...] | art run [FILE.py] \
                     [--code CODE] [--args JSON] [--port P] [--timeout S] [--keep] | art look \
                     [NAME]";

/// Parses `gg art`'s arguments.
///
/// Fails with `gg.args` for arguments that aren't one of [`USAGE`]'s.
pub fn parse(parsed: &mut Parsed) -> Result<Art, Failure> {
    let given = parsed.positional(1, usize::MAX, USAGE)?;
    let (action, rest) = given.split_first().expect("one at least");
    let most = |count: usize| {
        if rest.len() > count {
            return Err(bad(format!("it's `gg {USAGE}`")));
        }
        Ok(())
    };
    let art = match action.as_str() {
        "up" => {
            most(1)?;
            let count = match rest.first() {
                Some(count) => count
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(|| {
                        bad(format!(
                            "`gg art up` takes a number of workers above 0, not `{count}`"
                        ))
                    })?,
                None => 1,
            };
            Art::Up {
                count,
                tag: parsed.value("--tag"),
            }
        }
        "ls" => {
            most(0)?;
            Art::Ls
        }
        "down" => {
            let ports = rest
                .iter()
                .map(|port| port_of(port))
                .collect::<Result<_, _>>()?;
            Art::Down(ports)
        }
        "run" => {
            most(1)?;
            let file = rest.first().map(PathBuf::from);
            let code = parsed.value("--code");
            let script = match (file, code) {
                (Some(file), None) => Script::File(file),
                (None, Some(code)) => Script::Code(code),
                _ => return Err(bad("`gg art run` takes a FILE or `--code`, one".to_owned())),
            };
            let args = match parsed.value("--args") {
                Some(text) => serde_json::from_str(&text)
                    .map_err(|error| bad(format!("`--args` takes a JSON object: {error}")))?,
                None => json!({}),
            };
            let port = parsed
                .value("--port")
                .map(|port| port_of(&port))
                .transpose()?;
            Art::Run {
                script,
                args: object(args)?,
                port,
                timeout: parsed.seconds("--timeout", RUN_TIMEOUT_S)?,
                keep: parsed.switch("--keep"),
            }
        }
        "look" => {
            most(1)?;
            Art::Look {
                name: rest.first().cloned(),
                assets: assets(parsed.scope()?.map(|scope| scope.manifest).as_deref())?,
            }
        }
        other => {
            return Err(bad(format!(
                "there's no `gg art {other}`: it's `gg {USAGE}`"
            )));
        }
    };
    Ok(art)
}

/// `gg mcp`'s `art` tool's arguments as an [`Art`], with `manifest` the project `gg mcp` serves.
///
/// Fails with `gg.args` for arguments the tool doesn't take.
pub fn from_arguments(
    mut arguments: Map<String, Value>,
    manifest: Option<&Path>,
    timeout: Duration,
) -> Result<Art, Failure> {
    let mut take = |name: &str| arguments.remove(name).filter(|value| !value.is_null());
    let action = take("action").and_then(|value| value.as_str().map(str::to_owned));
    let port = |value: Option<Value>| -> Result<Option<u16>, Failure> {
        value
            .map(|value| {
                (value.as_u64().and_then(|port| u16::try_from(port).ok()))
                    .ok_or_else(|| bad(format!("a port is a whole number, not {value}")))
            })
            .transpose()
    };
    let art = match action.as_deref() {
        Some("up") => Art::Up {
            count: match take("count") {
                Some(count) => count
                    .as_u64()
                    .and_then(|count| u32::try_from(count).ok())
                    .filter(|count| *count > 0)
                    .ok_or_else(|| bad(format!("`count` is a number above 0, not {count}")))?,
                None => 1,
            },
            tag: take("tag").and_then(|tag| tag.as_str().map(str::to_owned)),
        },
        Some("ls") => Art::Ls,
        Some("down") => {
            let ports = match take("ports") {
                Some(Value::Array(ports)) => {
                    let ports = ports.into_iter().map(|value| port(Some(value)));
                    ports
                        .map(|port| port.map(|port| port.expect("given")))
                        .collect::<Result<_, _>>()?
                }
                Some(other) => return Err(bad(format!("`ports` is an array, not {other}"))),
                None => Vec::new(),
            };
            Art::Down(ports)
        }
        Some("run") => {
            let file = take("file").and_then(|file| file.as_str().map(PathBuf::from));
            let code = take("code").and_then(|code| code.as_str().map(str::to_owned));
            let script = match (file, code) {
                (Some(file), None) => Script::File(file),
                (None, Some(code)) => Script::Code(code),
                _ => return Err(bad("`run` takes a `file` or `code`, one".to_owned())),
            };
            let timeout = match take("timeout_s") {
                Some(seconds) => Duration::from_secs(
                    (seconds.as_u64().filter(|seconds| *seconds > 0)).ok_or_else(|| {
                        bad(format!(
                            "`timeout_s` is a number of seconds above 0, not {seconds}"
                        ))
                    })?,
                ),
                None => timeout,
            };
            Art::Run {
                script,
                args: object(take("args").unwrap_or_else(|| json!({})))?,
                port: port(take("port"))?,
                timeout,
                keep: take("keep").is_some_and(|keep| keep == json!(true)),
            }
        }
        Some("look") => Art::Look {
            name: take("name").and_then(|name| name.as_str().map(str::to_owned)),
            assets: assets(manifest)?,
        },
        _ => {
            let message = "`action` is one of `up`, `ls`, `down`, `run` and `look`";
            return Err(bad(message.to_owned()));
        }
    };
    if let Some(name) = arguments.keys().next() {
        return Err(bad(format!(
            "the `art` tool's `{name}` isn't for this action"
        )));
    }
    Ok(art)
}

/// Does `art`, returning what to print.
///
/// Fails like gg-art's calls fail.
pub fn art(art: &Art) -> Result<Value, Failure> {
    match art {
        Art::Up { count, tag } => {
            let started = (0..*count)
                .map(|_| worker::start(tag.as_deref()).map(|record| record.shown()))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(started))
        }
        Art::Ls => {
            let workers = worker::list()?.into_iter().map(|(record, state)| {
                let mut shown = record.shown();
                shown["state"] = json!(match state {
                    State::Idle => "idle",
                    State::Busy => "busy",
                });
                shown
            });
            Ok(Value::Array(workers.collect()))
        }
        Art::Down(ports) => {
            let workers = worker::list()?;
            let mut stopped = Vec::new();
            for port in ports {
                if !workers.iter().any(|(record, _)| record.port == *port) {
                    let message = format!("no worker on port {port}: `gg art ls` lists them");
                    return Err(Failure::new("art.no_worker", message));
                }
            }
            for (record, _) in &workers {
                if ports.is_empty() || ports.contains(&record.port) {
                    worker::stop(record)?;
                    stopped.push(record.port);
                }
            }
            Ok(json!({"stopped": stopped}))
        }
        Art::Run {
            script,
            args,
            port,
            timeout,
            keep,
        } => {
            let found = match worker::find(*port) {
                Ok(record) => Some(record),
                Err(failure) if failure.code == "art.no_worker" && port.is_none() => None,
                Err(failure) => return Err(failure),
            };
            let (record, started) = match found {
                Some(record) => (record, false),
                None => (worker::start(None)?, true),
            };
            let ran = worker::run(&record, script, args, Some(*timeout));
            if started && !keep {
                worker::stop(&record)?;
            }
            let mut ran = ran?;
            ran["port"] = json!(record.port);
            if started {
                ran["worker"] = json!(if *keep {
                    "started, kept"
                } else {
                    "started, stopped"
                });
            }
            Ok(ran)
        }
        Art::Look { name, assets } => {
            let root = assets.as_deref().unwrap_or(Path::new(""));
            match name {
                Some(name) => Ok(shown_look(name, &Look::find(root, name)?, root)),
                None => {
                    let mut names: Vec<String> = Look::BUILT_IN
                        .iter()
                        .map(|(name, _)| (*name).to_owned())
                        .collect();
                    let folder = root.join(Look::FOLDER);
                    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                        let path = entry.path();
                        if path.extension().is_some_and(|extension| extension == "ron")
                            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                            && !names.iter().any(|name| name == stem)
                        {
                            names.push(stem.to_owned());
                        }
                    }
                    let looks = names.iter().map(|name| {
                        Look::find(root, name).map(|look| shown_look(name, &look, root))
                    });
                    Ok(Value::Array(looks.collect::<Result<_, _>>()?))
                }
            }
        }
    }
}

/// A look as `gg art look` shows it: its fields, where it's from, and its camera's numbers.
fn shown_look(name: &str, look: &Look, root: &Path) -> Value {
    let file = root.join(Look::FOLDER).join(format!("{name}.ron"));
    let from = if file.is_file() {
        json!(file)
    } else {
        json!("built in")
    };
    json!({
        "name": name,
        "from": from,
        "look": look,
        "rotation": look.rotation(),
        "y_scale": look.y_scale(),
        // Where a metre along each world axis lands on screen, in pixels.
        "metre": {
            "x": look.screen([1.0, 0.0, 0.0]),
            "y": look.screen([0.0, 1.0, 0.0]),
            "z": look.screen([0.0, 0.0, 1.0]),
        },
    })
}

/// The asset root of the project whose manifest is `manifest`.
fn assets(manifest: Option<&Path>) -> Result<Option<PathBuf>, Failure> {
    let Some(dir) = manifest.and_then(Path::parent) else {
        return Ok(None);
    };
    let project = Project::read(dir)?;
    Ok(Some(dir.join(project.assets)))
}

fn port_of(text: &str) -> Result<u16, Failure> {
    text.parse()
        .map_err(|_| bad(format!("a port is a whole number, not `{text}`")))
}

fn object(value: Value) -> Result<Value, Failure> {
    if !value.is_object() {
        return Err(bad(format!(
            "a script's args are a JSON object, not {value}"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Art, Failure> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut parsed = Parsed::new(&args)?;
        let art = parse(&mut parsed)?;
        parsed.finish("art")?;
        Ok(art)
    }

    #[test]
    fn runs_take_a_file_or_code() {
        let Art::Run { script, args, .. } =
            parsed(&["run", "make.py", "--args", r#"{"seed":3}"#]).expect("parsed")
        else {
            panic!("a run");
        };
        assert!(matches!(script, Script::File(path) if path == Path::new("make.py")));
        assert_eq!(args, json!({"seed": 3}));
        assert!(matches!(
            parsed(&["run", "--code", "result = 1"]),
            Ok(Art::Run {
                script: Script::Code(_),
                ..
            })
        ));
        for wrong in [
            &["run"][..],
            &["run", "a.py", "--code", "x"],
            &["run", "a.py", "--args", "[1]"],
        ] {
            assert_eq!(
                parsed(wrong).expect_err("refused").code,
                "gg.args",
                "{wrong:?}"
            );
        }
    }

    #[test]
    fn ups_and_downs_take_numbers() {
        assert!(matches!(
            parsed(&["up", "2", "--tag", "trees"]),
            Ok(Art::Up { count: 2, .. })
        ));
        assert!(
            matches!(parsed(&["down", "5000", "5001"]), Ok(Art::Down(ports)) if ports == [5000, 5001])
        );
        assert_eq!(parsed(&["up", "0"]).expect_err("refused").code, "gg.args");
        assert_eq!(parsed(&["nope"]).expect_err("refused").code, "gg.args");
        assert_eq!(parsed(&[]).expect_err("refused").code, "gg.args");
    }

    #[test]
    fn the_tool_takes_the_commands_arguments() {
        let arguments = |value: Value| value.as_object().expect("an object").clone();
        let run = from_arguments(
            arguments(json!({"action": "run", "code": "result = 2", "timeout_s": 5})),
            None,
            Duration::from_secs(50),
        );
        assert!(matches!(run, Ok(Art::Run { timeout, .. }) if timeout == Duration::from_secs(5)));
        let down = from_arguments(
            arguments(json!({"action": "down", "ports": [7]})),
            None,
            Duration::ZERO,
        );
        assert!(matches!(down, Ok(Art::Down(ports)) if ports == [7]));
        let stray = from_arguments(
            arguments(json!({"action": "ls", "code": "x"})),
            None,
            Duration::ZERO,
        );
        assert_eq!(stray.expect_err("refused").code, "gg.args");
    }

    #[test]
    fn every_look_is_shown_with_its_numbers() {
        let shown = art(&Art::Look {
            name: None,
            assets: None,
        })
        .expect("shown");
        let names: Vec<_> = shown
            .as_array()
            .expect("looks")
            .iter()
            .map(|look| look["name"].clone())
            .collect();
        assert_eq!(names, [json!("iso"), json!("oblique")]);
        let z = &shown[1]["metre"]["z"];
        let z = [z[0].as_f64().expect("x"), z[1].as_f64().expect("y")];
        assert!(
            z[0].abs() < 1e-4 && (z[1] + 64.0).abs() < 1e-3,
            "a metre up is 64 pixels: {z:?}"
        );
    }
}
