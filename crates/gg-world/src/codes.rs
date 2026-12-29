gg_diag::codes! {
    // Assets the world names.
    /// A texture's sprite sheet description, or one of its maps, can't be read.
    ASSET_BAD_SHEET = "asset.bad_sheet";
    /// A name or path that names no font.
    ASSET_NO_FONT = "asset.no_font";
    /// A name or path that names no model.
    ASSET_NO_MODEL = "asset.no_model";
    /// A name or path that names no prefab.
    ASSET_NO_PREFAB = "asset.no_prefab";
    /// A name or path that names no texture.
    ASSET_NO_TEXTURE = "asset.no_texture";
    /// A texture that wasn't loaded from a file, so a scene has no name to save it by.
    ASSET_UNNAMED = "asset.unnamed";

    // Cameras.
    /// A camera's projection can't project: a size or an angle out of range.
    CAMERA_BAD_PROJECTION = "camera.bad_projection";

    // The simulation's time.
    /// A time scale of NaN, which changes nothing.
    CLOCK_NAN_TIME_SCALE = "clock.nan_time_scale";

    // The world's entities, components and resources.
    /// A component's field that a delete clears isn't an `Option<Entity>` of its own.
    ECS_BAD_CLEARED = "ecs.bad_cleared";
    /// A component's exclusive field isn't a `bool` of its own.
    ECS_BAD_EXCLUSIVE = "ecs.bad_exclusive";
    /// Text that isn't an entity's ID: 16 lowercase hex digits, not all zero.
    ECS_BAD_ID = "ecs.bad_id";
    /// A deferred edit whose entity is gone, or that the world refuses, so it's skipped.
    ECS_DEFERRED_GONE = "ecs.deferred_gone";
    /// An undo of a create would delete an entity that wasn't made with it.
    ECS_HAS_CHILDREN = "ecs.has_children";
    /// An entity's ID that another entity has.
    ECS_ID_TAKEN = "ecs.id_taken";
    /// An edit of a model's node, which the world spawns under the model's root.
    ECS_MODEL_NODE = "ecs.model_node";
    /// A saved resource's name that another resource's type has.
    ECS_NAME_TAKEN = "ecs.name_taken";
    /// An entity's ID that no living entity has.
    ECS_NO_ENTITY = "ecs.no_entity";
    /// Entities that code attached to a model's node, moved under the root as the node went.
    ECS_NODE_LEFT = "ecs.node_left";
    /// An entity or component that no instance's prefab gives.
    ECS_NO_PREFAB = "ecs.no_prefab";
    /// A parent that would make an entity its own ancestor.
    ECS_PARENT_CYCLE = "ecs.parent_cycle";
    /// A parent that would make the hierarchy deeper than `MAX_HIERARCHY_DEPTH`.
    ECS_PARENT_TOO_DEEP = "ecs.parent_too_deep";
    /// An edit of what an instance's prefab gives, or a link that would change it.
    ECS_PREFAB_ENTITY = "ecs.prefab_entity";
    /// Entities moved out from under one that their instance's prefab no longer gives.
    ECS_PREFAB_LEFT = "ecs.prefab_left";
    /// A link to a prefab whose entities or components the instance lacks.
    ECS_PREFAB_MISSING = "ecs.prefab_missing";
    /// A link to a prefab that gives an entity another parent than it has.
    ECS_PREFAB_PARENT = "ecs.prefab_parent";
    /// Entities of the world's own that an instance took in, because its prefab gives them now.
    ECS_PREFAB_TOOK = "ecs.prefab_took";
    /// A component type registered after the world loaded mods, whose scripts may take its name.
    ECS_REGISTERED_LATE = "ecs.registered_late";
    /// An ID drawn for an entity is taken, so the IDs' stream is reseeded.
    ECS_RESEED = "ecs.reseed";

    // The view's environment.
    /// Several entities have an Environment, so the view renders with the lowest ID's.
    ENVIRONMENT_TIE = "environment.tie";

    // The job system.
    /// The jobs' threads can't start, or a pool started before in the process.
    JOBS_NO_THREADS = "jobs.no_threads";

    // Operations and their log.
    /// An operation applied.
    OPS_APPLIED = "ops.applied";
    /// A duplicate's IDs for its copies are too few, too many, or one given twice.
    OPS_BAD_COPIES = "ops.bad_copies";
    /// An undo or redo is refused, so its edit is dropped from the log.
    OPS_DROPPED = "ops.dropped";
    /// An undo or redo needs an entity that another edit took out and can still bring back.
    OPS_ENTITY_OUT = "ops.entity_out";
    /// An append to an edit is refused and can't be rolled back, so the edit keeps what applied.
    OPS_KEPT = "ops.kept";
    /// An append to an edit after the world moved on from it.
    OPS_LATE_APPEND = "ops.late_append";
    /// An undo or redo of an edit that a restart couldn't keep whole.
    OPS_LOST = "ops.lost";
    /// An inverse of another world's operation, or of one from before the world was restored.
    OPS_OTHER_WORLD = "ops.other_world";
    /// An undo or redo would overwrite what a later edit changed.
    OPS_OVERWRITES = "ops.overwrites";
    /// An operation was redone.
    OPS_REDONE = "ops.redone";
    /// An undo or redo of an edit made before the scene changed.
    OPS_SCENE_CHANGED = "ops.scene_changed";
    /// An operation was undone.
    OPS_UNDONE = "ops.undone";

    // Reflection: components and their fields by name.
    /// A field's default that its field refuses.
    REFLECT_BAD_DEFAULT = "reflect.bad_default";
    /// A declared type's or field's name that isn't an identifier, or is given twice.
    REFLECT_BAD_NAME = "reflect.bad_name";
    /// A field's path that doesn't parse.
    REFLECT_BAD_PATH = "reflect.bad_path";
    /// A component given twice to one entity.
    REFLECT_DUPLICATE_COMPONENT = "reflect.duplicate_component";
    /// A field given twice in one value.
    REFLECT_DUPLICATE_FIELD = "reflect.duplicate_field";
    /// A component that the entity has already.
    REFLECT_HAS_COMPONENT = "reflect.has_component";
    /// A component that the entity hasn't.
    REFLECT_MISSING_COMPONENT = "reflect.missing_component";
    /// A field that a value leaves out, where each is given.
    REFLECT_MISSING_FIELD = "reflect.missing_field";
    /// A component type's name that another type has.
    REFLECT_NAME_TAKEN = "reflect.name_taken";
    /// A component or field that has no default, where one is needed.
    REFLECT_NO_DEFAULT = "reflect.no_default";
    /// A field that the component or value hasn't.
    REFLECT_NO_FIELD = "reflect.no_field";
    /// A variant that the enum hasn't.
    REFLECT_NO_VARIANT = "reflect.no_variant";
    /// A rotation that isn't a unit quaternion.
    REFLECT_NOT_NORMALIZED = "reflect.not_normalized";
    /// A value that reflection keeps but doesn't make or set.
    REFLECT_OPAQUE = "reflect.opaque";
    /// A number out of its field's range, or not finite.
    REFLECT_OUT_OF_RANGE = "reflect.out_of_range";
    /// A component that the world keeps itself, so it isn't set by name.
    REFLECT_READ_ONLY = "reflect.read_only";
    /// A component type's name that no type has.
    REFLECT_UNKNOWN_TYPE = "reflect.unknown_type";
    /// A component type that describes itself as neither a struct nor an enum.
    REFLECT_UNNAMED = "reflect.unnamed";
    /// A value of another kind than its field holds.
    REFLECT_WRONG_KIND = "reflect.wrong_kind";
    /// An array given another count of elements than it holds.
    REFLECT_WRONG_LENGTH = "reflect.wrong_length";

    // Recordings.
    /// A recording's line that doesn't read.
    REPLAY_SYNTAX = "replay.syntax";

    // Scenes and prefabs as text.
    /// A name that a scene can't write: not an ASCII identifier, or one of its words.
    SCENE_BAD_NAME = "scene.bad_name";
    /// An entity's ID that a scene gives twice.
    SCENE_DUPLICATE_ID = "scene.duplicate_id";
    /// A scene's file can't be read or written.
    SCENE_FILE = "scene.file";
    /// A saved component refers to an entity that was despawned.
    SCENE_GONE_REFERENCE = "scene.gone_reference";
    /// A child of a model's node, which scenes don't save.
    SCENE_MODEL_NODE = "scene.model_node";
    /// A saved component refers to an entity that isn't saved with it.
    SCENE_OUTSIDE = "scene.outside";
    /// Prefabs that link each other.
    SCENE_PREFAB_CYCLE = "scene.prefab_cycle";
    /// An instance's root that another instance's prefab gives.
    SCENE_PREFAB_ENTITY = "scene.prefab_entity";
    /// An instance that lacks an entity or component its prefab gives.
    SCENE_PREFAB_MISSING = "scene.prefab_missing";
    /// An entity an instance's prefab gives is under a parent that the scene doesn't save.
    SCENE_PREFAB_PARENT = "scene.prefab_parent";
    /// A prefab that hasn't exactly one root.
    SCENE_PREFAB_ROOTS = "scene.prefab_roots";
    /// A prefab whose root links another prefab.
    SCENE_PREFAB_VARIANT = "scene.prefab_variant";
    /// A scene's text that doesn't read.
    SCENE_SYNTAX = "scene.syntax";
    /// A value that nests deeper than a scene's may.
    SCENE_TOO_DEEP = "scene.too_deep";
    /// A reference to an entity that the scene hasn't.
    SCENE_UNKNOWN_ID = "scene.unknown_id";

    // Snapshots and saved state.
    /// A saved part of the world that doesn't read.
    SNAPSHOT_BAD = "snapshot.bad";
    /// A name that a snapshot can't write: empty, or holding whitespace.
    SNAPSHOT_BAD_NAME = "snapshot.bad_name";
    /// A snapshot is restored otherwise than it was saved, to match its types as they are.
    SNAPSHOT_CHANGED = "snapshot.changed";
    /// A saved value that writes a line break, which would end its line of the snapshot.
    SNAPSHOT_LINE_BREAK = "snapshot.line_break";
    /// An opaque value's saved text that its type doesn't load.
    SNAPSHOT_OPAQUE = "snapshot.opaque";
    /// A snapshot's text or bytes that don't parse.
    SNAPSHOT_SYNTAX = "snapshot.syntax";
    /// A value that nests deeper than a snapshot's may.
    SNAPSHOT_TOO_DEEP = "snapshot.too_deep";
    /// A snapshot's part past its most bytes.
    SNAPSHOT_TOO_LARGE = "snapshot.too_large";
}
