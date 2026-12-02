//! The menu, `menus/session.ui`: Escape or a pad's Start opens it over the game, which plays on.
//!
//! - Its first page resumes, hosts a session, joins one, or quits. In a session, Online game stands
//!   for Host and Join.
//! - Host starts a session through the run's relay (`Context::host`), and its page shows the code
//!   to give the other player, which Copy the code puts on the clipboard.
//! - Join takes the code typed or pasted into its field (`Context::join`).
//! - Leave the game ends the session, and each run plays on alone.
//!
//! The joiner's hero comes in once its player presses Attack (`scripts/hero.luau`).

use gg_engine::SessionPhase;
use gg_engine::prelude::*;

/// The menu's pages, each a panel of the file's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    First,
    Session,
    Joining,
}

impl Page {
    const ALL: [Self; 3] = [Self::First, Self::Session, Self::Joining];

    fn panel(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Session => "session",
            Self::Joining => "joining",
        }
    }
}

/// The menu's state: whether it's open, its page, and the session as it last showed it.
pub(crate) struct Menu {
    ui: Option<GameUi>,
    open: bool,
    page: Page,
    shown: Option<Option<SessionPhase>>,
}

impl Menu {
    pub(crate) fn new() -> Self {
        Self {
            ui: None,
            open: false,
            page: Page::First,
            shown: None,
        }
    }

    /// Adds the menu's file.
    pub(crate) fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        self.ui = Some(cx.add_ui("menu", "menus/session.ui")?);
        Ok(())
    }

    /// Whether it's open, so the game's actions take no presses.
    pub(crate) fn open(&self) -> bool {
        self.open
    }

    /// The menu's UI, once loaded. For tests.
    #[cfg(test)]
    pub(crate) fn ui(&self) -> GameUi {
        self.ui.expect("loaded")
    }

    /// Follows the session and draws the menu while it's open.
    pub(crate) fn draw(&mut self, cx: &mut Context) {
        let Some(ui) = self.ui else {
            return;
        };
        self.follow_session(cx, ui);
        if self.open {
            ui.draw(cx);
        }
    }

    /// Opens or closes the menu by Escape or Start, and gives it the event while it's open.
    ///
    /// Returns whether the event was the menu's, so the game's actions don't take it.
    pub(crate) fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> bool {
        let Some(ui) = self.ui else {
            return false;
        };
        let toggle = matches!(
            event,
            Event::Key {
                key: Key::Escape,
                pressed: true,
                repeat: false,
            } | Event::PadButton {
                button: PadButton::Start,
                pressed: true,
                ..
            }
        );
        if !self.open {
            if toggle {
                self.show(cx, ui, true);
                return true;
            }
            return false;
        }
        if matches!(
            event,
            Event::PadButton {
                button: PadButton::Start,
                pressed: true,
                ..
            }
        ) {
            self.show(cx, ui, false);
            return true;
        }
        match ui.event(cx, event) {
            Some(UiEvent::Pressed(button)) => self.press(cx, ui, &button),
            Some(UiEvent::Back) if self.page == Page::First => self.show(cx, ui, false),
            Some(UiEvent::Back) => self.page(cx, ui, Page::First),
            Some(UiEvent::Focused(_) | UiEvent::Changed(..)) | None => {}
        }
        true
    }

    /// Does what button `button` stands for.
    fn press(&mut self, cx: &mut Context, ui: GameUi, button: &str) {
        match button {
            "resume" => self.show(cx, ui, false),
            "host" => match cx.host() {
                Ok(()) => self.page(cx, ui, Page::Session),
                Err(error) => say(cx, ui, "menu_status", &error),
            },
            "join" => self.page(cx, ui, Page::Joining),
            "online" => self.page(cx, ui, Page::Session),
            // Enter in the code's field, or Join.
            "code" | "join_code" => {
                let Ok(UiValue::Text(code)) = ui.value(cx, "code") else {
                    return;
                };
                match cx.join(&code) {
                    Ok(()) => self.page(cx, ui, Page::Session),
                    Err(error) => say(cx, ui, "joining_status", &error),
                }
            }
            "copy" => {
                if let Some(code) = cx.session().map(|status| status.code().to_owned()) {
                    cx.copy(&code);
                }
            }
            "leave" => {
                cx.leave();
                self.page(cx, ui, Page::First);
            }
            "session_back" | "joining_back" => self.page(cx, ui, Page::First),
            "quit" => cx.exit(),
            _ => {}
        }
    }

    /// Opens the menu at its first page, or closes it.
    fn show(&mut self, cx: &mut Context, ui: GameUi, open: bool) {
        self.open = open;
        if open {
            let _ = ui.set_visible(cx, "menu_status", false);
            self.page = Page::Session;
            self.page(cx, ui, Page::First);
        }
    }

    /// Shows `page` in place of the others, focusing its first choice.
    fn page(&mut self, cx: &mut Context, ui: GameUi, page: Page) {
        if page == Page::Joining {
            let _ = ui.set_text(cx, "code", "");
            let _ = ui.set_visible(cx, "joining_status", false);
        }
        for each in Page::ALL {
            let _ = ui.set_visible(cx, each.panel(), each == page);
        }
        let focus = match page {
            Page::First => "resume",
            Page::Session => "copy",
            Page::Joining => "code",
        };
        if page != self.page {
            let _ = ui.set_focus(cx, focus);
        }
        self.page = page;
    }

    /// Offers Host and Join alone, or else Online game, and says where the session stands, with
    /// its code, as that changes.
    fn follow_session(&mut self, cx: &mut Context, ui: GameUi) {
        let networked = cx.networked();
        let _ = ui.set_visible(cx, "host", !networked);
        let _ = ui.set_visible(cx, "join", !networked);
        let _ = ui.set_visible(cx, "online", networked);
        let phase = cx.session().map(|status| status.phase().clone());
        if self.shown.as_ref() == Some(&phase) {
            return;
        }
        if phase.is_none() && self.page == Page::Session {
            self.page(cx, ui, Page::First);
        }
        let (code, said) = match cx.session() {
            Some(status) => (status.code().to_owned(), phase_text(status.phase())),
            None => (String::new(), String::new()),
        };
        let _ = ui.set_text(cx, "session_code", &code);
        let _ = ui.set_text(cx, "session_status", &said);
        self.shown = Some(phase);
    }
}

/// Shows `error`'s message in text `name`, its first letter a capital, as a player reads it.
fn say(cx: &mut Context, ui: GameUi, name: &str, error: &Error) {
    let message = error.to_string();
    let mut chars = message.chars();
    let message: String = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    });
    let _ = ui.set_text(cx, name, &message);
    let _ = ui.set_visible(cx, name, true);
}

/// What the menu says of a session as it stands at `phase`.
fn phase_text(phase: &SessionPhase) -> String {
    match phase {
        SessionPhase::Waiting => "Waiting for the other player: give them the code".to_owned(),
        SessionPhase::Unhosted => "No game has this code yet: still looking".to_owned(),
        SessionPhase::Joining => "Joining the game".to_owned(),
        SessionPhase::Playing => "Playing together: press Attack to join in".to_owned(),
        SessionPhase::Refused { why } => format!("The host refused this game: {why}"),
        SessionPhase::Unreachable { why } => format!("Can't reach the relay: {why}"),
        SessionPhase::Lost => "Lost the host: trying to reach it again".to_owned(),
    }
}
