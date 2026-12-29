//! Sand grids' textures: a pixel a cell, written where cells changed since the last frame.
//!
//! It's drawing's alone, outside the world: a texture follows whatever world a frame draws,
//! rewound, restored or another, by comparing its cells with those it last wrote.

use gg_core::math::linear_to_srgb;
use gg_renderer::{Texture, Textures};

use crate::codes;
use crate::sand::{CHUNK, raw_cells};
use crate::tile_gen::mix;
use crate::{Entity, EntityId, Sand, SandMaterial, World};

/// The textures the frames draw grids with, kept from frame to frame.
///
/// A frame writes each chunk whose cells differ from what its texture shows. So a settled grid
/// costs a comparison of its cells, and a frame allocates nothing once its buffers have grown. A
/// grid gone leaves its texture for the next grid of its size, because a renderer never reuses a
/// texture's slot.
#[derive(Default)]
pub(crate) struct SandTextures {
    shown: Vec<Shown>,
    /// Textures no grid shows, with their sizes.
    spare: Vec<(Texture, [u32; 2])>,
    /// A chunk's pixels, as written.
    pixels: Vec<u8>,
    /// Frames prepared, which tell a grid seen this frame.
    frame: u64,
    /// Grids that couldn't get a texture, kept until their size changes, they leave, a spare of
    /// their size arrives, or a full renderer has room again.
    failed: Vec<Failed>,
}

/// A grid that failed to get a texture, so later frames skip rebuilding its pixels and warning.
struct Failed {
    id: EntityId,
    size: [u32; 2],
    /// Whether creation failed because the renderer had no texture slots left.
    full: bool,
    /// The frame that last saw it.
    seen: u64,
}

/// A grid's texture.
struct Shown {
    id: EntityId,
    texture: Texture,
    size: [u32; 2],
    /// The cells the texture shows.
    cells: Vec<u16>,
    /// RGBA8 by material and shade's top 3 bits: `material * 8 + shade`.
    palette: Vec<[u8; 4]>,
    /// A digest of the colors the palette was made of.
    colors: u64,
    /// The frame that last saw it.
    seen: u64,
}

/// Shades a palette tells apart: a shade's top 3 bits.
const SHADES: usize = 8;

impl SandTextures {
    /// Writes into `textures` what changed of each of `world`'s grids since the last frame, making
    /// a texture for a grid that has none.
    pub(crate) fn prepare(&mut self, world: &World, textures: &mut Textures) {
        if world.component::<Sand>().is_none() && self.shown.is_empty() && self.failed.is_empty() {
            return;
        }
        let _zone = gg_core::zone!();
        self.frame += 1;
        for (entity, sand) in world.query::<(Entity, &Sand)>() {
            let Some(id) = world.id(entity) else {
                continue;
            };
            let size = [sand.cells.width(), sand.cells.height()];
            if size.contains(&0) {
                continue;
            }
            let at = self.shown.iter().position(|shown| shown.id == id);
            let at = match at {
                Some(at) if self.shown[at].size == size => at,
                found => {
                    if let Some(at) = found {
                        let gone = self.shown.swap_remove(at);
                        self.spare.push((gone.texture, gone.size));
                    }
                    if let Some(at) = self.failed.iter().position(|failed| failed.id == id) {
                        let retry = self.failed[at].size != size
                            || self.spare.iter().any(|&(_, spare)| spare == size)
                            || (self.failed[at].full && textures.room() > 0);
                        if !retry {
                            self.failed[at].seen = self.frame;
                            continue;
                        }
                        self.failed.swap_remove(at);
                    }
                    match self.show(id, sand, textures) {
                        Ok(at) => at,
                        Err(full) => {
                            self.failed.push(Failed {
                                id,
                                size,
                                full,
                                seen: self.frame,
                            });
                            continue;
                        }
                    }
                }
            };
            let shown = &mut self.shown[at];
            shown.seen = self.frame;
            shown.write(sand, textures, &mut self.pixels);
        }
        let frame = self.frame;
        let mut i = 0;
        while i < self.shown.len() {
            if self.shown[i].seen == frame {
                i += 1;
                continue;
            }
            let gone = self.shown.swap_remove(i);
            self.spare.push((gone.texture, gone.size));
        }
        let mut i = 0;
        while i < self.failed.len() {
            if self.failed[i].seen == frame {
                i += 1;
                continue;
            }
            self.failed.swap_remove(i);
        }
    }

    /// The texture grid `id` draws with, and its size in cells.
    pub(super) fn texture(&self, id: EntityId) -> Option<(Texture, [u32; 2])> {
        let shown = self.shown.iter().find(|shown| shown.id == id)?;
        Some((shown.texture, shown.size))
    }

    /// Shows grid `id` of `sand`, in a spare texture of its size or a new one, and returns where
    /// it is among those shown. Fails with whether the renderer had no texture slots left.
    fn show(&mut self, id: EntityId, sand: &Sand, textures: &mut Textures) -> Result<usize, bool> {
        let size = [sand.cells.width(), sand.cells.height()];
        let spare = self.spare.iter().position(|&(_, spare)| spare == size);
        if spare.is_none() && textures.room() == 0 {
            tracing::warn!(
                code = codes::SAND_NO_TEXTURE.as_str(),
                entity = %id,
                "sand grid {id} draws nothing: the renderer holds no more textures"
            );
            return Err(true);
        }
        let mut shown = Shown {
            id,
            texture: Texture::WHITE,
            size,
            cells: raw_cells(&sand.cells).to_vec(),
            palette: Vec::new(),
            colors: 0,
            seen: self.frame,
        };
        shown.paint(&sand.materials);
        let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
        for &cell in &shown.cells {
            pixels.extend_from_slice(&shown.color(cell));
        }
        match spare {
            Some(spare) => {
                shown.texture = self.spare.swap_remove(spare).0;
                textures.write(shown.texture, [0, 0], size, &pixels);
            }
            None => {
                let name = format!("sand {id}");
                match textures.add_written(&name, size, &pixels) {
                    Ok(texture) => shown.texture = texture,
                    Err(error) => {
                        tracing::warn!(
                            code = codes::SAND_NO_TEXTURE.as_str(),
                            entity = %id,
                            "sand grid {id} draws nothing: {error:#}"
                        );
                        return Err(textures.room() == 0);
                    }
                }
            }
        }
        self.shown.push(shown);
        Ok(self.shown.len() - 1)
    }
}

impl Shown {
    /// Writes each chunk of `sand` whose cells differ from what the texture shows, with `pixels`
    /// to hold a chunk's.
    fn write(&mut self, sand: &Sand, textures: &mut Textures, pixels: &mut Vec<u8>) {
        let repainted = self.paint(&sand.materials);
        let [width, height] = self.size;
        let cells = raw_cells(&sand.cells);
        let (across, down) = (width.div_ceil(CHUNK), height.div_ceil(CHUNK));
        for cy in 0..down {
            for cx in 0..across {
                let (x0, y0) = (cx * CHUNK, cy * CHUNK);
                let (x1, y1) = ((x0 + CHUNK).min(width), (y0 + CHUNK).min(height));
                let rows = |y: u32| {
                    let start = (y * width + x0) as usize;
                    start..start + (x1 - x0) as usize
                };
                let changed = repainted || (y0..y1).any(|y| cells[rows(y)] != self.cells[rows(y)]);
                if !changed {
                    continue;
                }
                pixels.clear();
                for y in y0..y1 {
                    let row = rows(y);
                    self.cells[row.clone()].copy_from_slice(&cells[row.clone()]);
                    for &cell in &cells[row] {
                        pixels.extend_from_slice(&self.color(cell));
                    }
                }
                textures.write(self.texture, [x0, y0], [x1 - x0, y1 - y0], pixels);
            }
        }
    }

    /// Makes the palette of `materials`' colors if they changed. Returns whether they did.
    fn paint(&mut self, materials: &[SandMaterial]) -> bool {
        let mut digest = 0x6a09_e667_f3bc_c909u64;
        for material in materials.iter().take(256) {
            for word in material.color.to_array().map(f32::to_bits) {
                digest = mix(digest ^ u64::from(word));
            }
            digest = mix(digest ^ u64::from(material.shade.to_bits()));
        }
        if digest == self.colors && !self.palette.is_empty() {
            return false;
        }
        self.colors = digest;
        self.palette.clear();
        self.palette.resize(256 * SHADES, [0; 4]);
        for (index, material) in materials.iter().enumerate().take(256) {
            for level in 0..SHADES {
                let darker =
                    1.0 - material.shade.clamp(0.0, 1.0) * level as f32 / (SHADES - 1) as f32;
                let color = material.color;
                let channel = |linear: f32| {
                    (linear_to_srgb((linear * darker).clamp(0.0, 1.0)) * 255.0).round() as u8
                };
                self.palette[index * SHADES + level] = [
                    channel(color.x),
                    channel(color.y),
                    channel(color.z),
                    (color.w.clamp(0.0, 1.0) * 255.0).round() as u8,
                ];
            }
        }
        true
    }

    /// The RGBA8 that `cell` shows.
    fn color(&self, cell: u16) -> [u8; 4] {
        let (material, shade) = (usize::from(cell & 0xff), usize::from(cell >> 13));
        self.palette[material * SHADES + shade]
    }
}

#[cfg(test)]
mod tests {
    use gg_renderer::Textures;

    use super::SandTextures;
    use crate::ecs::Operation;
    use crate::edits::Edit;
    use crate::reflect::{Reflect, Value};
    use crate::{Context, Sand, SandCells, SandForm, SandMaterial, SandShape, World};

    /// A frame between two edits of a grid's size shows it at the size it has, and loses none of
    /// the cells drawn by hand.
    #[test]
    fn a_frame_keeps_a_drawn_grid_s_cells() {
        let mut cx = Context::seeded(1);
        let drawn = "4x1:0*3,1";
        let cells = SandCells::from_value(&Value::String(drawn.to_owned())).expect("cells");
        let entity = cx.world_mut().spawn((Sand {
            height: 1,
            cells,
            ..Sand::default()
        },));
        for width in [1, 4] {
            let sand = cx.world_mut().get_mut::<Sand>(entity).expect("alive");
            sand.width = width;
            cx.draw_world(1.0, 0.0, 0);
            let cells = &cx.world().get::<Sand>(entity).expect("alive").cells;
            assert_eq!((cells.width(), &*cells.text()), (width, drawn));
            assert_eq!(cells.material(width - 1, 0), Some(u8::from(width == 4)));
        }
    }

    /// Edits leave a grid the cells its last shapes painted, whether a frame drew between them, as
    /// in a run, or none did, as in its replay.
    #[test]
    fn edits_leave_a_grid_alike_without_frames() {
        let row = |y: i32| SandShape {
            material: "rock".into(),
            form: SandForm::Rect {
                x: 0,
                y,
                width: 4,
                height: 1,
            },
            ..SandShape::default()
        };
        let material = |name: &str| SandMaterial {
            name: name.into(),
            ..SandMaterial::default()
        };
        for frames in [true, false] {
            let mut cx = Context::seeded(1);
            let mut sand = Sand {
                width: 4,
                height: 2,
                materials: ["air", "rock"].map(material).into(),
                shapes: vec![row(0)],
                ..Sand::default()
            };
            sand.make();
            // As a run restored from a snapshot reads it.
            let sand = Sand::from_value(&sand.to_value()).expect("read back");
            let entity = cx.world_mut().spawn((sand,));
            let id = cx.world().id(entity).expect("alive");
            for shapes in [vec![row(1)], vec![]] {
                if frames {
                    cx.draw_world(1.0, 0.0, 0);
                }
                let set = Operation::Set {
                    entity: id,
                    component: "Sand".into(),
                    path: "shapes".into(),
                    value: shapes.to_value(),
                };
                let edit = Edit::Apply {
                    author: "someone".into(),
                    operations: vec![set],
                };
                cx.apply_edit(edit).expect("applied");
            }
            let cells = &cx.world().get::<Sand>(entity).expect("alive").cells;
            assert_eq!(cells.text(), "4x2:0*4,1*4", "{frames}");
        }
    }

    /// A grid that can't get a texture warns `sand.no_texture` once across repeated frames and
    /// recovers when room returns.
    #[test]
    fn full_textures_warns_once_per_grid_and_recovers() {
        let mut world = World::default();
        let entity = world.spawn((Sand {
            width: 8,
            height: 8,
            materials: vec![SandMaterial::default()],
            ..Sand::default()
        },));
        crate::sand::step(&mut world);
        let id = world.id(entity).expect("alive");

        let mut full = Textures::default();
        let pixel = [0u8; 4];
        while full.room() > 0 {
            full.add_written("fill", [1, 1], &pixel).expect("fits");
        }

        let logged = crate::testing::logged();
        let mut sand = SandTextures::default();
        for _ in 0..5 {
            sand.prepare(&world, &mut full);
        }
        let warnings: Vec<_> = logged
            .codes
            .try_iter()
            .filter(|code| code == "sand.no_texture")
            .collect();
        assert_eq!(warnings.len(), 1, "warned once while full");
        assert!(sand.texture(id).is_none());

        let mut fresh = Textures::default();
        sand.prepare(&world, &mut fresh);
        assert!(sand.texture(id).is_some(), "recovered when room returned");
    }
}
