//! The game's assets, as the API's `assets` lists them after each change.
//!
//! The Inspector shows an asset by the path listed for its ID. The Assets panel shows the ID file
//! of each asset listed with a problem.
//!
//! A listing reads the game's whole asset database on its main thread. So the editor lists once as
//! a game serves, then only once the view's memory says the database changed
//! ([`Reader::asset_changes`]). Before the memory says, as before the view is shared or from an
//! older game, it lists every second.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gg_api::view::Reader;
use gg_api::{AssetList, ListedAsset};
use serde_json::{Value, json};

use super::Game;
use super::logs::Level;

/// How often the assets are listed while the game doesn't say when they change, as often as the
/// Assets panel lists its folder.
pub(super) const ASSETS_EVERY: Duration = Duration::from_secs(1);

/// The most assets a page asks for, which is the most `assets` lists.
const PAGE: usize = 10_000;

/// A listing of the game's assets, read a page at a time.
#[derive(Default)]
pub(super) struct Listing {
    /// The pages read of the listing under way. `None` between listings.
    reading: Option<Vec<ListedAsset>>,
    /// Whether an `assets` waits for its answer. Only one waits at a time.
    asking: bool,
    /// When the last listing began, and the game's count of its asset changes then, if it said.
    pub(super) at: Option<Instant>,
    changes: Option<u64>,
    /// Whether the game refused `assets`. The editor asks it no more until another game serves.
    refused: bool,
}

impl Game {
    /// Asks the game for a page of its assets, while one serves and no page waits.
    ///
    /// The page is the next of the listing under way, or the first of a new one. A new one begins
    /// as the game serves, and then once the game's count of its asset changes moves. While the
    /// game doesn't say the count, one begins [`ASSETS_EVERY`] after the last began.
    pub(super) fn ask_assets(&mut self) {
        let listing = &mut self.listing;
        let Some(talker) = &self.talker else {
            return;
        };
        if listing.asking || listing.refused {
            return;
        }
        let changes = self.reader.as_ref().and_then(Reader::asset_changes);
        let due = match (listing.at, changes) {
            (None, _) => true,
            (Some(_), Some(changes)) => listing.changes != Some(changes),
            (Some(at), None) => at.elapsed() >= ASSETS_EVERY,
        };
        let skip = match &listing.reading {
            Some(read) => read.len(),
            None if due => {
                (listing.at, listing.changes) = (Some(Instant::now()), changes);
                listing.reading = Some(Vec::new());
                0
            }
            None => return,
        };
        talker.ask("assets", json!({"skip": skip, "take": PAGE}));
        listing.asking = true;
    }

    /// Takes the game's refusal of an `assets`. The listing ends, and no other begins.
    pub(super) fn assets_refused(&mut self) {
        let listing = &mut self.listing;
        (listing.asking, listing.reading, listing.refused) = (false, None, true);
    }

    /// Takes `answer`, the game's answer to an `assets`, a page of the listing.
    ///
    /// Once the listing has the page's count, the Inspector's link and the Paint tool's palette name
    /// the listed assets' paths by ID, and the Assets panel takes the problems.
    pub(super) fn take_assets(&mut self, answer: Value) {
        let listing = &mut self.listing;
        listing.asking = false;
        let page = match serde_json::from_value::<AssetList>(answer) {
            Ok(page) => page,
            Err(error) => {
                listing.reading = None;
                let message = format!("`assets`: an answer that isn't one: {error}");
                self.log(Level::Error, message);
                return;
            }
        };
        let read = listing.reading.get_or_insert_with(Vec::new);
        let more = !page.assets.is_empty() && read.len() + page.assets.len() < page.total;
        read.extend(page.assets);
        if more {
            return;
        }
        let listed = listing.reading.take().expect("being read");
        let paths: HashMap<String, String> = (listed.iter())
            .filter_map(|asset| Some((asset.id.clone()?, asset.path.clone())))
            .collect();
        self.view.paint.sheets.assets.clone_from(&paths);
        self.view.link.name_assets(paths);
        if let Some(assets) = &mut self.assets {
            assets.take_listed(&listed);
        }
    }
}
