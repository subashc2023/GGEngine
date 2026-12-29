//! Clients' edits: their operations, read by the world's types, and their answers.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;

use gg_api::{Applied, Failure, Patched, SavedPrefab};
use gg_core::{Error, Result};
use gg_diag::About;
use serde_json::Value;

use super::connection::Reply;
use super::world::Subject;
use super::{Api, failure};
use crate::api::json;
use crate::assets::Asset;
use crate::codes;
use crate::ecs::Operation;
use crate::edits::{Done, rows};
use crate::layer::{Offered, Stack};
use crate::reflect::{self, Ident};
use crate::{Context, Entity, EntityId, Font, Model, Prefab, Texture, World};

/// The request of an edit or patch offered to a lockstep session. The request's answer reads it.
pub(super) enum Offer {
    /// An `apply`, with the other scene that keeps it, or the scene as edited's refusal of what the
    /// playing copy took, if any.
    Apply {
        change: Option<Box<gg_api::Change>>,
        author: String,
        operation: Option<String>,
        count: usize,
        play: bool,
        kept_in: Option<String>,
        not_kept: Option<Failure>,
    },
    /// An `undo` or a `redo`, with what the playing copy's step did to the scene as edited.
    Step {
        author: String,
        kept_in: Option<String>,
        not_kept: Option<Failure>,
    },
    Patch,
    /// A save as a prefab link: its path from the asset root, and its name.
    Prefab {
        path: String,
        name: String,
    },
}

impl Offer {
    /// It with what became of it past the playing copy, as [`kept`](super::kept) gives it.
    pub(super) fn passed(mut self, (scene, refusal): (Option<String>, Option<Failure>)) -> Self {
        if let Self::Apply {
            kept_in, not_kept, ..
        }
        | Self::Step {
            kept_in, not_kept, ..
        } = &mut self
        {
            (*kept_in, *not_kept) = (scene, refusal);
        }
        self
    }
}

impl Api {
    /// Answers `reply` now if the edit applied (`ticks` is the next tick). In a lockstep session,
    /// keeps `reply` until the tick the edit applies before.
    pub(super) fn answer_offered(
        &mut self,
        reply: Reply,
        offered: Offered,
        offer: Offer,
        ticks: u64,
    ) {
        match offered {
            Offered::Now(done) => self.answer_done(reply, offer, ticks, done),
            Offered::Later(ticket) => self.offered.push((reply, ticket, offer)),
        }
    }

    /// Answers `reply` with `done`, applied before tick `ticks`.
    pub(super) fn answer_done(
        &mut self,
        reply: Reply,
        offer: Offer,
        ticks: u64,
        done: Result<Done>,
    ) {
        match (offer, done) {
            (_, Err(error)) => reply.send(Err(failure(&error))),
            (
                Offer::Apply {
                    change,
                    author,
                    operation,
                    count,
                    play,
                    kept_in,
                    not_kept,
                },
                Ok(Done::Applied(made)),
            ) => {
                // Only a successful apply counts, once, before even a keyed retry can see the answer.
                let edit = operation.as_ref().map(|operation| {
                    self.edits += 1;
                    tracing::info!(
                        target: gg_core::log::EDIT_RECEIPTS,
                        code = gg_api::events::API_APPLIED,
                        edit = self.edits,
                        ticks,
                        author,
                        operation,
                        count,
                        play = play || not_kept.is_some(),
                        "Applied an edit"
                    );
                    self.edits
                });
                reply.result(&Applied {
                    change: change.map(|change| *change),
                    ticks,
                    entities: made.iter().map(EntityId::to_string).collect(),
                    pid: edit.map(|_| std::process::id()),
                    edit,
                    kept_in,
                    not_kept,
                });
            }
            (
                Offer::Step {
                    author,
                    kept_in,
                    not_kept,
                },
                Ok(Done::Stepped(stepped)),
            ) => {
                let edit = stepped.map(|step| gg_api::Edit {
                    author,
                    operations: words(&step.operations),
                    changed: step.changed,
                    kept_in,
                    not_kept,
                });
                reply.result(&edit);
            }
            (Offer::Patch, Ok(_)) => {
                self.patches += 1;
                reply.result(&Patched {
                    ticks,
                    restarted: None,
                });
            }
            (Offer::Prefab { path, name }, Ok(Done::Applied(_))) => {
                reply.result(&SavedPrefab { path, name, ticks })
            }
            (Offer::Apply { .. } | Offer::Prefab { .. }, Ok(Done::Stepped(_))) => {
                unreachable!("an apply applies")
            }
            (Offer::Step { .. }, Ok(Done::Applied(_))) => unreachable!("an undo or a redo steps"),
        }
    }
}

/// Saves `id` and its descendants as a prefab at `path` ([`Context::save_prefab`]) to offer its
/// link.
///
/// Fails like `Context::save_prefab`, and with `api.no_scene`:
///
/// - in a game run from its package, which reads no file under its root;
/// - in a networked game, whose files would part from its peers', like `scene`'s `save`.
///
/// While a copy plays, the link passes through to the world as edited. The prefab is saved from
/// the world as edited where that world has `id`.
pub(super) fn save_prefab(
    cx: &mut Context,
    stack: &Stack,
    id: EntityId,
    path: Option<PathBuf>,
) -> Result<crate::prefab::Saved> {
    let why = if cx.reads_package() {
        Some("it runs from its package, which holds no files under its root to write")
    } else if stack.is_peer() {
        Some("the run is networked, and its prefabs would part from the session's others'")
    } else {
        None
    };
    if let Some(why) = why {
        let message = format!("the game can't save a prefab: {why}");
        return Err(Error::new(codes::API_NO_SCENE, message));
    }
    cx.save_prefab(id, path.as_deref())
}

/// Checks the set's destinations before loading assets or touching an undo log.
///
/// Local offers apply on this thread before another tick, reload or request. Networked games
/// would have to check at the tick that commits the edit.
pub(super) fn check_expected(
    cx: &mut Context,
    stack: &Stack,
    asked: &mut gg_api::Apply,
) -> Result<(), Failure> {
    let Some(expect) = &asked.expect else {
        return Ok(());
    };
    if stack.is_peer() {
        let message = "a guarded edit needs a local game without peers";
        return Err(Failure::new(codes::NET_NO_EDIT, message));
    }
    let [
        gg_api::Operation::Set {
            id,
            component,
            path,
            ..
        },
    ] = &mut asked.operations[..]
    else {
        unreachable!("only a single set takes a guard")
    };
    let target = Subject::of(id)
        .resolve(cx.world())
        .map_err(|error| failure(&error))?;
    let stale = |message| {
        let about = About::default()
            .entity(target.get())
            .component(component.as_str())
            .field(path.as_str());
        Failure::new(codes::API_STALE_VALUE, message).with_about(about)
    };
    let check = |world: &World, which: &str, expected: &Value| -> Result<(), Failure> {
        let actual = super::world::field(world, target, component, path).map_err(|mut error| {
            error.message = format!("checking `expect` in {which}: {}", error.message);
            error
        })?;
        let ty = world
            .field_type(component, path)
            .map_err(|error| failure(&error))?;
        let value = json::read(expected, &ty, world)
            .map_err(|error| failure(&reflect::within(error, &reflect::join(component, path))))?;
        // Compare what `get` can observe, including dead references and non-finite numbers.
        let mut wanted = String::new();
        json::write(&mut wanted, &value, world);
        if actual != wanted {
            let field = reflect::join(component, path);
            let detail = if actual.len() + wanted.len() <= 256 {
                format!("is {actual}, expected {wanted}")
            } else {
                "differs from the expected value".to_owned()
            };
            let message = format!("`{field}` of {target} in {which} {detail}. Read it again.");
            return Err(stale(message));
        }
        Ok(())
    };
    check(cx.world(), "the current world", &expect.value)?;
    if cx.dev.edited.is_some() {
        if !asked.play {
            let keeper = cx.keeper().map_err(|error| stale(format!("{error:#}")))?;
            // A preview leaves that scene's map unmade, as it is. The edit makes it next anyway.
            if !asked.preview && rows::needs_map(cx.kept_world(keeper), component, Some(path)) {
                cx.in_keeper(keeper, |cx| rows::make_maps(cx.world_mut(), &[target]));
            }
            let world = match asked.preview {
                true => cx.kept_made(keeper, target, component, path),
                false => Cow::Borrowed(cx.kept_world(keeper)),
            };
            let value = expect.authored.as_ref().unwrap_or(&expect.value);
            check(&world, "the scene as edited", value)?;
        }
    } else if asked.play || expect.authored.is_some() {
        return Err(stale("this edit requires a playing copy".to_owned()));
    }
    *id = target.to_string();
    Ok(())
}

/// The unloaded textures, models, fonts and prefabs that `given`'s values name, to load before the
/// edit is read.
///
/// The values are read like [`operations`] reads them in `world`.
pub(super) fn assets_named(world: &World, given: &[gg_api::Operation]) -> Vec<Asset<String>> {
    let missing = RefCell::default();
    let names = EditNames {
        world,
        missing: Some(&missing),
    };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "only the assets the read finds missing matter, not its result"
    )]
    let _ = read_operations(world, &names, given.to_vec());
    missing.into_inner()
}

/// References stay IDs until the operation applies. An earlier operation may create the target.
/// The first read collects unloaded assets. The second needs their handles.
struct EditNames<'w> {
    world: &'w World,
    missing: Option<&'w RefCell<Vec<Asset<String>>>>,
}

impl EditNames<'_> {
    fn asset(
        &self,
        asset: Asset<&str>,
        value: Result<reflect::Value>,
        placeholder: reflect::Value,
    ) -> Result<reflect::Value> {
        let Some(missing) = self.missing.filter(|_| value.is_err()) else {
            return value;
        };
        let mut missing = missing.borrow_mut();
        if !missing.iter().any(|missed| missed.as_deref() == asset) {
            missing.push(asset.owned());
        }
        Ok(placeholder)
    }
}

impl json::Names for EditNames<'_> {
    fn types(&self) -> &reflect::Types {
        self.world.types()
    }

    fn id(&self, entity: Entity) -> Option<EntityId> {
        self.world.id(entity)
    }

    fn name(&self, texture: Texture) -> Option<&str> {
        self.world.assets().name(texture)
    }

    fn entity(&self, id: EntityId) -> Result<reflect::Value> {
        Ok(reflect::Value::EntityId(id))
    }

    fn texture(&self, name: &str) -> Result<reflect::Value> {
        self.asset(
            Asset::Texture(name),
            json::Names::texture(self.world, name),
            reflect::Value::Texture(Texture::WHITE),
        )
    }

    fn model_name(&self, model: Model) -> Option<&str> {
        Some(self.world.assets().model_name(model))
    }

    fn model(&self, name: &str) -> Result<reflect::Value> {
        self.asset(
            Asset::Model(name),
            json::Names::model(self.world, name),
            reflect::Value::Model(Model::new(0)),
        )
    }

    fn font_name(&self, font: Font) -> Option<&str> {
        Some(self.world.assets().font_name(font))
    }

    fn font(&self, name: &str) -> Result<reflect::Value> {
        self.asset(
            Asset::Font(name),
            json::Names::font(self.world, name),
            reflect::Value::Font(Font::new(0)),
        )
    }

    fn prefab_name(&self, prefab: Prefab) -> Option<&str> {
        Some(self.world.assets().prefab_name(prefab))
    }

    fn prefab(&self, name: &str) -> Result<reflect::Value> {
        self.asset(
            Asset::Prefab(name),
            json::Names::prefab(self.world, name),
            reflect::Value::Prefab(Prefab::new(0)),
        )
    }
}

/// `given`'s operations, with values read by `world`'s component and field types
/// ([`json::read`] with the edit's names).
///
/// Fails, naming the operation, with:
///
/// - `ecs.bad_id`: an invalid ID for a new entity;
/// - `ecs.no_entity` or `ecs.ambiguous_name`: a name ([`Subject::resolve`]);
/// - `reflect.unknown_type` or `reflect.no_field`: an unregistered component type, or a path to a
///   missing field, listing every one there is ([`World::field_type`]);
/// - what `json::read` fails with, for a value.
pub(super) fn operations(
    world: &World,
    given: Vec<gg_api::Operation>,
) -> Result<Vec<Operation>, Failure> {
    let names = EditNames {
        world,
        missing: None,
    };
    read_operations(world, &names, given)
}

fn read_operations(
    world: &World,
    names: &dyn json::Names,
    given: Vec<gg_api::Operation>,
) -> Result<Vec<Operation>, Failure> {
    let count = given.len();
    let operations = given.into_iter().enumerate().map(|(i, operation)| {
        operation_of(world, names, operation).map_err(|error| {
            let failure = failure(&error);
            if count == 1 {
                return failure;
            }
            Failure::new(
                failure.code,
                format!("operation {}: {}", i + 1, failure.message),
            )
        })
    });
    operations.collect()
}

fn operation_of(
    world: &World,
    names: &dyn json::Names,
    given: gg_api::Operation,
) -> Result<Operation> {
    use gg_api::Operation as Given;

    // `id` resolves an entity as a request names it, by ID or name. `fresh` is the ID a new
    // entity is to have.
    let id = |text: &str| Subject::of(text).resolve(world);
    let fresh = |text: &str| text.parse::<EntityId>();
    let maybe = |text: Option<String>| text.as_deref().map(id).transpose();
    // The type of `component`'s field at `path`. Its errors list every type and field, as an agent
    // picks from them.
    let field = |component: &str, path: &str| world.field_type(component, path);
    let value = |component: &str, path: &str, json: &Value| {
        let ty = field(component, path)?;
        json::read(json, &ty, names)
            .map_err(|error| reflect::within(error, &reflect::join(component, path)))
    };
    Ok(match given {
        Given::Create {
            id: made,
            parent,
            components,
        } => Operation::Create {
            entity: made.as_deref().map(fresh).transpose()?,
            parent: maybe(parent)?,
            components: components
                .iter()
                .map(|(name, json)| Ok((Ident::from(name.clone()), value(name, "", json)?)))
                .collect::<Result<_>>()?,
        },
        Given::Duplicate { id: of, copies } => Operation::Duplicate {
            entity: id(&of)?,
            copies: copies
                .iter()
                .map(|copy| fresh(copy))
                .collect::<Result<_>>()?,
        },
        Given::Delete { id: of } => Operation::Delete { entity: id(&of)? },
        Given::Add {
            id: of,
            component,
            value: given,
        } => Operation::Add {
            entity: id(&of)?,
            value: match given {
                Some(json) => value(&component, "", &json)?,
                None => {
                    // Checked first, so that an unknown type's error lists every type.
                    field(&component, "")?;
                    world.default_of(&component)?
                }
            },
            component: component.into(),
        },
        Given::Remove { id: of, component } => {
            let entity = id(&of)?;
            // Checked here, not as the edit applies, so that its error lists every type.
            field(&component, "")?;
            Operation::Remove {
                entity,
                component: component.into(),
            }
        }
        Given::Set {
            id: of,
            component,
            path,
            value: json,
        } => Operation::Set {
            entity: id(&of)?,
            value: value(&component, &path, &json)?,
            component: component.into(),
            path,
        },
        Given::Reparent {
            id: of,
            parent,
            in_place,
        } => {
            let (entity, parent) = (id(&of)?, maybe(parent)?);
            match in_place {
                true => Operation::ReparentInPlace { entity, parent },
                false => Operation::Reparent { entity, parent },
            }
        }
        Given::Unlink { id: of } => Operation::Unlink { entity: id(&of)? },
        Given::Revert {
            id: of,
            component,
            path,
        } => {
            // Refused like a set of the path, for a missing type or field.
            field(&component, &path)?;
            Operation::Revert {
                entity: id(&of)?,
                component: component.into(),
                path,
            }
        }
    })
}

/// `operations` in words, the way an edit is reported.
pub(super) fn words(operations: &[Operation]) -> Vec<String> {
    operations.iter().map(ToString::to_string).collect()
}
