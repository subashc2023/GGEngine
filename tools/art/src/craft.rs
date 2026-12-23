//! The Craft apps, PhotoCraft, VectorCraft and AniCraft, driven headless over their MCP servers
//! (ARCHITECTURE.md's Art).
//!
//! Each app's command-line tool serves MCP on stdio: newline-delimited JSON-RPC 2.0. A
//! [`Session`] starts one headless, with no window, confined to folders it may read and one it
//! may write, and calls its tools. Its documents live as long as the session.
//!
//! - A session never reaches the user's open app. The variables that would bridge it to an app
//!   window, those named for the app, are removed from its environment.
//! - Images in a result, such as a render's preview, are saved as files and named in place of
//!   their bytes, so an agent opens them instead of reading base64.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::Failure;
use serde_json::{Map, Value, json};

use crate::{codes, trim};

/// The MCP version sessions speak.
const PROTOCOL: &str = "2025-06-18";

/// One of the Craft apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct App {
    /// Its name, which its command-line tool's starts with: `photocraft` has `photocraft-cli`.
    pub name: &'static str,
    /// The release `gg setup` installs.
    pub version: &'static str,
    /// The SHA-256 of that release's `<name>-cli-<version>-macos-universal.zip`, in lowercase hex,
    /// as the release's `SHA256SUMS.txt` gives it. storytold ships the tool for macOS only.
    pub macos_sha256: &'static str,
    /// Its tool that lists its engine's commands.
    pub commands: &'static str,
    /// Its tool that runs one engine command, and that tool's argument naming it.
    pub run: (&'static str, &'static str),
}

/// The apps, by name.
pub const APPS: [App; 3] = [
    App {
        name: "photocraft",
        version: "0.23.1",
        macos_sha256: "a6ecdc6d4add02881642bda0a0b191b4974118651f2ec5641dc71b2c3ff4b752",
        commands: "command_list",
        run: ("command_run", "id"),
    },
    App {
        name: "vectorcraft",
        version: "0.25.2",
        macos_sha256: "8961ff1b74fe508cd115a860e48d1697167eeb8e3b8e66e477c37d09837a5607",
        commands: "list_commands",
        run: ("run_command", "command"),
    },
    App {
        name: "anicraft",
        version: "0.3.0",
        macos_sha256: "98cad0029ea455448c737bcefa0abac257dd8728fb25147d349a2af52e688607",
        commands: "anicraft_commands",
        run: ("anicraft_run", "command"),
    },
];

impl App {
    /// The app named `name`.
    ///
    /// # Errors
    ///
    /// - `craft.no_app`: no app has that name.
    pub fn named(name: &str) -> Result<Self, Failure> {
        (APPS.iter().copied())
            .find(|app| app.name == name)
            .ok_or_else(|| {
                let message = format!(
                    "there's no Craft app `{name}`: it's photocraft, vectorcraft or anicraft"
                );
                Failure::new(codes::CRAFT_NO_APP, message)
            })
    }

    /// The variable that names its command-line tool in place of the installed one:
    /// `GG_PHOTOCRAFT` for PhotoCraft.
    pub fn variable(&self) -> String {
        format!("GG_{}", self.name.to_ascii_uppercase())
    }

    /// Its command-line tool's folder under `gg setup`'s tools folder, as setup installs it.
    pub fn folder(&self) -> String {
        format!("craft/{}-cli-{}", self.name, self.version)
    }

    /// Its release's macOS archive on GitHub, which `gg setup` fetches.
    pub fn macos_url(&self) -> String {
        format!(
            "https://github.com/storytold/{name}/releases/download/v{version}/\
             {name}-cli-{version}-macos-universal.zip",
            name = self.name,
            version = self.version
        )
    }

    /// Its command-line tool's file name.
    pub fn exe(&self) -> String {
        let suffix = if cfg!(windows) { ".exe" } else { "" };
        format!("{}-cli{suffix}", self.name)
    }

    /// Its command-line tool: the variable's path where set, else the one `gg setup` installed.
    ///
    /// # Errors
    ///
    /// - `craft.missing`: the variable's path isn't a file, or setup installed none.
    /// - `art.no_home`: as [`crate::tools_dir`] fails.
    pub fn find(&self) -> Result<PathBuf, Failure> {
        let variable = self.variable();
        if let Some(path) = std::env::var_os(&variable) {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Ok(path);
            }
            let message = format!("{variable} names {}, which isn't a file", path.display());
            return Err(Failure::new(codes::CRAFT_MISSING, message));
        }
        let path = crate::tools_dir()?.join(self.folder()).join(self.exe());
        if path.is_file() {
            return Ok(path);
        }
        let message = format!(
            "{}'s command-line tool {} isn't installed at {}: run `gg setup`, or set {variable} \
             to its path",
            self.name,
            self.version,
            path.display()
        );
        Err(Failure::new(codes::CRAFT_MISSING, message))
    }
}

/// The folders a session may read and the one it may write. Every path a step names is
/// absolute, because the apps resolve relative ones differently.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Roots {
    /// Read in this order. The write root is read last if it isn't among them.
    pub read: Vec<PathBuf>,
    pub write: PathBuf,
}

/// What a tool's call gave back.
#[derive(Clone, Debug, PartialEq)]
pub struct Called {
    /// False where the app said the call failed.
    pub ok: bool,
    /// Its text, as JSON where it reads as JSON.
    pub text: Value,
    /// The images it gave, saved as files.
    pub images: Vec<PathBuf>,
}

/// A headless session of one app's MCP server.
pub struct Session {
    pub app: App,
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
    images: PathBuf,
    saved: usize,
    timeout: Duration,
}

impl Session {
    /// Starts `app`'s server headless, confined to `roots`, saving images into `images`, each
    /// request waiting at most `timeout`.
    ///
    /// Its stderr goes to `craft.log` in `images`.
    ///
    /// # Errors
    ///
    /// - As [`App::find`] fails.
    /// - `craft.start`: the folders can't be made, or the tool doesn't start or answer
    ///   `initialize`.
    pub fn start(
        app: App,
        roots: &Roots,
        images: &Path,
        timeout: Duration,
    ) -> Result<Self, Failure> {
        let exe = app.find()?;
        let failed = |message: String| Failure::new(codes::CRAFT_START, message);
        for dir in roots
            .read
            .iter()
            .chain([&roots.write, &images.to_path_buf()])
        {
            fs::create_dir_all(dir)
                .map_err(|error| failed(format!("can't make {}: {error}", dir.display())))?;
        }
        let log = fs::File::create(images.join("craft.log"))
            .map_err(|error| failed(format!("can't make {}'s log: {error}", app.name)))?;
        let mut command = Command::new(&exe);
        command.arg("mcp");
        let mut read = roots.read.clone();
        if !read.contains(&roots.write) {
            read.push(roots.write.clone());
        }
        for root in &read {
            command.arg("--automation-read-root").arg(root);
        }
        command.arg("--automation-write-root").arg(&roots.write);
        // A variable named for the app could bridge the server to the user's open window.
        let prefix = format!("{}_", app.name.to_ascii_uppercase());
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with(&prefix) {
                command.env_remove(&name);
            }
        }
        let mut child = (command.current_dir(&roots.write))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .map_err(|error| failed(format!("{} doesn't start: {error}", exe.display())))?;
        let stdout = child.stdout.take().expect("piped");
        let (send, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        let mut session = Self {
            app,
            stdin: child.stdin.take(),
            child,
            lines,
            next: 0,
            images: images.to_path_buf(),
            saved: 0,
            timeout,
        };
        let hello = json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "gg", "version": env!("CARGO_PKG_VERSION")},
        });
        session
            .request("initialize", hello)
            .map_err(|failure| failed(format!("{}: {}", app.name, failure.message)))?;
        session.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(session)
    }

    fn send(&mut self, message: &Value) -> Result<(), Failure> {
        let gone = |error: std::io::Error| {
            let message = format!("{} stopped taking requests: {error}", self.app.name);
            Failure::new(codes::CRAFT_GONE, message)
        };
        let stdin = self.stdin.as_mut().expect("open while the session is");
        let mut line = message.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).map_err(gone)?;
        stdin.flush().map_err(gone)
    }

    /// Sends request `method` and returns its result.
    ///
    /// Notifications and the server's own requests that come before the answer are skipped.
    ///
    /// # Errors
    ///
    /// - `craft.gone`: the server stopped.
    /// - `craft.timeout`: no answer within the session's timeout.
    /// - `craft.error`: it answered with an error.
    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let until = Instant::now() + self.timeout;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    let message = format!(
                        "{} didn't answer {method} within {} s",
                        self.app.name,
                        self.timeout.as_secs()
                    );
                    return Err(Failure::new(codes::CRAFT_TIMEOUT, message));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let message = format!(
                        "{} stopped before answering {method}: its log is {}",
                        self.app.name,
                        self.images.join("craft.log").display()
                    );
                    return Err(Failure::new(codes::CRAFT_GONE, message));
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("id") != Some(&json!(id)) || message.get("method").is_some() {
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error["message"].as_str().unwrap_or("an error");
                let message = format!("{}'s {method}: {text}", self.app.name);
                return Err(Failure::new(codes::CRAFT_ERROR, message));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Its tools, each with its name, description and input schema.
    ///
    /// # Errors
    ///
    /// - As [`request`](Self::request) fails.
    pub fn tools(&mut self) -> Result<Vec<Value>, Failure> {
        let listed = self.request("tools/list", json!({}))?;
        Ok(listed["tools"].as_array().cloned().unwrap_or_default())
    }

    /// Calls tool `tool` with `args`, saving the images it gives as `<app>-<n>.png` and the like.
    ///
    /// # Errors
    ///
    /// - As [`request`](Self::request) fails.
    /// - `craft.image`: an image can't be decoded or saved.
    pub fn call(&mut self, tool: &str, args: Value) -> Result<Called, Failure> {
        let result = self.request("tools/call", json!({"name": tool, "arguments": args}))?;
        let mut texts = Vec::new();
        let mut images = Vec::new();
        for item in result["content"].as_array().into_iter().flatten() {
            match item["type"].as_str() {
                Some("text") => texts.push(item["text"].as_str().unwrap_or("").to_owned()),
                Some("image") => images.push(self.save(item)?),
                Some("resource") => texts.push(item["resource"].to_string()),
                _ => {}
            }
        }
        let text = texts.join("\n");
        Ok(Called {
            ok: result["isError"] != json!(true),
            text: serde_json::from_str(&text).unwrap_or(Value::String(text)),
            images,
        })
    }

    /// Calls `tool` as [`call`](Self::call) does, failing where the app says it failed.
    ///
    /// # Errors
    ///
    /// - As `call` fails.
    /// - `craft.failed`: the app said the call failed; the message is what it said.
    pub fn done(&mut self, tool: &str, args: Value) -> Result<Called, Failure> {
        let called = self.call(tool, args)?;
        if !called.ok {
            let said = match &called.text {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let message = format!("{}'s {tool}: {said}", self.app.name);
            return Err(Failure::new(codes::CRAFT_FAILED, message));
        }
        Ok(called)
    }

    /// Its engine's commands, those whose names hold `filter` if given, with their parameters.
    ///
    /// # Errors
    ///
    /// - As [`done`](Self::done) fails.
    pub fn commands(&mut self, filter: Option<&str>) -> Result<Value, Failure> {
        let args = match filter {
            Some(filter) => json!({"filter": filter}),
            None => json!({}),
        };
        let listed = self.done(self.app.commands, args)?.text;
        // VectorCraft's list takes no filter.
        match (filter, listed) {
            (Some(filter), Value::Array(commands)) => Ok(Value::Array(
                (commands.into_iter())
                    .filter(|command| command.to_string().contains(filter))
                    .collect(),
            )),
            (_, listed) => Ok(listed),
        }
    }

    /// Runs engine command `command` with `params`, whichever app this is.
    ///
    /// # Errors
    ///
    /// - As [`done`](Self::done) fails.
    pub fn command(&mut self, command: &str, params: Value) -> Result<Called, Failure> {
        let (tool, key) = self.app.run;
        let mut args = Map::new();
        args.insert(key.to_owned(), json!(command));
        args.insert("params".to_owned(), params);
        self.done(tool, Value::Object(args))
    }

    fn save(&mut self, item: &Value) -> Result<PathBuf, Failure> {
        let failed = |message: String| Failure::new(codes::CRAFT_IMAGE, message);
        let extension = match item["mimeType"].as_str() {
            Some("image/jpeg") => "jpg",
            Some("image/webp") => "webp",
            _ => "png",
        };
        let data = item["data"].as_str().unwrap_or("");
        let bytes = base64(data).ok_or_else(|| failed("an image isn't base64".to_owned()))?;
        self.saved += 1;
        let path = (self.images).join(format!("{}-{}.{extension}", self.app.name, self.saved));
        fs::write(&path, bytes)
            .map_err(|error| failed(format!("can't write {}: {error}", path.display())))?;
        Ok(path)
    }
}

impl Drop for Session {
    /// Closes the server's stdin, which ends it, then kills it if it hasn't ended within 10 s.
    fn drop(&mut self) {
        drop(self.stdin.take());
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child is being stopped, and it may have ended already"
        )]
        let _ = self.child.kill();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the child is being stopped, and it may have ended already"
        )]
        let _ = self.child.wait();
    }
}

/// A step of Craft steps: a tool and its arguments.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub tool: String,
    #[serde(default = "empty")]
    pub args: Value,
}

fn empty() -> Value {
    json!({})
}

/// Reads steps: a JSON array of `{"tool": NAME, "args": {...}}`.
///
/// Every string in their args has `{assets}` and `{art}` replaced by `places`' paths, for steps
/// that name files.
///
/// # Errors
///
/// - `craft.steps`: the text isn't such an array.
pub fn steps(text: &str, places: &[(&str, &Path)]) -> Result<Vec<Step>, Failure> {
    let mut steps: Vec<Step> = serde_json::from_str(text).map_err(|error| {
        let message =
            format!("steps are a JSON array of {{\"tool\": NAME, \"args\": {{...}}}}: {error}");
        Failure::new(codes::CRAFT_STEPS, message)
    })?;
    for step in &mut steps {
        placed(&mut step.args, places);
    }
    Ok(steps)
}

/// Replaces each `{name}` of `places` in every string of `value` with its path.
fn placed(value: &mut Value, places: &[(&str, &Path)]) {
    match value {
        Value::String(text) => {
            for (name, path) in places {
                let pattern = format!("{{{name}}}");
                if text.contains(&pattern) {
                    *text = text.replace(&pattern, &path.to_string_lossy());
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| placed(item, places)),
        Value::Object(fields) => fields.values_mut().for_each(|item| placed(item, places)),
        _ => {}
    }
}

/// Has `steps` that name a trimmed sheet's picture read a copy of its even grid instead, which it
/// writes in `folder`.
///
/// # Errors
///
/// - As [`trim::even_copy`] fails.
pub fn even(steps: &mut [Step], folder: &Path) -> Result<(), Failure> {
    steps
        .iter_mut()
        .try_for_each(|step| evened(&mut step.args, folder))
}

fn evened(value: &mut Value, folder: &Path) -> Result<(), Failure> {
    match value {
        Value::String(text) if text.ends_with(".png") => {
            if let Some(copy) = trim::even_copy(Path::new(text), folder)? {
                *text = copy.to_string_lossy().into_owned();
            }
        }
        Value::Array(items) => items.iter_mut().try_for_each(|item| evened(item, folder))?,
        Value::Object(fields) => fields
            .values_mut()
            .try_for_each(|item| evened(item, folder))?,
        _ => {}
    }
    Ok(())
}

/// Runs `steps` in one session, stopping at the first that fails. Returns each step's result.
///
/// # Errors
///
/// - As [`Session::done`] fails; the message names the step by its index and tool.
pub fn run(session: &mut Session, steps: &[Step]) -> Result<Vec<Value>, Failure> {
    let mut results = Vec::new();
    for (at, step) in steps.iter().enumerate() {
        let called = session
            .done(&step.tool, step.args.clone())
            .map_err(|failure| {
                let message = format!("step {at}, {}: {}", step.tool, failure.message);
                Failure::new(failure.code, message)
            })?;
        results.push(json!({
            "step": at,
            "tool": step.tool,
            "text": called.text,
            "images": called.images,
        }));
    }
    Ok(results)
}

/// Decodes standard base64, padding optional and whitespace ignored, as the apps may send it.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut text: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    gg_core::base64::decode(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(base64("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64("aGVsbG8h").as_deref(), Some(&b"hello!"[..]));
        assert_eq!(base64("aGk=").as_deref(), Some(&b"hi"[..]));
        assert_eq!(base64("aGVs\nbG8").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64("a"), None);
        assert_eq!(base64("a*==").as_deref(), None);
    }

    #[test]
    fn steps_name_their_folders() {
        let assets = Path::new("/game/assets");
        let text = r#"[
            {"tool": "doc_new", "args": {"width": 64}},
            {"tool": "doc_export", "args": {"path": "{assets}/icons/potion.png", "list": ["{art}"]}},
            {"tool": "render_preview"}
        ]"#;
        let steps = steps(text, &[("assets", assets), ("art", Path::new("/game/art"))]);
        let steps = steps.expect("read");
        assert_eq!(steps[1].args["path"], "/game/assets/icons/potion.png");
        assert_eq!(steps[1].args["list"][0], "/game/art");
        assert_eq!(steps[2].args, json!({}));
        let wrong = super::steps("[{\"tool\": 3}]", &[]).expect_err("refused");
        assert_eq!(wrong.code, codes::CRAFT_STEPS.as_str());
    }

    #[test]
    fn apps_are_named_and_found_by_their_variables() {
        let app = App::named("vectorcraft").expect("an app");
        assert_eq!(app.variable(), "GG_VECTORCRAFT");
        assert_eq!(app.folder(), "craft/vectorcraft-cli-0.25.2");
        assert_eq!(
            App::named("krita").expect_err("none").code,
            codes::CRAFT_NO_APP.as_str()
        );
    }
}
