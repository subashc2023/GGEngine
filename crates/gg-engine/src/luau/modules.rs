//! Modules: code scripts share through `require`.
//!
//! A module is a `.luau` file whose chunk returns what scripts share, such as a table of numbers or
//! functions, and declares no component. [`Scripts`] says where modules load from and how a saved
//! one reloads the scripts that require it.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use gg_core::Error;
use gg_diag::Code;
use mlua::chunk::ChunkMode;
use mlua::{Function, Lua, LuaString, Value as Lua_};

#[cfg(doc)]
use super::Scripts;
use super::bytecode::Assigned;
use super::compile::{Compiled, compiled};
use super::host::{calling, environment, settle};
use super::{Loading, Shared, shared};
use crate::codes;

/// The modules' texts, by their paths from the project's root.
///
/// The hosts of a context share it. Loads and edits change it, so a replay and a lockstep peer
/// hold the same texts at the same tick.
pub(super) type Store = Rc<RefCell<BTreeMap<String, String>>>;

/// A module a VM has run, kept until its text or a module it requires changes.
pub(super) struct Module {
    pub(super) path: String,
    /// The text it ran.
    pub(super) text: String,
    /// What its chunk returned, frozen.
    value: Lua_,
    /// The modules it reached through `require`, directly or not.
    pub(super) requires: Vec<String>,
    /// By each of its functions' index in its bytecode: where a closure of it keeps state, if it
    /// does. A chunk that keeps a closure of it made by a call is refused ([`settle`]).
    pub(super) held: Vec<Option<Assigned>>,
    /// Its chunk's function, which the VM holds as long as the module, in every build.
    _function: Function,
}

/// Installs `require` in a game's VM. A mod's VM goes without.
pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    lua.globals()
        .raw_set("require", super::hooks::function(lua, require)?)
}

/// The path from the project's root of the module that `spec` names, required by the file at
/// `from`.
///
/// `spec` starts with `./` or `../` and goes from `from`'s folder, `/` between parts. The module's
/// `.luau` may be left off.
pub(super) fn resolve(from: &str, spec: &str) -> Result<String, String> {
    // Its errors name `spec` by its first bytes.
    let shown = || super::shown(spec.as_bytes());
    if !spec.starts_with("./") && !spec.starts_with("../") {
        return Err(format!(
            "`require` takes a path from the requiring file's folder, starting `./` or `../`, as \
             `./tuning`, where it's given `{}`",
            shown()
        ));
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for part in spec.split('/') {
        match part {
            "." => {}
            ".." => {
                let up = parts.pop();
                if up.is_none_or(|up| up == "..") {
                    return Err(format!("`{}` leads out of the project's root", shown()));
                }
            }
            "" => return Err(format!("`{}` has an empty part", shown())),
            part if part.contains('\\') => {
                return Err(format!(
                    "`{}` holds `\\`, where its parts go between `/`",
                    shown()
                ));
            }
            part => parts.push(part),
        }
    }
    let mut path = parts.join("/");
    if !path.ends_with(".luau") {
        path.push_str(".luau");
    }
    Ok(path)
}

/// The modules the text `text`, of the file at `from`, requires by a string literal: each one's
/// path as `require` takes it and as it [`resolve`]s. A path that doesn't resolve is left out, for
/// `require` to refuse.
pub(super) fn required(from: &str, text: &str) -> Vec<(String, String)> {
    let specs = super::compile::check(text).unwrap_or_default().into_iter();
    let resolved = specs.map(|spec| resolve(from, &spec).map(|module| (spec, module)));
    resolved.filter_map(Result::ok).collect()
}

/// Where on the disk, or in the package, the module that `spec` names is, required by the file at
/// `from`. `spec` [`resolve`]s.
pub(super) fn path_of(from: &Path, spec: &str) -> PathBuf {
    let mut path = PathBuf::new();
    let spec = match spec.ends_with(".luau") {
        true => spec.to_owned(),
        false => format!("{spec}.luau"),
    };
    let joined = from.parent().unwrap_or(Path::new("")).join(spec);
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(path.components().next_back(), Some(Component::Normal(_))) =>
            {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

/// `require(path)`: runs the module at `path` the first time, and returns what its chunk returned.
///
/// It runs only as a chunk loads, and a module's chunk runs as a script's does.
fn require(lua: &Lua, spec: LuaString) -> mlua::Result<Lua_> {
    shared(|shared| {
        let spec = spec.to_str()?.to_owned();
        let (from, path) = {
            let loading = shared.loading.borrow();
            let Some(loading) = loading.as_ref() else {
                return Err(mlua::Error::runtime(
                    "`require` runs as a script's chunk loads: call it at the top of the script",
                ));
            };
            let from = loading.modules.last().unwrap_or(&loading.path).clone();
            (from.clone(), resolve(&from, &spec))
        };
        // Its errors name the requiring file by its path's first bytes, as `load`'s do.
        let path = path.map_err(|why| {
            let from = super::shown(from.as_bytes());
            refuse(shared, codes::SCRIPT_NO_MODULE, format!("{from}: {why}"))
        })?;
        load(lua, shared, &path)
    })
}

/// The module at `path`, run unless this VM has run its text, as a chunk loads.
///
/// Counts it, and those it requires, among the modules the loading chunk reached.
pub(super) fn load(lua: &Lua, shared: &Shared, path: &str) -> mlua::Result<Lua_> {
    let cycle = {
        let loading = shared.loading.borrow();
        let loading = loading.as_ref().expect("a module loads as a chunk loads");
        let at = loading.modules.iter().position(|module| module == path);
        at.map(|at| {
            let chain = loading.modules[at..].iter().map(String::as_str);
            chain.chain([path]).collect::<Vec<_>>().join(" requires ")
        })
    };
    if let Some(chain) = cycle {
        let what = format!("{chain}: modules that require each other never finish loading");
        return Err(refuse(shared, codes::SCRIPT_MODULE_CYCLE, what));
    }
    let text = shared.store.borrow().borrow().get(path).cloned();
    let Some(text) = text else {
        let from = {
            let loading = shared.loading.borrow();
            let loading = loading.as_ref().expect("a module loads as a chunk loads");
            loading.modules.last().unwrap_or(&loading.path).clone()
        };
        // Each path by its first bytes: `path` comes from what a script gave `require`.
        let (from, path) = (super::shown(from.as_bytes()), super::shown(path.as_bytes()));
        let what = format!(
            "{from} requires {path}, which isn't a module loaded: the file isn't there, or \
             `require` doesn't take its path as a string literal"
        );
        return Err(refuse(shared, codes::SCRIPT_NO_MODULE, what));
    };
    let kept = (shared.modules.borrow().iter())
        .find(|module| module.path == path && module.text == text)
        .map(|module| (module.value.clone(), module.requires.clone()));
    if let Some((value, requires)) = kept {
        reached(shared, path, requires);
        return Ok(value);
    }
    let Compiled { bytecode, held } = compiled(path, &text).map_err(|error| {
        let code = error.code();
        refuse(shared, code.into(), format!("{error:#}"))
    })?;
    let env = environment(lua)?;
    let started = {
        let mut loading = shared.loading.borrow_mut();
        let loading = loading.as_mut().expect("a module loads as a chunk loads");
        loading.modules.push(path.to_owned());
        loading.required.len()
    };
    let ran = (|| -> mlua::Result<(Function, Lua_)> {
        let chunk = lua.load(&bytecode[..]).set_name(format!("={path}"));
        let function = (chunk.set_mode(ChunkMode::Binary))
            .set_environment(env.clone())
            .into_function()?;
        let value = function.call::<Lua_>(())?;
        Ok((function, value))
    })();
    let requires = {
        let mut loading = shared.loading.borrow_mut();
        let loading = loading.as_mut().expect("a module loads as a chunk loads");
        loading.modules.pop();
        let mut requires = loading.required.split_off(started);
        requires.sort();
        requires.dedup();
        requires
    };
    let (function, value) = ran?;
    let kept = [Lua_::Table(env), value.clone()];
    settle(lua, shared, path, &held, kept).map_err(|error| {
        let code = error.code();
        refuse(shared, code.into(), format!("{error:#}"))
    })?;
    #[cfg(feature = "dev")]
    shared.hooked.loaded(path, function.clone());
    let mut modules = shared.modules.borrow_mut();
    modules.retain(|module| module.path != path);
    modules.push(Module {
        path: path.to_owned(),
        text,
        value: value.clone(),
        requires: requires.clone(),
        held,
        _function: function,
    });
    drop(modules);
    reached(shared, path, requires);
    Ok(value)
}

/// Counts `path` and the modules it `requires` among those the loading chunk reached.
fn reached(shared: &Shared, path: &str, requires: Vec<String>) {
    let mut loading = shared.loading.borrow_mut();
    let loading = loading.as_mut().expect("a module loads as a chunk loads");
    loading.required.extend(requires);
    loading.required.push(path.to_owned());
}

/// Refuses the loading chunk with error `code`, saying `what`, and returns the error for Luau.
fn refuse(shared: &Shared, code: Code, what: String) -> mlua::Error {
    let error = Error::new(code, what);
    let message = error.to_string();
    if let Some(loading) = shared.loading.borrow_mut().as_mut()
        && loading.refused.is_none()
    {
        loading.refused = Some(error);
    }
    mlua::Error::runtime(message)
}

/// Runs the module at `path` alone, as an edit adds or changes it, to check it loads.
///
/// Fails like its chunk does. A chunk that declares a component, as a script does, fails with
/// `script.unknown` if the module is `unknown`, a file no layer loaded.
pub(super) fn check(lua: &Lua, shared: &Shared, path: &str, unknown: bool) -> gg_core::Result<()> {
    *shared.loading.borrow_mut() = Some(Loading::new(path, None));
    calling(shared);
    let ran = load(lua, shared, path);
    let loading = shared.loading.borrow_mut().take();
    let loading = loading.expect("the module's loading is kept until it's run");
    if loading.declares && unknown {
        return Err(Error::new(
            codes::SCRIPT_UNKNOWN,
            format!(
                "{path} declares a component, as a script does, but no layer loaded a script at \
                 {path}, nor a folder holding it"
            ),
        ));
    }
    match ran {
        Ok(_) => Ok(()),
        Err(error) => Err(loading
            .refused
            .unwrap_or_else(|| super::host::bad(path, &error))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path goes from the requiring file's folder, and `.luau` may be left off.
    #[test]
    fn requires_resolve_from_the_requiring_folder() {
        let resolved = |spec| resolve("scripts/grove.luau", spec);
        assert_eq!(resolved("./tuning").as_deref(), Ok("scripts/tuning.luau"));
        assert_eq!(
            resolved("./lib/math.luau").as_deref(),
            Ok("scripts/lib/math.luau")
        );
        assert_eq!(resolved("../shared/x").as_deref(), Ok("shared/x.luau"));
        assert!(resolved("../../x").is_err(), "out of the root");
        assert!(resolved("tuning").is_err(), "no ./");
        assert!(resolved(".//x").is_err(), "an empty part");
        assert_eq!(resolve("grove.luau", "./x").as_deref(), Ok("x.luau"));
        let from = Path::new("games/grove/scripts/grove.luau");
        assert_eq!(
            path_of(from, "../shared/x"),
            Path::new("games/grove/shared/x.luau")
        );
        assert_eq!(
            path_of(from, "./tuning.luau"),
            Path::new("games/grove/scripts/tuning.luau")
        );
    }
}
