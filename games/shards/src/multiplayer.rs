//! Shards' invitation screens, outside the arena and its command stream.

use gg_engine::{Context, Error, Event, Key, LocalRelay, SessionPhase};

use crate::{ITEMS, Item};

type Items = &'static [(Item, &'static str)];

/// Keep drawing, focus and hit testing on the same set of buttons.
pub(super) struct Panel<'a> {
    pub title: &'static str,
    pub help: &'a str,
    pub code: Option<&'a str>,
    pub items: Items,
}

#[derive(Default, PartialEq, Eq)]
enum Page {
    #[default]
    Main,
    Choose,
    Enter,
    Hosting,
    Joining,
    Connected,
}

#[derive(Default)]
pub(super) struct Multiplayer {
    pub relay: Option<Relay>,
    page: Page,
    input: String,
    note: String,
}

pub(super) enum Relay {
    Local(LocalRelay),
    Online,
}

impl Relay {
    pub fn can_host(&self) -> bool {
        match self {
            Self::Local(local) => local.can_host(),
            Self::Online => true,
        }
    }
}

const MAIN: Items = &[
    (Item::Resume, "Resume"),
    (Item::NewMatch, "New match"),
    (Item::Multiplayer, "Multiplayer"),
    (Item::Quit, "Quit"),
];
const BOTH: Items = &[
    (Item::Host, "Host game"),
    (Item::Enter, "Join game"),
    (Item::Back, "Back"),
];
const JOIN: Items = &[(Item::Join, "Join game"), (Item::Back, "Back")];
const WAIT: Items = &[(Item::Leave, "Cancel")];
const SHARE: Items = &[(Item::Copy, "Copy code"), (Item::Leave, "Cancel")];
const PLAY: Items = &[(Item::Resume, "Resume"), (Item::Leave, "Leave game")];
const CHECK_INVITE: &str = "Check the 12-symbol invitation.";

impl Multiplayer {
    pub fn configure(&mut self, cx: &Context) {
        self.relay = if cx.networked() {
            None
        } else if std::env::var_os("GG_RELAY_MENU").is_some() {
            // Even a broken launcher must keep its guests off the package's online relay.
            LocalRelay::from_launcher().map(Relay::Local)
        } else {
            cx.can_invite().then_some(Relay::Online)
        };
    }

    pub fn panel<'a>(&'a self, session: Option<&'a gg_engine::SessionStatus>) -> Panel<'a> {
        let invitation = session.and_then(|s| s.invitation());
        let (title, help, code, items) = match self.page {
            Page::Main => (
                "SHARDS",
                "",
                None,
                if self.relay.is_some() { MAIN } else { &ITEMS },
            ),
            Page::Choose => (
                "Multiplayer",
                if matches!(self.relay, Some(Relay::Online)) {
                    "Play online on an approved network."
                } else {
                    "Play with someone on this computer."
                },
                None,
                BOTH,
            ),
            Page::Enter => (
                "Join game",
                "Type or paste your invitation.",
                Some(self.input.as_str()),
                JOIN,
            ),
            Page::Hosting if invitation.is_some() => (
                "Host game",
                "Share this code with player two.",
                invitation,
                SHARE,
            ),
            Page::Hosting | Page::Joining | Page::Connected => {
                let playing = self.page == Page::Connected;
                let title = if playing {
                    "Multiplayer"
                } else if self.page == Page::Hosting {
                    "Host game"
                } else {
                    "Join game"
                };
                let help = match session.map(|s| s.phase()) {
                    Some(SessionPhase::Unreachable { .. }) => "Relay unavailable. Retrying…",
                    Some(SessionPhase::Refused { .. }) if self.page == Page::Hosting => {
                        "Invitation expired. Host again."
                    }
                    Some(SessionPhase::Refused { .. }) => "Ask for a new invitation.",
                    Some(SessionPhase::Lost) => "Host disconnected. Reconnecting…",
                    Some(SessionPhase::Unhosted) => "Game not found. Check the code.",
                    Some(SessionPhase::Playing) => "Two players connected",
                    Some(SessionPhase::Joining) => "Joining game…",
                    Some(SessionPhase::Waiting) if playing => "Waiting for player two…",
                    _ if self.page == Page::Hosting => "Starting game…",
                    _ => "Finding game…",
                };
                (title, help, None, if playing { PLAY } else { WAIT })
            }
        };
        let note = if self.note.is_empty() || (self.page == Page::Hosting && invitation.is_none()) {
            help
        } else {
            &self.note
        };
        Panel {
            title,
            help: note,
            code,
            items,
        }
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.note.clear();
        self.input.clear();
    }

    pub fn reset(&mut self) {
        if let Some(Relay::Local(relay)) = &mut self.relay {
            relay.cancel();
        }
        self.go(Page::Main);
    }

    pub fn back(&self) -> Option<Item> {
        match self.page {
            Page::Main => None,
            Page::Hosting | Page::Joining => Some(Item::Leave),
            _ => Some(Item::Back),
        }
    }

    /// Take text and key presses here. Actions still needs releases for keys held on entry.
    pub fn typing(&mut self, event: &Event<'_>) -> bool {
        if self.page != Page::Enter {
            return false;
        }
        match event {
            Event::Key {
                key: Key::Backspace,
                pressed: true,
                ..
            } => {
                self.note.clear();
                self.input.pop();
            }
            Event::Text(text) | Event::Paste(text) => {
                let paste = matches!(event, Event::Paste(_));
                let text = text.trim();
                if text.len() > 64
                    || !text
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b": -".contains(&b))
                {
                    self.note = "Check the invitation.".into();
                    if paste {
                        self.input.clear();
                    }
                    return true;
                }
                if paste {
                    self.input.clear();
                }
                let added = text.chars().filter(|c| !matches!(c, ' ' | '-')).count();
                if self.input.len() + added > 16 {
                    self.note = "The invitation is too long.".into();
                    return true;
                }
                self.note.clear();
                self.input.extend(
                    text.chars()
                        .filter(|c| !matches!(c, ' ' | '-'))
                        .map(|c| c.to_ascii_uppercase()),
                );
            }
            Event::Key {
                key: Key::Escape | Key::ArrowDown | Key::ArrowUp | Key::Enter,
                ..
            } => return false,
            Event::Key { pressed: true, .. } => {}
            _ => return false,
        }
        true
    }

    fn failed(&mut self, error: Error) {
        if self.page == Page::Joining {
            self.page = Page::Enter;
        } else if self.page == Page::Hosting {
            self.page = Page::Choose;
        }
        self.note = match error.code().as_str() {
            "net.code" if matches!(self.relay, Some(Relay::Online)) => CHECK_INVITE.into(),
            "net.code" | "net.relay" => error.to_string(),
            "net.busy" => "Please wait and try again.".into(),
            _ => "Could not start the game.".into(),
        };
    }

    /// Returns the new focus after a choice on a multiplayer screen.
    pub fn choose(&mut self, cx: &mut Context, item: Item) -> usize {
        let Some(relay) = &mut self.relay else {
            return 0;
        };
        match item {
            Item::Multiplayer if cx.networked() => self.go(Page::Connected),
            Item::Multiplayer if relay.can_host() => self.go(Page::Choose),
            Item::Multiplayer | Item::Enter => self.go(Page::Enter),
            Item::Back if self.page == Page::Enter && relay.can_host() => {
                self.go(Page::Choose);
                return 1;
            }
            Item::Back | Item::Leave => {
                if item == Item::Leave {
                    cx.leave();
                }
                self.reset();
                return 2;
            }
            Item::Host | Item::Join => {
                let result = match relay {
                    Relay::Local(local) if item == Item::Host => local.invite(cx),
                    Relay::Local(local) => local.join(cx, &self.input),
                    Relay::Online if item == Item::Host => cx.invite(),
                    // A regional invitation belongs to a different relay.
                    Relay::Online if self.input.len() != 12 || self.input.contains(':') => {
                        self.note = CHECK_INVITE.into();
                        return 0;
                    }
                    Relay::Online => cx.join(&self.input),
                };
                match result {
                    Ok(()) => self.go(if item == Item::Host {
                        Page::Hosting
                    } else {
                        Page::Joining
                    }),
                    Err(error) => self.failed(error),
                }
            }
            Item::Copy => {
                if let Some(session) = cx.session().cloned()
                    && let Some(code) = session.invitation()
                {
                    cx.copy(code);
                    self.note = "Code copied".into();
                }
            }
            _ => {}
        }
        0
    }

    /// Both players return to the arena when the host's world is ready.
    pub fn update(&mut self, cx: &mut Context) -> bool {
        if let Some(Relay::Local(relay)) = &mut self.relay
            && let Some(Err(error)) = relay.poll(cx)
        {
            self.failed(error);
        }
        matches!(self.page, Page::Hosting | Page::Joining)
            && cx
                .session()
                .is_some_and(|s| s.phase() == &SessionPhase::Playing)
    }
}

#[test]
fn the_online_menu_keeps_regional_invitations_out_of_the_session() {
    let mut cx = Context::seeded(1);
    let mut menu = Multiplayer {
        relay: Some(Relay::Online),
        ..Multiplayer::default()
    };
    menu.choose(&mut cx, Item::Multiplayer);
    assert_eq!(menu.panel(None).items, BOTH);
    menu.choose(&mut cx, Item::Enter);
    for text in ["LOC:1234-5678-9ABC", "OH:123456789", "1234"] {
        menu.typing(&Event::Paste(text));
        menu.choose(&mut cx, Item::Join);
        let panel = menu.panel(None);
        assert_eq!(panel.items, JOIN);
        assert_eq!(panel.help, CHECK_INVITE);
    }
    assert_eq!(menu.choose(&mut cx, Item::Back), 1);
    assert!(menu.input.is_empty());
    assert!(menu.note.is_empty());
}

#[test]
fn entering_an_invitation_keeps_steering_keys_in_the_text_field() {
    let mut menu = Multiplayer::default();
    menu.go(Page::Enter);
    for key in [Key::KeyW, Key::KeyS, Key::KeyA, Key::KeyD, Key::Space] {
        assert!(menu.typing(&Event::Key {
            key,
            pressed: true,
            repeat: false
        }));
        assert!(!menu.typing(&Event::Key {
            key,
            pressed: false,
            repeat: false
        }));
    }
    menu.typing(&Event::Text("ws"));
    menu.typing(&Event::Key {
        key: Key::Backspace,
        pressed: true,
        repeat: false,
    });
    assert_eq!(menu.panel(None).code, Some("W"));
    menu.typing(&Event::Paste("loc:1234-5678-9abc\n"));
    assert_eq!(menu.panel(None).code, Some("LOC:123456789ABC"));
    menu.typing(&Event::Paste("loc:1234-5678-9abc-D"));
    assert_eq!(menu.panel(None).code, Some(""));
    assert!(!menu.note.is_empty());
    menu.typing(&Event::Paste("1234 5678 9abc"));
    assert_eq!(menu.panel(None).code, Some("123456789ABC"));
    menu.reset();
    assert_eq!(menu.panel(None).code, None);
    assert!(menu.input.is_empty());
}
