//! Checking a shader against the contract games' shaders keep, which Vulkan doesn't check.

use std::collections::HashMap;
use std::mem::offset_of;

use gg_gpu::SHADER_CAPABILITIES;

use super::{
    ARRAY_STRIDE, BASE_INSTANCE, BASE_VERTEX, BINDING, BUFFER_BLOCK, BUILT_IN, DESCRIPTOR_SET,
    DIM_2D, DRAW_INDEX, FRAG_DEPTH, FRAGMENT, INPUT, INSTANCE_INDEX, LOCATION, MATRIX_STRIDE,
    Module, NON_WRITABLE, OFFSET, OUTPUT, PHYSICAL_STORAGE_BUFFER, PUSH_CONSTANT, SAMPLE_MASK,
    STORAGE_BUFFER, Type, UNIFORM, UNIFORM_CONSTANT, VERTEX, VERTEX_INDEX, Variable, instructions,
    words,
};
use crate::mesh::{FrameData, Push};
use crate::shader::Types;

/// How deep the check follows nested types.
///
/// It's far past any type laid out as a Rust type. It's short of the stack a self-holding type
/// would take. Invalid SPIR-V can declare a self-holding type.
const MOST_NESTED: u32 = 64;

/// The most steps the check takes through a type: one per type met, including each array element.
///
/// It's past any vertex, parameters or frame data. It's short of the time and memory billions of
/// fields would take.
const MOST_STEPS: u32 = 1 << 20;

/// Decoration-group opcodes the contract checker and bindless patcher don't expand.
const OP_DECORATION_GROUP: u32 = 73;
const OP_GROUP_DECORATE: u32 = 74;
const OP_GROUP_MEMBER_DECORATE: u32 = 75;

/// Each member of a [`Push`] at its offset, in order, except the final padding word.
const PUSHED: [(u32, &str, Pushed); 10] = [
    (
        offset_of!(Push, clip_from_world) as u32,
        "the matrix from the world to clip space",
        Pushed::Matrix,
    ),
    (
        offset_of!(Push, vertices) as u32,
        "the vertices' address",
        Pushed::Vertices,
    ),
    (
        offset_of!(Push, transforms) as u32,
        "the instances' transforms' address",
        Pushed::Transforms,
    ),
    (
        offset_of!(Push, ids) as u32,
        "the instances' IDs' address",
        Pushed::Ids,
    ),
    (
        offset_of!(Push, params) as u32,
        "the instances' parameters' address",
        Pushed::Params,
    ),
    (
        offset_of!(Push, view) as u32,
        "the view's size in pixels",
        Pushed::View,
    ),
    (
        offset_of!(Push, frame) as u32,
        "the frame's data's address",
        Pushed::Frame,
    ),
    (
        offset_of!(Push, meshlets) as u32,
        "the address of a draw of meshlets",
        Pushed::Meshlets,
    ),
    (
        offset_of!(Push, draw) as u32,
        "which of the culled runs a draw into the visibility buffer is",
        Pushed::Draw,
    ),
    (
        offset_of!(Push, previous) as u32,
        "how many transforms past each instance's its transform the frame before is",
        Pushed::Previous,
    ),
];

const PUSHED_BYTES: usize = size_of::<Push>();

/// What a member of a [`Push`] is.
#[derive(Clone, Copy)]
enum Pushed {
    /// A float4x4.
    Matrix,
    /// The vertices' address, a `V` each.
    Vertices,
    /// The transforms' address, a float4x4 per instance.
    Transforms,
    /// The IDs' address, a uint2 per instance.
    Ids,
    /// The parameters' address, a `P` per instance.
    Params,
    /// A float2.
    View,
    /// The address of the frame's [`FrameData`].
    Frame,
    /// The address of a meshlet draw's uint2s, read by the model shaders' meshlet geometry. 0 for
    /// any other draw.
    Meshlets,
    /// A uint the model shaders' meshlets write into the visibility buffer. 0 for any other draw.
    Draw,
    /// A uint: how many transforms past each instance's transform its last frame's transform is.
    Previous,
}

/// Capabilities games' shaders may reach for that need what the engine doesn't enable. Each is
/// named by what in Slang asks for it. Others are named by number.
const REFUSED_CAPABILITIES: [(u32, &str); 31] = [
    (9, "Float16, for `half`"),
    (10, "Float64, for `double`"),
    (11, "Int64, for 64-bit integers"),
    (22, "Int16, for 16-bit integers"),
    (39, "Int8, for 8-bit integers"),
    (4433, "StorageBuffer16BitAccess, for 16-bit data"),
    (4435, "StoragePushConstant16, for 16-bit data"),
    (4436, "StorageInputOutput16, for 16-bit varyings"),
    (4448, "StorageBuffer8BitAccess, for 8-bit data"),
    (4450, "StoragePushConstant8, for 8-bit data"),
    (2, "Geometry, for `SV_PrimitiveID`"),
    (69, "ShaderLayer, for `SV_RenderTargetArrayIndex`"),
    (70, "ShaderViewportIndex, for `SV_ViewportArrayIndex`"),
    (4439, "MultiView, for `SV_ViewID`"),
    (52, "InterpolationFunction, for `EvaluateAttribute*`"),
    (25, "ImageGatherExtended, for gathers at offsets that vary"),
    (32, "ClipDistance, for `SV_ClipDistance`"),
    (33, "CullDistance, for `SV_CullDistance`"),
    (34, "ImageCubeArray, for arrays of cube maps"),
    (35, "SampleRateShading, for `SV_SampleIndex`"),
    (41, "SparseResidency, for samples' residency status"),
    (42, "MinLod, for samples with a least level of detail"),
    (61, "GroupNonUniform, for wave operations"),
    (62, "GroupNonUniformVote, for wave operations"),
    (63, "GroupNonUniformArithmetic, for wave operations"),
    (64, "GroupNonUniformBallot, for wave operations"),
    (65, "GroupNonUniformShuffle, for wave operations"),
    (66, "GroupNonUniformShuffleRelative, for wave operations"),
    (68, "GroupNonUniformQuad, for quad operations"),
    (4427, "DrawParameters, for `SV_VertexID` and the like"),
    (5379, "DemoteToHelperInvocation, for demoting fragments"),
];

/// Each way `spirv`, as slangc compiled it, breaks the contract for `types`, a line each. Empty if
/// it keeps to it.
pub(in crate::shader) fn breaches(spirv: &[u8], types: &Types) -> Vec<String> {
    check_breaches(spirv, types, true)
}

/// Like [`breaches`], for built-in engine shaders that are not rewritten by `bound_indices`
/// (allowing `circle` and `line`, which sample only `Frame::split.depth` so slangc strips the
/// unused `texture_slots` binding).
#[cfg(test)]
pub(in crate::shader) fn engine_breaches(spirv: &[u8], types: &Types) -> Vec<String> {
    check_breaches(spirv, types, false)
}

fn check_breaches(spirv: &[u8], types: &Types, check_frame_slot_table: bool) -> Vec<String> {
    let Some(module) = Module::read(spirv) else {
        return vec!["it isn't SPIR-V the engine can read".to_owned()];
    };
    let mut breaches = Vec::new();
    check_decoration_groups(spirv, &mut breaches);
    module.check_entry_points(&mut breaches);
    let reads_frame_past_eye = module.check_push_constants(types, &mut breaches);
    module.check_resources(
        check_frame_slot_table && reads_frame_past_eye,
        &mut breaches,
    );
    module.check_interfaces(&mut breaches);
    module.check_capabilities(&mut breaches);
    module.check_writes(&mut breaches);
    // Read or not, each draw's parameters follow the last's. So part of a word would put every
    // later draw's parameters off the words shaders read them by.
    let (size, rust) = types.params();
    if size % 4 != 0 {
        breaches.push(format!(
            "its type of parameters, {rust}, takes {size} bytes, not a whole number of 4-byte \
             words: each draw's go after the last's, which shaders read by words"
        ));
    }
    breaches
}

/// A 32-bit scalar where a type lays it out, and whether it's a float.
pub(super) struct Scalar {
    at: u32,
    pub(super) float: bool,
}

/// What [`Module::scalars`] gathers of a type: its 32-bit scalars, and the steps taken, counted
/// against [`MOST_STEPS`].
pub(super) struct Laid {
    /// Whether an address in a buffer counts as two 32-bit scalars, like the frame's data has them.
    addresses: bool,
    pub(super) scalars: Vec<Scalar>,
    steps: u32,
}

impl Laid {
    pub(super) fn new(addresses: bool) -> Self {
        Self {
            addresses,
            scalars: Vec::new(),
            steps: 0,
        }
    }
}

impl Module {
    /// Gathers into `laid` the 32-bit scalars `ty` is made of.
    ///
    /// It starts from byte `at`, `depth` types deep. A matrix's columns are `matrix_stride` bytes
    /// apart, as a struct says. Errs with what in `ty` isn't a 32-bit scalar, takes the check past
    /// [`MOST_NESTED`] or [`MOST_STEPS`], or lies past 32-bit offsets.
    pub(super) fn scalars(
        &self,
        ty: u32,
        at: u32,
        matrix_stride: Option<u32>,
        depth: u32,
        laid: &mut Laid,
    ) -> Result<(), String> {
        laid.steps += 1;
        if laid.steps > MOST_STEPS {
            return Err(format!(
                "more than {MOST_STEPS} fields, past what the check reads"
            ));
        }
        if depth > MOST_NESTED {
            return Err(format!(
                "types nested more than {MOST_NESTED} deep, as one that holds itself is"
            ));
        }
        let depth = depth + 1;
        match self.types.get(&ty) {
            Some(Type::Int { width: 32, .. }) => laid.scalars.push(Scalar { at, float: false }),
            Some(Type::Float { width: 32 }) => laid.scalars.push(Scalar { at, float: true }),
            Some(Type::Int { width, .. }) => return Err(format!("a {width}-bit integer")),
            Some(Type::Float { width }) => return Err(format!("a {width}-bit float")),
            Some(&Type::Vector { component, count }) => {
                for i in 0..count {
                    self.scalars(component, past(at, i, 4)?, None, depth, laid)?;
                }
            }
            Some(&Type::Matrix { column, count }) => {
                let rows = match self.types.get(&column) {
                    Some(&Type::Vector { count, .. }) => count,
                    _ => return Err("a matrix of what isn't vectors".to_owned()),
                };
                let stride = match matrix_stride {
                    Some(stride) => stride,
                    None => past(0, rows, 4)?,
                };
                for i in 0..count {
                    self.scalars(column, past(at, i, stride)?, None, depth, laid)?;
                }
            }
            Some(&Type::Array { element, length }) => {
                let Some(&length) = self.constants.get(&length) else {
                    return Err("an array of a length given as the pipeline's made".to_owned());
                };
                // The first element, at `at`, gives the stride where no decoration does.
                let mut stride = self.decoration(ty, ARRAY_STRIDE);
                for i in 0..length {
                    let first = laid.scalars.len();
                    let at = past(at, i, stride.unwrap_or(0))?;
                    self.scalars(element, at, None, depth, laid)?;
                    stride.get_or_insert(4 * (laid.scalars.len() - first) as u32);
                }
            }
            Some(Type::Struct { members }) => {
                for (member, &member_type) in (0..).zip(members) {
                    let Some(offset) = self.member_decoration(ty, member, OFFSET) else {
                        let name = self.member_name(ty, member);
                        return Err(format!("{name}, laid out nowhere"));
                    };
                    let stride = self.member_decoration(ty, member, MATRIX_STRIDE);
                    self.scalars(member_type, past(at, 1, offset)?, stride, depth, laid)?;
                }
            }
            Some(Type::RuntimeArray { .. }) => {
                return Err("an array without a length, which no Rust type is".to_owned());
            }
            Some(&Type::Pointer { storage, .. })
                if laid.addresses && storage == PHYSICAL_STORAGE_BUFFER =>
            {
                laid.scalars.push(Scalar { at, float: false });
                laid.scalars.push(Scalar {
                    at: past(at, 1, 4)?,
                    float: false,
                });
            }
            Some(Type::Pointer { .. }) => return Err("an address".to_owned()),
            Some(Type::Bool) => return Err("a bool".to_owned()),
            _ => return Err("what isn't data".to_owned()),
        }
        Ok(())
    }

    /// The size `ty` lays out from byte 0, if it's 32-bit scalars back to back.
    ///
    /// Addresses count among them if `addresses` ([`scalars`](Self::scalars)). Otherwise it gives
    /// why not, naming what `ty` holds.
    fn packed_size(&self, ty: u32, addresses: bool) -> Result<u32, String> {
        let mut laid = Laid::new(addresses);
        self.scalars(ty, 0, None, 0, &mut laid)
            .map_err(|what| format!("hold {what}"))?;
        packed(&laid.scalars)
    }

    /// Whether `ty`, with its columns `matrix_stride` bytes apart, is 16 floats back to back.
    /// That's a float4x4 as slangc lays one out.
    fn is_float4x4(&self, ty: u32, matrix_stride: Option<u32>) -> bool {
        let mut laid = Laid::new(false);
        let laid_out = self.scalars(ty, 0, matrix_stride, 0, &mut laid).is_ok();
        let scalars = &laid.scalars;
        laid_out
            && scalars.len() == 16
            && packed(scalars) == Ok(64)
            && scalars.iter().all(|scalar| scalar.float)
    }

    fn check_entry_points(&self, breaches: &mut Vec<String>) {
        let has = |model, name| {
            (self.entry_points.iter()).any(|entry| entry.model == model && entry.name == name)
        };
        if self.entry_points.len() != 2
            || !has(VERTEX, "vertex_main")
            || !has(FRAGMENT, "fragment_main")
        {
            let names: Vec<&str> = (self.entry_points.iter())
                .map(|entry| entry.name.as_str())
                .collect();
            breaches.push(format!(
                "its entry points are {}, where a shader has `vertex_main`, a vertex shader, and \
                 `fragment_main`, a fragment shader",
                names.join(", ")
            ));
        }
    }

    fn check_push_constants(&self, types: &Types, breaches: &mut Vec<String>) -> bool {
        let blocks: Vec<&Variable> = (self.variables.iter())
            .filter(|variable| variable.storage == PUSH_CONSTANT)
            .collect();
        // slangc leaves them out of a shader that reads none.
        let block = match blocks[..] {
            [] => return false,
            [block] => block,
            _ => {
                breaches.push(format!(
                    "it has {} blocks of push constants, where the engine pushes one",
                    blocks.len()
                ));
                return false;
            }
        };
        let block = self.pointee(block.ty, PUSH_CONSTANT);
        let Some((block, Type::Struct { members })) =
            block.and_then(|block| Some((block, self.types.get(&block)?)))
        else {
            breaches.push("its push constants aren't a struct".to_owned());
            return false;
        };
        let mut reads_frame_past_eye = false;
        for (member, &ty) in (0..).zip(members) {
            let name = self.member_name(block, member);
            let offset = self.member_decoration(block, member, OFFSET);
            let Some(&(pushed_at, pushed, kind)) = PUSHED.get(member as usize) else {
                breaches.push(format!(
                    "it reads {name} from its push constants, past the {PUSHED_BYTES} bytes the \
                     engine pushes"
                ));
                continue;
            };
            if offset != Some(pushed_at) {
                let at = offset.map_or_else(|| "nowhere".to_owned(), |at| format!("byte {at}"));
                breaches.push(format!(
                    "it reads {name} from its push constants at {at}, where the engine pushes \
                     {pushed} at byte {pushed_at}"
                ));
                continue;
            }
            match kind {
                Pushed::Matrix => {
                    let stride = self.member_decoration(block, member, MATRIX_STRIDE);
                    if !self.is_float4x4(ty, stride) {
                        breaches.push(format!(
                            "its push constants' {name} isn't a float4x4, where the engine \
                             pushes {pushed}"
                        ));
                    }
                }
                Pushed::Vertices => {
                    self.check_pointee(ty, "vertices", "vertex type", types.vertex(), breaches);
                }
                Pushed::Transforms => {
                    let transforms = self.pointee(ty, PHYSICAL_STORAGE_BUFFER);
                    let stride = self.decoration(ty, ARRAY_STRIDE);
                    let float4x4 = transforms.is_some_and(|ty| self.is_float4x4(ty, None));
                    if !float4x4 || stride.is_some_and(|stride| stride != 64) {
                        breaches.push(format!(
                            "its push constants' {name} isn't the address of float4x4s, where \
                             the engine pushes {pushed}"
                        ));
                    }
                }
                // Not a struct, because otherwise 8-byte `P* params` declared where the IDs go
                // would read as their address.
                Pushed::Ids | Pushed::Meshlets => {
                    let pointee = self.pointee(ty, PHYSICAL_STORAGE_BUFFER);
                    let stride = self.decoration(ty, ARRAY_STRIDE);
                    let uint2 = pointee.is_some_and(|ty| self.signed_int2(ty) == Some(false));
                    if !uint2 || stride.is_some_and(|stride| stride != 8) {
                        breaches.push(format!(
                            "its push constants' {name} isn't the address of uint2s, where the \
                             engine pushes {pushed}"
                        ));
                    }
                }
                Pushed::Params if types.params_size == 0 => breaches.push(format!(
                    "it reads parameters through {name}, but it's added without them, `()`"
                )),
                Pushed::Params => self.check_pointee(
                    ty,
                    "parameters",
                    "type of parameters",
                    types.params(),
                    breaches,
                ),
                Pushed::View => {
                    let float2 = matches!(self.types.get(&ty), Some(&Type::Vector { component, count: 2 })
                        if self.is_float(component));
                    if !float2 {
                        breaches.push(format!(
                            "its push constants' {name} isn't a float2, where the engine pushes \
                             {pushed}"
                        ));
                    }
                }
                Pushed::Frame => reads_frame_past_eye |= self.check_frame(ty, breaches),
                Pushed::Draw | Pushed::Previous => {
                    let uint = matches!(
                        self.types.get(&ty),
                        Some(Type::Int {
                            width: 32,
                            signed: false
                        })
                    );
                    if !uint {
                        breaches.push(format!(
                            "its push constants' {name} isn't a uint, where the engine pushes \
                             {pushed}"
                        ));
                    }
                }
            }
        }
        reads_frame_past_eye
    }

    /// Checks that `pointer`, the frame data push constant's type, points at a prefix of what
    /// [`FrameData`] lays out, returning whether the prefix reaches past `eye` (`offset >= 56`).
    ///
    /// The prefix takes no more bytes, of 32-bit fields and addresses without padding. So a shader
    /// that reads the fields before those the engine adds at its end keeps to the contract.
    fn check_frame(&self, pointer: u32, breaches: &mut Vec<String>) -> bool {
        let size = size_of::<FrameData>();
        let Some(pointee) = self.pointee(pointer, PHYSICAL_STORAGE_BUFFER) else {
            breaches.push(
                "its push constants hold the frame's data's address as what isn't an address"
                    .to_owned(),
            );
            return false;
        };
        let name = self.name(pointee);
        match self.packed_size(pointee, true) {
            Ok(found) if found as usize <= size => found as usize > offset_of!(FrameData, sky),
            Ok(found) => {
                breaches.push(format!(
                    "its frame's data, {name}, take {found} bytes, past the {size} the engine's \
                     take"
                ));
                false
            }
            Err(why) => {
                breaches.push(format!(
                    "its frame's data, {name}, {why}, where the engine's have 32-bit fields and \
                     addresses alone, without padding"
                ));
                false
            }
        }
    }

    /// Checks that `pointer` points at what `rust` lays out: as many bytes, of 32-bit fields
    /// without padding.
    ///
    /// `pointer` is the type of a push constant addressing the shader's `what`. `rust` is its Rust
    /// type, named `role`.
    fn check_pointee(
        &self,
        pointer: u32,
        what: &str,
        role: &str,
        (size, rust): (usize, &str),
        breaches: &mut Vec<String>,
    ) {
        let Some(pointee) = self.pointee(pointer, PHYSICAL_STORAGE_BUFFER) else {
            breaches.push(format!(
                "its push constants hold its {what} as what isn't an address"
            ));
            return;
        };
        let name = self.name(pointee);
        let found = self.packed_size(pointee, false).and_then(|found| {
            match self.decoration(pointer, ARRAY_STRIDE) {
                Some(stride) if stride != found => Err(format!(
                    "take {stride} bytes each, {} of them padding",
                    stride.saturating_sub(found)
                )),
                _ => Ok(found),
            }
        });
        match found {
            Ok(found) if found as usize == size => {}
            Ok(found) => breaches.push(format!(
                "its {what}, {name}, take {found} bytes, where its {role}, {rust}, takes {size}"
            )),
            Err(why) => breaches.push(format!(
                "its {what}, {name}, {why}, where its {role}, {rust}, has 32-bit fields alone, \
                 without padding"
            )),
        }
    }

    fn check_resources(&self, reads_frame_past_eye: bool, breaches: &mut Vec<String>) {
        let resources = [UNIFORM_CONSTANT, UNIFORM, STORAGE_BUFFER];
        let mut has_2d_textures = false;
        let mut has_texture_slots = false;
        for variable in &self.variables {
            if !resources.contains(&variable.storage) {
                continue;
            }
            let set = self.decoration(variable.id, DESCRIPTOR_SET);
            let binding = self.decoration(variable.id, BINDING);
            let pointee = self.pointee(variable.ty, variable.storage);
            let bindless = match (set, binding, variable.storage, pointee) {
                (Some(0), Some(0), UNIFORM_CONSTANT, Some(array)) => {
                    if let Some(&Type::RuntimeArray { element }) = self.types.get(&array)
                        && let Some(Type::Image(image)) = self.types.get(&element)
                        && image.is_texture()
                        && self.is_float(image.sampled)
                    {
                        has_2d_textures |= image.dim == DIM_2D;
                        true
                    } else {
                        false
                    }
                }
                (Some(0), Some(1), UNIFORM_CONSTANT, Some(array)) => {
                    matches!(
                        self.types.get(&array),
                        Some(&Type::RuntimeArray { element })
                            if matches!(self.types.get(&element), Some(Type::Sampler))
                    )
                }
                (Some(0), Some(3), STORAGE_BUFFER, Some(block)) => {
                    let readonly = self.decoration(variable.id, NON_WRITABLE).is_some()
                        || self.member_decoration(block, 0, NON_WRITABLE).is_some();
                    let valid = readonly
                        && matches!(
                            self.types.get(&block),
                            Some(Type::Struct { members })
                                if members.len() == 1
                                    && matches!(
                                        self.types.get(&members[0]),
                                        Some(&Type::RuntimeArray { element })
                                            if matches!(
                                                self.types.get(&element),
                                                Some(Type::Int {
                                                    width: 32,
                                                    signed: false,
                                                })
                                            )
                                    )
                        );
                    has_texture_slots |= valid;
                    valid
                }
                _ => false,
            };
            if bindless {
                continue;
            }
            let at = match (set, binding) {
                (Some(set), Some(binding)) => format!("at set {set}, binding {binding}"),
                _ => "outside the descriptor sets".to_owned(),
            };
            breaches.push(format!(
                "it binds {}, {}, {at}, where a shader binds only the bindless set's \
                 `Texture2D textures[]`, `TextureCube cubes[]` or `Texture3D volumes[]` at set 0, \
                 binding 0, `SamplerState samplers[]` or `SamplerComparisonState comparisons[]` \
                 at binding 1, and optionally `StructuredBuffer<uint> texture_slots` at binding 3",
                self.resource(variable),
                self.name(variable.id)
            ));
        }
        if reads_frame_past_eye && has_2d_textures && !has_texture_slots {
            breaches.push(
                "it reads `Frame` past `eye` (where raw 2D bindless slots such as `sky`, `brdf`, \
                 `shadows.maps`, `ambient_occlusion`, `reflections`, `aerial` and `probes` live) \
                 alongside 2D `textures[]` without binding `[[vk::binding(3, 0)]] \
                 StructuredBuffer<uint> texture_slots`: bind `texture_slots` at set 0, binding 3 \
                 and resolve user texture handles explicitly (`texture_slots[handle]`, matching \
                 `shaders/mesh.slang`) so raw `Frame` 2D slots are not routed through \
                 `texture_slots`"
                    .to_owned(),
            );
        }
    }

    /// What a bound resource is, for a breach to name.
    fn resource(&self, variable: &Variable) -> &'static str {
        let pointee = self.pointee(variable.ty, variable.storage);
        if variable.storage == STORAGE_BUFFER
            || pointee.is_some_and(|block| self.decoration(block, BUFFER_BLOCK).is_some())
        {
            return "a buffer";
        }
        if variable.storage == UNIFORM {
            return "a constant buffer";
        }
        // Follows an array's elements, as deep as the check follows types. A self-holding array's
        // elements would go on for good.
        let mut ty = pointee;
        for _ in 0..MOST_NESTED {
            match ty.and_then(|ty| self.types.get(&ty)) {
                Some(&(Type::Array { element, .. } | Type::RuntimeArray { element })) => {
                    ty = Some(element);
                }
                _ => break,
            }
        }
        match ty.and_then(|ty| self.types.get(&ty)) {
            Some(Type::Image(image)) if image.usage == 2 => "a storage image",
            Some(Type::Image(image)) => match self.types.get(&image.sampled) {
                Some(Type::Float { width: 32 }) => "textures",
                Some(Type::Int { .. }) => "textures of integers",
                _ => "textures of what isn't 32-bit floats",
            },
            Some(Type::Sampler) => "samplers",
            Some(Type::SampledImage) => "combined textures and samplers",
            _ => "a resource",
        }
    }

    fn check_interfaces(&self, breaches: &mut Vec<String>) {
        let variables: HashMap<u32, &Variable> = (self.variables.iter())
            .map(|variable| (variable.id, variable))
            .collect();
        for entry in &self.entry_points {
            let interface = (entry.interface.iter()).filter_map(|id| variables.get(id).copied());
            match entry.model {
                VERTEX => {
                    for input in interface.filter(|variable| variable.storage == INPUT) {
                        self.check_vertex_input(input, breaches);
                    }
                }
                FRAGMENT => {
                    let outputs: Vec<&Variable> = interface
                        .filter(|variable| variable.storage == OUTPUT)
                        .collect();
                    self.check_fragment_outputs(&outputs, breaches);
                }
                _ => {}
            }
        }
    }

    fn check_vertex_input(&self, input: &Variable, breaches: &mut Vec<String>) {
        let name = (self.interface_name(input.id)).unwrap_or_else(|| "a value".to_owned());
        // Draw parameters, which need a feature.
        let parameter = match self.decoration(input.id, BUILT_IN) {
            Some(VERTEX_INDEX | INSTANCE_INDEX) => return,
            Some(BASE_VERTEX) => "BaseVertex, as `SV_VertexID` and `SV_StartVertexLocation` do",
            Some(BASE_INSTANCE) => "BaseInstance, as `SV_InstanceID` does",
            Some(DRAW_INDEX) => "DrawIndex",
            Some(built_in) => {
                breaches.push(format!(
                    "its vertex stage reads built-in {built_in}, {name}, where it reads only \
                     `SV_VulkanVertexID` and `SV_VulkanInstanceID`"
                ));
                return;
            }
            None => {
                let location = self.decoration(input.id, LOCATION);
                let at = location.map_or_else(String::new, |at| format!(" at location {at}"));
                breaches.push(format!(
                    "its vertex stage reads {name}{at} as a vertex attribute, which the engine \
                     gives nothing; it reads its vertices through their address"
                ));
                return;
            }
        };
        breaches.push(format!(
            "its vertex stage reads {parameter}, which needs a feature the engine doesn't \
             enable; it reads `SV_VulkanVertexID` and `SV_VulkanInstanceID`"
        ));
    }

    fn check_fragment_outputs(&self, outputs: &[&Variable], breaches: &mut Vec<String>) {
        let (mut color, mut id) = (false, false);
        let float4 = |ty: Option<u32>| {
            ty.and_then(|ty| self.types.get(&ty)).is_some_and(|ty| {
                matches!(ty, &Type::Vector { component, count: 4 } if self.is_float(component))
            })
        };
        for output in outputs {
            let name = self.interface_name(output.id);
            // ", color," for a returned field, nothing for what it returns whole.
            let named = (name.as_ref()).map_or_else(String::new, |name| format!(", {name},"));
            let location = self.decoration(output.id, LOCATION);
            let ty = self.pointee(output.ty, OUTPUT);
            match (self.decoration(output.id, BUILT_IN), location) {
                (None, Some(0)) => {
                    color = true;
                    if !float4(ty) {
                        breaches.push(format!(
                            "its fragment stage returns its color{named} as what isn't a float4"
                        ));
                    }
                }
                (None, Some(2)) => {
                    if !float4(ty) {
                        breaches.push(format!(
                            "its fragment stage returns its motion{named} as what isn't a float4"
                        ));
                    }
                }
                (None, Some(3)) => {
                    if !float4(ty) {
                        breaches.push(format!(
                            "its fragment stage returns its lit mask{named} as what isn't a float4"
                        ));
                    }
                }
                (None, Some(1)) => {
                    id = true;
                    match ty.and_then(|ty| self.signed_int2(ty)) {
                        Some(false) => {}
                        Some(true) => breaches.push(format!(
                            "its fragment stage writes its ID{named} as int2: write uint2, as \
                             the view's IDs are unsigned"
                        )),
                        None => breaches.push(format!(
                            "its fragment stage writes its ID{named} as what isn't a uint2"
                        )),
                    }
                }
                (None, location) => {
                    let what = name.unwrap_or_else(|| "its color".to_owned());
                    let at = location.map_or_else(String::new, |at| format!(" at location {at}"));
                    breaches.push(format!(
                        "its fragment stage writes {what}{at}, where the engine draws into four \
                         targets: the color at location 0, the ID at location 1, the motion at \
                         location 2, and the lit mask at location 3"
                    ));
                }
                (Some(FRAG_DEPTH), _) => breaches.push(
                    "its fragment stage writes its depth, `SV_Depth`, which the engine leaves to \
                     the rasterizer"
                        .to_owned(),
                ),
                (Some(SAMPLE_MASK), _) => breaches.push(
                    "its fragment stage writes its coverage, `SV_Coverage`, which the engine \
                     leaves to the rasterizer"
                        .to_owned(),
                ),
                (Some(built_in), _) => breaches.push(format!(
                    "its fragment stage writes built-in {built_in}{named} where it returns only \
                     its color, its ID and its motion"
                )),
            }
        }
        if !color {
            breaches.push("its fragment stage returns no color at location 0".to_owned());
        }
        if !id {
            breaches.push(
                "its fragment stage writes no entity ID at location 1: beside its color it returns \
                 its draw's ID, a uint2, its instance's, read through `uint2* ids` in its push \
                 constants, before `P* params`, or 0 where it draws no entity"
                    .to_owned(),
            );
        }
    }

    fn check_capabilities(&self, breaches: &mut Vec<String>) {
        for &capability in &self.capabilities {
            if SHADER_CAPABILITIES.contains(&capability) {
                continue;
            }
            let named = REFUSED_CAPABILITIES.iter().find(|&&(n, _)| n == capability);
            let name = named.map_or_else(|| capability.to_string(), |&(_, name)| name.to_owned());
            breaches.push(format!(
                "it uses SPIR-V's capability {name}, which needs a feature the engine doesn't \
                 enable"
            ));
        }
    }

    fn check_writes(&self, breaches: &mut Vec<String>) {
        let through_address = self.written.iter().any(|pointer| {
            self.value_types.get(pointer).is_some_and(|&ty| {
                self.pointee(ty, PHYSICAL_STORAGE_BUFFER).is_some()
                    || self.pointee(ty, STORAGE_BUFFER).is_some()
            })
        });
        if through_address {
            breaches.push(
                "it writes through an address the engine pushes, such as its vertices', which \
                 shaders only read: writing from these stages needs features the engine doesn't \
                 enable"
                    .to_owned(),
            );
        }
    }
}

/// The size of `scalars` if they're back to back from byte 0, like in an unpadded struct.
/// Otherwise, where the first gap is.
fn packed(scalars: &[Scalar]) -> Result<u32, String> {
    for (i, scalar) in (0..).zip(scalars) {
        if scalar.at != 4 * i {
            return Err(format!("have padding before byte {}", scalar.at.max(4 * i)));
        }
    }
    Ok(4 * scalars.len() as u32)
}

/// Refuses SPIR-V decoration groups (`OpDecorationGroup`, `OpGroupDecorate`,
/// `OpGroupMemberDecorate`).
///
/// The checker and `bound_indices` inspect `OpDecorate` and `OpMemberDecorate` directly, so a
/// decoration group could hide `NonUniform` or interface and layout decorations from them.
fn check_decoration_groups(spirv: &[u8], breaches: &mut Vec<String>) {
    let words = words(spirv).expect("read once already");
    let grouped = instructions(&words).any(|instruction| {
        let (_, opcode, _) = instruction.expect("read once already");
        matches!(
            opcode,
            OP_DECORATION_GROUP | OP_GROUP_DECORATE | OP_GROUP_MEMBER_DECORATE
        )
    });
    if grouped {
        breaches.push(
            "it uses SPIR-V decoration groups (`OpDecorationGroup`, `OpGroupDecorate` or \
             `OpGroupMemberDecorate`), which the engine doesn't support"
                .to_owned(),
        );
    }
}

/// Byte `at` plus `count` times `size`, if 32-bit offsets reach it. Otherwise, what a field there
/// is, for a breach to name.
fn past(at: u32, count: u32, size: u32) -> Result<u32, String> {
    (count.checked_mul(size))
        .and_then(|bytes| at.checked_add(bytes))
        .ok_or_else(|| "fields past 4 GiB".to_owned())
}

#[cfg(test)]
mod tests {
    use super::super::{
        DIM_CUBE, MAGIC, NON_UNIFORM, OP_CONSTANT, OP_DECORATE, OP_ENTRY_POINT, OP_MEMBER_DECORATE,
        OP_TYPE_ARRAY, OP_TYPE_FLOAT, OP_TYPE_IMAGE, OP_TYPE_INT, OP_TYPE_MATRIX, OP_TYPE_POINTER,
        OP_TYPE_RUNTIME_ARRAY, OP_TYPE_STRUCT, OP_TYPE_VECTOR, OP_VARIABLE,
    };
    use super::*;

    fn assemble(body: &[Vec<u32>]) -> Vec<u8> {
        let mut out = vec![MAGIC, 0x0001_0500, 0, 64, 0];
        for instruction in body {
            let (opcode, operands) = instruction.split_first().expect("an opcode");
            out.push(((1 + operands.len() as u32) << 16) | opcode);
            out.extend_from_slice(operands);
        }
        out.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    /// Decoration groups (`OpDecorationGroup`, `OpGroupDecorate`, `OpGroupMemberDecorate`) break
    /// the contract so `bound_indices` and the contract checks can never silently miss grouped
    /// decorations such as `NonUniform`.
    #[test]
    fn decoration_groups_break_the_contract() {
        let types = Types::of::<[f32; 3], ()>();
        let base = vec![
            vec![
                OP_ENTRY_POINT,
                VERTEX,
                20,
                u32::from_le_bytes(*b"vert"),
                u32::from_le_bytes(*b"ex_m"),
                u32::from_le_bytes(*b"ain\0"),
            ],
            vec![
                OP_ENTRY_POINT,
                FRAGMENT,
                21,
                u32::from_le_bytes(*b"frag"),
                u32::from_le_bytes(*b"ment"),
                u32::from_le_bytes(*b"_mai"),
                u32::from_le_bytes(*b"n\0\0\0"),
                10,
                11,
            ],
            vec![OP_DECORATE, 10, LOCATION, 0],
            vec![OP_DECORATE, 11, LOCATION, 1],
            vec![OP_TYPE_FLOAT, 1, 32],
            vec![OP_TYPE_VECTOR, 2, 1, 4],
            vec![OP_TYPE_INT, 3, 32, 0],
            vec![OP_TYPE_VECTOR, 4, 3, 2],
            vec![OP_TYPE_POINTER, 5, OUTPUT, 2],
            vec![OP_TYPE_POINTER, 6, OUTPUT, 4],
            vec![OP_VARIABLE, 5, 10, OUTPUT],
            vec![OP_VARIABLE, 6, 11, OUTPUT],
        ];
        assert!(breaches(&assemble(&base), &types).is_empty());

        // Plain `OpDecorate` keeps passing.
        let mut plain = base.clone();
        plain.push(vec![OP_DECORATE, 30, NON_UNIFORM]);
        assert!(breaches(&assemble(&plain), &types).is_empty());

        // Each decoration-group opcode is explicitly refused.
        let grouped = [
            vec![OP_DECORATION_GROUP, 30],
            vec![OP_GROUP_DECORATE, 30, 31],
            vec![OP_GROUP_MEMBER_DECORATE, 30, 31, 0],
        ];
        for instruction in grouped {
            let mut module = base.clone();
            module.push(instruction);
            let found = breaches(&assemble(&module), &types);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains("decoration groups"), "{found:?}");
        }
    }

    /// Reading `Frame` past `eye` (`offset >= 56`) alongside 2D `textures[]` requires binding
    /// `texture_slots` at set 0, binding 3; reading only up to `eye` or binding only cubes keeps
    /// working without binding 3.
    #[test]
    fn frame_past_eye_with_2d_textures_requires_texture_slots_binding() {
        let types = Types::of::<[f32; 3], [f32; 4]>();
        let build = |frame_words: u32, dim: u32, with_slots: bool| {
            let mut body = vec![
                vec![
                    OP_ENTRY_POINT,
                    VERTEX,
                    20,
                    u32::from_le_bytes(*b"vert"),
                    u32::from_le_bytes(*b"ex_m"),
                    u32::from_le_bytes(*b"ain\0"),
                ],
                vec![
                    OP_ENTRY_POINT,
                    FRAGMENT,
                    21,
                    u32::from_le_bytes(*b"frag"),
                    u32::from_le_bytes(*b"ment"),
                    u32::from_le_bytes(*b"_mai"),
                    u32::from_le_bytes(*b"n\0\0\0"),
                    10,
                    11,
                ],
                vec![OP_DECORATE, 10, LOCATION, 0],
                vec![OP_DECORATE, 11, LOCATION, 1],
                vec![OP_DECORATE, 42, DESCRIPTOR_SET, 0],
                vec![OP_DECORATE, 42, BINDING, 0],
                // Push constants struct (id 35): clip_from_world, vertices, transforms, ids,
                // params, view, frame.
                vec![OP_MEMBER_DECORATE, 35, 0, OFFSET, 0],
                vec![OP_MEMBER_DECORATE, 35, 0, MATRIX_STRIDE, 16],
                vec![OP_MEMBER_DECORATE, 35, 1, OFFSET, 64],
                vec![OP_MEMBER_DECORATE, 35, 2, OFFSET, 72],
                vec![OP_MEMBER_DECORATE, 35, 3, OFFSET, 80],
                vec![OP_MEMBER_DECORATE, 35, 4, OFFSET, 88],
                vec![OP_MEMBER_DECORATE, 35, 5, OFFSET, 96],
                vec![OP_MEMBER_DECORATE, 35, 6, OFFSET, 104],
                // Frame struct (id 33): single array of `frame_words` uints at offset 0.
                vec![OP_MEMBER_DECORATE, 33, 0, OFFSET, 0],
                vec![OP_DECORATE, 32, ARRAY_STRIDE, 4],
                // Base types and fragment outputs.
                vec![OP_TYPE_FLOAT, 1, 32],
                vec![OP_TYPE_VECTOR, 2, 1, 4],
                vec![OP_TYPE_INT, 3, 32, 0],
                vec![OP_TYPE_VECTOR, 4, 3, 2],
                vec![OP_TYPE_POINTER, 5, OUTPUT, 2],
                vec![OP_TYPE_POINTER, 6, OUTPUT, 4],
                vec![OP_VARIABLE, 5, 10, OUTPUT],
                vec![OP_VARIABLE, 6, 11, OUTPUT],
                // Push constant member types.
                vec![OP_TYPE_MATRIX, 22, 2, 4],
                vec![OP_TYPE_VECTOR, 23, 1, 3],
                vec![OP_TYPE_VECTOR, 24, 1, 2],
                vec![OP_TYPE_POINTER, 25, PHYSICAL_STORAGE_BUFFER, 23],
                vec![OP_TYPE_POINTER, 26, PHYSICAL_STORAGE_BUFFER, 22],
                vec![OP_TYPE_POINTER, 27, PHYSICAL_STORAGE_BUFFER, 4],
                vec![OP_TYPE_POINTER, 28, PHYSICAL_STORAGE_BUFFER, 2],
                vec![OP_CONSTANT, 3, 31, frame_words],
                vec![OP_TYPE_ARRAY, 32, 3, 31],
                vec![OP_TYPE_STRUCT, 33, 32],
                vec![OP_TYPE_POINTER, 34, PHYSICAL_STORAGE_BUFFER, 33],
                vec![OP_TYPE_STRUCT, 35, 22, 25, 26, 27, 28, 24, 34],
                vec![OP_TYPE_POINTER, 36, PUSH_CONSTANT, 35],
                vec![OP_VARIABLE, 36, 37, PUSH_CONSTANT],
                // Bindless textures[] at set 0, binding 0.
                vec![OP_TYPE_IMAGE, 39, 1, dim, 0, 0, 0, 1, 0],
                vec![OP_TYPE_RUNTIME_ARRAY, 40, 39],
                vec![OP_TYPE_POINTER, 41, UNIFORM_CONSTANT, 40],
                vec![OP_VARIABLE, 41, 42, UNIFORM_CONSTANT],
            ];
            if with_slots {
                body.extend([
                    vec![OP_DECORATE, 53, DESCRIPTOR_SET, 0],
                    vec![OP_DECORATE, 53, BINDING, 3],
                    vec![OP_DECORATE, 53, NON_WRITABLE],
                    vec![OP_TYPE_RUNTIME_ARRAY, 50, 3],
                    vec![OP_TYPE_STRUCT, 51, 50],
                    vec![OP_TYPE_POINTER, 52, STORAGE_BUFFER, 51],
                    vec![OP_VARIABLE, 52, 53, STORAGE_BUFFER],
                ]);
            }
            breaches(&assemble(&body), &types)
        };

        // 56 bytes (14 words, through `eye`) + 2D textures[] without binding 3 is valid.
        assert!(build(14, DIM_2D, false).is_empty());

        // 60 bytes (15 words, reaching `sky`) + 2D textures[] without binding 3 is refused.
        let refused = build(15, DIM_2D, false);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].contains("texture_slots"), "{refused:?}");

        // Binding `texture_slots` at set 0, binding 3 makes it valid.
        assert!(build(15, DIM_2D, true).is_empty());

        // Cubes alone (no 2D textures[]) stay valid without binding 3.
        assert!(build(15, DIM_CUBE, false).is_empty());
    }
}
