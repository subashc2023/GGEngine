//! Capabilities: what a mod's scripts and a tool API connection may do.
//!
//! See ARCHITECTURE.md's Game code and Agents and tools.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use crate::codes;
use gg_core::{Error, Result};

/// What a mod's scripts or a tool API connection may do.
///
/// It is `read` or `write` of the whole world or one type's components (`read:Shard`), or one of
/// the tool API's own: `play`, `input`, `view`, `scene`, `snapshot`, `debug`, `patch`, `files`,
/// `note` or `quit`. A mod may ask only for `read` and `write`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Capability {
    /// Only the components of the named type, or all.
    Read(Option<String>),
    Write(Option<String>),
    /// Plays, stops, pauses and steps.
    Play,
    /// Hands the layers input.
    Input,
    /// Captures, shares the view, picks, and sets the viewport.
    View,
    /// Opens, saves and empties the open scene.
    Scene,
    /// Saves the world as a snapshot.
    Snapshot,
    /// Debugs the scripts.
    Debug,
    /// Applies patches of the game's code. Patches run client-given code.
    Patch,
    /// Writes a capture or snapshot where a request names.
    Files,
    /// Logs a client's notes.
    Note,
    /// Ends the run.
    Quit,
}

/// The capabilities that aren't `read` or `write`, by their names.
const OWN: [(&str, Capability); 10] = [
    ("play", Capability::Play),
    ("input", Capability::Input),
    ("view", Capability::View),
    ("scene", Capability::Scene),
    ("snapshot", Capability::Snapshot),
    ("debug", Capability::Debug),
    ("patch", Capability::Patch),
    ("files", Capability::Files),
    ("note", Capability::Note),
    ("quit", Capability::Quit),
];

impl Capability {
    /// Whether `self` allows all `other` does.
    ///
    /// It does if it is `other`, or if it is whole-world `read` or `write` where `other` is one
    /// type's.
    pub fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Read(None), Self::Read(_)) | (Self::Write(None), Self::Write(_)) => true,
            _ => self == other,
        }
    }

    /// Whether it's `read` or `write`, the only capabilities a mod may ask for.
    pub fn of_the_world(&self) -> bool {
        matches!(self, Self::Read(_) | Self::Write(_))
    }
}

impl FromStr for Capability {
    type Err = Error;

    /// Reads a capability as [`Display`](fmt::Display) writes it.
    ///
    /// Fails with `grant.unknown` for an unknown name or an empty type after `read:`/`write:`. The
    /// error names it by its first bytes, as a mod's manifest gives it, up to 1 MiB.
    fn from_str(name: &str) -> Result<Self> {
        let unknown = || {
            let own = OWN.map(|(name, _)| name).join(", ");
            Error::new(
                codes::GRANT_UNKNOWN,
                format!(
                    "there's no capability `{}`: the capabilities are `read` and `write`, or of \
                     one component type's, as `read:Shard`, and {own}",
                    crate::reflect::shown(name)
                ),
            )
        };
        let of = |ty: &str| (!ty.is_empty()).then(|| ty.to_owned()).ok_or_else(unknown);
        Ok(match name.split_once(':') {
            None if name == "read" => Self::Read(None),
            None if name == "write" => Self::Write(None),
            Some(("read", ty)) => Self::Read(Some(of(ty)?)),
            Some(("write", ty)) => Self::Write(Some(of(ty)?)),
            Some(_) => return Err(unknown()),
            None => (OWN.iter())
                .find_map(|(own, capability)| (*own == name).then(|| capability.clone()))
                .ok_or_else(unknown)?,
        })
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(None) => f.write_str("read"),
            Self::Write(None) => f.write_str("write"),
            Self::Read(Some(ty)) => write!(f, "read:{ty}"),
            Self::Write(Some(ty)) => write!(f, "write:{ty}"),
            own => {
                let name = OWN.iter().find(|(_, capability)| capability == own);
                f.write_str(name.expect("every other capability is named").0)
            }
        }
    }
}

/// Bitmask for a non-world capability matching its index in [`OWN`].
const fn own_bit(capability: &Capability) -> Option<u16> {
    let bit = match capability {
        Capability::Play => 0,
        Capability::Input => 1,
        Capability::View => 2,
        Capability::Scene => 3,
        Capability::Snapshot => 4,
        Capability::Debug => 5,
        Capability::Patch => 6,
        Capability::Files => 7,
        Capability::Note => 8,
        Capability::Quit => 9,
        Capability::Read(_) | Capability::Write(_) => return None,
    };
    Some(1u16 << bit)
}

/// Capabilities granted.
///
/// - What a mod's manifest asks for.
/// - The most a game grants mods.
/// - What a tool API connection is kept to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    /// Deduplicated capabilities in first-seen order, for display and iteration.
    list: Vec<Capability>,
    read_all: bool,
    write_all: bool,
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
    /// Bit `i` corresponds to `OWN[i]`.
    own: u16,
}

impl Grant {
    /// Inserts `capability` if not already present, preserving first-seen order in `list`.
    fn push(&mut self, capability: Capability) {
        match capability {
            Capability::Read(None) => {
                if !self.read_all {
                    self.read_all = true;
                    self.list.push(Capability::Read(None));
                }
            }
            Capability::Write(None) => {
                if !self.write_all {
                    self.write_all = true;
                    self.list.push(Capability::Write(None));
                }
            }
            Capability::Read(Some(ty)) => {
                if self.reads.insert(ty.clone()) {
                    self.list.push(Capability::Read(Some(ty)));
                }
            }
            Capability::Write(Some(ty)) => {
                if self.writes.insert(ty.clone()) {
                    self.list.push(Capability::Write(Some(ty)));
                }
            }
            other => {
                let bit = own_bit(&other).expect("every other capability has an OWN bit");
                if self.own & bit == 0 {
                    self.own |= bit;
                    self.list.push(other);
                }
            }
        }
    }

    /// Every capability. A tool API connection has them all unless its `hello` names fewer.
    pub fn all() -> Self {
        let mut grant = Self::default();
        grant.push(Capability::Read(None));
        grant.push(Capability::Write(None));
        for (_, capability) in OWN {
            grant.push(capability);
        }
        grant
    }

    /// The capabilities `names` name, as a mod's manifest and the tool API's `hello` write them
    /// (`["read", "write:Sprite"]`).
    ///
    /// Fails with `grant.unknown`, like reading a capability.
    pub fn parse<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> Result<Self> {
        let mut grant = Self::default();
        for name in names {
            grant.push(name.as_ref().parse()?);
        }
        Ok(grant)
    }

    /// Whether it allows all `capability` does.
    pub fn has(&self, capability: &Capability) -> bool {
        match capability {
            Capability::Read(None) => self.read_all,
            Capability::Read(Some(ty)) => self.read_all || self.reads.contains(ty.as_str()),
            Capability::Write(None) => self.write_all,
            Capability::Write(Some(ty)) => self.write_all || self.writes.contains(ty.as_str()),
            other => own_bit(other).is_some_and(|bit| self.own & bit != 0),
        }
    }

    /// Whether it allows reading `component`. Allocates nothing, as `has` would to name it.
    pub fn reads(&self, component: &str) -> bool {
        self.read_all || self.reads.contains(component)
    }

    /// Whether it allows writing `component`. Allocates nothing, as `has` would to name it.
    pub fn writes(&self, component: &str) -> bool {
        self.write_all || self.writes.contains(component)
    }

    /// Whether it allows writing at least one component type or the whole world.
    pub(crate) fn writes_any(&self) -> bool {
        self.write_all || !self.writes.is_empty()
    }

    /// Its capabilities that `limits` doesn't cover.
    pub fn beyond<'g>(&'g self, limits: &Self) -> impl Iterator<Item = &'g Capability> {
        self.list
            .iter()
            .filter(|capability| !limits.has(capability))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Capability> {
        self.list.iter()
    }
}

impl fmt::Display for Grant {
    /// Comma-separated, like `gg --grant` takes them. `nothing` for none.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.list.is_empty() {
            return f.write_str("nothing");
        }
        for (at, capability) in self.list.iter().enumerate() {
            if at > 0 {
                f.write_str(",")?;
            }
            write!(f, "{capability}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_read_as_they_write_and_the_whole_world_s_cover_a_type_s() {
        let names = ["read", "write:Sprite", "view", "read:Shard", "quit"];
        let grant = Grant::parse(names).expect("capabilities");
        assert_eq!(grant.to_string(), names.join(","));
        let again = Grant::parse(grant.to_string().split(',')).expect("capabilities");
        assert_eq!(again, grant);
        assert!(grant.reads("Match") && grant.writes("Sprite") && !grant.writes("Match"));
        assert!(grant.has(&Capability::View) && !grant.has(&Capability::Patch));
        assert!(!grant.has(&Capability::Write(None)));
        let asked = Grant::parse(["read:Match", "write:Match", "write"]).expect("capabilities");
        let beyond: Vec<String> = asked.beyond(&grant).map(ToString::to_string).collect();
        assert_eq!(beyond, ["write:Match", "write"]);
        assert!(Grant::all().beyond(&Grant::all()).next().is_none());
        for name in ["reed", "read:", "write:", "view:Shard", ""] {
            let refused = name.parse::<Capability>().expect_err("not a capability");
            assert_eq!(refused.code(), "grant.unknown", "{name}");
        }
        for (index, (_, capability)) in OWN.iter().enumerate() {
            assert_eq!(own_bit(capability), Some(1u16 << index));
        }
    }

    #[test]
    fn large_indexed_grant_deduplicates_and_checks_fast() {
        let mut names = Vec::with_capacity(10_008);
        for i in 0..5_000 {
            names.push(format!("read:Comp{i:05}"));
        }
        for i in 0..5_000 {
            names.push(format!("write:Comp{i:05}"));
        }
        // Duplicates interspersed, preserving first-seen order.
        names.push("read:Comp00000".to_owned());
        names.push("write:Comp04999".to_owned());
        names.push("view".to_owned());
        names.push("view".to_owned());
        names.push("quit".to_owned());
        names.push("quit".to_owned());

        let grant = Grant::parse(&names).expect("capabilities");
        assert_eq!(grant.iter().count(), 10_002);
        assert!(grant.writes_any());
        assert!(!Grant::parse(["read:A", "view"]).expect("cap").writes_any());
        assert!(Grant::parse(["write"]).expect("cap").writes_any());

        assert!(grant.reads("Comp00000"));
        assert!(grant.reads("Comp04999"));
        assert!(!grant.reads("Comp05000"));
        assert!(grant.writes("Comp00000"));
        assert!(grant.writes("Comp04999"));
        assert!(!grant.writes("Comp05000"));
        assert!(grant.has(&Capability::Read(Some("Comp02500".to_owned()))));
        assert!(grant.has(&Capability::Write(Some("Comp02500".to_owned()))));
        assert!(!grant.has(&Capability::Read(None)));
        assert!(!grant.has(&Capability::Write(None)));
        assert!(grant.has(&Capability::View));
        assert!(grant.has(&Capability::Quit));
        assert!(!grant.has(&Capability::Patch));

        let asked = Grant::parse([
            "read:Comp01234",
            "write:Comp04321",
            "read:Missing",
            "write:Missing",
            "view",
            "patch",
        ])
        .expect("asked");
        let beyond: Vec<String> = asked.beyond(&grant).map(ToString::to_string).collect();
        assert_eq!(beyond, ["read:Missing", "write:Missing", "patch"]);

        // First-seen order preserved across duplicates.
        let dup = Grant::parse(["write:B", "read:A", "write:B", "play", "read:A", "play"])
            .expect("dedup");
        assert_eq!(dup.to_string(), "write:B,read:A,play");
    }
}
