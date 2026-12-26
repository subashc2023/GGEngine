//! Light as paths traced find it: a view's reference, kept from run to run, and the parts of it
//! that the raster draws apart.
//!
//! A reference is kept with its pilot, its first [`PILOT`] paths a pixel. Each run traces the pilot
//! again. The same paths through the same light give the same image, so a pilot that comes out as it
//! was says that the rest would too, whatever changed since. One that doesn't has the view traced
//! anew. So what paths read needs no list, and a change that no path sees costs nothing.

use std::fs;
use std::path::PathBuf;
use std::sync::PoisonError;

use gg_api::Failure;
use gg_lab::table::Part;
use gg_lab::traced::{lost, same_light, stray};
use gg_lab::{Image, Surfaces, mixed, score, score_part};
use serde_json::{Value, json};

use super::game::{Game, View};
use super::{Lab, SKIPPED, VERSION, failed, filed, read_light, slug, told};

/// The part of a view's light a reference holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    /// All of it, as far as paths bounce by themselves.
    Whole,
    /// What came straight from lights, emitters and the sky.
    Straight,
    /// The same without the sky.
    Lights,
    /// The same without the sky and the lights: what emitters give off, seen and straight from
    /// them.
    Emitters,
}

impl Of {
    fn name(self) -> &'static str {
        match self {
            Self::Whole => "whole",
            Self::Straight => "straight",
            Self::Lights => "lights",
            Self::Emitters => "emitters",
        }
    }
}

/// How many times fewer paths a pixel the parts of a view's light take than all of it: light that
/// doesn't bounce has little noise.
const PARTS_FEWER: u32 = 4;

/// The paths a pixel of a reference's pilot. Over a view of 1280x720 they are some 4 million, so few
/// changes to its light miss them all.
const PILOT: u32 = 4;

/// How many times light is traced before a pixel that a GPU loses each time fails the run.
///
/// Under KosmicKrisp, 1 of 55 references of 4,096 paths a pixel lost one, and each of a view in fog
/// some 30. The same paths give the same image, so another trace has what the first lost, unless it
/// loses the same pixel.
const TRIES: u32 = 3;

/// The files of a reference, which its light's own pilot names.
struct Files {
    light: PathBuf,
    pilot: PathBuf,
    /// Its noise's score and what it's of, written last: a reference without it isn't whole.
    about: PathBuf,
}

impl Lab<'_> {
    /// The traced light of the view `name` and its noise's score, traced now unless it's kept.
    pub(super) fn reference(
        &self,
        game: &mut Game,
        name: &str,
        surfaces: &Surfaces,
    ) -> Result<(Image, f32), Failure> {
        let whole = self.kept(game, name, Of::Whole, surfaces)?;
        game.viewport(json!({"view_mode": null}))?;
        Ok(whole)
    }

    /// The paths a pixel the light `of` a kind takes.
    fn paths(&self, of: Of) -> u32 {
        match of {
            Of::Whole => self.asked.paths,
            Of::Straight | Of::Lights | Of::Emitters => (self.asked.paths / PARTS_FEWER).max(1),
        }
    }

    /// The files of the reference whose names start with `stem`, and with what its `pilot` says.
    fn files(&self, stem: &str, pilot: &Image) -> Files {
        let bytes: Vec<u8> = (pilot.pixels.as_flattened().iter())
            .flat_map(|light| light.to_le_bytes())
            .collect();
        let stem = format!("{stem}-{}", &gg_sha256::sha256(&bytes)[..16]);
        let file = |ending: &str| self.references.join(format!("{stem}.{ending}"));
        Files {
            light: file("pfm"),
            pilot: file("pilot.pfm"),
            about: file("json"),
        }
    }

    /// The reference whose names start with `stem` and whose pilot is of the same light as `pilot`,
    /// and its noise's score.
    fn found(&self, stem: &str, pilot: &Image) -> Option<(Image, f32)> {
        let entries = fs::read_dir(&self.references).ok()?;
        let paths = entries.flatten().map(|entry| entry.path());
        let named = paths.filter_map(|path| {
            let name = path
                .file_name()?
                .to_str()?
                .strip_suffix(".json")?
                .to_owned();
            // The pilot's digest and nothing more, because another size's stem may start with this one.
            let digest = name.strip_prefix(stem)?.strip_prefix('-')?;
            (!digest.contains('-')).then_some(name)
        });
        // One that can't be read is as good as none.
        let light = |name: &str, ending: &str| {
            read_light(&self.references.join(format!("{name}.{ending}"))).ok()
        };
        named.into_iter().find_map(|name| {
            if !same_light(&light(&name, "pilot.pfm")?, pilot) {
                return None;
            }
            let about = fs::read(self.references.join(format!("{name}.json"))).ok()?;
            let about: Value = serde_json::from_slice(&about).ok()?;
            Some((light(&name, "pfm")?, about["noise"].as_f64()? as f32))
        })
    }

    /// The light `of` a kind of the view `name`, and its noise's score, or 0 for a part of the light.
    fn kept(
        &self,
        game: &mut Game,
        name: &str,
        of: Of,
        surfaces: &Surfaces,
    ) -> Result<(Image, f32), Failure> {
        let asked = self.asked;
        let paths = self.paths(of);
        let [width, height] = asked.size;
        let stem = format!(
            "{}-{}-{width}x{height}-{paths}-v{VERSION}",
            slug(name),
            of.name()
        );
        // As few as a run of a few paths halves into.
        let pilot = PILOT.min(paths / 2).max(1);
        let _tracing = self.tracing.lock().unwrap_or_else(PoisonError::into_inner);
        // Before the viewport shows paths, which would take more than a pilot has before it's captured.
        let (first, taken) = self.traced(game, of, pilot)?;
        if taken != pilot {
            return Err(failed(format!(
                "{name}: asked for {pilot} paths a pixel, the game took {taken}"
            )));
        }
        if !asked.fresh
            && let Some(kept) = self.found(&stem, &first)
        {
            return Ok(kept);
        }
        told(&format!(
            "{name}: tracing {paths} paths a pixel ({})",
            of.name()
        ));
        // All of a view's light goes on from its first half, whose difference to the rest is its noise.
        // Between the two, the viewport goes on showing paths. So either may have a few paths more than
        // it asked for, and where few are asked for, both may have as many.
        let halves = |game: &mut Game| {
            let half = match of {
                Of::Whole => {
                    game.viewport(json!({"view_mode": "path_traced"}))?;
                    Some(self.traced(game, of, paths / 2)?)
                }
                _ => None,
            };
            let (whole, taken) = self.traced(game, of, paths)?;
            let mut lost_at = stray(&whole);
            lost_at.extend(match &half {
                Some((half, half_taken)) => [
                    lost(&first, pilot, half, *half_taken),
                    lost(half, *half_taken, &whole, taken),
                ]
                .concat(),
                None => lost(&first, pilot, &whole, taken),
            });
            lost_at.sort_unstable();
            lost_at.dedup();
            Ok::<_, Failure>((half, (whole, taken), lost_at))
        };
        let (mut half, (mut whole, taken), mut lost_at) = halves(game)?;
        for tried in 1.. {
            let Some(&at) = lost_at.first() else {
                break;
            };
            let (count, [x, y]) = (lost_at.len(), [at as u32 % width, at as u32 / width]);
            let lost = format!("{name}: the GPU lost light at {count} pixels, as at {x}, {y}");
            if tried == TRIES {
                return Err(failed(format!("{lost}, in each of {TRIES} traces")));
            }
            told(&format!("{lost}; tracing again for them"));
            // Paths start over once a frame shows something else.
            if of == Of::Whole {
                game.viewport(json!({"view_mode": null}))?;
                let shown = game.frames()?;
                game.reach(shown + 3)?;
            }
            let (again_half, (again, _), lost_again) = halves(game)?;
            lost_at.retain(|at| {
                let lost = lost_again.binary_search(at).is_ok();
                if !lost {
                    whole.pixels[*at] = again.pixels[*at];
                    if let (Some((half, _)), Some((again, _))) = (&mut half, &again_half) {
                        half.pixels[*at] = again.pixels[*at];
                    }
                }
                lost
            });
        }
        let noise = match &half {
            Some((half, half_taken)) if *half_taken < taken => {
                score::noise(&whole, taken, half, *half_taken, surfaces)
                    .map_err(|why| failed(format!("{name}: {why}")))?
            }
            _ => 0.0,
        };
        let files = self.files(&stem, &first);
        // Without it, what a run leaves here isn't kept.
        crate::ops::remove_if_present(&files.about);
        for (light, path) in [(&first, &files.pilot), (&whole, &files.light)] {
            filed(fs::write(path, gg_api::pfm::encode(light)), "write", path)?;
        }
        let about = json!({
            "view": name,
            "of": of.name(),
            "size": asked.size,
            "paths": paths,
            "noise": noise,
        });
        let written = fs::write(&files.about, format!("{about}\n"));
        filed(written, "write", &files.about)?;
        Ok((whole, noise))
    }

    /// The view's light `of` a kind by `paths` paths a pixel, and the paths it has: more where the
    /// viewport showed paths before that had taken more.
    fn traced(&self, game: &mut Game, of: Of, paths: u32) -> Result<(Image, u32), Failure> {
        let path = self.out.join(format!("traced-{}.pfm", game.pid()));
        let mut asked = json!({"view_mode": "path_traced", "paths": paths});
        if of != Of::Whole {
            asked["bounces"] = json!(0);
        }
        let taken = game.capture(&path, asked)?.paths;
        let light = read_light(&path);
        crate::ops::remove_if_present(&path);
        Ok((light?, taken.unwrap_or_default()))
    }

    /// How far `view`, named `name`, is off by parts of its light, each the same light in both. `whole` is
    /// its traced light.
    ///
    /// The scene is as `view` captured it, and is left without passes. Each part is a difference
    /// of captures, because neither renderer draws them apart:
    ///
    /// - The raster draws bounced light by itself (`bounce_light`), and paths that bounce no more
    ///   than 0 times find the rest. But the raster counts what comes straight from emitters among
    ///   the bounced, as its probes gather both. So paths in the scene without its lights and sky
    ///   say what emitters give, which moves to the bounced light.
    /// - Reflections stay out, on the raster's side: probes then give all the light a surface
    ///   reflects of others.
    pub(super) fn parts(
        &self,
        game: &mut Game,
        name: &str,
        view: &View,
        whole: &Image,
        surfaces: &Surfaces,
    ) -> Result<Vec<Part>, Failure> {
        let without = |more: &[&str]| {
            let skip = [&SKIPPED[..], more].concat();
            json!({ "skip": skip })
        };
        let straight =
            |game: &mut Game, of: Of| Ok::<_, Failure>(self.kept(game, name, of, surfaces)?.0);
        game.viewport(without(&["reflections"]))?;
        game.settle()?;
        let mut drawn = self.light(game, json!({}))?;
        let bounced = self.light(game, json!({"view_mode": "bounce_light"}))?;
        let traced_straight = straight(game, Of::Straight)?;

        game.viewport(without(&["bounce_light", "reflections", "sky"]))?;
        // An image's sun takes the place of the scene's own, which would light the scene here.
        let mut by_lights = None;
        if !game.with("Light")?.is_empty() && view.look.sky != "Image" {
            game.settle()?;
            by_lights = Some((self.light(game, json!({}))?, straight(game, Of::Lights)?));
        }
        game.viewport(without(&["bounce_light", "lights", "reflections", "sky"]))?;
        game.settle()?;
        let mut given_off = self.light(game, json!({}))?;
        let covered = self.surfaces(game)?;
        gg_lab::blackened(&mut given_off, &covered);
        if view.look.sky == "ClearColor" {
            gg_lab::blackened(&mut drawn, &covered);
        }
        let traced_emitters = straight(game, Of::Emitters)?;

        // What reaches surfaces straight from emitters.
        let emitted = mixed(&[(1.0, &traced_emitters), (-1.0, &given_off)]);
        let mut pairs = vec![
            (
                "straight",
                mixed(&[(1.0, &drawn), (-1.0, &bounced)]),
                mixed(&[(1.0, &traced_straight), (-1.0, &emitted)]),
            ),
            (
                "bounced",
                bounced,
                mixed(&[(1.0, whole), (-1.0, &traced_straight), (1.0, &emitted)]),
            ),
        ];
        if let Some((mut drawn, traced)) = by_lights {
            gg_lab::blackened(&mut drawn, &covered);
            pairs.push((
                "lights",
                mixed(&[(1.0, &drawn), (-1.0, &given_off)]),
                mixed(&[(1.0, &traced), (-1.0, &traced_emitters)]),
            ));
        }
        let scored = pairs.into_iter().filter_map(|(name, ours, theirs)| {
            // A part no light is in has no scores.
            let scores = score_part(&ours, &theirs, whole, surfaces).ok()?;
            Some(Part {
                name: name.to_owned(),
                scores,
            })
        });
        Ok(scored.collect())
    }
}
