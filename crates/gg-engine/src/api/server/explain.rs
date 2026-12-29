//! A field in the playing world, the world as edited and its open scene.

use gg_api::{Explanation, Failure, FieldUse, SceneField};

use super::world::{Subject, found};
use crate::Context;
use crate::api::json::{failure, json};
use crate::scene_files;

impl Context {
    /// Describes how the game uses a field, for `gg explain`.
    ///
    /// Call in [`Layer::load`](crate::Layer::load) after registering the component.
    /// The last description of a field replaces any earlier one.
    ///
    /// # Errors
    ///
    /// - An unknown component or a path its type doesn't have.
    pub fn describe_field(
        &mut self,
        component: &'static str,
        path: &'static str,
        usage: FieldUse,
    ) -> gg_core::Result<()> {
        self.world().field_type(component, path)?;
        self.dev.field_uses.insert((component, path), usage);
        Ok(())
    }
}

pub(super) fn field(
    cx: &Context,
    ticks: u64,
    subject: &Subject,
    component: String,
    path: String,
) -> Result<Explanation, Failure> {
    let _zone = gg_core::zone!();
    let world = cx.world();
    let id = subject.resolve(world).map_err(|error| failure(&error))?;
    let entity = found(world, id)?;
    let value = world
        .get_field_listing_every(entity, &component, &path)
        .map_err(|error| failure(&error))?;
    let live = json(&value, world);
    // Names and slots can differ between the two worlds. Even an entity-valued field must
    // resolve its target's ID in the world we read it from.
    let playing = cx.dev.edited.is_some();
    let edited = (cx.keeper_made()).map(|keeper| cx.kept_made(keeper, id, &component, &path));
    let edited = edited.as_deref();
    let authored = match edited {
        None => (!playing).then(|| live.clone()),
        Some(world) => world.entity(id).and_then(|entity| {
            let value = world.get_field(entity, &component, &path).ok()?;
            Some(json(&value, world))
        }),
    };
    let default = world
        .default_field(&component, &path)
        .ok()
        .map(|value| json(&value, world));
    let scene = scene_files::edited_file(cx).and_then(|file| {
        let world = edited.unwrap_or(world);
        let (line, value) = world.scene_scalar(&file.text, id, &component, &path)?;
        Some(SceneField {
            path: file.author.clone(),
            line,
            value: json(&value, world),
        })
    });
    let declared = cx
        .dev
        .field_uses
        .get(&(component.as_str(), path.as_str()))
        .cloned();
    Ok(Explanation {
        observation: None,
        id: id.to_string(),
        component,
        path,
        ticks,
        copy: playing,
        live,
        authored,
        default,
        scene,
        declared,
    })
}
