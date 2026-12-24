//! The showcase's UI: the HUDs it draws by code, and what its UI files show.

use std::fmt::{self, Write as _};

use gg_engine::prelude::*;
use gg_engine::reflect::Value;
use gg_engine::{Collector2D, GameUi, Horde2D, Name, Rewind, SwarmSpawner2D, UiValue};

use crate::components::{Dialogue, Hud, Themes, View, shown};
use crate::{VIEW_KEYS, gallery};

/// How far the HUD's labels are from the canvas's sides, then its top and bottom, in its units: the
/// default theme's `margin.x` and `margin.y`, which keep inside the view's title-safe area.
const HUD_INSET: Vec2 = Vec2::new(128.0, 76.0);

/// How much higher the HUD's bottom labels stand in a scene with views, clear of the views' bar:
/// `ui/views.ui`'s panel, about 65 units, and a gap.
const VIEWS_BAR: f32 = 90.0;

/// The HUD's edge and corner labels, by anchor, across then down.
const ANCHORED: [([Align; 2], &str); 8] = [
    ([Align::Start, Align::Start], "TOP LEFT"),
    ([Align::Center, Align::Start], "TOP"),
    ([Align::End, Align::Start], "TOP RIGHT"),
    ([Align::Start, Align::Center], "LEFT"),
    ([Align::End, Align::Center], "RIGHT"),
    ([Align::Start, Align::End], "BOTTOM LEFT"),
    ([Align::Center, Align::End], "BOTTOM"),
    ([Align::End, Align::End], "BOTTOM RIGHT"),
];

/// The HUD's button: its middle and its half size, from the canvas's middle.
const BUTTON: (Vec2, Vec2) = (Vec2::new(0.0, -40.0), Vec2::new(190.0, 56.0));

/// Shows the dialogue's UI while the world has a [`Dialogue`]. `talk.ron`'s script sets its data.
pub(crate) fn drive_dialogue(cx: &mut Context, ui: GameUi) {
    let talk = cx.world().query::<&Dialogue>().next().is_some();
    ui.show(cx, talk);
    ui.draw(cx);
}

/// Shows the page while the world has [`Themes`] that apply ([`shown`]), in the theme they say,
/// with what they counted and where the focus is.
///
/// The theme is the run's, the front end's too, so it goes as the [`Themes`] do. `brutal` is
/// whether the run has it. A UI that's hidden is drawn all the same, as these are, so that it's
/// seen to leave.
pub(crate) fn drive_themes(cx: &mut Context, ui: GameUi, brutal: &mut bool) {
    let page = shown::<Themes>(cx.world()).is_some();
    let wanted = shown::<Themes>(cx.world()).is_some_and(|themes| themes.brutal);
    if wanted != *brutal {
        *brutal = wanted;
        if !wanted {
            cx.clear_ui_theme();
        } else if let Err(error) = cx.set_ui_theme("ui/brutal.theme") {
            warn!(code = error.code().as_str(), "{error:#}");
        }
    }
    let (mut uis, world) = cx.uis_and_world();
    ui.show(&mut uis, page);
    ui.set(&mut uis, "brutal", wanted);
    if let Some(themes) = shown::<Themes>(world) {
        ui.set(&mut uis, "seconds", (Tick::DT * themes.ticks).as_secs());
        ui.set(&mut uis, "presses", themes.changes);
        ui.set(&mut uis, "changed", &themes.changed);
        let focused = ui.focused(&mut uis);
        ui.set(&mut uis, "focused", focused.as_deref().unwrap_or("nothing"));
    }
    ui.draw(cx);
}

/// What the caption card says while `world` plays a scene of the gallery: the scene's name, then
/// the caption of the [`View`] the view sees through. A scene without views, or a view without a
/// caption, has the gallery's sentence about the scene. `None` where [`gallery::card`] is.
pub(crate) fn caption(world: &World) -> Option<(&'static str, &str)> {
    let (name, about) = gallery::card(world.scene()?)?;
    let mut views = world.query::<(&Camera, &View)>();
    let seen = views.find(|(camera, _)| camera.primary);
    let said = seen.map(|(_, view)| view.caption.as_str());
    Some((name, said.filter(|said| !said.is_empty()).unwrap_or(about)))
}

/// Shows the caption card ([`caption`]) and what the scene counts, in `ui/hud.ui`: its clock, the
/// time its [`Rewind`] keeps, and its horde.
pub(crate) fn drive_hud(cx: &mut Context, ui: GameUi) {
    let (mut uis, world) = cx.uis_and_world();
    let uis = &mut uis;
    let card = caption(world);
    ui.set(uis, "card", card.is_some());
    if let Some((name, said)) = card {
        ui.set(uis, "name", name);
        ui.set(uis, "caption", said);
    }
    let clock = world.clock();
    ui.set(uis, "clock", clock.is_some());
    if let Some(clock) = clock {
        ui.set(uis, "day", clock.day_of_season());
        ui.set(uis, "weekday", clock.weekday());
        ui.set(uis, "season", clock.season());
        let (hour, minute) = (clock.hour(), clock.minute_of_hour());
        ui.set_fmt(uis, "time", format_args!("{hour:02}:{minute:02}"));
        ui.set(uis, "scale", world.time_scale());
    }
    let rewind = world.query::<&Rewind>().next();
    ui.set(uis, "rewind", rewind.is_some());
    if let Some(rewind) = rewind {
        ui.set(uis, "rewinding", rewind.rewinding);
        ui.set(uis, "kept", rewind.kept);
    }
    let horde = world.query::<&SwarmSpawner2D>().next().is_some();
    ui.set(uis, "horde", horde);
    if horde {
        let foes = world.resource::<Horde2D>().map_or(0, Horde2D::swarmers);
        let gems: u32 = world.query::<&Collector2D>().map(|c| c.collected).sum();
        ui.set(uis, "foes", foes);
        ui.set(uis, "gems", gems);
    }
    // `scripts/climber.luau`'s climber: its run's ticks, its best run's and its climbs.
    let climber = (world.entities(Some("Climb")).ok()).and_then(|mut found| found.next());
    let field = |climber, name| match world.get_field(climber, "Climb", name) {
        Ok(Value::F64(number)) => Some(number),
        _ => None,
    };
    let climb = climber.and_then(|climber| {
        Some((
            field(climber, "ticks")?,
            field(climber, "best")?,
            field(climber, "climbs")?,
        ))
    });
    ui.set(uis, "climb", climb.is_some());
    if let Some((ticks, best, climbs)) = climb {
        let seconds = f64::from(Tick::SECONDS);
        ui.set(uis, "climbing", ticks * seconds);
        ui.set(uis, "best", best * seconds);
        ui.set(uis, "climbs", climbs);
    }
    ui.show(uis, true);
    ui.draw(cx);
}

/// The most views whose tabs are each named. A scene of more names only the one seen, so its bar
/// fits a 4:3 view with its arrows.
const NAMED_VIEWS: usize = 6;

/// What the tab of the view of `order` says: the key that picks it, and its name if it's `named`. A
/// view past the tenth has no key ([`VIEW_KEYS`]), so its name is all its tab can say.
pub(crate) struct ViewTab<'a> {
    pub(crate) order: u32,
    pub(crate) name: &'a str,
    pub(crate) named: bool,
}

impl fmt::Display for ViewTab<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = self.order % 10;
        if self.order as usize > VIEW_KEYS.len() {
            f.write_str(self.name)
        } else if self.named {
            write!(f, "{key}  {}", self.name)
        } else {
            write!(f, "{key}")
        }
    }
}

/// Shows the views' bar while the world has a [`View`]: a tab for each, in order, labeled by its
/// key and its camera's name ([`ViewTab`]), the primary camera's lit. Past [`NAMED_VIEWS`], only the
/// one lit is named.
pub(crate) fn drive_views(cx: &mut Context, ui: GameUi) {
    let (mut uis, world) = cx.uis_and_world();
    let count = world.query::<&View>().count();
    ui.show(&mut uis, count > 0);
    if count > 0 {
        let mut views = world.query::<(&Camera, &View)>();
        let seen = (views.find(|(camera, _)| camera.primary)).map_or(0, |(_, view)| view.order);
        ui.set(&mut uis, "seen", seen);
        let named = count <= NAMED_VIEWS;
        let mut list = ui.list(&mut uis, "views");
        // A scene has a few views, so a scan finds each next one and nothing allocates.
        let mut past = 0;
        while let Some((entity, order)) = (world.query::<(Entity, &View)>())
            .filter(|(_, view)| view.order > past)
            .map(|(entity, view)| (entity, view.order))
            .min_by_key(|&(_, order)| order)
        {
            past = order;
            let tab = ViewTab {
                order,
                name: world.get::<Name>(entity).map_or("", |name| name.0.as_str()),
                named: named || order == seen,
            };
            list.item(order).set_fmt("label", tab);
        }
    }
    ui.draw(cx);
}

/// A widget's `value`, as [`Themes`] record it.
pub(crate) fn said(value: &UiValue) -> String {
    match value {
        UiValue::Number(number) => format!("{number:.2}"),
        UiValue::On(on) => (if *on { "on" } else { "off" }).to_owned(),
        UiValue::Choice(choice) => choice.to_string(),
        UiValue::Text(text) => text.clone(),
    }
}

/// Whether `at`, on the canvas from its middle, is on the HUD's button.
pub(crate) fn on_button(at: Vec2) -> bool {
    let (middle, half) = BUTTON;
    let off = (at - middle).abs();
    off.x <= half.x && off.y <= half.y
}

/// Draws `hud` on the view's canvas in `font`, writing its numbers through `text`.
pub(crate) fn draw_hud(cx: &mut Context, hud: Hud, font: Font, text: &mut String) {
    let style = |size: f32, color: Vec4, align: [Align; 2]| TextStyle {
        font: Some(font),
        size,
        color,
        align,
    };
    let at = |x: f32, y: f32| Mat4::from_translation(Vec3::new(x, y, 0.0));
    let dim = Vec4::new(0.62, 0.66, 0.78, 1.0);
    let viewed = cx.world().query::<&View>().next().is_some();
    let bottom = if viewed {
        HUD_INSET.y + VIEWS_BAR
    } else {
        HUD_INSET.y
    };
    for (anchor, label) in ANCHORED {
        // Inward from the edges it's anchored to: across from the left or the right, and down from
        // the top or up from the bottom.
        let inward = |align: Align, toward: f32, start: f32, end: f32| match align {
            Align::Start => toward * start,
            Align::Center => 0.0,
            Align::End => -toward * end,
        };
        let place = at(
            inward(anchor[0], 1.0, HUD_INSET.x, HUD_INSET.x),
            inward(anchor[1], -1.0, HUD_INSET.y, bottom),
        );
        cx.canvas(anchor)
            .draw_text(place, label, &style(30.0, dim, anchor));
    }
    let mut canvas = cx.canvas([Align::Center; 2]);
    let middle = [Align::Center; 2];
    let title = style(52.0, Vec4::ONE, middle);
    canvas.draw_text(at(0.0, 260.0), "A GAME'S UI, ON THE VIEW'S CANVAS", &title);
    let write = |text: &mut String, label: &str, value: u32| {
        text.clear();
        write!(text, "{label} {value}").expect("a string takes any text");
    };
    write(text, "TICKS", hud.ticks);
    canvas.draw_text(at(0.0, 150.0), text, &style(40.0, dim, middle));
    let lit = canvas.cursor().is_some_and(on_button);
    let (fill, ink) = if lit {
        (Vec4::new(0.95, 0.55, 0.15, 1.0), Vec4::ONE)
    } else {
        (Vec4::new(1.0, 1.0, 1.0, 0.1), Vec4::new(1.0, 1.0, 1.0, 0.8))
    };
    let (button, half) = BUTTON;
    let rect =
        Mat4::from_translation(button.extend(0.0)) * Mat4::from_scale((half * 2.0).extend(1.0));
    let sprite = Sprite {
        color: fill,
        ..Sprite::default()
    };
    canvas.draw_sprite(rect, sprite);
    canvas.draw_text(
        at(button.x, button.y),
        "CLICK ME",
        &style(40.0, ink, middle),
    );
    write(text, "CLICKS", hud.clicks);
    canvas.draw_text(at(0.0, -170.0), text, &style(40.0, dim, middle));
    let hint =
        "PLAY COUNTS THE TICKS AND THE CLICKS: THE LABELS KEEP TO THE VIEW'S EDGES AS IT RESIZES";
    canvas.draw_text(at(0.0, -260.0), hint, &style(24.0, dim, middle));
}
