//! The windows of the dock's torn-off groups: egui's immediate viewports.
//!
//! A callback opens them as egui asks, and runs each window's pass inside the main window's pass.
//! The main window's frame renders them all.

use std::cell::RefCell;
use std::iter;
use std::rc::Rc;
use std::sync::Arc;

use egui::epaint::ClippedShape;
use egui::{
    ClippedPrimitive, ImmediateViewport, OrderedViewportIdMap, Pos2, RawInput, Rect, Vec2,
    ViewportBuilder, ViewportClass, ViewportCommand, ViewportEvent, ViewportId, ViewportIdMap,
    ViewportIdPair, ViewportIdSet, ViewportInfo, ViewportOutput, pos2, vec2,
};
use egui_winit::EventResponse;
use gg_core::{Error, Result};
use gg_renderer::Renderer;
use tracing::{debug, warn};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::monitor::MonitorHandle;
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::chrome::Chrome;
use crate::codes;
use crate::render_thread::TextureChanges;
use crate::window::Clipboard;

scoped_tls::scoped_thread_local! {
    static EVENT_LOOP: ActiveEventLoop
}

thread_local! {
    /// The OS's clipboard, for egui's copies and pastes in every window.
    ///
    /// egui-winit builds without its own `clipboard`, whose arboard would turn on arboard's
    /// `image-data` and so the image crate's TIFF codecs. It keeps only text of its own, which a
    /// paste shortcut fills from here first ([`WindowInput::on_window_event`]) and [`copy_out`]
    /// copies here.
    static CLIPBOARD: RefCell<Clipboard> = RefCell::default();
}

/// Puts the text an egui pass copied (`OutputCommand::CopyText`) on the OS's clipboard. Call
/// before egui-winit takes `output`.
pub(crate) fn copy_out(output: &egui::PlatformOutput) {
    for command in &output.commands {
        if let egui::OutputCommand::CopyText(text) = command {
            CLIPBOARD.with_borrow_mut(|clipboard| clipboard.copy(text.clone()));
        }
    }
}

/// Whether a key press is egui-winit's paste shortcut: Paste, Cmd+V on macOS or Ctrl+V elsewhere
/// by `logical` key or `physical` place, or Shift+Insert on Windows, given the held `modifiers`.
///
/// It takes a key by its place too, as egui-winit does for layouts without Latin letters. Where
/// egui-winit would take the logical key instead, the paste only reads the clipboard needlessly.
fn pastes(logical: &Key, physical: PhysicalKey, modifiers: ModifiersState) -> bool {
    let v = matches!(logical, Key::Character(c) if c.eq_ignore_ascii_case("v"))
        || physical == PhysicalKey::Code(KeyCode::KeyV);
    let insert = matches!(logical, Key::Named(NamedKey::Insert));
    let command = match cfg!(target_os = "macos") {
        true => ModifiersState::SUPER,
        false => ModifiersState::CONTROL,
    };
    matches!(logical, Key::Named(NamedKey::Paste))
        || (modifiers == command && v)
        || (cfg!(target_os = "windows") && modifiers == ModifiersState::SHIFT && insert)
}

/// Runs `frame` with the event loop set, for egui's callback to open windows.
pub(crate) fn with_event_loop<R>(event_loop: &ActiveEventLoop, frame: impl FnOnce() -> R) -> R {
    EVENT_LOOP.set(event_loop, frame)
}

/// The windows that open and close as egui shows their viewports.
pub(crate) struct Viewports {
    shared: Rc<RefCell<Shared>>,
}

/// What the main window's frame shares with egui's callback.
///
/// Neither holds a borrow while egui runs a pass, because the callback runs inside the main
/// window's pass.
struct Shared {
    /// The main window, which owns the others, and what egui knows of it.
    main: Arc<Window>,
    main_info: ViewportInfo,
    children: Vec<Child>,
    /// This frame's passes, in run order.
    passes: Vec<Pass>,
    /// Deferred viewports already warned about. They don't open.
    warned: ViewportIdSet,
    chrome: Chrome,
}

struct Child {
    id: ViewportId,
    window: Arc<Window>,
    input: WindowInput,
    info: ViewportInfo,
    /// What egui last asked, to diff against its next ask.
    builder: ViewportBuilder,
    /// Whether the renderer presents to it yet.
    presented: bool,
    /// The size taken while the renderer was away. The renderer is told it once back.
    resized: Option<PhysicalSize<u32>>,
    /// Whether other windows cover it whole, where the OS says.
    covered: bool,
}

struct Pass {
    viewport: ViewportId,
    shapes: Vec<ClippedShape>,
    pixels_per_point: f32,
    textures: TextureChanges,
}

pub(crate) struct Drawn {
    key: u64,
    primitives: Vec<ClippedPrimitive>,
    textures: TextureChanges,
    pixels_per_point: f32,
}

impl Drawn {
    /// The window's renderer key, and its UI.
    pub(crate) fn egui_frame(&mut self) -> (u64, gg_renderer::EguiFrame<'_>) {
        let ui = gg_renderer::EguiFrame {
            primitives: &self.primitives,
            textures: &mut self.textures.0,
            pixels_per_point: self.pixels_per_point,
        };
        (self.key, ui)
    }
}

impl Viewports {
    /// Lets egui open windows that `main` owns, framed by `chrome`.
    ///
    /// On Wayland, windows can't be placed, so egui keeps viewports inside the main window.
    pub(crate) fn new(
        egui: &egui::Context,
        event_loop: &ActiveEventLoop,
        main: Arc<Window>,
        chrome: Chrome,
    ) -> Self {
        let mut main_info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut main_info, egui, &main, true);
        let shared = Rc::new(RefCell::new(Shared {
            main,
            main_info,
            children: Vec::new(),
            passes: Vec::new(),
            warned: ViewportIdSet::default(),
            chrome,
        }));
        let display = event_loop.display_handle().map(|display| display.as_raw());
        egui.set_embed_viewports(matches!(display, Ok(RawDisplayHandle::Wayland(_))));
        // The callback outlives this. The windows don't.
        let weak = Rc::downgrade(&shared);
        egui::Context::set_immediate_viewport_renderer(move |egui, viewport| {
            let shared = weak
                .upgrade()
                .expect("egui runs viewports only in the main window's frames");
            run(&shared, egui, viewport);
        });
        Self { shared }
    }

    /// The main window's input for a frame, with every window's place.
    pub(crate) fn input(&self, main: &mut WindowInput) -> RawInput {
        let mut shared = self.shared.borrow_mut();
        let shared = &mut *shared;
        let egui = main.state.egui_ctx();
        egui_winit::update_viewport_info(&mut shared.main_info, egui, &shared.main, false);
        for child in &mut shared.children {
            egui_winit::update_viewport_info(&mut child.info, egui, &child.window, false);
        }
        let mut input = main.state.take_egui_input(&shared.main);
        input.viewports = shared.infos();
        input
    }

    /// Ends a frame's windows, after the main window's pass, with the renderer back.
    ///
    /// - Applies egui's window changes.
    /// - Closes windows egui no longer shows.
    /// - Tells the renderer the windows' new sizes, and has it present to new windows.
    ///
    /// `main` is the main window's input. Returns the windows' drawing in pass order, and whether
    /// egui asked to close the main window. The layers allow that close, like the OS's close
    /// button.
    pub(crate) fn end_frame(
        &self,
        egui: &egui::Context,
        main: &mut WindowInput,
        mut outputs: OrderedViewportIdMap<ViewportOutput>,
        renderer: &mut Renderer,
    ) -> (Vec<Drawn>, bool) {
        let _zone = gg_core::zone!();
        let mut shared = self.shared.borrow_mut();
        let shared = &mut *shared;
        for (&id, output) in &outputs {
            // A pass after the main window's would leave egui's state pointing at the other
            // window.
            if output.class == ViewportClass::Deferred && shared.warned.insert(id) {
                let title = title(&output.builder);
                warn!(
                    code = codes::ENGINE_VIEWPORT_DEFERRED.as_str(),
                    window = title,
                    "egui's deferred viewport {title:?} doesn't open; show it with \
                     `show_viewport_immediate`"
                );
            }
        }
        // The main window's builder stays as opened. Only its commands apply.
        let mut close = false;
        if let Some(output) = outputs.remove(&ViewportId::ROOT) {
            let mut commands = output.commands;
            close = commands.contains(&ViewportCommand::Close);
            commands.retain(|command| *command != ViewportCommand::Close);
            apply(egui, &mut shared.main_info, main, &shared.main, commands);
        }
        shared.children.retain_mut(|child| {
            let Some(output) = outputs.remove(&child.id) else {
                debug!(title = child.window.title(), "Panel window closed");
                renderer.close_window(key(child.id));
                return false;
            };
            // This frame's passes saw the events.
            child.info.events.clear();
            // The dock never changes what only a new window changes.
            let (mut commands, _) = child.builder.patch(output.builder);
            commands.extend(output.commands);
            apply(
                egui,
                &mut child.info,
                &mut child.input,
                &child.window,
                commands,
            );
            // A new window already has the size it took.
            let resized = child.resized.take();
            if !child.presented {
                let size = child.window.inner_size();
                let window = child.window.clone();
                let title = child.window.title();
                if let Err(error) =
                    renderer.open_window(key(child.id), window, &title, size.width, size.height)
                {
                    embed(egui, &error, &title);
                    return false;
                }
                child.presented = true;
            } else if let Some(size) = resized {
                renderer.resize_window(key(child.id), size.width, size.height);
            }
            renderer.set_window_visible(key(child.id), !child.covered);
            true
        });
        // Tessellated now, because the main window's pass could grow the font atlas.
        let drawn = (shared.passes.drain(..))
            .map(|pass| Drawn {
                key: key(pass.viewport),
                primitives: egui.tessellate(pass.shapes, pass.pixels_per_point),
                textures: pass.textures,
                pixels_per_point: pass.pixels_per_point,
            })
            .collect();
        (drawn, close)
    }

    /// Hands egui a window's event. The layers never see these events.
    ///
    /// A new size waits for [`Viewports::end_frame`], because the renderer is away rendering
    /// between frames.
    pub(crate) fn window_event(&self, id: WindowId, event: &WindowEvent) {
        let mut shared = self.shared.borrow_mut();
        let Some(child) = shared
            .children
            .iter_mut()
            .find(|child| child.window.id() == id)
        else {
            return;
        };
        match event {
            // The windows render with the main window's frames.
            WindowEvent::RedrawRequested => return,
            WindowEvent::Resized(size) => child.resized = Some(*size),
            WindowEvent::Occluded(covered) => child.covered = *covered,
            // The dock floats the window's group over the main window instead.
            WindowEvent::CloseRequested => child.info.events.push(ViewportEvent::Close),
            _ => {}
        }
        // Nothing else gets what egui doesn't keep.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "nothing else gets what egui doesn't keep"
        )]
        let _ = child.input.on_window_event(&child.window, event);
    }
}

impl Shared {
    /// What egui knows of every window, for each pass's input.
    fn infos(&self) -> ViewportIdMap<ViewportInfo> {
        let children = (self.children.iter()).map(|child| (child.id, child.info.clone()));
        iter::once((ViewportId::ROOT, self.main_info.clone()))
            .chain(children)
            .collect()
    }
}

/// egui's callback: runs a window's pass inside the main window's pass, opening the window if new.
fn run(shared: &RefCell<Shared>, egui: &egui::Context, viewport: ImmediateViewport<'_>) {
    let ImmediateViewport {
        ids,
        builder,
        mut viewport_ui_cb,
    } = viewport;
    let input = {
        let mut shared = shared.borrow_mut();
        let shared = &mut *shared;
        if !shared.children.iter().any(|child| child.id == ids.this) {
            let opened = EVENT_LOOP.with(|event_loop| {
                Child::open(egui, event_loop, &shared.main, shared.chrome, ids, &builder)
            });
            match opened {
                Ok(child) => shared.children.push(child),
                Err(error) => embed(egui, &error, title(&builder)),
            }
        }
        let child = shared
            .children
            .iter_mut()
            .find(|child| child.id == ids.this);
        let mut input = match child {
            Some(child) => child.input.state.take_egui_input(&child.window),
            None => RawInput {
                viewport_id: ids.this,
                screen_rect: (builder.inner_size).map(|size| Rect::from_min_size(Pos2::ZERO, size)),
                max_texture_side: Some(crate::main_loop::MAX_TEXTURE_SIDE),
                ..RawInput::default()
            },
        };
        input.viewports = shared.infos();
        // A window that couldn't open still gets its pass, because egui needs one. Nothing shows
        // it.
        input.viewports.entry(ids.this).or_default();
        input
    };
    let output = egui.run_ui(input, |ui| viewport_ui_cb(ui));
    let mut shared = shared.borrow_mut();
    let shared = &mut *shared;
    if let Some(child) = shared
        .children
        .iter_mut()
        .find(|child| child.id == ids.this)
    {
        copy_out(&output.platform_output);
        (child.input.state).handle_platform_output(&child.window, output.platform_output);
    }
    match shared
        .passes
        .iter_mut()
        .find(|pass| pass.viewport == ids.this)
    {
        // egui discarded the first pass and ran another, and the second pass draws. Texture
        // changes add up. The renderer applies the windows' changes before all the main window's,
        // like eframe, even though the passes took turns here. So a texture changed in both (a
        // growing font atlas) can miss the windows' changes. Exact order needs egui to hand over
        // each main-window pass's changes apart.
        Some(pass) => {
            pass.shapes = output.shapes;
            pass.pixels_per_point = output.pixels_per_point;
            pass.textures.0.append(output.textures_delta);
        }
        None => shared.passes.push(Pass {
            viewport: ids.this,
            shapes: output.shapes,
            pixels_per_point: output.pixels_per_point,
            textures: TextureChanges(output.textures_delta),
        }),
    }
}

impl Child {
    /// Opens a window as `builder` asks, moved onto a monitor if it would show on none
    /// ([`onto_monitor`]).
    fn open(
        egui: &egui::Context,
        event_loop: &ActiveEventLoop,
        main: &Window,
        chrome: Chrome,
        ids: ViewportIdPair,
        builder: &ViewportBuilder,
    ) -> Result<Self> {
        let mut opening = builder.clone();
        let moved = moved_onto_monitor(egui, event_loop, main, builder);
        if let Some(min) = moved {
            let ppp = egui_winit::pixels_per_point(egui, main);
            opening.position = Some(min / ppp);
            debug!(
                title = title(builder),
                x = min.x,
                y = min.y,
                "Panel window moved onto a monitor, because it would show on none"
            );
        }
        let attributes = egui_winit::create_winit_window_attributes(egui, opening.clone());
        let window = event_loop
            .create_window(owned_by(attributes, main))
            .map_err(|error| {
                Error::new(
                    codes::ENGINE_VIEWPORT,
                    format!(
                        "can't open window {:?} for a group of panels",
                        title(builder)
                    ),
                )
                .with_source(error)
            })?;
        // What egui sets once the window is on a monitor, at its scale.
        egui_winit::apply_viewport_builder_to_window(egui, &window, &opening);
        // In pixels, because egui places it at its own monitor's scale.
        if let Some(min) = moved {
            window.set_outer_position(PhysicalPosition::new(min.x, min.y));
        }
        os_frame(chrome, &window)?;
        let mut info = ViewportInfo {
            parent: Some(ids.parent),
            ..ViewportInfo::default()
        };
        egui_winit::update_viewport_info(&mut info, egui, &window, true);
        let size = window.inner_size();
        debug!(
            title = window.title(),
            width = size.width,
            height = size.height,
            "Panel window opened"
        );
        Ok(Self {
            id: ids.this,
            input: WindowInput::new(egui, ids.this, &window),
            window: Arc::new(window),
            info,
            // egui's ask, not where the window moved. A diff against the ask would move it back.
            builder: builder.clone(),
            presented: false,
            resized: None,
            covered: false,
        })
    }
}

/// How much of a window shows on a monitor for it to count as on one, in physical pixels each way.
///
/// That is enough of its bar to drag it by.
const SHOWN: f32 = 48.0;

/// Where on the desktop the window `builder` asks for opens instead, in physical pixels, if it
/// would show on no monitor. `None` if it opens where asked.
fn moved_onto_monitor(
    egui: &egui::Context,
    event_loop: &ActiveEventLoop,
    main: &Window,
    builder: &ViewportBuilder,
) -> Option<Pos2> {
    // The dock places a new window in the main window's points.
    let ppp = egui_winit::pixels_per_point(egui, main);
    let size = builder.inner_size.unwrap_or(Vec2::ZERO);
    let window = Rect::from_min_size(builder.position? * ppp, size * ppp);
    let on_desktop = |monitor: MonitorHandle| {
        let (min, size) = (monitor.position(), monitor.size());
        let min = pos2(min.x as f32, min.y as f32);
        Rect::from_min_size(min, vec2(size.width as f32, size.height as f32))
    };
    let monitors: Vec<Rect> = event_loop.available_monitors().map(on_desktop).collect();
    let min = onto_monitor(window, &monitors, main.current_monitor().map(on_desktop));
    (min != window.min).then_some(min)
}

/// Where window `window` opens: its outer rectangle's top left on the desktop.
///
/// All is in physical pixels.
///
/// - It stays where it is if [`SHOWN`] of it each way shows on one of `monitors`, or all of it if
///   smaller. It also stays with no monitors known.
/// - Otherwise it moves onto `main`, the main window's monitor, else the nearest of `monitors`. It
///   moves as little as that monitor fits it, else to the monitor's top left.
fn onto_monitor(window: Rect, monitors: &[Rect], main: Option<Rect>) -> Pos2 {
    let shows = |monitor: &Rect| {
        // Negative where they don't meet.
        let shown = window.intersect(*monitor).size();
        shown.x >= SHOWN.min(window.width()) && shown.y >= SHOWN.min(window.height())
    };
    if monitors.is_empty() || monitors.iter().any(shows) {
        return window.min;
    }
    let center = window.center();
    let nearest = (monitors.iter().copied())
        .min_by(|a, b| (a.distance_sq_to_pos(center)).total_cmp(&b.distance_sq_to_pos(center)));
    let Some(monitor) = main.or(nearest) else {
        return window.min;
    };
    let max = (monitor.max - window.size()).max(monitor.min);
    window.min.clamp(monitor.min, max)
}

/// Applies egui's changes to `window`.
///
/// A move or resize hands the pointer to the OS. On macOS, X11 and Wayland, the OS may never send
/// back the button's release. So egui gets the release as egui-winit starts the move, which
/// egui-winit does only while the window is focused. On Windows the release comes back too. egui
/// and the layers ignore it, because they saw no press.
fn apply(
    egui: &egui::Context,
    info: &mut ViewportInfo,
    input: &mut WindowInput,
    window: &Window,
    commands: Vec<ViewportCommand>,
) {
    let moves = commands.iter().any(|command| match command {
        ViewportCommand::StartDrag => window.has_focus(),
        ViewportCommand::BeginResize(_) => true,
        _ => false,
    });
    if moves {
        input.release(egui::PointerButton::Primary);
    }
    // egui's cut, copy and paste requests go unanswered. The engine sends none.
    egui_winit::process_viewport_commands(egui, info, commands, window, &mut Vec::new());
}

/// On Windows, the main window owns the others, so they stay above it and hide when it's
/// minimized.
#[cfg(target_os = "windows")]
fn owned_by(attributes: WindowAttributes, main: &Window) -> WindowAttributes {
    use winit::platform::windows::WindowAttributesExtWindows;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match main.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => attributes.with_owner_window(handle.hwnd.get()),
        _ => attributes,
    }
}

#[cfg(not(target_os = "windows"))]
fn owned_by(attributes: WindowAttributes, _: &Window) -> WindowAttributes {
    attributes
}

/// On Windows, a window whose title bar the UI draws gets the rest of its frame from the OS.
#[cfg(target_os = "windows")]
fn os_frame(chrome: Chrome, window: &Window) -> Result<()> {
    if chrome == Chrome::InWindowsFrame {
        crate::windows_frame::Frame::install(window)?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn os_frame(_: Chrome, _: &Window) -> Result<()> {
    Ok(())
}

/// After window `title` fails to open, keeps viewports inside the main window from the next frame.
///
/// The dock then floats their groups over the main window.
fn embed(egui: &egui::Context, error: &Error, title: &str) {
    gg_core::log_warn!(
        error,
        window = title,
        "{error:#}; panels float over the main window instead"
    );
    egui.set_embed_viewports(true);
}

/// The title of the window `builder` opens. The dock titles a window by its showing panel.
fn title(builder: &ViewportBuilder) -> &str {
    builder.title.as_deref().unwrap_or_default()
}

fn key(id: ViewportId) -> u64 {
    id.0.value()
}

/// egui's view of one window: egui-winit's state and the cursor.
pub(crate) struct WindowInput {
    pub(crate) state: egui_winit::State,
    viewport: ViewportId,
    /// In points.
    cursor: Pos2,
    /// As the window's last `ModifiersChanged` said, for [`pastes`].
    modifiers: ModifiersState,
}

impl WindowInput {
    pub(crate) fn new(egui: &egui::Context, viewport: ViewportId, window: &Window) -> Self {
        let scale = Some(window.scale_factor() as f32);
        Self {
            state: egui_winit::State::new(
                egui.clone(),
                viewport,
                window,
                scale,
                window.theme(),
                Some(crate::main_loop::MAX_TEXTURE_SIDE),
            ),
            viewport,
            cursor: Pos2::ZERO,
            modifiers: ModifiersState::empty(),
        }
    }

    pub(crate) fn cursor(&self) -> Pos2 {
        self.cursor
    }

    /// Hands `event` to egui.
    ///
    /// egui-winit drops a release when the cursor has left the window and not moved since. That
    /// would leave egui's and the dock's drags held. So this release goes in at the cursor's last
    /// position. A paste shortcut first gives egui-winit the OS clipboard's text ([`CLIPBOARD`]).
    pub(crate) fn on_window_event(
        &mut self,
        window: &Window,
        event: &WindowEvent,
    ) -> EventResponse {
        if let WindowEvent::KeyboardInput { event: key, .. } = event
            && key.state == ElementState::Pressed
            && pastes(&key.logical_key, key.physical_key, self.modifiers)
            && let Some(text) = CLIPBOARD.with_borrow_mut(Clipboard::paste)
        {
            self.state.set_clipboard_text(text);
        }
        match *event {
            WindowEvent::ModifiersChanged(modifiers) => self.modifiers = modifiers.state(),
            WindowEvent::CursorMoved { position, .. } => {
                let ppp = egui_winit::pixels_per_point(self.state.egui_ctx(), window);
                self.cursor = pos2(position.x as f32 / ppp, position.y as f32 / ppp);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button,
                ..
            } if !self.state.is_pointer_in_window() => {
                if let Some(button) = pointer_button(button) {
                    self.release(button);
                }
            }
            _ => {}
        }
        self.state.on_window_event(window, event)
    }

    fn release(&mut self, button: egui::PointerButton) {
        let modifiers = (self.state.egui_ctx()).input_for(self.viewport, |i| i.modifiers);
        self.state
            .egui_input_mut()
            .events
            .push(egui::Event::PointerButton {
                pos: self.cursor,
                button,
                pressed: false,
                modifiers,
            });
    }
}

fn pointer_button(button: MouseButton) -> Option<egui::PointerButton> {
    match button {
        MouseButton::Left => Some(egui::PointerButton::Primary),
        MouseButton::Right => Some(egui::PointerButton::Secondary),
        MouseButton::Middle => Some(egui::PointerButton::Middle),
        MouseButton::Back => Some(egui::PointerButton::Extra1),
        MouseButton::Forward => Some(egui::PointerButton::Extra2),
        MouseButton::Other(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(width, height))
    }

    /// Paste, and Cmd+V or Ctrl+V by letter or by place, read the clipboard for egui. V alone,
    /// or with Shift too, doesn't.
    #[test]
    fn a_paste_shortcut_reads_the_clipboard() {
        let command = match cfg!(target_os = "macos") {
            true => ModifiersState::SUPER,
            false => ModifiersState::CONTROL,
        };
        let none = ModifiersState::empty();
        let v = Key::Character("v".into());
        let other = Key::Character("м".into());
        let (key_v, key_c) = (
            PhysicalKey::Code(KeyCode::KeyV),
            PhysicalKey::Code(KeyCode::KeyC),
        );
        assert!(pastes(&v, key_v, command));
        assert!(
            pastes(&other, key_v, command),
            "a layout without Latin letters"
        );
        assert!(pastes(&Key::Character("V".into()), key_c, command));
        assert!(pastes(&Key::Named(NamedKey::Paste), key_c, none));
        assert!(!pastes(&v, key_v, none));
        assert!(!pastes(&v, key_v, command | ModifiersState::SHIFT));
        assert!(!pastes(&Key::Character("c".into()), key_c, command));
    }

    /// Two monitors side by side, the left one the main window's.
    const LEFT: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
    const RIGHT: Rect = Rect::from_min_max(pos2(1920.0, 0.0), pos2(4480.0, 1440.0));

    #[test]
    fn a_window_showing_on_a_monitor_opens_where_it_was_saved() {
        let monitors = [LEFT, RIGHT];
        for window in [
            rect(100.0, 100.0, 400.0, 300.0),
            // Across both.
            rect(1800.0, 500.0, 400.0, 300.0),
            // Mostly off the right one, its corner on it.
            rect(4480.0 - SHOWN, 1440.0 - SHOWN, 400.0, 300.0),
            // Partly off the left one, above the desktop.
            rect(-300.0, -200.0, 400.0, 300.0),
        ] {
            assert_eq!(
                onto_monitor(window, &monitors, Some(LEFT)),
                window.min,
                "{window:?}"
            );
        }
        // Monitors unknown.
        let off = rect(-5000.0, 0.0, 400.0, 300.0);
        assert_eq!(onto_monitor(off, &[], None), off.min);
    }

    #[test]
    fn a_window_off_every_monitor_moves_onto_the_main_windows_else_the_nearest() {
        let monitors = [LEFT, RIGHT];
        // Where a monitor right of the right one was: onto the main window's, at its edge.
        let gone = rect(5000.0, 200.0, 400.0, 300.0);
        assert_eq!(
            onto_monitor(gone, &monitors, Some(LEFT)),
            pos2(1520.0, 200.0)
        );
        // Without the main window's monitor known: onto the nearest, at its edge.
        assert_eq!(onto_monitor(gone, &monitors, None), pos2(4080.0, 200.0));
        // Too little of it shows: a sliver over the left one's left edge.
        let sliver = rect(-400.0 + SHOWN - 1.0, 100.0, 400.0, 300.0);
        assert_eq!(onto_monitor(sliver, &monitors, None), pos2(0.0, 100.0));
        // Larger than the monitor: at its top left.
        let large = rect(-3000.0, -2000.0, 2500.0, 1500.0);
        assert_eq!(onto_monitor(large, &monitors, Some(LEFT)), LEFT.min);
        // A small window counts as showing only once all of it shows.
        let small = rect(1920.0 - 10.0, 1080.0 + 5.0, 20.0, 20.0);
        assert_eq!(
            onto_monitor(small, &monitors, Some(LEFT)),
            pos2(1900.0, 1060.0)
        );
    }
}
