//! Game draws whose mesh and shader can be found again after a local restart.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Again, again};
use crate::ecs::{BytesDigest, text_digest};
use crate::{MeshDraw, World};

/// A digest of the actual slot assignments. Asset notes give only cumulative counts.
/// A reloaded model or an engine image can reserve slots without its own note.
pub(super) fn texture_slots(world: &World, count: u32) -> u64 {
    let assets = world.assets();
    let mut digest = BytesDigest::new(8 * u64::from(count));
    for index in 0..count {
        let path = assets
            .texture_at(index)
            .and_then(|texture| assets.path(texture));
        digest.update(&path.map_or(0, text_digest).to_le_bytes());
    }
    digest.finish()
}

/// A name includes the vertex and parameter types and sizes, and a shader's blend.
/// Two allocations under one name leave no unambiguous match.
#[derive(Default)]
struct Names<'a>(HashMap<&'a str, Option<u32>>);

impl<'a> Names<'a> {
    fn add(&mut self, name: &'a str, index: u32) {
        self.0
            .entry(name)
            .and_modify(|at| *at = None)
            .or_insert(Some(index));
    }

    fn matched(&self, live: &Self) -> HashMap<u32, u32> {
        self.0
            .iter()
            .filter_map(|(name, &old)| Some((old?, (*live.0.get(name)?)?)))
            .collect()
    }
}

#[derive(Default)]
struct Assets<'a> {
    meshes: Names<'a>,
    removed: HashSet<u32>,
    shaders: Names<'a>,
}

impl<'a> Assets<'a> {
    /// Counts include the asset just added. Slot zero holds the quad or sprite shader.
    fn read(lines: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut assets = Self::default();
        let (mut meshes, mut shaders, mut textures) = (1, 1, 1);
        for line in lines {
            let line = line.strip_prefix("forgotten ").unwrap_or(line);
            if line.starts_with("engine ") || line.starts_with("removed ") {
                match again(line)? {
                    Again::Engine { mesh, index, .. } => {
                        let count = if mesh { &mut meshes } else { &mut shaders };
                        if index < *count {
                            return None;
                        }
                        *count = index.checked_add(1)?;
                    }
                    Again::RemoveMesh(index) => {
                        assets.removed.insert(index);
                    }
                    Again::RemoveTexture(..) | Again::RemoveModel(..) => {}
                    Again::Load { .. } | Again::Forgotten { .. } => return None,
                }
                continue;
            }
            let mut parts = line.strip_prefix("named ").unwrap_or(line).splitn(5, ' ');
            let kind = parts.next()?;
            let m = parts.next()?.parse::<u32>().ok()?;
            let s = parts.next()?.parse::<u32>().ok()?;
            let t = parts.next()?.parse::<u32>().ok()?;
            let name = parts.next()?;
            if m < meshes || s < shaders || t < textures || name.is_empty() {
                return None;
            }
            match kind {
                "mesh" if m > meshes => assets.meshes.add(name, m - 1),
                // A repeated shader add can return an earlier handle, even after other shaders.
                "shader" if s > shaders => assets.shaders.add(name, s - 1),
                "shader" | "model" | "texture" | "font" | "prefab" => {}
                _ => return None,
            }
            (meshes, shaders, textures) = (m, s, t);
        }
        Some(assets)
    }
}

pub(super) struct Draws {
    meshes: HashMap<u32, u32>,
    shaders: HashMap<u32, u32>,
    same_textures: bool,
}

impl Draws {
    pub(super) fn matched(
        saved: &[String],
        live: &[Arc<str>],
        same_textures: bool,
    ) -> Option<Self> {
        let saved = Assets::read(saved.iter().map(String::as_str))?;
        let live = Assets::read(live.iter().map(AsRef::as_ref))?;
        let mut meshes = saved.meshes.matched(&live.meshes);
        meshes.retain(|old, new| !saved.removed.contains(old) && !live.removed.contains(new));
        let shaders = saved.shaders.matched(&live.shaders);
        if meshes.is_empty() || shaders.is_empty() {
            return None;
        }
        Some(Self {
            meshes,
            shaders,
            same_textures,
        })
    }

    pub(super) fn restore(&self, draw: MeshDraw) -> Option<MeshDraw> {
        let (mesh, shader, batched, culls, params) = draw.parts();
        // Parameters are opaque. They may hold texture indices that can't be rewritten.
        if !params.is_empty() && !self.same_textures {
            return None;
        }
        MeshDraw::from_parts(
            *self.meshes.get(&mesh)?,
            *self.shaders.get(&shader)?,
            batched,
            culls,
            params,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draw_needs_matching_layouts_and_live_handles() {
        let count = 17;
        let saved = [
            format!("mesh 2 1 {count} bridge V 8"),
            format!("shader 2 2 {count} my shader V 8 P 4 Opaque"),
            format!("texture 2 2 {} water.png", count + 1),
        ];
        let draw = MeshDraw::from_parts(1, 1, true, true, &[1; 4]).unwrap();
        let mut live = vec![
            Arc::from("engine shader 1 text"),
            Arc::from(format!("font 1 2 {count} new font.ttf")),
            Arc::from(format!("mesh 2 2 {count} bridge V 8")),
            Arc::from(format!("shader 2 3 {count} my shader V 8 P 4 Opaque")),
            Arc::from(format!("named texture 2 3 {} water.png", count + 1)),
        ];
        let restore = |live: &[Arc<str>]| Draws::matched(&saved, live, true)?.restore(draw);
        let expected = MeshDraw::from_parts(1, 2, true, true, &[1; 4]);
        assert_eq!(restore(&live), expected);
        for (at, changed) in [
            (2, format!("mesh 2 2 {count} bridge W 8")),
            (3, format!("shader 2 3 {count} my shader V 8 Q 4 Opaque")),
            (3, format!("shader 2 3 {count} my shader V 8 P 4 Alpha")),
        ] {
            let mut other = live.clone();
            other[at] = changed.into();
            assert_eq!(restore(&other), None);
        }
        let shifted = Draws::matched(&saved, &live, false).unwrap();
        assert_eq!(shifted.restore(draw), None);
        assert!(
            shifted
                .restore(MeshDraw::from_parts(1, 1, true, true, &[]).unwrap())
                .is_some()
        );
        live.push(Arc::from("removed mesh 1"));
        assert_eq!(restore(&live), None);
    }
}
