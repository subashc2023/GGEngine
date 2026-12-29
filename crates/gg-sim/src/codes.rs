gg_diag::codes! {
    // Animation.
    /// A flipbook cuts a baked sheet into another grid than the sheet has.
    ANIMATION_MISCUT = "animation.miscut";
    /// A model's animation player or state plays a clip its model hasn't.
    ANIMATION_NO_CLIP = "animation.no_clip";
    /// A state machine is set or read by a parameter it hasn't.
    ANIMATION_NO_PARAM = "animation.no_param";
    /// A state machine is in, or goes to, a state it hasn't.
    ANIMATION_NO_STATE = "animation.no_state";
    /// A state machine's parameter is set to a value of another kind than it holds.
    ANIMATION_WRONG_PARAM = "animation.wrong_param";
    /// A tween stops, as the field it moves refuses a value.
    TWEEN_FAILED = "tween.failed";

    // Navigation.
    /// A NavMeshVolume's sizes that can't bake a navmesh.
    NAVIGATION_BAD_VOLUME = "navigation.bad_volume";
    /// A NavAgent under a parent isn't moved.
    NAVIGATION_CHILD_AGENT = "navigation.child_agent";
    /// A NavAgent finds no path to its destination.
    NAVIGATION_NO_PATH = "navigation.no_path";
    /// A NavAgent has a destination, but no volume bakes a navmesh.
    NAVIGATION_NO_VOLUME = "navigation.no_volume";
    /// A navmesh would have past its most cells.
    NAVIGATION_TOO_LARGE = "navigation.too_large";
    /// Several navmesh volumes, so the lowest ID's alone bakes.
    NAVIGATION_VOLUMES = "navigation.volumes";

    // Physics.
    /// A body under a parent isn't moved.
    PHYSICS_CHILD_BODY = "physics.child_body";
    /// A joint's body names no entity, or one without a body.
    PHYSICS_JOINT_NO_BODY = "physics.joint_no_body";
    /// A joint's two bodies are one.
    PHYSICS_JOINT_ONE_BODY = "physics.joint_one_body";
    /// Physics' saved state can't be loaded into the world.
    PHYSICS_LOAD = "physics.load";
    /// A mesh collider collides as nothing.
    PHYSICS_NO_SURFACE = "physics.no_surface";
    /// A character controller doesn't move its entity.
    PHYSICS_NOT_CHARACTER = "physics.not_character";
    /// A body's transform or velocity isn't finite.
    PHYSICS_NOT_FINITE = "physics.not_finite";
    /// Physics' state can't be saved.
    PHYSICS_SAVE = "physics.save";

    // The other simulations.
    /// A horde's entity can't spawn its prefab.
    HORDE_SPAWN = "horde.spawn";
    /// A world's items that the mods' data doesn't declare.
    ITEMS_GONE = "items.gone";
    /// A machine's kind or recipe that the mods' data hasn't.
    MACHINE_UNKNOWN = "machine.unknown";
    /// A sand grid's cells' text that doesn't read.
    SAND_BAD_CELLS = "sand.bad_cells";
    /// A sand grid's material that none of its materials is.
    SAND_UNKNOWN_MATERIAL = "sand.unknown_material";
    /// An entity's schedule sends it to a place that no entity is named.
    SCHEDULE_NO_PLACE = "schedule.no_place";
    /// An entity's schedule sends it where no path reaches.
    SCHEDULE_UNREACHABLE = "schedule.unreachable";
    /// A tile world's fields' chunk whose values don't read.
    TILE_FIELDS_CELLS = "tile_fields.cells";
    /// A map's generator changed, but the map holds tiles it didn't make, so it keeps them.
    TILE_GEN_KEPT = "tile_gen.kept";
    /// A tile world's chunk's edits that don't read.
    TILE_WORLD_EDITS = "tile_world.edits";
}
