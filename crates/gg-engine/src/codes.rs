gg_diag::codes! {
    // Actions and their bindings.
    /// A binding an action can't take: of another kind, a button to travel, or an axis's ends alike.
    ACTION_BAD_BINDING = "action.bad_binding";
    /// A player's rebinding of an action's slot that the slot refuses.
    ACTION_CANT_BIND = "action.cant_bind";
    /// A player's binding kept in the settings that no longer binds, so it's skipped.
    ACTION_KEPT_BINDING = "action.kept_binding";
    /// A rebinding names an action that no layer binds, or a slot the action hasn't.
    ACTION_NO_SLOT = "action.no_slot";
    /// A script reads an action that no layer shares, so it reads at rest.
    ACTION_UNKNOWN = "action.unknown";

    // Animation.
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

    // The tool API's server.
    /// The tool API can't accept or serve a connection.
    API_ACCEPT = "api.accept";
    /// `hello` or `prove` came other than as a connection's first two requests.
    API_BAD_REQUEST = "api.bad_request";
    /// `capture` can't write its file.
    API_CAPTURE_FILE = "api.capture_file";
    /// A `capture` has waited long for the view to show what it asked.
    API_CAPTURE_WAITING = "api.capture_waiting";
    /// A call sent again under a key whose answer the game no longer keeps, so it did nothing.
    API_FORGOTTEN = "api.forgotten";
    /// A call names an action that no layer binds.
    API_NO_ACTION = "api.no_action";
    /// A value names a font that the world hasn't.
    API_NO_FONT = "api.no_font";
    /// A value names a model that the world hasn't.
    API_NO_MODEL = "api.no_model";
    /// A value names a prefab that the world hasn't.
    API_NO_PREFAB = "api.no_prefab";
    /// The game can't draw the nonce of `hello`'s challenge.
    API_NO_RANDOM = "api.no_random";
    /// `scene` can't open, save or empty a scene, as the game runs from its package.
    API_NO_SCENE = "api.no_scene";
    /// `stop` can't stop the game, saying why.
    API_NO_STOP = "api.no_stop";
    /// A value names a texture that the world hasn't.
    API_NO_TEXTURE = "api.no_texture";
    /// A capture or pixel asks for what the view doesn't show: no view, no area, or none of it.
    API_NO_VIEW = "api.no_view";
    /// A patch of the game's code can't be loaded or applied.
    API_PATCH = "api.patch";
    /// A capture of paths traced fails, as the GPU has no ray queries.
    API_PATH_TRACED = "api.path_traced";
    /// A call that needs the game to run comes while its window holds it paused.
    API_PAUSED = "api.paused";
    /// A call that needs ticks comes while the game quits.
    API_QUITTING = "api.quitting";
    /// The game restarted in place, dropping the calls that waited on its frames and input.
    API_RESTARTED = "api.restarted";
    /// The session file can't be written again with the run's player.
    API_SESSION = "api.session";
    /// `fit_sound` can't write the sound file it fitted.
    API_SOUND_FILE = "api.sound_file";
    /// The tool API's server can't start: no listener, no session file or no thread.
    API_START = "api.start";
    /// A call that needs ticks comes while the game is stopped.
    API_STOPPED = "api.stopped";
    /// A value nests deeper than a scene's may.
    API_TOO_DEEP = "api.too_deep";
    /// Connections are refused while too many are saying hello.
    API_TOO_MANY_HELLOS = "api.too_many_hellos";
    /// An input aims at a point or an entity that the view doesn't show.
    API_UNSEEN = "api.unseen";
    /// The view can't be published or drawn, or its memory can't be opened.
    API_VIEW = "api.view";

    // Assets: their files, IDs and loading.
    /// A texture's sprite sheet description, or one of its maps, can't be read.
    ASSET_BAD_SHEET = "asset.bad_sheet";
    /// A sprite sheet's cells are 0 pixels on a side, or larger than its image.
    ASSET_BAD_SHEET_CELLS = "asset.bad_sheet_cells";
    /// A font's file can't be read, or doesn't bake.
    ASSET_BAD_FONT = "asset.bad_font";
    /// A model's file can't be read, or isn't glTF the engine reads.
    ASSET_BAD_MODEL = "asset.bad_model";
    /// A music file can't be read or decoded.
    ASSET_BAD_MUSIC = "asset.bad_music";
    /// A prefab's file can't be read or written, or its folder can't be listed.
    ASSET_BAD_PREFAB = "asset.bad_prefab";
    /// A sound's file can't be read, decoded or parsed, or is longer than a fit takes.
    ASSET_BAD_SOUND = "asset.bad_sound";
    /// A texture's image can't be read or decoded.
    ASSET_BAD_TEXTURE = "asset.bad_texture";
    /// An asset's ID is another's this run, so it keeps the one it had, or gets none.
    ASSET_DUPLICATE_ID = "asset.duplicate_id";
    /// A prefab's save would overwrite a file, or an ID file a deleted asset left.
    ASSET_EXISTS = "asset.exists";
    /// A font's glyphs baked: their count, the atlas's size, and how long it took.
    ASSET_FONT_BAKED = "asset.font_baked";
    /// A font loaded, and how long it took.
    ASSET_FONT_LOADED = "asset.font_loaded";
    /// An asset's ID file holds another ID now, which the asset takes at the next run.
    ASSET_ID_CHANGED = "asset.id_changed";
    /// An asset's ID file was written.
    ASSET_ID_WRITTEN = "asset.id_written";
    /// An ID file was renamed to its asset's spelling, which it differed from in case or form.
    ASSET_META_RENAMED = "asset.meta_renamed";
    /// An ID file holds settings that the engine doesn't know, which it ignores.
    ASSET_META_UNKNOWN = "asset.meta_unknown";
    /// A model's file changed in a way that its instances can't take while the run goes on.
    ASSET_MODEL_CHANGED = "asset.model_changed";
    /// A name of a model's image names an image that the model hasn't.
    ASSET_MODEL_IMAGE = "asset.model_image";
    /// A model loaded: its meshes, images, and how long it took.
    ASSET_MODEL_LOADED = "asset.model_loaded";
    /// Music loaded, and how long it took.
    ASSET_MUSIC_LOADED = "asset.music_loaded";
    /// The assets' prints can't be kept, so an asset renamed while no run watches gets a fresh ID.
    ASSET_NO_CACHE = "asset.no_cache";
    /// A name or path that names no font.
    ASSET_NO_FONT = "asset.no_font";
    /// An asset has no ID file, and this run writes none.
    ASSET_NO_ID = "asset.no_id";
    /// A name or path that names no model.
    ASSET_NO_MODEL = "asset.no_model";
    /// A name or path that names no prefab.
    ASSET_NO_PREFAB = "asset.no_prefab";
    /// A name or path that names no sound.
    ASSET_NO_SOUND = "asset.no_sound";
    /// A name or path that names no texture.
    ASSET_NO_TEXTURE = "asset.no_texture";
    /// A lockstep joiner loads an asset that its host hasn't given it.
    ASSET_NOT_GIVEN = "asset.not_given";
    /// An ID file whose asset is gone.
    ASSET_ORPHANED = "asset.orphaned";
    /// A path that leads outside the asset root.
    ASSET_OUTSIDE_ROOT = "asset.outside_root";
    /// A prefab changed, which its instances don't take while the run is recorded or in lockstep.
    ASSET_PREFAB_CHANGED = "asset.prefab_changed";
    /// A prefab loaded, and how long it took.
    ASSET_PREFAB_LOADED = "asset.prefab_loaded";
    /// A prefab saved to its folder isn't added while the run is recorded or in lockstep.
    ASSET_PREFAB_NOT_ADDED = "asset.prefab_not_added";
    /// An asset was renamed or moved, its ID file with it, and keeps its ID.
    ASSET_RENAMED = "asset.renamed";
    /// A sprite sheet's texture changed size, so it draws as it did until the run starts again.
    ASSET_SHEET_RESIZED = "asset.sheet_resized";
    /// A sound loaded, and how long it took.
    ASSET_SOUND_LOADED = "asset.sound_loaded";
    /// A texture that can't be loaded is drawn as a stand-in, as the run follows another.
    ASSET_STAND_IN = "asset.stand_in";
    /// A texture's image decoded, and how long it took.
    ASSET_TEXTURE_DECODED = "asset.texture_decoded";
    /// A texture loaded, and how long it took.
    ASSET_TEXTURE_LOADED = "asset.texture_loaded";
    /// A UI file loaded, and how long it took.
    ASSET_UI_LOADED = "asset.ui_loaded";
    /// An asset's ID that no asset of the game has.
    ASSET_UNKNOWN_ID = "asset.unknown_id";
    /// A shape's name that no shape has.
    ASSET_UNKNOWN_SHAPE = "asset.unknown_shape";
    /// A folder under the asset root can't be scanned, so no asset in it has an ID.
    ASSET_UNLISTED = "asset.unlisted";
    /// A prefab's file or an ID file can't be written.
    ASSET_UNWRITTEN = "asset.unwritten";

    // Audio.
    /// The bus plays its most sounds at once, so a sound is left out.
    AUDIO_FULL = "audio.full";
    /// Music failed as it played, so it stops.
    AUDIO_MUSIC_FAILED = "audio.music_failed";
    /// Music decodes fewer frames than its file says it holds.
    AUDIO_MUSIC_SHORT = "audio.music_short";
    /// A name that no music was added as, so it plays nothing.
    AUDIO_NO_MUSIC = "audio.no_music";
    /// The sound's output can't start, so the run plays no sound.
    AUDIO_NO_OUTPUT = "audio.no_output";
    /// A name that no sound was added as, so it plays nothing.
    AUDIO_NO_SOUND = "audio.no_sound";
    /// The sound listened to can't play.
    AUDIO_NOT_HEARD = "audio.not_heard";
    /// The sound's output opened, and how long it took.
    AUDIO_OPENED = "audio.opened";
    /// The sound's output failed, so it goes on with the default device, or unheard.
    AUDIO_OUTPUT_FAILED = "audio.output_failed";
    /// A recording can't start: no input device, or its stream fails.
    ENGINE_NO_MICROPHONE = "engine.no_microphone";

    // Baking models into sprites, and thumbnails.
    /// A model to bake draws nothing.
    BAKE_EMPTY = "bake.empty";
    /// A bake's or a thumbnail's options are out of range.
    BAKE_OPTIONS = "bake.options";
    /// A model to bake has a skin, which baking doesn't pose.
    BAKE_SKINNED = "bake.skinned";
    /// A model to bake was still streaming after its most frames.
    BAKE_STREAMING = "bake.streaming";
    /// A bake's sheet would be larger than a texture can be.
    BAKE_TOO_BIG = "bake.too_big";
    /// A thumbnail's file can't be read.
    THUMBNAIL_UNREAD = "thumbnail.unread";

    // Cameras, the view and the window.
    /// A camera's projection can't project: a size or an angle out of range.
    CAMERA_BAD_PROJECTION = "camera.bad_projection";
    /// No layer steps the camera rigs, so cameras don't follow or shake.
    CAMERA_UNSTEPPED = "camera.unstepped";
    /// Several cameras are primary, so the view sees through the lowest ID's.
    ENGINE_CAMERA_TIE = "engine.camera_tie";
    /// The cursor can't be grabbed, so it's hidden while raw motion still comes.
    ENGINE_CURSOR_GRAB = "engine.cursor_grab";
    /// The window can't take its icon, so it opens without one.
    ENGINE_ICON = "engine.icon";
    /// The game's pointer image can't be made, so the OS draws the pointer.
    ENGINE_POINTER = "engine.pointer";
    /// egui's window for a group of panels can't open.
    ENGINE_VIEWPORT = "engine.viewport";
    /// egui's deferred viewport doesn't open.
    ENGINE_VIEWPORT_DEFERRED = "engine.viewport_deferred";
    /// The window system can't connect, its event loop fails, or a window can't be made.
    ENGINE_WINDOW = "engine.window";
    /// A window can't take Windows' own frame.
    ENGINE_WINDOW_FRAME = "engine.window_frame";
    /// The world's fog has a field that isn't finite, so the view draws without fog.
    FOG_NOT_FINITE = "fog.not_finite";

    // Cells the world streams.
    /// An entity's Cells has a size that isn't finite and positive.
    CELLS_BAD_SIZE = "cells.bad_size";
    /// A cell came in: its roots, and how long it took.
    CELLS_ENTERED = "cells.entered";
    /// The world holds its most cells, so a folder's further cells don't come in.
    CELLS_FULL = "cells.full";
    /// A cell can't go out, so its streamed roots stay in the world.
    CELLS_HELD = "cells.held";
    /// A cell went out: its roots, and how long it took.
    CELLS_LEFT = "cells.left";
    /// A folder of cells' files can't be listed, so no cell comes in from a file.
    CELLS_LISTING = "cells.listing";
    /// A cell was prepared off the main thread: how long it took, or why it was refused.
    CELLS_PREPARED = "cells.prepared";
    /// A cell's file or text is refused, so the cell doesn't come in.
    CELLS_REFUSED = "cells.refused";
    /// Several entities have Cells, so the world streams by the lowest ID's.
    CELLS_TIE = "cells.tie";
    /// A tick waited for the cells it brings in to be prepared.
    CELLS_WAITED = "cells.waited";

    // The world's entities, components and edits.
    /// A name that several entities have, where one is asked for.
    ECS_AMBIGUOUS_NAME = "ecs.ambiguous_name";
    /// A layer queued deferred edits outside its tick, so they're dropped.
    ECS_DEFERRED_NOT_IN_TICK = "ecs.deferred_not_in_tick";
    /// An entity's ID that another entity has.
    ECS_ID_TAKEN = "ecs.id_taken";
    /// An entity's ID that no living entity has.
    ECS_NO_ENTITY = "ecs.no_entity";
    /// The edits that the authors could undo or redo were dropped.
    EDITS_HISTORY_CLEARED = "edits.history_cleared";
    /// An undo or redo would overwrite what a later edit changed.
    OPS_OVERWRITES = "ops.overwrites";
    /// An undo or redo of an edit made before the scene changed.
    OPS_SCENE_CHANGED = "ops.scene_changed";
    /// What the playing copy took isn't kept in the world as edited.
    PLAY_NOT_KEPT = "play.not_kept";

    // Reflection: components and their fields by name.
    /// A component that the entity hasn't.
    REFLECT_MISSING_COMPONENT = "reflect.missing_component";
    /// A component type's name that another type has.
    REFLECT_NAME_TAKEN = "reflect.name_taken";
    /// A component or field that has no default, where one is needed.
    REFLECT_NO_DEFAULT = "reflect.no_default";
    /// A field that the component or value hasn't.
    REFLECT_NO_FIELD = "reflect.no_field";
    /// A variant that the enum hasn't.
    REFLECT_NO_VARIANT = "reflect.no_variant";
    /// A number out of its field's range, or not finite.
    REFLECT_OUT_OF_RANGE = "reflect.out_of_range";
    /// A component type's name that no type has.
    REFLECT_UNKNOWN_TYPE = "reflect.unknown_type";
    /// A value of another kind than its field holds.
    REFLECT_WRONG_KIND = "reflect.wrong_kind";

    // The engine's run: its arguments, threads, files and supervision.
    /// An argument the run doesn't take, or a value it refuses.
    ENGINE_ARGS = "engine.args";
    /// The thread that watches the asset root can't start.
    ENGINE_ASSET_WATCH = "engine.asset_watch";
    /// An error logged without a code, as the message box that ends a run names it.
    ENGINE_ERROR = "engine.error";
    /// gilrs can't start, so the gamepads it reads are off.
    ENGINE_GAMEPADS = "engine.gamepads";
    /// The thread that watches assets' files can't start.
    ENGINE_HOT_RELOAD = "engine.hot_reload";
    /// A region of the run took past its limit, so the run is taken as hung and ends.
    ENGINE_HUNG = "engine.hung";
    /// Ctrl+C can't be taken, so it ends the process at once.
    ENGINE_INTERRUPT = "engine.interrupt";
    /// The run loaded: how long it took, and its memory then.
    ENGINE_LOADED = "engine.loaded";
    /// The threads that decode images can't start.
    ENGINE_LOADER = "engine.loader";
    /// A model draws without what the engine ignores of it.
    ENGINE_MODEL_IGNORED = "engine.model_ignored";
    /// No window shows a file dialog over it, so it isn't shown.
    ENGINE_NO_DIALOG = "engine.no_dialog";
    /// The sprite map can't make another page.
    ENGINE_NO_MAP_PAGE = "engine.no_map_page";
    /// A message box can't be shown.
    ENGINE_NO_MESSAGE_BOX = "engine.no_message_box";
    /// The run's package isn't there.
    ENGINE_NO_PACKAGE = "engine.no_package";
    /// The run isn't a project's, so it has no manifest, scenes or open scene.
    ENGINE_NO_PROJECT = "engine.no_project";
    /// The run has no asset root to save under.
    ENGINE_NO_ROOT = "engine.no_root";
    /// A frame to capture wasn't, as the run ended first.
    ENGINE_NOT_CAPTURED = "engine.not_captured";
    /// The run didn't end soon after its supervisor's stdin ended, so the process ends.
    ENGINE_ORPHAN_HUNG = "engine.orphan_hung";
    /// The pipeline cache can't be loaded or kept, so pipelines are made anew.
    ENGINE_PIPELINE_CACHE = "engine.pipeline_cache";
    /// A layer's command queued for the world as edited is refused, so it's dropped.
    ENGINE_QUEUE_REFUSED = "engine.queue_refused";
    /// The render thread can't start.
    ENGINE_RENDER_THREAD = "engine.render_thread";
    /// A hung game can't be started again.
    ENGINE_RESTART = "engine.restart";
    /// Gamepads can't shake.
    ENGINE_RUMBLE = "engine.rumble";
    /// What the app keeps, such as its settings or placement, can't be read, written or backed up.
    ENGINE_STATE = "engine.state";
    /// stdin can't be watched, so the run outlives its supervisor.
    ENGINE_SUPERVISED = "engine.supervised";
    /// A text is longer than the most a text draws, so its rest is cut.
    ENGINE_TEXT_TOO_LONG = "engine.text_too_long";
    /// A frame's texts are past their most bytes, so a text is left out.
    ENGINE_TOO_MUCH_TEXT = "engine.too_much_text";
    /// A model's glTF uses what the engine doesn't draw.
    ENGINE_UNSUPPORTED_MODEL = "engine.unsupported_model";
    /// Hangs can't be watched for, so a hung run stays hung.
    ENGINE_UNWATCHED = "engine.unwatched";
    /// Vulkan validation reported problems, so the run fails.
    ENGINE_VALIDATION = "engine.validation";

    // The dock, the front end, and a game's UI.
    /// A dock layout's name that's empty, too long, or holds what a file's name can't.
    DOCK_BAD_LAYOUT_NAME = "dock.bad_layout_name";
    /// A dock layout can't be read, written, listed or deleted.
    ENGINE_DOCK_LAYOUT = "engine.dock_layout";
    /// The front end asked for a scene, but the world's scene hasn't changed to it.
    FRONT_END_SCENE_IGNORED = "front_end.scene_ignored";
    /// The graphics of a first run were timed, and lowered or not.
    FRONT_END_TUNED = "front_end.tuned";
    /// A UI's name that several of its nodes have.
    UI_AMBIGUOUS_NODE = "ui.ambiguous_node";
    /// The OS's clipboard can't be opened, read or written.
    UI_CLIPBOARD = "ui.clipboard";
    /// A UI's node is covered by an open dropdown.
    UI_COVERED = "ui.covered";
    /// A UI's node is disabled, so it can't be pressed.
    UI_DISABLED = "ui.disabled";
    /// A UI's node doesn't show.
    UI_HIDDEN = "ui.hidden";
    /// A UI takes no input, saying why.
    UI_NO_INPUT = "ui.no_input";
    /// A name that no UI was added as.
    UI_NO_UI = "ui.no_ui";
    /// A UI file or theme can't be read, isn't a file, or isn't UTF-8.
    UI_UNREADABLE = "ui.unreadable";

    // Grants of the tool API and of mods.
    /// A capability's name that no capability has.
    GRANT_UNKNOWN = "grant.unknown";

    // Mods.
    /// A mod's manifest, scripts or data are refused, or there are past the most mods.
    MOD_BAD = "mod.bad";
    /// A mod passes its budget of memory or time as it loads.
    MOD_BUDGET = "mod.budget";
    /// A mod's calls in a tick ran past their deadline, so the mod is off.
    MOD_DEADLINE = "mod.deadline";
    /// A mod needs a mod that isn't there, or that's refused.
    MOD_DEPENDENCY = "mod.dependency";
    /// A mod ran as the game last ended badly, so the run starts without it.
    MOD_HELD = "mod.held";
    /// A mod calls what its grant doesn't give it.
    MOD_UNGRANTED = "mod.ungranted";
    /// A mod printed past its most lines in a second of ticks.
    MOD_UNPRINTED = "mod.unprinted";
    /// A mod's folder or file can't be read.
    MOD_UNREADABLE = "mod.unreadable";
    /// A mod is for another game.
    MOD_WRONG_GAME = "mod.wrong_game";

    // Networking: sessions, links and their worlds.
    /// A command that the session doesn't take, or that this peer can't queue.
    NET_BAD_COMMAND = "net.bad_command";
    /// A peer's connection sent a line that isn't one, so it's dropped.
    NET_BAD_LINE = "net.bad_line";
    /// A state from the server that the client can't take.
    NET_BAD_STATE = "net.bad_state";
    /// The run's package can't be digested to name its build.
    NET_BUILD = "net.build";
    /// The run takes part in a session already.
    NET_BUSY = "net.busy";
    /// A cell's file differs between the lockstep peers.
    NET_CELL_FILE = "net.cell_file";
    /// The run's key was read or made, and its session's code printed; or a code that isn't one.
    NET_CODE = "net.code";
    /// The world's copies a lockstep peer keeps reach their budget.
    NET_COPIES_FULL = "net.copies_full";
    /// How often a client corrected to the server's states.
    NET_CORRECTED = "net.corrected";
    /// The lockstep delay a session took: its least, its most, and its waits.
    NET_DELAY = "net.delay";
    /// The peers' worlds parted.
    NET_DESYNC = "net.desync";
    /// The peers' worlds hold the same content, and part in their layout.
    NET_DESYNC_FIELD = "net.desync_field";
    /// The peers' worlds parted, but no copy names where.
    NET_DESYNC_UNNAMED = "net.desync_unnamed";
    /// A link goes direct, past the relay.
    NET_DIRECT = "net.direct";
    /// The session ended before an edit sent through it applied.
    NET_ENDED = "net.ended";
    /// A peer or client sent past the most this peer holds, so it's dropped.
    NET_FLOODED = "net.flooded";
    /// A packet that doesn't open under the link's keys, so it's dropped.
    NET_FORGED = "net.forged";
    /// The run's key can't be kept, or has nowhere to be kept.
    NET_KEY = "net.key";
    /// A server's state came past the ticks a client corrects within.
    NET_LATE_STATE = "net.late_state";
    /// A link can't be made or kept.
    NET_LINK = "net.link";
    /// A peer, server or client was lost.
    NET_LOST = "net.lost";
    /// A mod ran past its deadline in a session, so the run leaves it.
    NET_MOD_DEADLINE = "net.mod_deadline";
    /// A mod of the run is off, so the run can't join a session.
    NET_MOD_OFF = "net.mod_off";
    /// A client's world takes no edit.
    NET_NO_EDIT = "net.no_edit";
    /// The run names no relay for the sessions it starts.
    NET_NO_RELAY = "net.no_relay";
    /// A lockstep joiner's world doesn't change its scene.
    NET_NO_SCENE_CHANGE = "net.no_scene_change";
    /// A client or joiner refused the run that answered as its host.
    NET_NOT_HOST = "net.not_host";
    /// The run is recorded, so it can't join a session.
    NET_RECORDED = "net.recorded";
    /// A handshake was refused.
    NET_REFUSED = "net.refused";
    /// The session's relay is lost, or refuses its registration.
    NET_RELAY = "net.relay";
    /// A link goes through the relay.
    NET_RELAYED = "net.relayed";
    /// The host's world took this peer's place before an edit applied.
    NET_RESYNCED = "net.resynced";
    /// How often a rollback peer rolled back.
    NET_ROLLBACK = "net.rollback";
    /// The peers' scripts differ.
    NET_SCRIPTS_DIFFER = "net.scripts_differ";
    /// What a server sent: its worlds, states and bytes.
    NET_SERVED = "net.served";
    /// A session can't start: no key or code, no thread, or no socket.
    NET_START = "net.start";
    /// A client's state is past its most bytes.
    NET_STATE_TOO_LARGE = "net.state_too_large";
    /// A link's traffic: its bytes sent and taken.
    NET_TRAFFIC = "net.traffic";

    // Packages.
    /// A package's file isn't one this engine reads.
    PACKAGE_BAD = "package.bad";
    /// A package's file can't be read.
    PACKAGE_UNREADABLE = "package.unreadable";
    /// A package's file can't be written.
    PACKAGE_UNWRITTEN = "package.unwritten";

    // Prefabs.
    /// A prefab saved to its folder was added.
    PREFAB_ADDED = "prefab.added";

    // Recording and replay.
    /// A command that a recording can't hold.
    RECORD_BAD_COMMAND = "record.bad_command";
    /// A recording's file can't be created or written.
    RECORD_FILE = "record.file";
    /// A recording's command that the replay can't give its layer.
    REPLAY_BAD_COMMAND = "replay.bad_command";
    /// A cell's file isn't the one the recording names.
    REPLAY_CELL_FILE = "replay.cell_file";
    /// A recording has no `end`, as its run was cut short.
    REPLAY_CUT_SHORT = "replay.cut_short";
    /// A mod ran past its deadline in the run, which a replay can't cut short where it did.
    REPLAY_DEADLINE = "replay.deadline";
    /// A tick's hash isn't the one recorded.
    REPLAY_DIVERGED = "replay.diverged";
    /// A recording's file can't be read.
    REPLAY_FILE = "replay.file";
    /// A recording isn't one the app replays: another format, app or layers.
    REPLAY_FORMAT = "replay.format";
    /// Every hash the replay checked is the one recorded.
    REPLAY_MATCHED = "replay.matched";
    /// A tick to stop after that the recording hasn't.
    REPLAY_NO_TICK = "replay.no_tick";
    /// The run's code was patched, which a replay can't apply.
    REPLAY_PATCHED = "replay.patched";
    /// The world can't be written to stdout.
    REPLAY_STDOUT = "replay.stdout";
    /// A recording's line that doesn't read.
    REPLAY_SYNTAX = "replay.syntax";
    /// A sync test's command that it can't give its layer.
    SYNC_TEST_BAD_COMMAND = "sync_test.bad_command";
    /// A tick run again on a copy of the world left it otherwise.
    SYNC_TEST_DIVERGED = "sync_test.diverged";
    /// Each tick ran again on a copy of the world, and left it alike.
    SYNC_TEST_MATCHED = "sync_test.matched";

    // Scenes and their files.
    /// A scene file's changes applied to the world.
    SCENE_APPLIED = "scene.applied";
    /// A scene's path that isn't one: empty, absolute, or outside the scenes' folders.
    SCENE_BAD_PATH = "scene.bad_path";
    /// A scene's path in another case than its file's.
    SCENE_CASE = "scene.case";
    /// A streamed cell isn't in, so saving would lose what its file holds.
    SCENE_CELL_OUT = "scene.cell_out";
    /// A scene's or cell's file changed on disk since it was read.
    SCENE_CHANGED = "scene.changed";
    /// A scene's entities were put in place of the world's.
    SCENE_ENTERED = "scene.entered";
    /// A scene's file can't be read or written.
    SCENE_FILE = "scene.file";
    /// A saved component refers to an entity that was despawned.
    SCENE_GONE_REFERENCE = "scene.gone_reference";
    /// A scene's file loaded.
    SCENE_LOADED = "scene.loaded";
    /// The open scene was emptied, and is untitled now.
    SCENE_NEW = "scene.new";
    /// No asset root to save the world's cells' files under.
    SCENE_NO_ROOT = "scene.no_root";
    /// A scene's path that no file has.
    SCENE_NOT_FOUND = "scene.not_found";
    /// A layer asked for a scene outside its tick, so it's dropped.
    SCENE_NOT_IN_TICK = "scene.not_in_tick";
    /// No scene file the layers loaded is the one named.
    SCENE_NOT_WATCHED = "scene.not_watched";
    /// A scene's file as last applied no longer loads, so its save applies as it is.
    SCENE_OLD_TEXT = "scene.old_text";
    /// A scene's file opened in place of the open scene.
    SCENE_OPENED = "scene.opened";
    /// A scene's entities took the place of the world's.
    SCENE_REPLACED = "scene.replaced";
    /// The open scene was saved to its file.
    SCENE_SAVED = "scene.saved";
    /// A scene's text that doesn't read.
    SCENE_SYNTAX = "scene.syntax";
    /// The open scene is untitled, so it's saved to a path given.
    SCENE_UNTITLED = "scene.untitled";
    /// A save or open would part a scene file the game loaded, or a host's own, from its world.
    SCENE_WATCHED = "scene.watched";

    // Scripts.
    /// A data file's rows or prototypes are refused.
    DATA_BAD = "data.bad";
    /// A script that's refused: a component or field it declares, or what its chunk returns.
    SCRIPT_BAD = "script.bad";
    /// A script's call with an argument it doesn't take.
    SCRIPT_BAD_ARGUMENT = "script.bad_argument";
    /// A script's call with an option it doesn't take.
    SCRIPT_BAD_OPTION = "script.bad_option";
    /// The scripts' saves can't be read, so the scripts start without them.
    SCRIPT_BAD_SAVES = "script.bad_saves";
    /// A script's error as it runs.
    SCRIPT_ERROR = "script.error";
    /// A component's fields hold another kind now, so they're reset to their defaults.
    SCRIPT_FIELD_RESET = "script.field_reset";
    /// A script's header sets how it compiles, which the engine sets.
    SCRIPT_HEADER = "script.header";
    /// A script does, as its chunk runs, what a script does in its tick.
    SCRIPT_LOADING = "script.loading";
    /// Modules that require each other.
    SCRIPT_MODULE_CYCLE = "script.module_cycle";
    /// The scripts gave past their most names to calls that take one.
    SCRIPT_NAMES = "script.names";
    /// A module that no file is.
    SCRIPT_NO_MODULE = "script.no_module";
    /// No script has stopped, so there's nothing to go on from.
    SCRIPT_NOT_STOPPED = "script.not_stopped";
    /// A script's component type renamed while instances hold it.
    SCRIPT_RENAMED = "script.renamed";
    /// A script's chunk keeps state that no snapshot, reload or peer keeps.
    SCRIPT_STATE = "script.state";
    /// A script started an animation, but no layer steps animation.
    SCRIPT_UNANIMATED = "script.unanimated";
    /// No client attended a script stopped at a breakpoint, so it goes on.
    SCRIPT_UNATTENDED = "script.unattended";
    /// A script's path that no layer loaded.
    SCRIPT_UNKNOWN = "script.unknown";
    /// A script's file can't be read.
    SCRIPT_UNREADABLE = "script.unreadable";
    /// The scripts saved, but this run writes no saves file.
    SCRIPT_UNSAVED = "script.unsaved";
    /// Luau can't start, or can't compile or run a chunk.
    SCRIPT_VM = "script.vm";
    /// The scripts' components and fields would take the world past its room.
    SCRIPT_WORLD_FULL = "script.world_full";

    // Snapshots and saved state.
    /// A saved part of the world that doesn't read.
    SNAPSHOT_BAD = "snapshot.bad";
    /// A snapshot is restored otherwise than it was saved, to match its types as they are.
    SNAPSHOT_CHANGED = "snapshot.changed";
    /// A snapshot's file can't be read or written.
    SNAPSHOT_FILE = "snapshot.file";
    /// A snapshot isn't one this engine reads.
    SNAPSHOT_FORMAT = "snapshot.format";
    /// A snapshot restored hashes otherwise than it did saved.
    SNAPSHOT_HASH = "snapshot.hash";
    /// A snapshot is of other layers than the app's.
    SNAPSHOT_OTHER_LAYERS = "snapshot.other_layers";
    /// A snapshot of a stopped or edited run, restored in a run that plays.
    SNAPSHOT_PLAYS = "snapshot.plays";
    /// A snapshot holds commands queued for a layer the app hasn't, so they're dropped.
    SNAPSHOT_QUEUE_REFUSED = "snapshot.queue_refused";
    /// A snapshot's part past its most bytes.
    SNAPSHOT_TOO_LARGE = "snapshot.too_large";

    // The simulation's modules.
    /// No layer steps navigation, so agents don't move.
    NAVIGATION_UNSTEPPED = "navigation.unstepped";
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
    /// No layer steps physics, so bodies don't move and casts find nothing.
    PHYSICS_UNSTEPPED = "physics.unstepped";
    /// A horde's entity can't spawn its prefab.
    HORDE_SPAWN = "horde.spawn";
    /// A machine's kind or recipe that the mods' data hasn't.
    MACHINE_UNKNOWN = "machine.unknown";
    /// A sand grid's cells' text that doesn't read.
    SAND_BAD_CELLS = "sand.bad_cells";
    /// A sand grid's texture can't be made, so it draws nothing.
    SAND_NO_TEXTURE = "sand.no_texture";
    /// A sand grid's material that none of its materials is.
    SAND_UNKNOWN_MATERIAL = "sand.unknown_material";
    /// An entity's schedule sends it to a place that no entity is named.
    SCHEDULE_NO_PLACE = "schedule.no_place";
    /// An entity's schedule sends it where no path reaches.
    SCHEDULE_UNREACHABLE = "schedule.unreachable";
    /// A tile world's chunk's edits that don't read.
    TILE_WORLD_EDITS = "tile_world.edits";
}
