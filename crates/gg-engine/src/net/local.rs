//! On-demand loopback sessions for games started by the private relay launcher.

use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use gg_core::{Error, Result};

use super::{Given, Invite, JoinCode, regions};
use crate::Context;
use crate::args::{Endpoint, Listen, Net, RelayAddress};
use crate::codes;

/// A game's connection to its local launcher, without the launcher's host token.
///
/// Keep one in the game's layer. Call [`invite`](Self::invite) or [`join`](Self::join)
/// on player input, then [`poll`](Self::poll) in each update until it returns a result.
/// Only the role and region go to the launcher. The invitation stays in the game.
pub struct LocalRelay {
    socket: PathBuf,
    region: String,
    hosting: bool,
    pending: Option<Pending>,
}

struct Pending {
    work: JoinHandle<Result<RelayAddress>>,
    /// None after cancellation. Keep the handle to bound the number of outstanding requests.
    action: Option<Action>,
}

enum Action {
    Host,
    Join(Invite),
}

impl LocalRelay {
    /// Reads the local Unix launcher's settings without contacting it.
    ///
    /// Returns `None` in an ordinary game or on platforms without the launcher.
    pub fn from_launcher() -> Option<Self> {
        let socket = PathBuf::from(std::env::var_os("GG_RELAY_MENU")?);
        let region = std::env::var("GG_RELAY_REGION").ok()?;
        if !cfg!(unix)
            || !socket.is_absolute()
            || !(1..=3).contains(&region.len())
            || !region.bytes().all(|b| b.is_ascii_uppercase())
        {
            return None;
        }
        Some(Self {
            socket,
            region,
            hosting: std::env::var("GG_RELAY_HOST").as_deref() == Ok("1"),
            pending: None,
        })
    }

    /// Whether the launcher offers hosting as well as joining.
    pub fn can_host(&self) -> bool {
        self.hosting
    }

    /// Asks the launcher to start or reuse a relay for a new invitation.
    pub fn invite(&mut self, cx: &Context) -> Result<()> {
        if !self.hosting {
            return Err(unavailable("Hosting is off for this player."));
        }
        self.request(cx, Action::Host)
    }

    /// Looks up an existing room's relay, without starting one.
    ///
    /// Accepts a bare 12-symbol invitation or one prefixed with this launcher's region.
    /// Rejects other regions and malformed invitations before any lookup.
    pub fn join(&mut self, cx: &Context, text: &str) -> Result<()> {
        let invalid = || Error::fixed(codes::NET_CODE, "Check the 12-symbol invitation.");
        let (region, body) = regions::split_code(text).map_err(|_| invalid())?;
        if region.is_some_and(|tag| tag != self.region) {
            return Err(Error::fixed(codes::NET_CODE, "Wrong invitation region."));
        }
        let Ok(JoinCode::Short(code)) = body.parse() else {
            return Err(invalid());
        };
        self.request(cx, Action::Join(code))
    }

    fn request(&mut self, cx: &Context, action: Action) -> Result<()> {
        cx.check_session()?;
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.action.is_some() || !p.work.is_finished())
        {
            return Err(Error::fixed(
                codes::NET_BUSY,
                "A request is still finishing.",
            ));
        }
        let socket = self.socket.clone();
        let region = self.region.clone();
        let role = match action {
            Action::Host => "host",
            Action::Join(_) => "join",
        };
        let work = thread::Builder::new()
            .name("gg-local-relay".into())
            .spawn(move || resolve(&socket, role, &region))
            .map_err(|_| unavailable("Could not start the request."))?;
        self.pending = Some(Pending {
            work,
            action: Some(action),
        });
        Ok(())
    }

    /// Starts the session once the launcher replies, or returns its failure, once.
    ///
    /// Check [`Context::session`] from the next frame. The host can share the code once
    /// [`SessionStatus::invitation`](super::SessionStatus::invitation) gives one.
    pub fn poll(&mut self, cx: &mut Context) -> Option<Result<()>> {
        if !self.pending.as_ref()?.work.is_finished() {
            return None;
        }
        let Pending { work, action } = self.pending.take()?;
        let action = action?;
        Some((|| {
            let relay = work
                .join()
                .map_err(|_| unavailable("Relay request failed."))??;
            cx.check_session()?;
            let (net, given) = match action {
                Action::Host => (Net::Host(Listen::through(relay)), Context::offer()?),
                Action::Join(code) => (Net::Join(Endpoint::Relay(relay)), Given::Redeem(code)),
            };
            cx.start_session(&net, given, Some(&self.region))
        })())
    }

    /// Discards a pending result. A relay already starting can leave on its idle timer.
    ///
    /// After a session starts use [`Context::leave`] instead.
    pub fn cancel(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.action = None;
        }
    }
}

fn unavailable(message: &'static str) -> Error {
    Error::fixed(codes::NET_RELAY, message)
}

#[cfg(not(unix))]
fn resolve(_: &Path, _: &str, _: &str) -> Result<RelayAddress> {
    Err(unavailable("Local launcher unavailable."))
}

#[cfg(unix)]
fn resolve(socket: &Path, role: &str, region: &str) -> Result<RelayAddress> {
    use std::fs::symlink_metadata;
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let failed = || unavailable("Local launcher unavailable.");
    let folder = symlink_metadata(socket.parent().ok_or_else(failed)?).map_err(|_| failed())?;
    let file = symlink_metadata(socket).map_err(|_| failed())?;
    if !folder.is_dir()
        || folder.mode() & 0o077 != 0
        || !file.file_type().is_socket()
        || folder.uid() != file.uid()
    {
        return Err(failed());
    }
    let mut connection = UnixStream::connect(socket).map_err(|_| failed())?;
    connection
        .set_write_timeout(Some(Duration::from_secs(1)))
        .map_err(|_| failed())?;
    writeln!(connection, "{role} {region}").map_err(|_| failed())?;
    // The directory bounds startup at 12 s. The launcher also verifies TLS and hosting.
    let until = Instant::now() + Duration::from_secs(24);
    let mut bytes = [0; 8192];
    let mut used = 0;
    loop {
        connection
            .set_read_timeout(Some(until.saturating_duration_since(Instant::now())))
            .map_err(|_| failed())?;
        let n = connection.read(&mut bytes[used..]).map_err(|_| failed())?;
        if n == 0 {
            return Err(failed());
        }
        used += n;
        if bytes[used - 1] == b'\n' {
            break;
        }
    }

    #[derive(serde::Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Reply {
        Ready {
            region: String,
            address: String,
            cert: String,
        },
        Failed {
            error: String,
        },
    }

    match serde_json::from_slice(&bytes[..used]).map_err(|_| failed())? {
        Reply::Ready {
            region: tag,
            address,
            cert,
        } if tag == region => {
            let relay = RelayAddress::local(address, cert);
            relay.endpoint().map_err(|_| failed())?;
            Ok(relay)
        }
        Reply::Ready { .. } => Err(failed()),
        Reply::Failed { error } => Err(unavailable(match error.as_str() {
            "offline" => "Ask the host to start a game.",
            "denied" => "Hosting is off for this player.",
            "limit" => "Daily relay limit reached.",
            "retiring" => "Relay closing. Try again later.",
            _ => "Local relay unavailable.",
        })),
    }
}

#[cfg(all(test, unix))]
#[test]
fn a_guest_cannot_start_a_relay_and_cancelling_discards_the_reply() {
    use std::io::{Read as _, Write as _};
    use std::os::unix::{fs::DirBuilderExt as _, net::UnixListener};
    use std::time::{Duration, Instant};

    let scratch = crate::test_support::Scratch::new("menu");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch.0)
        .unwrap();
    let socket = scratch.0.join("menu.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut local = LocalRelay {
        socket,
        region: "OH".into(),
        hosting: false,
        pending: None,
    };
    let mut cx = Context::seeded(1);
    assert!(local.invite(&cx).is_err());
    for text in [
        "PR:1234-5678-9ABC",
        "OH:1234",
        "OH:1234-5678-9ABC-DEFG-HJKM",
    ] {
        let error = local.join(&cx, text).unwrap_err();
        assert_eq!(error.code(), "net.code");
        assert!(!format!("{error:?}").contains("1234"));
    }
    assert!(local.pending.is_none());

    for (cancel, text) in [(true, "oh:1234-5678-9abc"), (false, "1234 5678 9abc")] {
        local.join(&cx, text).unwrap();
        assert!(local.poll(&mut cx).is_none());
        let until = Instant::now() + Duration::from_secs(5);
        let mut socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
            assert!(Instant::now() < until, "no lookup");
            thread::sleep(Duration::from_millis(1));
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut bytes = [0; 8];
        socket.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"join OH\n");
        if cancel {
            local.cancel();
        }
        assert_eq!(local.join(&cx, text).unwrap_err().code(), "net.busy");
        socket.write_all(b"{\"error\":\"offline\"}\n").unwrap();
        while !local.pending.as_ref().unwrap().work.is_finished() {
            assert!(Instant::now() < until, "lookup never finished");
            thread::sleep(Duration::from_millis(1));
        }
        let reply = local.poll(&mut cx);
        if cancel {
            assert!(reply.is_none());
        } else {
            assert_eq!(reply.unwrap().unwrap_err().code(), "net.relay");
        }
        assert!(local.poll(&mut cx).is_none());
        assert!(cx.session().is_none());
    }
}
