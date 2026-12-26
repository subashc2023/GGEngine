//! Light as paths traced find it: a view's reference, kept from run to run, and the parts of it
//! that the raster draws apart.

use std::fs;
use std::sync::PoisonError;

use gg_api::Failure;
use gg_lab::table::Part;
use gg_lab::{Image, Surfaces, mixed, score, score_part};
use serde_json::{Value, json};

use super::game::{Game, TICKS, View};
use super::{Lab, SKIPPED, Subject, VERSION, failed, filed, key, read_light, slug, told};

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

/// How many times light is traced before a pixel that can't be light fails the run. Under
/// KosmicKrisp, 1 of 55 references of 4,096 paths a pixel had one.
const TRIES: u32 = 3;

impl Lab<'_> {
    /// `subject`'s traced light and its noise's score, traced now unless it's kept.
    pub(super) fn reference(
        &self,
        game: &mut Game,
        subject: &Subject<'_>,
        surfaces: &Surfaces,
    ) -> Result<(Image, f32), Failure> {
        // Between captures, the viewport goes on showing paths traced, so the second capture goes
        // on from the first.
        let trace = |game: &mut Game, path: &std::path::Path| {
            game.viewport(json!({"view_mode": "path_traced"}))?;
            let half_path = path.with_extension("half.pfm");
            let half = game.capture(&half_path, json!({"paths": self.asked.paths / 2}))?;
            let whole = game.capture(path, json!({"paths": self.asked.paths}))?;
            game.viewport(json!({"view_mode": null}))?;
            let first = read_light(&half_path);
            crate::ops::remove_if_present(&half_path);
            let taken = |of: &gg_api::Captured| of.paths.unwrap_or_default();
            // A few paths a frame may take both captures past what was asked, at once.
            if taken(&half) >= taken(&whole) {
                return Ok(0.0);
            }
            let (whole_paths, half_paths) = (taken(&whole), taken(&half));
            score::noise(
                &read_light(path)?,
                whole_paths,
                &first?,
                half_paths,
                surfaces,
            )
            .map_err(|why| failed(format!("{}: {why}", subject.name)))
        };
        self.kept(game, subject, Of::Whole, trace)
    }

    /// The paths a pixel the light `of` a kind takes.
    fn paths(&self, of: Of) -> u32 {
        match of {
            Of::Whole => self.asked.paths,
            Of::Straight | Of::Lights | Of::Emitters => (self.asked.paths / PARTS_FEWER).max(1),
        }
    }

    /// `subject`'s light `of` a kind and the number kept with it, by what `trace` writes and
    /// answers unless they're kept.
    fn kept(
        &self,
        game: &mut Game,
        subject: &Subject<'_>,
        of: Of,
        trace: impl Fn(&mut Game, &std::path::Path) -> Result<f32, Failure>,
    ) -> Result<(Image, f32), Failure> {
        let asked = self.asked;
        let paths = self.paths(of);
        let key = key(&[
            ("version", VERSION),
            ("tracer", subject.tracer),
            ("files", subject.digest),
            ("view", subject.name),
            ("viewpoint", subject.seen),
            ("size", &format!("{}x{}", asked.size[0], asked.size[1])),
            ("paths", &paths.to_string()),
            ("ticks", &TICKS.to_string()),
            ("of", of.name()),
        ]);
        let stem = format!("{}-{}-{key}", slug(subject.name), of.name());
        let path = self.references.join(format!("{stem}.pfm"));
        let beside = self.references.join(format!("{stem}.json"));
        let told_before = fs::read_to_string(&beside).ok();
        let noise = told_before
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|kept| kept["noise"].as_f64());
        if !asked.fresh
            && let Some(noise) = noise
            && path.is_file()
        {
            return Ok((read_light(&path)?, noise as f32));
        }
        told(&format!(
            "{}: tracing {} paths a pixel ({})",
            subject.name,
            paths,
            of.name()
        ));
        let noise = {
            let _tracing = self.tracing.lock().unwrap_or_else(PoisonError::into_inner);
            // Without it, what a run leaves here isn't kept.
            crate::ops::remove_if_present(&beside);
            let mut tried = 1;
            loop {
                let noise = trace(game, &path)?;
                let Some([x, y]) = gg_lab::stray(&read_light(&path)?) else {
                    break noise;
                };
                let lost = format!(
                    "{}: the pixel at {x}, {y} is brighter than any light, a value the GPU lost",
                    subject.name
                );
                if tried == TRIES {
                    return Err(failed(format!("{lost}, in each of {TRIES} traces")));
                }
                told(&format!("{lost}; tracing again"));
                tried += 1;
            }
        };
        let about = json!({
            "view": subject.name,
            "of": of.name(),
            "size": asked.size,
            "paths": paths,
            "tracer": subject.tracer,
            "noise": noise,
        });
        // Written last, so a reference without it isn't whole.
        filed(fs::write(&beside, format!("{about}\n")), "write", &beside)?;
        Ok((read_light(&path)?, noise))
    }

    /// How far `view` is off by parts of its light, each the same light in both. `whole` is its
    /// traced light.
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
        subject: &Subject<'_>,
        view: &View,
        whole: &Image,
        surfaces: &Surfaces,
    ) -> Result<Vec<Part>, Failure> {
        let without = |more: &[&str]| {
            let skip = [&SKIPPED[..], more].concat();
            json!({ "skip": skip })
        };
        let straight = |game: &mut Game, of: Of| {
            let trace = |game: &mut Game, path: &std::path::Path| {
                let asked = json!({
                    "view_mode": "path_traced",
                    "bounces": 0,
                    "paths": self.paths(of),
                });
                game.capture(path, asked)?;
                Ok(0.0)
            };
            Ok::<_, Failure>(self.kept(game, subject, of, trace)?.0)
        };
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
