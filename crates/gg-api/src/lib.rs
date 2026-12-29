//! The tool API's protocol: a game's development build serves it, and tools speak it
//! (ARCHITECTURE.md's Agents and tools).
//!
//! Also here: the session file ([`Session`]), the view's shared memory ([`view`]), a [`Client`],
//! the project manifest ([`Project`]), assets' ID files ([`asset`]), the fetch list ([`Fetch`]), a
//! game's source digest ([`build`]), looks ([`Look`]), sheets' descriptions ([`Sheet`]), machine
//! readings ([`system`]) and the Luau API's definitions for editors ([`luau`]). No engine crate is
//! a dependency, so tools and build scripts build without the GPU's toolchain.
//!
//! # Wire
//!
//! Requests and answers are lines of JSON over TCP on the loopback, at most [`MAX_LINE`] bytes
//! each.
//!
//! - A request is `{"id":1,"method":"step","params":{"ticks":2}}`. `params` is left out for none.
//! - Its answer is `{"id":1,"result":...}` or `{"id":1,"error":{"code":...,"message":...}}`
//!   ([`Failure`]). Codes are stable dotted names, such as `ecs.no_entity`. An error that knows
//!   what it's about adds `"about":{...}` ([`About`]), such as `{"entity":"5f3a9c0e12b47d68"}`.
//! - Every other failure an answer or the session file holds is a [`Failure`] too: `types`'
//!   `refused`, `assets`' `problem`, `apply`'s `not_kept` and the session file's `cold`.
//! - The first two requests are `hello` and `prove`, a mutual challenge ([Hello](#hello)).
//! - The session file and `prove`'s answer name the protocol's revision, [`PROTOCOL`].
//! - A request given a `key` ([`Request::key`]) is done once. Sent again with that key, as after
//!   `api.timeout`, it gets the first request's answer. It fails with `api.forgotten` if the game
//!   no longer keeps that answer.
//! - Requests are strict, so an agent's typo is refused, never read as a default. A game refuses a
//!   method its engine doesn't know with `api.unknown_method`. It refuses a field or variant its
//!   engine doesn't know with `api.bad_params`, naming it. A [`Client`] adds both sides' revisions
//!   to such a refusal when they differ.
//! - Answers and the session file are lenient. A reader ignores fields it doesn't know, and takes
//!   a missing field's default, as each such field's docs say for older engines.
//! - [`PROTOCOL`] says which changes take a new revision.
//!
//! # Entities
//!
//! Where a request takes an entity, its value is an ID or a name.
//!
//! These take an entity: `entity`, `get`, `explain`, `observe` on `step` and `input`,
//! `save_prefab`, `entities`' `parent`, `pick`'s `within`,
//! `cast`'s `exclude`, `world_to_screen`'s `entity`, [`InputEvent::Aim`], and the `id` and `parent`
//! of [`Operation`]s.
//!
//! - Text of 16 hex digits is an ID.
//! - Any other text is the `Name` of the one entity that has it. The request fails with
//!   `ecs.no_entity`, naming the text, if no entity has it. It fails with `ecs.ambiguous_name`,
//!   listing their IDs, if several have it.
//!
//! The IDs a request makes (`create`'s `id`, `duplicate`'s `copies`) are only IDs.
//!
//! # Hello
//!
//! A connection opens with a mutual challenge: each side proves it holds the session file's token
//! ([`Session::token`]), and the token never crosses the socket.
//!
//! 1. The client sends `hello` ([`Hello`]) with a fresh nonce of its own.
//! 2. The game answers ([`Challenge`]) with a fresh nonce of its own and the game's proof.
//! 3. The client checks the game's proof. Only if it checks does the client send `prove`
//!    ([`Prove`]) with the client's proof. Otherwise it sends nothing more.
//! 4. The game checks the client's proof and answers [`Welcome`]. It refuses any other proof with
//!    `api.unauthorized` and closes the connection.
//!
//! The wire:
//!
//! - A nonce is 32 bytes from the OS's secure source, as 64 lowercase hex digits ([`nonce`]).
//! - A proof is HMAC-SHA-256 (RFC 2104) keyed by the token's text, as 64 lowercase hex digits
//!   ([`proof`]). Its message is `gg-api <side> <client nonce> <game nonce>`, with `<side>` `game`
//!   for the game's proof and `client` for the client's.
//! - The side keeps one side's proof from serving as the other's. Without it, a client could hand
//!   the game's proof back as its own.
//! - Both nonces are fresh, so no proof serves twice.
//! - Each line is at most [`MAX_HELLO`] bytes, and both must come within the game's deadline of
//!   10 s.
//!
//! The game's proof matters after a crash: the session file outlives the game, and another process
//! may then listen on its port. That process learns neither the token nor any request.
//!
//! A game whose engine predates the challenge refuses `hello` with `api.unauthorized`. The client
//! then fails with `api.old_engine` and never falls back to sending the token. A game refuses a
//! `hello` that gives the token, an older client's, with `api.unauthorized` too.
//!
//! A game also refuses a `hello` with a field its engine doesn't know with `api.unauthorized`, so a
//! client newer than the game fails with `api.old_engine`. It never drops such a field, because a
//! hello's fields, such as its grant, limit the connection.
//!
//! # Methods
//!
//! [`METHOD_TABLE`] holds the methods, in this table's order, with what each does and needs. `-` is
//! none; `needs` is a [grant](#grants)'s capability. Notes follow the table.
//!
//! | method | does | params | result | needs |
//! |---|---|---|---|---|
//! | `hello` | opens a connection | [`Hello`] | [`Challenge`] | - |
//! | `prove` | proves the client holds the token | [`Prove`] | [`Welcome`] | - |
//! | `ping` | answers at once, frames or not | - | [`Pulse`] | - |
//! | `status` | answers the game's state | - | [`Status`] | - |
//! | `pause` | pauses the simulation | - | [`Status`] | `play` |
//! | `resume` | resumes the simulation | - | [`Status`] | `play` |
//! | `play` | plays a copy of the world as edited | - | [`Status`] | `play` |
//! | `stop` | brings back the world as edited | - | [`Status`] | `play` |
//! | `step` | runs ticks, then pauses | [`Step`] | [`Status`] or [`Observed`] | `play` |
//! | `scene` | opens, saves or empties the open scene | [`Scene`] | [`Status`] | `scene` |
//! | `capture` | writes a PNG or reads a pixel | [`Capture`] | [`Captured`] or [`pixel::Sample`] | `view` |
//! | `frames` | captures frames in a row | [`Frames`] | [`Framed`] | `view`, `files` |
//! | `view` | publishes each frame's view | [`View`] | `{}` | `view` |
//! | `input` | hands the layers input | [`Input`] | [`Handed`], [`Status`] or [`Observed`] | `input` |
//! | `press` | clicks a UI's node | [`Press`] | [`Pressed`] | `input` |
//! | `actions` | lists the layers' controls | - | [`ActionList`] | `input` |
//! | `viewport` | sets the view settings clients share | [`ViewportSettings`] | [`ViewportState`] | `view` |
//! | `overlays` | turns debug overlays on and off | [`Overlays`] | [`Overlaid`] | `view` |
//! | `pick` | answers the entity at a pixel | [`Pick`] | [`Picked`] | `view` |
//! | `cast` | casts a ray through a pixel, or a line through a 2D world | [`Cast`] | [`Hit`] | `view` |
//! | `world_to_screen` | finds a point in the view | [`WorldToScreen`] | [`ScreenPoint`] | `view` |
//! | `images` | lists the images a frame makes | - | [`ImageList`] | `view` |
//! | `spectrogram` | draws a sound's spectrogram | [`Spectrogram`] | [`Heard`] | `read`, `files` |
//! | `fit_sound` | fits a sound file to a recording | [`FitSound`] | [`Fitted`] | `read`, `files` |
//! | `refine_sound` | refines a sound file's numbers | [`RefineSound`] | [`Refined`] | `read`, `files` |
//! | `entities` | lists entities | [`Entities`] | [`EntityList`] | `read` |
//! | `entity` | answers an entity whole | [`Entity`] | see notes | `read` |
//! | `get` | reads a component's field | [`Field`] | a value or [`Reading`] | `read` |
//! | `explain` | compares a field with its sources | [`Field`] | [`Explanation`] | `read` |
//! | `types` | describes the component types | [`Describe`] | [`Types`] | `read` |
//! | `hash` | hashes the world | - | [`struct@Hash`] | `read` |
//! | `cells` | answers the world's cells | - | [`CellList`] | `read` |
//! | `assets` | lists the assets | [`Assets`] | [`AssetList`] | `read` |
//! | `ui` | lists the UIs, laid out | - | [`UiList`] | `read` |
//! | `snapshot` | saves the world as a file | [`Snapshot`] | [`Snapshotted`] | `snapshot` |
//! | `patch` | applies a patch of the game's code | [`Patch`] | [`Patched`] | `patch` |
//! | `apply` | applies an edit | [`Apply`] | [`Applied`] | `write` |
//! | `save_prefab` | saves an entity as a prefab | [`SavePrefab`] | [`SavedPrefab`] | `write`, `scene` |
//! | `undo` | undoes an author's last edit | [`Undo`] | [`Edit`] or `null` | `write` |
//! | `redo` | redoes the last edit undone | [`Undo`] | [`Edit`] or `null` | `write` |
//! | `edits` | lists authors' edits | [`Edits`] | [`History`] | `read` |
//! | `logs` | answers the game's log events | [`Logs`] | [`LogEvents`] | `read` |
//! | `system` | answers what the machine is doing | [`system::Ask`] | [`system::Readings`] | `read` |
//! | `note` | logs a client's event | [`Note`] | `{}` | `note` |
//! | `quit` | ends the run | - | `{}` | `quit` |
//! | `debug` | debugs the game's scripts | [`Debug`](struct@Debug) | [`Debugging`] | `debug` |
//!
//! ## Notes
//!
//! - `ping`: answers at once, even while the main thread is busy.
//! - `play`, `stop`: each does nothing in the state it already holds.
//!
//!   `stop` freezes the world as edited until `play`. While stopped, frames run no ticks. Only
//!   edits, scene files' saves and `scene`'s `open` and `new` change the world as edited. `play`
//!   plays a copy in its place, from its ticks.
//!
//!   Authors' edits and scene files' saves while the copy plays apply to both worlds, the copy's
//!   IDs with them. The copy's ticks change only the copy. Stopping the copy restores the world as
//!   edited at its ticks. The world keeps those edits, its scene files as last applied, and the
//!   authors' logs, and `undo` steps back through those logs again. What the copy's ticks made
//!   goes, and the IDs those ticks drew are drawn again. The world as edited refuses edits of what
//!   those ticks made. The game warns `play.not_kept` for each refusal.
//!
//!   Once those ticks change scene, a project's game keeps edits as the new scene's, apart from the
//!   world as edited, and the copy shows them whenever it plays that scene. They stay unsaved
//!   across a stop ([`Status::also_unsaved`]). Such a scene takes no edit of its cells' entities. One
//!   outside the project's scenes folders takes none. Once a lockstep joiner has come, a scene the
//!   ticks change to shows only saved edits. The game warns `scene.as_saved` of others, which a
//!   scene save brings in.
//!
//!   A project's game that can stop starts by playing a copy of the world its layers attached. Any
//!   other game plays from its start, with no world as edited. `stop` stops that game where it is,
//!   and that world is the world as edited from then on. Its ticks change the world `unsaved`
//!   compares, so `unsaved` is true once physics moves a body. Ticks never set
//!   [`Status::edited`].
//!
//!   `stop` fails waiting `step`s with `api.stopped`. `stop` itself fails with `api.no_stop` in a
//!   recorded run or a lockstep peer, because those play from start to end.
//! - `step`: runs ticks, pausing the simulation, and answers after them. Fails with `api.stopped`
//!   while stopped.
//! - `observe` on `step` or a held `input` measures fields in paused local play. Start outside a
//!   menu with no steps or holds pending. A rising edge ends the batch at that tick. The game
//!   releases the controls the request pressed, including on interruption. A change of world,
//!   reload, lost entity or competing command can interrupt sampling (`api.observation_changed`).
//!   The ticks already run stand.
//! - `scene`: opens, saves or empties the open scene. The open scene is the scene file the game
//!   started in or opened since ([`Status::scene`]).
//!
//!   The scene owns the entities its file held as last applied, and clients' creates and
//!   duplicates since. It never owns the game's code's entities. `open` replaces them with a scene
//!   file's entities and watches the file. `new` deletes them, leaving the scene untitled. `save`
//!   writes them to its file or to `path`, which becomes its file. The watch applies nothing for
//!   that write.
//!
//!   In a world of cells, the cells' entities are the scene's too. `save` writes each streamed
//!   root, with what's under it, to its cell's file, for each file that would change. It writes the
//!   rest to the world's file. `new` and `open` delete the cells' entities and empty the cells.
//!   While stopped, cells come in around the viewport's viewpoint, and an edited cell stays in
//!   until saved. A cell's file saved on disk applies to its cell, like the scene's file does.
//!
//!   Each acts on the world as edited. `save` writes it while a copy plays. It also writes each
//!   scene of [`Status::also_unsaved`] to its file, and leaves the open scene's file alone where
//!   only those have unsaved edits. `open` of such a scene opens it as edited, with its authors'
//!   edits to undo, and leaves the others as they are.
//!
//!   `open` and `new` stop the copy first, then play a copy of what they leave. They can't be
//!   undone: every author's edits start afresh, as after a restore.
//!
//!   `path` is absolute or from the asset root ([`Status::scene`]), in a project scene folder,
//!   ending `.ron`. Fails with:
//!   - `engine.no_project`: not a project's game;
//!   - `scene.bad_path`: a path outside the scene folders, `save` of an open scene whose file is
//!     outside them, `save` of a world whose cells' folder isn't inside the asset root, or `save`
//!     of a changed cell whose folder is outside the scene folders;
//!   - `scene.unsaved`: `open` or `new` with unsaved edits of the open scene, unless `discard`;
//!   - `scene.untitled`: `save` of an untitled scene without a path;
//!   - `scene.watched`: a path another scene file the game loaded has;
//!   - `scene.exists`: `save` to a path another file has, unless `replace`;
//!   - `scene.changed`: `save` while the file, or a cell's file it would write, differs from what
//!     the game last applied (an edit to it isn't lost);
//!   - `scene.cell_out`: `save` while a streamed root stands in a cell whose file hasn't come in,
//!     such as a refused cell or one a root just moved to. Its entities would be lost;
//!   - `api.no_scene`: a lockstep peer, and `open` and `new` in a recorded run;
//!   - and the codes loading or saving a scene fails with, such as `scene.file` or
//!     `scene.outside`.
//! - `capture`: writes the view as a PNG once a frame renders it, or its `rect`, scaled down to
//!   `most_side`. Fails with `api.bad_params` for an image name that `viewport` refuses, a `rect`
//!   of no area or a `most_side` of 0. Fails with `api.no_view` for a `rect` with none of the view.
//!   With [`Capture::probe`], answers a [`pixel::Sample`] instead. A pick fails with
//!   `api.view_changed` if the world changes while its ID comes back.
//! - `spectrogram`: decodes a sound's file whole and writes its spectrogram as a PNG, off the main
//!   thread, and answers what it measured ([`SoundFacts`]). With `against`, the PNG shows where the
//!   two sounds differ, and the answer says by how much ([`Compared`]). `sound`, `against` and any
//!   recordings a `.sound` file names are confined to the project's asset root (paths relative to
//!   it, or absolute paths inside it). Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound`, `against`, or a `.sound` recording resolves outside the asset
//!     root;
//!   - `api.bad_params`: a PNG `path` that isn't absolute, a size outside [`MOST_SPECTROGRAM`], or
//!     `seconds` or `hz` not finite, in order and apart, with `hz` above 0;
//!   - `asset.bad_sound`: a file that can't be read, is past 64 MiB, or doesn't decode as a
//!     `.sound` file or as WAV, Ogg Vorbis, FLAC or MP3 (1,000 to 384,000 Hz, at most some 6
//!     minutes at 48 kHz);
//!   - `api.capture_file`: a PNG it can't write.
//! - `fit_sound`: decodes a recording whole, fits it with a sound file of tones and noise, and
//!   writes the file, off the main thread. It answers how near the fit comes ([`Compared`]). Both
//!   `sound` and `path` are confined to the project's asset root. Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound` or `path` resolves outside the asset root;
//!   - `api.bad_params`: a `path` that doesn't end `.sound`, or `tones` and `bands` past
//!     [`MOST_FIT_LAYERS`] together;
//!   - `asset.bad_sound`: a recording that `spectrogram` couldn't read, or one longer than 30 s,
//!     a sound file's longest;
//!   - `api.sound_file`: a sound file it can't write, or one changed since it began, which stays.
//! - `refine_sound`: searches a sound file's numbers for those that bring it nearest a recording,
//!   rendering it up to `tries` times, and writes it, off the main thread. It answers how near it
//!   comes before and after ([`Refined`]). `sound`, `against`, `path` and any `.sound` recordings
//!   are confined to the project's asset root. Fails with:
//!   - `engine.no_root`: the game has no asset root;
//!   - `asset.outside_root`: `sound`, `against`, `path`, or a `.sound` recording resolves outside
//!     the asset root;
//!   - `api.bad_params`: a `sound` or `path` that doesn't end `.sound`, or `tries` of 0 or past
//!     [`MOST_REFINE_TRIES`];
//!   - `asset.bad_sound`: a sound file or recording that `spectrogram` couldn't read;
//!   - `api.sound_file`: a sound file it can't write, or one changed since it began, which stays.
//! - `frames`: captures frames of the view in a row, none skipped. A `frames` asked while another
//!   captures waits. So does a `capture` that shows otherwise. Fails with:
//!   - `api.bad_params`: what `capture` and `viewport` would refuse for its `view_mode` and
//!     viewpoints; a `dir` that isn't an absolute path to a directory; a `count` of 0 or past
//!     [`MOST_FRAMES`]; a `rect` of no area; frames past [`MOST_FRAMES_BYTES`] of pixels;
//!   - `api.no_view`: a frame without a view, without any of the `rect`, or that doesn't render,
//!     as while a window resizes. Such a frame would break the row;
//!   - `api.capture_file`: a PNG it can't write.
//! - `view`: has the game publish each frame's view, from the next frame on, into the memory a
//!   client made with [`view::Reader`]. That memory replaces any before it; `null` stops. Fails
//!   with `api.view` if the memory can't be opened. A run `--embedded` renders at the memory's
//!   size, and runs a frame once the client has taken the last. Another run publishes at its own
//!   size, while it fits.
//! - `input`: hands the game's layers the events in order, like its window would. It hands them as
//!   the frame starts, after each [`InputEvent::Wait`]'s ticks. It fails with:
//!   - `api.bad_params`: a key `code` doesn't name, a stick past 1 from rest, a trigger outside 0
//!     to 1, or waits and `hold` past 10,000 ticks together. `api.stopped`: waits or `hold` while
//!     stopped;
//!   - `api.no_action`, naming the actions: an [`InputEvent::Action`] no layer binds.
//!     `api.bad_params`: its value is of another kind than the action's, or none of its bindings
//!     gives that value. Every action is checked before any event is handed, and read again as
//!     it's handed. An [`ActionKind::Point`] action is handed as an aim, so it needs `view` too;
//!   - the codes `world_to_screen` fails with for an [`InputEvent::Aim`]'s entity or point, or for
//!     an [`ActionKind::Point`] action. `api.unseen`: the view doesn't show its point as it's
//!     handed. Events after it aren't handed, and a `hold` lets go of what the events before it
//!     left down.
//! - `actions`: lists the actions the layers bind, by name, with their bindings and what each
//!   does. It also lists the controls the layers read apart from actions. Each layer's
//!   `Layer::actions` gives them. A client learns the game's controls without reading its code,
//!   and sets actions by name.
//! - `press`: clicks a UI's button or widget at the middle of its visible part, through `input`,
//!   like a player would. A button presses, a toggle flips, a drop-down opens or closes its
//!   options, a text field takes the focus and the caret, and a slider takes its middle value.
//!   Then it runs `ticks` ticks, if given, like a held `input` does. It fails, clicking nothing,
//!   with:
//!   - `ui.no_ui`: no UI of the name `ui` gives;
//!   - `ui.no_node`: no node of the name, in `ui` if given;
//!   - `ui.ambiguous_node`: nodes of the name in several UIs, without `ui`;
//!   - `ui.wrong_kind`: a node that's no button or widget;
//!   - `ui.disabled`: a disabled node;
//!   - `ui.covered`: another control, a scroll bar or a panel in that UI blocks the click;
//!   - `ui.hidden`: a node that doesn't show. The node or a node above it is hidden, or its lists,
//!     its clipping containers or the view's edges hide it;
//!   - `ui.no_input`: a node of a UI that takes no input, or that the last frame didn't draw;
//!   - `api.bad_params`: `ticks` of 0 or past 10,000. `api.stopped`: `ticks` while stopped.
//! - `viewport`: sets parts of the viewport, the view settings clients share. A part holds until a
//!   client changes it or the run ends, and the last setter of a part wins. A part is set as a
//!   frame starts, and that frame draws with it. `{}` or no params answers the viewport as it is.
//!   Fails with `api.bad_params`, saying why, for:
//!   - a viewpoint that isn't finite, whose rotation doesn't normalize, or whose projection can't
//!     project ([`Projection`]);
//!   - an outline with an ID that isn't 16 hex digits, a color that isn't finite, or a width that
//!     isn't finite and positive;
//!   - an image name that's empty or past [`MOST_IMAGE_NAME`] bytes.
//!
//!   Not refused: an outline that outlines nothing, an image name the frame doesn't make.
//! - `pick`: answers the entity the view shows at a pixel as shown, with the viewport's settings.
//!   The answer comes from the frame that reads the pixel, about four frames on. `within` names
//!   an entity by ID or `Name` ([Entities](#entities)): a name fails with `ecs.no_entity` or
//!   `ecs.ambiguous_name`, while an ID of no living entity is treated as none. What the game draws
//!   over the world, such as a crosshair on its canvas, shows on top: `pick` answers `null` there.
//! - `cast`, `world_to_screen`: answer at once, from the viewpoint and view the last frame drew,
//!   like the game's `Context::ray` reads them. `cast` sees the colliders as the last tick left
//!   them. It sees 3D colliders, and 2D ones in the plane z = 0. Both fail with `api.no_view`
//!   before a frame has drawn the view, and in replays. `world_to_screen` fails with
//!   `api.bad_params` for neither or both of `entity` and `point`, or a point that isn't finite.
//! - `images`: lists the images [`ViewMode::Image`] names that the next rendering frame makes. Each
//!   comes by debug name, with what it holds and its size, in the frame's order. They follow the
//!   viewport. With the light drawn or an image shown, they are every pass's images except
//!   antialiasing's. A frame showing an image doesn't make antialiasing's. With a part of shading,
//!   there are none after the view's passes.
//! - `entities`: with `fields`, answers each entity's values of them, as `get` reads one. Fails
//!   with `reflect.unknown_type` for a field's type that no component has. Fails as `get` does for
//!   a path that a listed entity's component lacks, and as `entity` does for a `parent` it can't
//!   find. With `since` equal to the world's current `revision` (and no filters or `fields`),
//!   answers `unchanged: true` with an empty `entities` page; refused with `api.bad_params` beside
//!   any filter or `fields`.
//! - `entity` answers an object with `id`, `name`, `parent`, `children` (with `children_more`
//!   when capped by [`Entity::children`]), `components` (`{"Transform":{...},...}`), `space`
//!   (`{"matrix":[...],"rotation":[...]}`), `touching` and, since protocol 13, an [`Observation`]
//!   in `observation`.
//!   It also has `bounds`, `box` and `instance` where they apply:
//!   - `name`: as [`Listed`] has it. `components`: in their types' registration order;
//!   - `space`: where its `Transform`'s space sits in the world, as the last tick left it. That is
//!     the parent's global transform, as 16 floats column by column, and a rotation, `[x, y, z,
//!     w]`, without the parent's scales. It's the identity for a root. Floats are written like a
//!     value's are;
//!   - `bounds`: a [`Sphere`], `{"center":[x,y,z],"radius":r}`, around what the entity and those
//!     under it draw, as the last tick left them. It covers meshes, sprites and circles. It doesn't
//!     cover text, particles, lines or a mesh of unknown extent. Absent where nothing draws;
//!   - `box`: a [`Box3`], `{"min":[x,y,z],"max":[x,y,z]}`, the box along the world's axes around
//!     the same things. It's closer than `bounds` around a long wall or a scaled sprite;
//!   - `touching` ([`Touching`]): the entities its colliders touched at the last step of physics,
//!     like the game's `World::contacts` has them. A body whose transform or colliders were set
//!     since is tested as its components are now. It also lists those a character hit as it
//!     moved, and a character's ground while it stands still;
//!   - `instance` ([`Instanced`]), for an instance's entity: what differs from its prefab, as a
//!     scene saves it. Reading it parses the prefab's text and changes nothing.
//! - `types`: lists the component types and the descriptions of the types they hold. Values are
//!   read and written by these descriptions, and a client draws and checks values by them, like
//!   the Inspector does. A description changes when a script declaring it reloads with other
//!   fields, or when a rebuilt game describes it otherwise. The revision changes with each, so a
//!   client reads the types again when `entities`' revision moves on. [`Describe`] narrows it to
//!   some types, or leaves the docs out.
//! - `cells`: in a world whose `Cells` cut it into scene files that come in around its streaming
//!   sources (gg-engine's `cells` module), it answers:
//!   - which cells are in, coming, kept, refused or filed;
//!   - the streaming sources, with the viewport's viewpoint among them while stopped;
//!   - which cells `scene`'s `save` would write.
//! - `assets`: answers a page of the textures, models, fonts, prefabs and UIs under the asset root,
//!   with their ID files' IDs ([`asset::Meta`]).
//!
//!   It answers once the game has looked at the root since the request. While frames pause, it
//!   answers at once from its last look. So an asset added or renamed since is listed. A run that
//!   writes ID files (a game on its own, or a lockstep host serving the API) has by then written
//!   each missing ID file. It has moved each ID file a rename left behind to beside its asset's
//!   file, and renamed each misnamed one. The run does the same as it starts and as it watches the
//!   root. An asset's `problem` says what's wrong with its ID file:
//!   - `asset.no_id`: none, in a run that writes none, such as a lockstep joiner. Its host writes
//!     it, like a game on its own does;
//!   - [`asset.bad_meta`]: one that doesn't read. Fix it, or remove it for a fresh one;
//!   - [`asset.meta_case`]: one whose name differs from `<file>.meta` only in case or Unicode form,
//!     in a run that writes no ID files or couldn't rename it. Rename it;
//!   - `asset.duplicate_id`: one holding the ID another asset has this run, as a copy's ID file
//!     does. Or none, while another ID file holds its ID. From the next run, the first asset by
//!     path whose ID file holds the ID has it, as the message says. Another asset goes without an
//!     ID until its ID file is removed, and then a run writes it a fresh one. Remove a copy's ID
//!     file, not the original's;
//!   - `asset.id_changed`: one changed since the run read it. The run keeps its ID until it ends;
//!   - `asset.unwritten`: one the run couldn't write, saying why.
//!
//!   An orphan is an ID file left behind, as by a rename the game couldn't pair with its file, as
//!   one made with an edit: it goes beside its asset, named for it, or is deleted. Fails with
//!   `engine.no_root` in a game with no asset root, and with `asset.unlisted` if the root can't be
//!   listed.
//! - `ui`: lists each UI the layers added (ARCHITECTURE.md's Events and layers), with its nodes
//!   laid out for the view, so a client checks a layout as data. It changes nothing, except that it
//!   lays out again a layout whose tree, texts or view changed since a frame drew it. `press`
//!   clicks a node by name.
//! - `snapshot`: saves the whole world as a file that a run given `--restore` starts from. A
//!   stopped game's file records that it's stopped. A snapshot taken while a copy plays saves the
//!   world as edited too, so a restored run goes on as it was, paused if it was. Fails with
//!   `api.not_ticked` before the first tick of a game playing from its start. That first tick
//!   applies what the layers queued as they started.
//! - `patch`: applies, between ticks, a patch of the game's code that `dx tools hotpatch` built for
//!   its process.
//!
//!   It fails with `api.bad_params` if the table's library, `lib`, isn't an absolute path. It fails
//!   with `api.patch` if:
//!   - the build can't take patches ([`Session::aslr_reference`]);
//!   - the table's reference is past where `main` is (the table isn't for this process);
//!   - the library doesn't load;
//!   - the library isn't a patch of the build, as one exporting no `main` isn't.
//!
//!   With `restart`, the game restarts in place with the patch ([`Patch::restart`]), keeping its
//!   process, window and connections. It fails with `api.restart`, changing nothing, if it can't
//!   restart: the game doesn't name the function that builds it, or the run is recorded,
//!   sync-tested, embedded, a rollback peer, a server or a client ([`Session::cold`]). A lockstep
//!   peer offers the restart as a patch. It restarts before the tick its host picks, like its peer
//!   does, writes the snapshot then, and answers once restarted. A failure once its layers have
//!   ended ends the game and answers `api.restart_failed`; the snapshot holds its world. Requests
//!   waiting on frames or input as it restarts are answered `api.restarted`.
//! - `apply`: applies an edit as the frame starts, between ticks. An edit is [`Operation`]s that
//!   undo and redo together. All or none: it fails with the code of the first operation refused,
//!   such as `ecs.no_entity`, which names it. An edit the playing copy took but the scene as edited
//!   refused answers [`Applied::not_kept`]. Guard a local set with [`Apply::expect`] to refuse
//!   a stale edit before changing either world.
//! - `save_prefab`: saves an entity and its descendants as a new prefab, and links the entity to
//!   it as the client's edit.
//!
//!   The file is `path`, absolute or from the asset root, in a folder [`asset::scan`] reaches,
//!   ending `.prefab`. Without a path, the file goes in `prefabs/` under the root, which it makes.
//!   It's named after the entity's `Name` in at most 64 lowercase letters, digits and `_`, or
//!   `prefab`. Then `-2`, `-3` and so on follow while a file of that name or its ID file is there.
//!   It's written whole, over nothing, with its ID file, like the game writes an asset's.
//!
//!   Each prefab entity's ID is the one the instance rooted at the entity mixes to the entity's
//!   ID. So linking changes no entity's ID, and nothing a scene saves except the link. `undo`
//!   unlinks, and leaves the file. What the file's edits did to the entities meanwhile stays, as
//!   with an unlink. The prefab root's `Transform` is the identity; the instance's own `Transform`
//!   is the entity's. While a copy plays, it saves the entities as the world as edited has them,
//!   where it has the entity, and the link passes through to it. Fails, writing nothing, with:
//!   - `engine.no_root`: no asset root;
//!   - `api.no_scene`: a game run from its package or networked, as `scene`'s `save` does;
//!   - `ecs.no_entity`: an ID or name no living entity has; `ecs.ambiguous_name`: a name several
//!     have;
//!   - `ecs.prefab_entity`: an entity an instance's prefab gives; `scene.prefab_variant`: an
//!     instance's root; `ecs.model_node`: a model's node;
//!   - `ecs.prefab_missing`, `ecs.prefab_parent`: play took an entity or a component from the
//!     subtree, or moved an entity in it, so the playing copy can't link it. `stop` first;
//!   - `asset.outside_root`: a path outside the asset root, whose folder isn't there, or that the
//!     scan skips ([`asset::reached`]), such as one in a folder starting `.`, a `target` or a
//!     top-level `tests`;
//!   - `asset.exists`: a path where a file is, or where the ID file of a deleted file is. Scenes
//!     may name that ID;
//!   - `asset.bad_prefab`: a prefab's text over 16 MiB, which no load reads;
//!   - and the codes saving a scene of the entity fails with, such as `scene.outside` for an
//!     entity that refers outside its subtree.
//! - `undo`, `redo`: `undo` undoes an author's last edit. The author is the client by default, or
//!   the one its name gives: a scene file's path, or `inspector` for the game's own Inspector.
//!   `redo` redoes the last edit it undid. Each answers `null` for none.
//!
//!   An edit the world refuses to undo or redo fails and is dropped, as when an entity it changed
//!   is gone. An edit that would change what another author set since fails and stays
//!   (`ops.overwrites`). `force` puts its values back over the other author's. What the game's
//!   ticks changed refuses nothing.
//!
//!   An edit also fails and stays where it puts back an entity or a component, and another edit
//!   keeps out the entity that goes under or on (`ops.entity_out`). The message says whose edit to
//!   undo or redo first. `force` doesn't change that.
//!
//!   A restart keeps every author's edits, deletions too. What a deletion took comes back matched
//!   to the types as they are, like the world, and `changed` says how it differs. An edit the
//!   restart couldn't keep fails with `ops.lost`, saying why, and is dropped.
//! - `logs`: answers events of the game's JSON log, of the last it keeps: at most 10,000 events and
//!   8 MiB of lines. A `from` given with another run's `run` reads from the oldest kept, so it
//!   misses nothing it can still have. A client following the logs across a restart gives such a
//!   `from`. `code` keeps only the events of a code, by its start, such as `script.`.
//! - `system`: answers what the machine was doing as the game ran: CPU, the busiest other
//!   processes, memory, power, heat and the GPU ([`system`]). A thread of the game's reads them
//!   every second, so the answer is at most about a second old, and comes while frames pause or
//!   hang. Fails with `api.bad_params` for a `last` past [`system::KEPT_READINGS`], and with
//!   `api.no_system` for a game started with `--no-system`, which reads nothing.
//! - `note`: has the game log an event the client gives. Those following its logs learn what the
//!   client knows, as when `gg run` tells of a failed patch or rebuild. Fails with
//!   `api.bad_params` for a code that isn't a stable code's shape (a dotted name such as
//!   `gg.patch_failed`) or is past [`MOST_NOTE_CODE`] bytes; an empty message; or a message or
//!   fields past [`MOST_NOTE`] bytes.
//! - `quit`: ends the run cleanly, like when its window closes. It doesn't ask its layers, which
//!   may keep a window open. Requests the main thread takes after a `quit`, or after a `snapshot`
//!   with `quit`, fail with `api.quitting` and apply nothing.
//! - `debug`: debugs the game's Luau scripts (ARCHITECTURE.md's Game code). A stopped script holds
//!   the main thread inside its tick until a `debug` has it go on. So it holds the frames and the
//!   requests the main thread answers too. Fails with `script.not_stopped` for a continue or a step
//!   while no script has stopped. Fails with `api.bad_params` for an empty path, a line of 0, or a
//!   wait past 10,000.
//!
//! # Threads
//!
//! The main thread answers all requests except `hello`, `prove`, `ping`, `logs`, `system`, `note`
//! and `debug`.
//!
//! - It answers them as a frame starts: those that came before that frame then, and the rest as
//!   the next frame starts.
//! - The run's first frame answers none. They wait for the second, after the layers' first update
//!   and UI.
//! - While the window is minimized and no frames are drawn, it answers all the same. Requests that
//!   need frames fail with `api.paused` then: `step`, `capture`, `frames`, `pick`, `images`, and an
//!   `input` or `press` that runs ticks. That holds in a networked session too, whose ticks go on.
//! - Requests wait while a file dialog or Windows' window menu holds the main thread, or while a
//!   script has stopped.
//!
//! The connection's own thread answers `hello`, `prove`, `ping`, `logs`, `system`, `note` and
//! `debug` as it reads them. So a `logs` or `debug` that waits holds up the connection's later
//! requests. Follow the logs, or wait for a script, on a connection of its own. At most
//! [`MOST_IN_FLIGHT`] requests are in flight, so a `ping` behind that many requests waiting for
//! the main thread waits too.
//!
//! # Grants
//!
//! A connection is kept to what its `hello` grants ([`Hello::grant`]). A `hello` without a grant
//! grants every capability. A request beyond the grant fails with `api.ungranted`, naming the
//! capability. The grant is checked before a kept answer ([`Request::key`]) is looked up. Besides
//! the table's `needs`:
//!
//! - `get` and `explain` need `read` of the component. So does each field of an [`Observe`]
//!   and a set guarded by [`Expected`]. `apply` needs `write` of the type each `set`,
//!   `add`, `remove` and `revert` names, and `write` of the whole world for any other operation;
//! - [`Apply::preview`] and [`Apply::if_revision`] also need `read` of the world for implicit writes;
//! - [`Observation::frame`] appears only on reads with `view`;
//! - naming an entity by `Name` instead of its 16-hex-digit ID (in `get`, `explain`, `observe`,
//!   `apply`, `pick`'s
//!   `within`, `cast`'s `exclude`, or `save_prefab`) needs `read` of `Name` too;
//! - `pick` and `cast` name their entity only with `read` of `Name` too. `world_to_screen` of an
//!   entity needs `read` too. An `input` with an aim or an [`ActionKind::Point`] action needs
//!   `view` too, and `read` for an entity's aim;
//! - an `input` with waits or a hold, or a `press` with `ticks`, needs `play` too;
//! - a `capture` or `snapshot` given a path needs `files` too. A `snapshot` with `quit` or
//!   `prepare` needs `quit` too.
//!
//! # Values
//!
//! Values are JSON, by kind:
//!
//! - a number, a string, a `bool`: as is;
//! - a vector or a quaternion: an array of numbers, `[x, y, z, w]` for a quaternion;
//! - a float that isn't finite: the string `inf`, `-inf` or `NaN`;
//! - an entity: its ID, a string of 16 hex digits, or `null` if it isn't alive;
//! - a texture: its asset ID where its file has one, such as `5f3c9a1e07b2d846`. A model's image
//!   is the model's ID and its place, such as `5f3c9a1e07b2d846#0`. Otherwise it's its path, such
//!   as `assets/logo.png`, or `null` for none. A model, a font or a prefab likewise;
//! - an option: `null` or its value. A list: an array;
//! - a struct: an object of its fields in order. A tuple struct's fields are named `0`, `1` and so
//!   on;
//! - an enum's variant: its name as a string. A variant with fields is an object of one key, its
//!   name, holding an object of the fields;
//! - what reflection doesn't read, such as a `MeshDraw`: the string `(opaque)`.
//!
//! A value given, such as an operation's, is read the same way. It's read by the type of the field
//! it goes in, as a component's description gives it. A given value also takes:
//!
//! - an integer where a float goes;
//! - a texture, a model, a font or a prefab by name or by a path to its file. The game loads it
//!   from under its asset root if it hasn't. A model's image loads with its model;
//! - an entity by a living one's ID, or `null` for none;
//! - a struct or a variant's fields missing a field. The missing field takes its default, as in a
//!   scene.
//!
//! A tuple struct or variant of one field also takes that field's value bare, as
//! `"Name": "Hero"` for `{"0": "Hero"}`. An object given for one is its field's value, unless it's
//! empty or has the key `0`. What's opaque is kept as it is, or made as the type's own is, as an
//! `(opaque)` that a create or an add gives says.
//!
//! [`asset.bad_meta`]: codes::ASSET_BAD_META
//! [`asset.meta_case`]: codes::ASSET_META_CASE

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

pub mod asset;
pub mod build;
mod client;
/// The codes of gg-api's failures, of the protocol's that tools match on, and of the events tools
/// read from development builds.
pub mod codes;
mod debug;
mod drawn;
pub mod events;
pub mod fetch;
mod input;
mod look;
pub mod luau;
pub mod pfm;
pub mod pixel;
pub mod private;
pub mod project;
mod run;
mod sheet;
mod sound;
pub mod system;
pub mod view;
mod viewport;
mod wire;
mod world;

pub use client::*;
pub use debug::*;
pub use drawn::*;
pub use fetch::Fetch;
pub use gg_diag::About;
pub use input::*;
pub use look::{Hex, Ink, Lamp, Look, Studio};
pub use project::{Project, UNBUILT, is_folder_name, is_windows_device};
pub use run::*;
pub use sheet::{ClipCells, Packed, Sheet, SheetClip};
pub use sound::*;
pub use viewport::*;
pub use wire::*;
pub use world::*;

/// The glTF 2.0 extensions the engine's model reader understands.
///
/// Covers unlit materials, punctual lights, emission above 1, specular-glossiness materials,
/// specular and transmission factors, IOR, glass volume, clearcoats, sheens, diffuse transmission,
/// and DDS textures. Both `gg-engine`'s glTF loader and `gg-art`'s model lint share this list.
pub const GLTF_READ_EXTENSIONS: [&str; 12] = [
    "KHR_materials_unlit",
    "KHR_lights_punctual",
    "KHR_materials_emissive_strength",
    "KHR_materials_pbrSpecularGlossiness",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_ior",
    "KHR_materials_volume",
    "KHR_materials_clearcoat",
    "KHR_materials_sheen",
    "KHR_materials_diffuse_transmission",
    "MSFT_texture_dds",
];

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, BufReader, Cursor, Write};
    use std::net::TcpListener;
    use std::num::NonZeroU32;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::wire::revisions;

    #[test]
    fn a_session_file_is_named_as_its_apps_log_is() {
        assert_eq!(Session::file_name("Sandbox", 42), "sandbox-42.json");
        assert_eq!(Session::file_name("My Game 2", 7), "my-game-2-7.json");
    }

    #[test]
    fn sessions_list_their_files_but_those_that_arent_ones() {
        let dir = std::env::temp_dir().join(format!("gg-api-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let session = |pid| Session {
            app: "Sandbox".to_owned(),
            pid,
            address: "127.0.0.1:4000".parse().unwrap(),
            token: "t".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0x7ff6_1234_5678,
            player: None,
            project: Some(PathBuf::from("games/shards/project.ron")),
            protocol: Some(PROTOCOL),
            hot: false,
            cold: None,
        };
        for pid in [2, 1] {
            let text = serde_json::to_string(&session(pid)).unwrap();
            fs::write(dir.join(Session::file_name("Sandbox", pid)), text).unwrap();
        }
        // Being written, beside its own; and something else.
        let whole = serde_json::to_string(&session(3)).unwrap();
        fs::write(dir.join("sandbox-3.json.tmp"), whole).unwrap();
        fs::write(dir.join("sandbox-4.json"), "{\"app\":").unwrap();
        // Of an engine older than projects and the protocol's revisions.
        let mut older = serde_json::to_value(session(5)).unwrap();
        older.as_object_mut().unwrap().remove("project");
        older.as_object_mut().unwrap().remove("protocol");
        fs::write(dir.join("sandbox-5.json"), older.to_string()).unwrap();
        let listed = Session::list(&dir);
        let pids: Vec<_> = listed.iter().map(|(_, session)| session.pid).collect();
        assert_eq!(pids, [1, 2, 5]);
        assert_eq!(listed[0].1, session(1));
        assert_eq!((&listed[2].1.project, listed[2].1.protocol), (&None, None));
        assert!(Session::list(&dir.join("none")).is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Operations are one-key objects, with defaults left out. A reparent names its parent, `null`
    /// for a root.
    #[test]
    fn operations_read_as_their_docs_say() {
        let read = |json: &str| serde_json::from_str::<Operation>(json);
        let set = read(r#"{"set": {"id": "a", "component": "Spin", "value": 2}}"#).unwrap();
        let expected = Operation::Set {
            id: "a".to_owned(),
            component: "Spin".to_owned(),
            path: String::new(),
            value: serde_json::json!(2),
        };
        assert_eq!(set, expected);
        let root = read(r#"{"reparent": {"id": "a", "parent": null}}"#).unwrap();
        let expected = Operation::Reparent {
            id: "a".to_owned(),
            parent: None,
            in_place: false,
        };
        assert_eq!(root, expected);
        assert_eq!(
            serde_json::to_value(root).unwrap(),
            json!({"reparent": {"id": "a", "parent": null}})
        );
        let json = r#"{"reparent": {"id": "a", "parent": "b", "in_place": true}}"#;
        let expected = Operation::Reparent {
            id: "a".to_owned(),
            parent: Some("b".to_owned()),
            in_place: true,
        };
        assert_eq!(read(json).unwrap(), expected);
        let kept = serde_json::to_value(&expected).unwrap();
        assert_eq!(kept["reparent"]["in_place"], true);
        let moved = serde_json::to_value(Operation::Reparent {
            id: "a".to_owned(),
            parent: Some("b".to_owned()),
            in_place: false,
        });
        assert_eq!(
            moved.unwrap(),
            json!({"reparent": {"id": "a", "parent": "b"}})
        );
        let revert = read(r#"{"revert": {"id": "a", "component": "Sprite"}}"#).unwrap();
        let expected = Operation::Revert {
            id: "a".to_owned(),
            component: "Sprite".to_owned(),
            path: String::new(),
        };
        assert_eq!(revert, expected);
        let unlink = read(r#"{"unlink": {"id": "a"}}"#).unwrap();
        assert_eq!(unlink, Operation::Unlink { id: "a".to_owned() });
        for refused in [
            r#"{"reparent": {"id": "a"}}"#,
            r#"{"set": {"id": "a", "component": "Spin", "value": 2, "extra": 1}}"#,
            r#"{"delete": {"id": "a"}, "remove": {"id": "a", "component": "Spin"}}"#,
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
    }

    /// A `null` default is a default, unlike none. Bounds keep integers apart from floats, a
    /// `u64`'s widest too.
    #[test]
    fn types_read_as_their_docs_say() {
        let json = r#"{"name": "Spin", "shape": {"struct": {"tuple": false, "fields": [
            {"name": "speed", "type": "f32", "min": {"float": -0.5}, "show": "degrees"},
            {"name": "count", "type": {"int": {"bits": 64, "signed": false}},
             "max": {"int": 18446744073709551615}},
            {"name": "target", "type": {"option": "entity"}, "default": null},
            {"name": "grid", "type": {"array": [{"named": "Cell"}, 4]}}]}}}"#;
        let info: TypeInfo = serde_json::from_str(json).unwrap();
        let Shape::Struct { fields, tuple } = &info.shape else {
            panic!("a struct: {info:?}");
        };
        assert!(!tuple);
        assert_eq!(fields[0].min, Some(Bound::Float(-0.5)));
        assert_eq!(fields[0].show, Show::Degrees);
        assert_eq!(fields[0].default, None);
        assert_eq!(fields[1].max, Some(Bound::Int(u64::MAX.into())));
        assert_eq!(fields[2].ty, Type::Option(Box::new(Type::Entity)));
        assert_eq!(fields[2].default, Some(Value::Null));
        let cell = Box::new(Type::Named("Cell".to_owned()));
        assert_eq!(fields[3].ty, Type::Array(cell, 4));
        let back: TypeInfo = serde_json::from_str(&serde_json::to_string(&info).unwrap()).unwrap();
        assert_eq!(back, info);
    }

    /// `logs` takes only what its docs say, defaulting the rest. Its answer keeps each event as the
    /// log wrote it.
    #[test]
    fn logs_read_as_their_docs_say_and_answer_events_as_written() {
        let logs: Logs = serde_json::from_str(r#"{"from": 3, "run": 7}"#).unwrap();
        assert_eq!((logs.from, logs.run, logs.last), (Some(3), Some(7), None));
        assert_eq!((logs.level, logs.wait_ms), (None, 0));
        assert!(serde_json::from_str::<Logs>(r#"{"form": 3}"#).is_err());
        let event = r#"{"timestamp":"t","level":"WARN","code":"asset.missing","message":"m"}"#;
        let answer = format!(r#"{{"run":7,"next":4,"end":4,"missed":0,"events":[{event}]}}"#);
        let read: LogEvents = serde_json::from_str(&answer).unwrap();
        assert_eq!((read.run, read.next, read.end, read.missed), (7, 4, 4, 0));
        assert_eq!(read.events.len(), 1);
        assert_eq!(read.events[0].get(), event);
    }

    /// A node leaves out what it doesn't have, and reads back whole either way.
    #[test]
    fn uis_round_trip_through_json() {
        let data = json!({
            "gold": 12, "over": false, "title": "SHOP", "tint": [1.0, 0.5, 0.25, 1.0],
            "slots": [{"key": 7, "icon": "ui/sword.png"}, {"key": "cape", "icon": ""}],
        });
        let plain = json!({
            "name": null, "kind": "column", "parent": null, "rect": [0.0, 0.0, 320.0, 200.0],
            "pixels": [0.0, 0.0, 640.0, 400.0], "visible": true,
        });
        let slot = json!({
            "name": "slot:7", "kind": "toggle", "parent": 0, "key": "7", "style": "hud.slot",
            "component": "Slot", "rect": [24.0, 24.0, 72.0, 72.0],
            "pixels": [48.0, 48.0, 144.0, 144.0], "visible": true, "text": "Sword",
            "value": {"on": true}, "focused": true, "states": ["focus", "on", "low"],
            "opacity": 0.5, "offset": [14.0, 0.0],
        });
        let listed = json!({"view": [2560, 1440], "uis": [{
            "name": "hud", "asset": "5f3c9a1e07b2d846", "path": "ui/hud.ui",
            "theme": "ui/night.theme", "drawn": true, "showing": true, "runs": 9, "input": true,
            "focus": "slot:7", "data": data, "nodes": [plain, slot],
        }]});
        let read: UiList = serde_json::from_value(listed.clone()).unwrap();
        let ui = &read.uis[0];
        assert_eq!((ui.theme.as_deref(), ui.runs), (Some("ui/night.theme"), 9));
        assert_eq!(ui.data["slots"][0]["key"], 7);
        let [plain, slot] = &ui.nodes[..] else {
            panic!("two nodes: {:?}", ui.nodes);
        };
        assert_eq!((plain.opacity, plain.states.len()), (1.0, 0));
        assert_eq!(
            (&plain.key, &plain.style, &plain.component),
            (&None, &None, &None)
        );
        assert_eq!((slot.kind, slot.opacity), (UiKind::Toggle, 0.5));
        assert_eq!(slot.states, ["focus", "on", "low"]);
        assert_eq!(serde_json::to_value(&read).unwrap(), listed);
        // The old format's kinds are gone.
        for gone in ["panel", "list"] {
            assert!(
                serde_json::from_value::<UiKind>(json!(gone)).is_err(),
                "{gone}"
            );
        }
    }

    #[test]
    fn what_a_press_gave_round_trips_through_json() {
        let answered = json!({
            "ui": "settings", "node": "row:quality", "at": [960.0, 540.0], "ticks": 7, "events": [
                {"ui": "settings", "kind": "focused", "node": "row:quality"},
                {"ui": "settings", "kind": "stepped", "node": "row:quality", "by": 1},
                {"ui": "settings", "kind": "changed", "node": "sound", "value": {"on": true}},
                {"ui": "settings", "kind": "next", "by": -1},
                {"ui": "settings", "kind": "alt"},
                {"ui": "settings", "kind": "back"},
            ],
        });
        let read: Pressed = serde_json::from_value(answered.clone()).unwrap();
        let [_, stepped, changed, ..] = &read.events[..] else {
            panic!("six events: {:?}", read.events);
        };
        assert_eq!((stepped.kind, stepped.by), (UiEventKind::Stepped, Some(1)));
        assert_eq!(changed.value, Some(UiValue::On(true)));
        assert_eq!(serde_json::to_value(&read).unwrap(), answered);
    }

    #[test]
    fn input_events_read_as_their_docs_say() {
        let json = r#"{"events": [{"key": {"key": "KeyW", "pressed": true}}, "cursor_left",
            {"button": {"button": {"other": 9}, "pressed": false}}, {"scroll": {"lines": [0, 1]}},
            {"cursor": [1.5, 2]}, {"text": "a"}, {"focused": false}, {"motion": [3, -4.5]},
            {"wait": 12}, {"aim": "Enemy 1"}, {"aim": [1, 2.5, -3]},
            {"pad_button": {"button": "dpad_up", "pressed": true}},
            {"pad_stick": {"pad": 1, "stick": "right", "value": [0.5, -1]}},
            {"pad_trigger": {"trigger": "left", "value": 0.25}},
            {"action": {"name": "Jump"}}, {"action": {"name": "Run", "value": -1}},
            {"action": {"name": "Move", "value": [0.5, 1]}}]}"#;
        let input: Input = serde_json::from_str(json).unwrap();
        let expected = [
            InputEvent::Key {
                key: "KeyW".to_owned(),
                pressed: true,
                repeat: false,
            },
            InputEvent::CursorLeft,
            InputEvent::Button {
                button: Button::Other(9),
                pressed: false,
            },
            InputEvent::Scroll(Scroll::Lines([0.0, 1.0])),
            InputEvent::Cursor([1.5, 2.0]),
            InputEvent::Text("a".to_owned()),
            InputEvent::Focused(false),
            InputEvent::Motion([3.0, -4.5]),
            InputEvent::Wait(12),
            InputEvent::Aim(Aimed::Entity("Enemy 1".to_owned())),
            InputEvent::Aim(Aimed::Point([1.0, 2.5, -3.0])),
            InputEvent::PadButton {
                pad: 0,
                button: PadButton::DPadUp,
                pressed: true,
            },
            InputEvent::PadStick {
                pad: 1,
                stick: Stick::Right,
                value: [0.5, -1.0],
            },
            InputEvent::PadTrigger {
                pad: 0,
                trigger: Trigger::Left,
                value: 0.25,
            },
            InputEvent::Action {
                name: "Jump".to_owned(),
                value: None,
            },
            InputEvent::Action {
                name: "Run".to_owned(),
                value: Some(ActionValue::Axis(-1.0)),
            },
            InputEvent::Action {
                name: "Move".to_owned(),
                value: Some(ActionValue::Axis2([0.5, 1.0])),
            },
        ];
        assert_eq!(input.events, expected);
        for refused in [
            r#"{"events": [{"key": {"key": "KeyW", "pressed": true, "held": true}}]}"#,
            r#"{"events": [{"wait": -1}]}"#,
            r#"{"events": [{"aim": 3}]}"#,
            r#"{"events": [{"aim": [1, 2]}]}"#,
            r#"{"events": [{"pad_button": {"button": "d_pad_up", "pressed": true}}]}"#,
            r#"{"events": [{"action": {"name": "Run", "value": [1, 0, 0]}}]}"#,
            r#"{"events": [{"action": {"name": "Run", "held": true}}]}"#,
        ] {
            assert!(serde_json::from_str::<Input>(refused).is_err(), "{refused}");
        }
        // A value of another shape says what a value is, not serde's variants.
        let fast = r#"{"events": [{"action": {"name": "Run", "value": "fast"}}]}"#;
        let error = serde_json::from_str::<Input>(fast).unwrap_err().to_string();
        assert!(
            error.starts_with("an action's `value`: a number"),
            "{error}"
        );
    }

    /// A binding's sources are written as `input` names them.
    #[test]
    fn sources_are_written_as_input_names_them() {
        let sources = [
            Source::Key("Space".to_owned()),
            Source::Button(Button::Left),
            Source::PadButton(PadButton::South),
            Source::PadStick(Stick::Left, Direction::Up),
            Source::PadTrigger(Trigger::Right),
            Source::Unbound,
        ];
        let written = serde_json::to_string(&sources).unwrap();
        let expected = r#"[{"key":"Space"},{"button":"left"},{"pad_button":"south"},{"pad_stick":["left","up"]},{"pad_trigger":"right"},"unbound"]"#;
        assert_eq!(written, expected);
    }

    /// A control is written as `input` names what it reads, and a list without controls or an
    /// action's `does` still reads.
    #[test]
    fn controls_read_as_input_names_them() {
        let reads = [
            Reads::Source(Source::Button(Button::Left)),
            Reads::Pointer(Pointer::Motion),
            Reads::Pointer(Pointer::Scroll),
            Reads::Pointer(Pointer::Cursor),
        ];
        let written = serde_json::to_string(&reads).unwrap();
        let expected = r#"[{"button":"left"},"motion","scroll","cursor"]"#;
        assert_eq!(written, expected);
        assert_eq!(serde_json::from_str::<Vec<Reads>>(&written).unwrap(), reads);
        let error = serde_json::from_str::<Reads>(r#""wheel""#).unwrap_err();
        assert!(error.to_string().starts_with("a source, as"), "{error}");
        let old = r#"{"actions": [{"name": "Jump", "layer": "Game", "kind": "button",
            "bindings": [[{"key": "Space"}]]}]}"#;
        let list: ActionList = serde_json::from_str(old).unwrap();
        assert_eq!(
            (list.actions[0].does.as_ref(), list.controls.len()),
            (None, 0)
        );
    }

    /// A part left out is kept, `null` gives it back to the game, and a value sets it. A projection
    /// is written like reflection writes a camera's.
    #[test]
    fn viewport_settings_read_as_their_docs_say() {
        let json = r#"{"viewpoint": {"position": [1000000.3, 1, 2.5], "rotation": [0, 0, 0, 1],
            "projection": {"Perspective": {"fov": 1.0, "near": 0.01}}}, "outline": null,
            "grid": "xz"}"#;
        let settings: ViewportSettings = serde_json::from_str(json).unwrap();
        let viewpoint = Viewpoint {
            position: [1_000_000.3, 1.0, 2.5],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.01,
            },
        };
        let expected = ViewportSettings {
            viewpoint: Some(Some(viewpoint)),
            outline: Some(None),
            grid: Some(Some(Plane::Xz)),
            colliders: None,
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
        };
        assert_eq!(settings, expected);
        let written = serde_json::to_value(&settings).unwrap();
        assert_eq!(written.get("outline"), Some(&Value::Null), "given back");
        assert_eq!(written.get("colliders"), None, "kept");
        let capped: ViewportSettings = serde_json::from_str(r#"{"max_fps": 30}"#).unwrap();
        assert_eq!(capped.max_fps, Some(NonZeroU32::new(30)));
        let uncapped: ViewportSettings = serde_json::from_str(r#"{"max_fps": null}"#).unwrap();
        assert_eq!(uncapped.max_fps, Some(None), "given back");
        let scaled: ViewportSettings = serde_json::from_str(r#"{"render_scale": 0.5}"#).unwrap();
        assert_eq!(scaled.render_scale, Some(Some(0.5)));
        let own: ViewportSettings = serde_json::from_str(r#"{"render_scale": null}"#).unwrap();
        assert_eq!(own.render_scale, Some(None), "given back");
        let text = serde_json::to_string(&own).unwrap();
        assert_eq!(text, r#"{"render_scale":null}"#);
        let text = serde_json::to_string(&scaled).unwrap();
        assert_eq!(text, r#"{"render_scale":0.5}"#);
        assert_eq!(
            serde_json::from_value::<ViewportSettings>(written).unwrap(),
            settings
        );
        assert_eq!(
            serde_json::from_str::<ViewportSettings>("{}").unwrap(),
            ViewportSettings::default()
        );
        let orthographic = Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        };
        assert_eq!(
            serde_json::to_string(&orthographic).unwrap(),
            r#"{"Orthographic":{"height":2.0,"near":-1.0,"far":1.0}}"#
        );
        let set = r#"{"outline": {"ids": ["2b7e151628aed2a6", "0123456789abcdef"],
            "color": [1, 0.5, 0, 1], "width": 2}, "colliders": false}"#;
        let settings: ViewportSettings = serde_json::from_str(set).unwrap();
        let outline = Outline {
            ids: vec!["2b7e151628aed2a6".to_owned(), "0123456789abcdef".to_owned()],
            color: [1.0, 0.5, 0.0, 1.0],
            width: 2.0,
        };
        assert_eq!(settings.outline, Some(Some(outline.clone())));
        let written = serde_json::to_value(&outline).unwrap();
        assert_eq!(
            written["ids"],
            serde_json::json!(["2b7e151628aed2a6", "0123456789abcdef"])
        );
        let empty = r#"{"outline": {"ids": [], "color": [1, 0, 0, 1], "width": 1}}"#;
        let none: ViewportSettings = serde_json::from_str(empty).unwrap();
        assert_eq!(none.outline.unwrap().unwrap().ids, Vec::<String>::new());
        assert_eq!(settings.colliders, Some(Some(false)));
        // A view mode: a part of shading by its name, or an image by its own.
        let modes = [
            (r#""base_color""#, ViewMode::BaseColor),
            (r#""vertex_normal""#, ViewMode::VertexNormal),
            (r#""direct_light""#, ViewMode::DirectLight),
            (r#""specular_color""#, ViewMode::SpecularColor),
            (r#""diffuse_light""#, ViewMode::DiffuseLight),
            (r#""specular_light""#, ViewMode::SpecularLight),
            (r#""bounce_light""#, ViewMode::BounceLight),
            (r#""traced_reflection""#, ViewMode::TracedReflection),
            (r#""reflection_rays""#, ViewMode::ReflectionRays),
            (r#""path_traced""#, ViewMode::PathTraced),
            (
                r#"{"image": "view depth"}"#,
                ViewMode::Image("view depth".to_owned()),
            ),
        ];
        for (json, mode) in modes {
            let settings: ViewportSettings =
                serde_json::from_str(&format!(r#"{{"view_mode": {json}}}"#)).unwrap();
            assert_eq!(settings.view_mode, Some(Some(mode.clone())), "{json}");
            let written = serde_json::to_value(&mode).unwrap();
            assert_eq!(written, serde_json::from_str::<Value>(json).unwrap());
        }
        let settings: ViewportSettings = serde_json::from_str(r#"{"view_mode": null}"#).unwrap();
        assert_eq!(settings.view_mode, Some(None), "given back");
        // The passes left out, by their names, written as they're read.
        let settings: ViewportSettings =
            serde_json::from_str(r#"{"skip": ["reflections", "depth_of_field"]}"#)
                .expect("passes by their names");
        let skip = vec![Pass::Reflections, Pass::DepthOfField];
        assert_eq!(settings.skip, Some(Some(skip)));
        let written = serde_json::to_value(&settings).unwrap();
        let names = serde_json::json!({"skip": ["reflections", "depth_of_field"]});
        assert_eq!(written, names);
        let settings: ViewportSettings = serde_json::from_str(r#"{"skip": null}"#).unwrap();
        assert_eq!(settings.skip, Some(None), "given back");
        let names = Pass::ALL.map(|pass| serde_json::to_value(pass).unwrap());
        let expected = [
            "ambient_occlusion",
            "bounce_light",
            "reflections",
            "shadows",
            "fog",
            "bloom",
            "depth_of_field",
            "motion_blur",
            "antialiasing",
            "color_grading",
            "lens",
            "auto_exposure",
            "lights",
            "sky",
        ];
        assert_eq!(names, expected.map(|name| serde_json::json!(name)));
        for refused in [
            r#"{"skip": ["Reflections"]}"#,
            r#"{"skip": ["tonemapper"]}"#,
            r#"{"skip": "fog"}"#,
            r#"{"view_mode": "BaseColor"}"#,
            r#"{"view_mode": "albedo"}"#,
            r#"{"view_mode": {"image": "view depth", "level": 0}}"#,
            r#"{"grid": "XZ"}"#,
            r#"{"max_fps": 0}"#,
            r#"{"max_fps": -1}"#,
            r#"{"max_fps": 2.5}"#,
            r#"{"render_scale": "half"}"#,
            r#"{"colliders": true, "camera": null}"#,
            r#"{"outline": {"ids": ["2b7e151628aed2a6"], "color": [1, 0, 0, 1]}}"#,
            r#"{"outline": {"id": "2b7e151628aed2a6", "color": [1, 0, 0, 1], "width": 2}}"#,
            r#"{"viewpoint": {"position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                "projection": {"perspective": {"fov": 1.0, "near": 0.01}}}}"#,
            r#"{"viewpoint": {"position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                "projection": {"Perspective": {"fov": 1.0, "near": 0.01, "far": 9}}}}"#,
        ] {
            assert!(
                serde_json::from_str::<ViewportSettings>(refused).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn images_read_and_write_by_their_names() {
        let json = serde_json::json!({"images": [
            {"name": "view depth", "kind": "depth", "size": [64, 32]},
            {"name": "bloom 1", "kind": "hdr", "size": [32, 16]},
        ]});
        let listed: ImageList = serde_json::from_value(json.clone()).expect("a list");
        let bloom = FrameImage {
            name: "bloom 1".to_owned(),
            kind: ImageKind::Hdr,
            size: [32, 16],
        };
        assert_eq!(listed.images[1], bloom);
        assert_eq!(listed.images[0].kind, ImageKind::Depth);
        assert_eq!(serde_json::to_value(&listed).expect("written"), json);
        let kinds = [
            ImageKind::Color,
            ImageKind::Hdr,
            ImageKind::Ids,
            ImageKind::Motion,
            ImageKind::Visibility,
            ImageKind::Depth,
            ImageKind::Scalar,
            ImageKind::Normals,
        ];
        let names = kinds.map(|kind| serde_json::to_value(kind).expect("a name"));
        let want = [
            "color",
            "hdr",
            "ids",
            "motion",
            "visibility",
            "depth",
            "scalar",
            "normals",
        ];
        assert_eq!(names, want.map(|name| serde_json::json!(name)));
    }

    /// Each part of the viewport is `null` where it's the game's own, beside who set the others.
    #[test]
    fn viewport_state_reads_as_its_docs_say() {
        let json = r#"{"viewpoint": null, "grid": "xy", "colliders": null,
            "outline": {"ids": ["2b7e151628aed2a6"], "color": [1, 0.5, 0, 1], "width": 2},
            "by": {"viewpoint": null, "outline": "editor", "grid": "gg", "colliders": null},
            "revision": 3, "run": 7, "seen": {"position": [0, 0, 5], "rotation": [0, 0, 0, 1],
            "projection": {"Orthographic": {"height": 2, "near": -1, "far": 1}}}}"#;
        let state: ViewportState = serde_json::from_str(json).unwrap();
        let seen = Viewpoint {
            position: [0.0, 0.0, 5.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection: Projection::Orthographic {
                height: 2.0,
                near: -1.0,
                far: 1.0,
            },
        };
        let expected = ViewportState {
            viewpoint: None,
            outline: Some(Outline {
                ids: vec!["2b7e151628aed2a6".to_owned()],
                color: [1.0, 0.5, 0.0, 1.0],
                width: 2.0,
            }),
            grid: Some(Plane::Xy),
            colliders: None,
            // An engine older than view modes, the passes it leaves out and the cap names
            // none of them.
            view_mode: None,
            skip: None,
            max_fps: None,
            render_scale: None,
            by: By {
                viewpoint: None,
                outline: Some("editor".to_owned()),
                grid: Some("gg".to_owned()),
                colliders: None,
                view_mode: None,
                skip: None,
                max_fps: None,
                render_scale: None,
            },
            revision: 3,
            run: 7,
            seen: Some(seen),
        };
        assert_eq!(state, expected);
        let moded = ViewportState {
            view_mode: Some(ViewMode::Roughness),
            skip: Some(vec![Pass::Shadows, Pass::AutoExposure]),
            max_fps: NonZeroU32::new(30),
            render_scale: Some(0.5),
            by: By {
                view_mode: Some("gg".to_owned()),
                skip: Some("agent".to_owned()),
                max_fps: Some("editor".to_owned()),
                render_scale: Some("editor".to_owned()),
                ..expected.by
            },
            ..expected
        };
        let back: ViewportState =
            serde_json::from_str(&serde_json::to_string(&moded).unwrap()).unwrap();
        assert_eq!(back, moded);
    }

    /// A sphere reads as `entity` writes `bounds`, and takes no other field.
    #[test]
    fn spheres_read_as_their_docs_say() {
        let sphere = r#"{"center": [1000000.3, 2.5, -3], "radius": 0.5}"#;
        let expected = Sphere {
            center: [1_000_000.3, 2.5, -3.0],
            radius: 0.5,
        };
        assert_eq!(serde_json::from_str::<Sphere>(sphere).unwrap(), expected);
        let written = serde_json::to_string(&expected).unwrap();
        assert_eq!(written, r#"{"center":[1000000.3,2.5,-3.0],"radius":0.5}"#);
        let extra = r#"{"center": [0, 0, 0], "radius": 1, "color": 0}"#;
        assert!(serde_json::from_str::<Sphere>(extra).is_err());
    }

    /// A pick names a pixel and answers an entity or none. A capture is of the view as shown unless
    /// it asks for the game's own.
    #[test]
    fn picks_and_captures_read_as_their_docs_say() {
        let pick: Pick = serde_json::from_str(r#"{"at": [3, 4.5]}"#).unwrap();
        assert_eq!(pick.at, [3.0, 4.5]);
        for refused in ["{}", r#"{"at": [3]}"#, r#"{"at": [3, 4], "frame": 1}"#] {
            assert!(serde_json::from_str::<Pick>(refused).is_err(), "{refused}");
        }
        // An older engine's, without a parent.
        let picked = r#"{"id": "2b7e151628aed2a6", "name": null}"#;
        let mut expected = Picked {
            id: Some("2b7e151628aed2a6".to_owned()),
            name: None,
            parent: None,
            parent_name: None,
        };
        assert_eq!(serde_json::from_str::<Picked>(picked).unwrap(), expected);
        let picked = r#"{"id": "2b7e151628aed2a6", "name": null, "parent": "00000000000000a0",
            "parent_name": "Unit 1"}"#;
        expected.parent = Some("00000000000000a0".to_owned());
        expected.parent_name = Some("Unit 1".to_owned());
        assert_eq!(serde_json::from_str::<Picked>(picked).unwrap(), expected);
        let capture: Capture = serde_json::from_str("{}").unwrap();
        assert_eq!(
            (capture.path, capture.own, capture.view_mode),
            (None, false, None)
        );
        let capture: Capture = serde_json::from_str(r#"{"own": true}"#).unwrap();
        assert!(capture.own);
        let capture: Capture = serde_json::from_str(r#"{"view_mode": "normal"}"#).unwrap();
        assert_eq!(capture.view_mode, Some(ViewMode::Normal));
        assert!(serde_json::from_str::<Capture>(r#"{"bare": true}"#).is_err());
        let capture: Capture = serde_json::from_str(r#"{"at": [3, 4.5]}"#).unwrap();
        assert_eq!((capture.at, capture.path), (Some([3.0, 4.5]), None));
        assert!(serde_json::from_str::<Capture>(r#"{"at": [3]}"#).is_err());
    }

    /// A capture's answer has a path unless it asked for only a pixel, and the pixel's bytes when
    /// asked. An older engine's answer has a path and no pixel.
    #[test]
    fn captured_reads_with_or_without_its_path_and_pixel() {
        let old = r#"{"path": "/c/a.png", "width": 4, "height": 2, "ticks": 7}"#;
        let captured: Captured = serde_json::from_str(old).unwrap();
        assert_eq!(captured.path, Some(PathBuf::from("/c/a.png")));
        assert_eq!(captured.pixel, None);
        let pixel =
            r#"{"path": null, "width": 4, "height": 2, "pixel": [1, 2, 3, 255], "ticks": 7}"#;
        let captured: Captured = serde_json::from_str(pixel).unwrap();
        assert_eq!(
            (captured.path, captured.pixel),
            (None, Some([1, 2, 3, 255]))
        );
        let bare = r#"{"width": 4, "height": 2, "ticks": 7}"#;
        assert_eq!(serde_json::from_str::<Captured>(bare).unwrap().path, None);
    }

    /// Frames need a directory and a count, and take viewpoints, a rect and a view mode. Each
    /// answered frame names its PNG and viewpoint.
    #[test]
    fn frames_read_as_their_docs_say() {
        let frames: Frames = serde_json::from_str(r#"{"dir": "/c/f", "count": 3}"#).unwrap();
        assert_eq!(
            (frames.viewpoints.len(), frames.rect, frames.view_mode),
            (0, None, None)
        );
        let given = r#"{"dir": "/c/f", "count": 2, "rect": [1, 2, 3, 4], "view_mode": "normal",
            "viewpoints": [{"position": [0, 1, 2], "rotation": [0, 0, 0, 1],
            "projection": {"Perspective": {"fov": 1.0, "near": 0.1}}}]}"#;
        let frames: Frames = serde_json::from_str(given).unwrap();
        assert_eq!(frames.viewpoints[0].position, [0.0, 1.0, 2.0]);
        assert_eq!(
            (frames.rect, frames.view_mode),
            (Some([1, 2, 3, 4]), Some(ViewMode::Normal))
        );
        for refused in [
            r#"{"count": 3}"#,
            r#"{"dir": "/c/f"}"#,
            r#"{"dir": "/c/f", "count": 3, "own": true}"#,
            r#"{"dir": "/c/f", "count": 3, "rect": [1, 2, 3]}"#,
        ] {
            assert!(
                serde_json::from_str::<Frames>(refused).is_err(),
                "{refused}"
            );
        }
        let framed = Framed {
            frames: vec![FrameShot {
                path: PathBuf::from("/c/f/frame-0001.png"),
                width: 4,
                height: 2,
                ticks: 7,
                streaming: false,
                viewpoint: frames.viewpoints[0],
            }],
        };
        let text = serde_json::to_string(&framed).unwrap();
        assert_eq!(serde_json::from_str::<Framed>(&text).unwrap(), framed);
    }

    /// A scene request names the action, with a path and flags when given. An older engine's
    /// status names no scene and has nothing unsaved.
    #[test]
    fn scenes_read_as_their_docs_say() {
        let scene: Scene = serde_json::from_str(r#"{"action": "new"}"#).unwrap();
        assert_eq!(
            (scene.action, scene.path, scene.discard),
            (SceneAction::New, None, false)
        );
        let open = r#"{"action": "open", "path": "scenes/arena.ron", "discard": true}"#;
        let scene: Scene = serde_json::from_str(open).unwrap();
        let path = Some(PathBuf::from("scenes/arena.ron"));
        assert_eq!(
            (scene.action, scene.path, scene.discard, scene.replace),
            (SceneAction::Open, path, true, false)
        );
        for refused in [
            "{}",
            r#"{"action": "close"}"#,
            r#"{"action": "save", "as": "a.ron"}"#,
        ] {
            assert!(serde_json::from_str::<Scene>(refused).is_err(), "{refused}");
        }
        let older = r#"{"ticks": 1, "paused": false, "frames": 2, "entities": 3, "view": null}"#;
        let status: Status = serde_json::from_str(older).unwrap();
        assert_eq!(
            (status.scene, status.unsaved, status.edited, status.cells),
            (None, false, false, None)
        );
        let streaming = r#"{"ticks": 1, "paused": false, "frames": 2, "entities": 3, "view": null,
            "cells": {"in": 4, "kept": 2}}"#;
        let status: Status = serde_json::from_str(streaming).unwrap();
        let cells = CellCounts {
            cells_in: 4,
            kept: 2,
        };
        assert_eq!(status.cells, Some(cells));
        let written = serde_json::to_value(cells).unwrap();
        assert_eq!(written, serde_json::json!({"in": 4, "kept": 2}));
    }

    /// A world's cells read as `cells` writes them: `in` for a cell in, and the viewport's
    /// viewpoint as a streaming source of no entity. No cells read as `null`.
    #[test]
    fn cell_lists_read_as_their_docs_say() {
        let json = r#"{"world": {"entity": "00000000000000a0", "folder": "scenes/cells",
            "size": 64, "sources": [{"entity": null, "position": [0, 10, 0], "radius": 512}],
            "cells": [{"cell": [3, 0, -2], "file": true, "made": false, "in": true, "coming": false,
            "refused": false, "kept": 0, "roots": 2, "unsaved": true}]}}"#;
        let list: CellList = serde_json::from_str(json).unwrap();
        let world = list.world.as_ref().unwrap();
        let cell = CellAt {
            cell: [3, 0, -2],
            file: true,
            made: false,
            is_in: true,
            coming: false,
            refused: false,
            kept: 0,
            roots: 2,
            unsaved: true,
        };
        assert_eq!(world.cells, [cell]);
        assert_eq!(
            (world.sources[0].entity.as_deref(), world.size),
            (None, 64.0)
        );
        let written = serde_json::to_value(&list).unwrap();
        assert_eq!(serde_json::from_value::<CellList>(written).unwrap(), list);
        let none: CellList = serde_json::from_str(r#"{"world": null}"#).unwrap();
        assert_eq!(none, CellList::default());
    }

    /// `assets` takes a kind or none and a page, defaulting each. Its answer gives kinds in
    /// lowercase, and a `problem` only where there is one.
    #[test]
    fn asset_lists_read_as_their_docs_say() {
        let read =
            |json: &str| serde_json::from_str::<Assets>(json).map(|a| (a.kind, a.skip, a.take));
        assert_eq!(read("{}").unwrap(), (None, 0, 100));
        let all = r#"{"kind": null, "skip": 0, "take": 100}"#;
        assert_eq!(read(all).unwrap(), (None, 0, 100), "as gg asks");
        let models = read(r#"{"kind": "model", "skip": 2}"#).unwrap();
        assert_eq!(models, (Some(asset::AssetKind::Model), 2, 100));
        for refused in [
            r#"{"kind": "sound"}"#,
            r#"{"kind": "Model"}"#,
            r#"{"with": "Sprite"}"#,
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
        let json = concat!(
            r#"{"total":2,"assets":[{"id":"5f3c9a1e07b2d846","path":"assets/sheet.png","#,
            r#""kind":"texture","loaded":true},{"id":null,"path":"assets/copy.png","#,
            r#""kind":"texture","loaded":false,"problem":{"code":"asset.duplicate_id","#,
            r#""message":"..."}}],"orphans":[{"path":"assets/gone.png.meta","kind":"texture","#,
            r#""id":"0a1b2c3d4e5f6071"}]}"#,
        );
        let expected = AssetList {
            total: 2,
            assets: vec![
                ListedAsset {
                    id: Some("5f3c9a1e07b2d846".to_owned()),
                    path: "assets/sheet.png".to_owned(),
                    kind: asset::AssetKind::Texture,
                    loaded: true,
                    loaded_sha256: None,
                    problem: None,
                },
                ListedAsset {
                    id: None,
                    path: "assets/copy.png".to_owned(),
                    kind: asset::AssetKind::Texture,
                    loaded: false,
                    loaded_sha256: None,
                    problem: Some(Failure::new("asset.duplicate_id", "...")),
                },
            ],
            orphans: vec![ListedOrphan {
                path: "assets/gone.png.meta".to_owned(),
                kind: asset::AssetKind::Texture,
                id: Some("0a1b2c3d4e5f6071".to_owned()),
            }],
        };
        assert_eq!(serde_json::from_str::<AssetList>(json).unwrap(), expected);
        assert_eq!(serde_json::to_string(&expected).unwrap(), json);
        let model = ListedAsset {
            kind: asset::AssetKind::Model,
            ..expected.assets[0].clone()
        };
        let written = serde_json::to_value(&model).unwrap();
        assert_eq!(written["kind"], "model");
        assert_eq!(written.get("problem"), None, "none to write");
    }

    /// A failure's `about` is in its JSON only when something is known, and reads back.
    #[test]
    fn a_failure_says_what_it_s_about_only_when_known() {
        let plain = Failure::new("ecs.no_component", "no `Spin`");
        let json = r#"{"code":"ecs.no_component","message":"no `Spin`"}"#;
        assert_eq!(serde_json::to_string(&plain).unwrap(), json);
        let empty = Failure {
            about: Some(Box::default()),
            ..plain.clone()
        };
        assert_eq!(serde_json::to_string(&empty).unwrap(), json);
        assert_eq!(plain.clone().with_about(About::default()), plain);
        let about = About::default()
            .entity(0x5f3a_9c0e_12b4_7d68)
            .component("Spin")
            .field("speed");
        let failure = plain.with_about(about);
        let line = answer_line(7, Err(&failure));
        let expected = r#"{"id":7,"error":{"code":"ecs.no_component","message":"no `Spin`","about":{"entity":"5f3a9c0e12b47d68","component":"Spin","field":"speed"}}}"#;
        assert_eq!(line, format!("{expected}\n"));
        let answer: Answer = serde_json::from_str(expected).unwrap();
        assert_eq!(answer.error, Some(failure));
    }

    #[test]
    fn lines_end_at_their_breaks_and_are_kept_short() {
        let mut reader = Cursor::new(b"first\nsecond\r\nthird, cut short".to_vec());
        assert_eq!(read_line(&mut reader).unwrap().as_deref(), Some("first"));
        assert_eq!(read_line(&mut reader).unwrap().as_deref(), Some("second"));
        assert_eq!(read_line(&mut reader).unwrap(), None);
        let mut long = vec![b'x'; MAX_LINE + 1];
        long.push(b'\n');
        let error = read_line(&mut Cursor::new(long)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        let mut most = vec![b'x'; MAX_LINE];
        most.push(b'\n');
        let line = read_line(&mut Cursor::new(most)).unwrap();
        assert_eq!(line.map(|line| line.len()), Some(MAX_LINE));
    }

    /// Serves connections one at a time as a game would, answering requests with `answer`, each
    /// until the client goes or `answer` gives `None`, which closes it.
    fn serve(answer: impl Fn(Request) -> Option<String> + Send + 'static) -> Session {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                while let Ok(Some(line)) = read_line(&mut reader) {
                    let Some(answer) = answer(serde_json::from_str(&line).unwrap()) else {
                        break;
                    };
                    if writer.write_all(answer.as_bytes()).is_err() {
                        break;
                    }
                }
            }
        });
        Session {
            app: "Sandbox".to_owned(),
            pid: 1,
            address,
            token: "secret".to_owned(),
            log: None,
            engine: "0.1.0 debug".to_owned(),
            aslr_reference: 0x7ff6_1234_5678,
            player: None,
            project: None,
            protocol: Some(PROTOCOL),
            hot: false,
            cold: None,
        }
    }

    /// Answers `hello` with a challenge under the token `secret`, `prove` with a welcome and
    /// `status` with an object whose keys aren't in order.
    fn game(request: Request) -> Option<String> {
        let answer = match request.method.as_str() {
            "hello" => {
                let nonce = request.params["nonce"].as_str().unwrap();
                let challenge = Challenge::new("secret", nonce).unwrap();
                Ok(serde_json::to_string(&challenge).unwrap())
            }
            "prove" => {
                Ok(r#"{"app":"Sandbox","pid":1,"engine":"0.1.0 debug","log":null}"#.to_owned())
            }
            "status" => Ok(r#"{"zebra":1,"apple":2}"#.to_owned()),
            // Write no bytes and keep the connection open until the client times out.
            "slow" | "apply" | "hash" => return Some(String::new()),
            "close" => return None,
            method => Err(Failure::new(codes::API_UNKNOWN_METHOD, method)),
        };
        Some(answer_line(request.id, answer.as_ref().map(String::as_str)))
    }

    #[test]
    fn a_client_says_hello_and_gets_results_as_the_game_wrote_them() {
        let session = serve(game);
        let timeout = Duration::from_secs(10);
        let mut client = Client::connect(&session, "test", timeout).unwrap();
        assert_eq!(client.welcome().app, "Sandbox");
        let status = client.call("status", Value::Null).unwrap();
        assert_eq!(status.get(), r#"{"zebra":1,"apple":2}"#);
        let error = client.call("nonsense", Value::Null).unwrap_err();
        assert_eq!(error, Failure::new(codes::API_UNKNOWN_METHOD, "nonsense"));
        let closed = client.call("close", Value::Null).unwrap_err();
        assert_eq!(closed.code, codes::API_CLOSED.as_str());
        let after = client.call("status", Value::Null).unwrap_err();
        assert_eq!(after.code, codes::API_CLOSED.as_str());
    }

    /// The client proves the token only to a game that proved it first. A game under another
    /// token, as after a crash's port is taken, gets only the `hello`, which holds no token. A game
    /// that predates the challenge gets only the `hello` too: the client doesn't fall back to
    /// sending the token.
    #[test]
    fn a_client_proves_itself_only_to_a_game_that_proves_the_token() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let hearing = |answer: fn(Request) -> Option<String>| {
            let heard = Arc::clone(&heard);
            move |request: Request| {
                heard
                    .lock()
                    .unwrap()
                    .push((request.method.clone(), request.params.clone()));
                answer(request)
            }
        };
        let session = serve(hearing(game));
        let client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
        assert_eq!(client.welcome().app, "Sandbox");
        let said = std::mem::take(&mut *heard.lock().unwrap());
        let methods: Vec<&str> = said.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(methods, ["hello", "prove"]);
        let (hello, prove) = (&said[0].1, &said[1].1);
        let ours = hello["nonce"].as_str().unwrap();
        assert!(is_nonce(ours), "{ours}");
        assert_eq!(hello["client"], "test");
        assert!(hello.get("token").is_none());
        assert!(
            prove["proof"]
                .as_str()
                .is_some_and(|proof| proof.len() == 64)
        );
        drop(client);

        let mut impostor = serve(hearing(game));
        impostor.token = "guess".to_owned();
        let error = Client::connect(&impostor, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_UNPROVEN.as_str())
        );
        let said = std::mem::take(&mut *heard.lock().unwrap());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(!said[0].1.to_string().contains("guess"));

        let old = |request: Request| {
            let refused = Failure::new(codes::API_UNAUTHORIZED, "not the token");
            Some(answer_line(request.id, Err(&refused)))
        };
        let session = serve(hearing(old));
        let error = Client::connect(&session, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_OLD_ENGINE.as_str())
        );
        assert_eq!(heard.lock().unwrap().len(), 1);
    }

    /// A side's proof checks only as that side's, under that token and those nonces. So a game's
    /// proof handed back isn't a client's. A proof differing in a byte, or cut short, doesn't
    /// check.
    #[test]
    fn a_proof_checks_only_for_its_side_token_and_nonces() {
        let (client, game) = (nonce().unwrap(), nonce().unwrap());
        assert!(is_nonce(&client) && client != game);
        let token = "0123456789abcdef0123456789abcdef";
        let theirs = proof(token, Side::Game, &client, &game);
        assert!(proves(token, Side::Game, &client, &game, &theirs));
        assert!(!proves(token, Side::Client, &client, &game, &theirs));
        assert!(!proves("another", Side::Game, &client, &game, &theirs));
        assert!(!proves(token, Side::Game, &game, &client, &theirs));
        let mut flipped = theirs.clone().into_bytes();
        flipped[63] = if flipped[63] == b'0' { b'1' } else { b'0' };
        let flipped = String::from_utf8(flipped).unwrap();
        for given in [&flipped, &theirs[..63], "", &format!("{theirs}0")] {
            assert!(!proves(token, Side::Game, &client, &game, given), "{given}");
        }
        assert!(!is_nonce(&client.to_uppercase()) && !is_nonce(&client[1..]));
    }

    #[test]
    fn a_client_gives_up_on_slow_answers() {
        let session = serve(game);
        let mut client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
        client.set_timeout(Some(Duration::from_millis(50))).unwrap();
        let error = client.call("slow", Value::Null).unwrap_err();
        assert_eq!(error.code, codes::API_TIMEOUT.as_str());
        assert_eq!(
            client.call("status", Value::Null).unwrap_err().code,
            codes::API_CLOSED.as_str()
        );

        let mut gone = serve(game);
        gone.address = "127.0.0.1:1".parse().unwrap();
        let error = Client::connect(&gone, "test", Duration::from_secs(10)).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(codes::API_CONNECT.as_str())
        );
    }

    /// Only an unanswered change warns that it may still apply.
    #[test]
    fn an_unanswered_change_is_said_to_maybe_have_applied() {
        for (method, code, may_apply) in [
            ("apply", codes::API_TIMEOUT, true),
            ("hash", codes::API_TIMEOUT, false),
            ("close", codes::API_CLOSED, true),
        ] {
            let session = serve(game);
            let mut client = Client::connect(&session, "test", Duration::from_secs(10)).unwrap();
            // Give the server its full deadline to read the request and close the connection.
            if code == codes::API_TIMEOUT {
                client.set_timeout(Some(Duration::from_millis(50))).unwrap();
            }
            let error = client.call(method, Value::Null).unwrap_err();
            assert_eq!(error.code, code.as_str(), "{method}");
            assert_eq!(
                error.message.contains("may yet apply"),
                may_apply,
                "{method}"
            );
        }
        assert!(changes("apply") && changes("snapshot") && !changes("status"));
        assert!(changes("nonsense"), "an unknown method may change the game");
    }

    /// The crate's table of methods lists [`METHOD_TABLE`]'s, in its order, each with what it does
    /// and needs. So the table can't fall behind the methods a game serves.
    #[test]
    fn the_methods_table_lists_each_method_as_method_table_has_it() {
        let rows = include_str!("lib.rs")
            .lines()
            .skip_while(|line| !line.starts_with("//! | method |"))
            .skip(2)
            .take_while(|line| line.starts_with("//! |"));
        let listed: Vec<(String, String, Vec<String>)> = rows
            .map(|row| {
                let cells: Vec<&str> = row["//! ".len()..].split('|').map(str::trim).collect();
                let [_, name, does, _params, _result, needs, _] = cells[..] else {
                    panic!("a row of five cells: {row}");
                };
                let needs = match needs {
                    "-" => Vec::new(),
                    needs => needs
                        .split(", ")
                        .map(|need| need.replace('`', ""))
                        .collect(),
                };
                (name.replace('`', ""), does.to_owned(), needs)
            })
            .collect();
        let want: Vec<(String, String, Vec<String>)> = (METHOD_TABLE.iter())
            .map(|method| {
                let needs = method.needs.iter().map(|&need| need.to_owned()).collect();
                (method.name.to_owned(), method.does.to_owned(), needs)
            })
            .collect();
        assert_eq!(listed, want);
    }

    #[test]
    fn methods_are_named_once_and_listed_by_name() {
        for (at, method) in METHOD_TABLE.iter().enumerate() {
            assert_eq!(METHODS[at], method.name);
            assert_eq!(self::method(method.name), Some(method));
            let named = METHOD_TABLE
                .iter()
                .filter(|other| other.name == method.name);
            assert_eq!(named.count(), 1, "{}", method.name);
        }
        assert_eq!(self::method("nonsense"), None);
    }

    /// A refusal of what a game's engine may not know names both revisions when they differ. The
    /// welcome's revision wins over the session file's, which stands in for a welcome without one.
    #[test]
    fn a_refusal_by_a_game_of_another_revision_names_both() {
        let older = |request: Request| match request.method.as_str() {
            "prove" => {
                let welcome = json!({
                    "app": "Sandbox", "pid": 1, "engine": "0.1.0 debug", "log": null,
                    "protocol": PROTOCOL - 1,
                });
                Some(answer_line(request.id, Ok(&welcome.to_string())))
            }
            "bad" => {
                let refused = Failure::new(codes::API_BAD_PARAMS, "`bad` takes unknown field `x`");
                Some(answer_line(request.id, Err(&refused)))
            }
            "missing" => {
                let refused = Failure::new("ecs.no_entity", "no entity `Hero`");
                Some(answer_line(request.id, Err(&refused)))
            }
            _ => game(request),
        };
        let session = serve(older);
        let timeout = Duration::from_secs(10);
        let mut client = Client::connect(&session, "test", timeout).unwrap();
        assert_eq!(client.welcome().protocol, Some(PROTOCOL - 1));
        for method in ["nonsense", "bad"] {
            let refused = client.call(method, Value::Null).unwrap_err();
            let older = format!(
                "revision {} of the tool API, older than this client's {PROTOCOL}",
                PROTOCOL - 1
            );
            assert!(refused.message.contains(&older), "{}", refused.message);
        }
        let missing = client.call("missing", Value::Null).unwrap_err();
        assert_eq!(missing.message, "no entity `Hero`");

        // The welcome of an engine older than its `protocol` leaves the session file's.
        let mut session = serve(game);
        let newer = PROTOCOL + 1;
        for (protocol, expected) in [
            (
                Some(newer),
                format!("revision {newer} of the tool API, newer than this client's {PROTOCOL}"),
            ),
            (
                None,
                format!("no revision of the tool API, older than this client's {PROTOCOL}"),
            ),
        ] {
            session.protocol = protocol;
            let mut client = Client::connect(&session, "test", timeout).unwrap();
            assert_eq!(client.welcome().protocol, protocol);
            let refused = client.call("nonsense", Value::Null).unwrap_err();
            assert!(refused.message.contains(&expected), "{}", refused.message);
        }
        assert_eq!(revisions(Some(PROTOCOL)), None);
    }
}
