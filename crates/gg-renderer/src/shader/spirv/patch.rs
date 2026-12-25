//! Patches a shader's SPIR-V: bounds a game's indices into the bindless set, decorates its sampled
//! images `NonUniform`, and returns zeros as its motion.

use std::collections::{HashMap, HashSet};

use gg_gpu::Blend;

use super::{
    ARRAY_STRIDE, BINDING, BLOCK, DESCRIPTOR_SET, DIM_2D, FRAGMENT, LOCATION, MOST_BOUND,
    NON_UNIFORM, NON_WRITABLE, OFFSET, OP_ACCESS_CHAIN, OP_ARRAY_LENGTH, OP_BITCAST,
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_CONSTANT_COMPOSITE,
    OP_CONSTANT_NULL, OP_DECORATE, OP_ENTRY_POINT, OP_FUNCTION, OP_FUNCTION_END,
    OP_IN_BOUNDS_ACCESS_CHAIN, OP_IN_BOUNDS_PTR_ACCESS_CHAIN, OP_LOAD, OP_MEMBER_DECORATE,
    OP_PTR_ACCESS_CHAIN, OP_RETURN, OP_SAMPLED_IMAGE, OP_SELECT, OP_SPEC_CONSTANT,
    OP_SPEC_CONSTANT_OP, OP_STORE, OP_TYPE_BOOL, OP_TYPE_FLOAT, OP_TYPE_IMAGE, OP_TYPE_INT,
    OP_TYPE_POINTER, OP_TYPE_RUNTIME_ARRAY, OP_TYPE_SAMPLER, OP_TYPE_STRUCT, OP_TYPE_VECTOR,
    OP_U_LESS_THAN, OP_UNDEF, OP_VARIABLE, OUTPUT, STORAGE_BUFFER, UNIFORM_CONSTANT, instructions,
    string, words,
};

/// The instructions outside functions that can make a 32-bit integer: `OpUndef`, `OpConstant`,
/// `OpConstantNull`, `OpSpecConstant` and `OpSpecConstantOp`.
const GLOBAL_INTEGERS: [u32; 5] = [
    OP_UNDEF,
    OP_CONSTANT,
    OP_CONSTANT_NULL,
    OP_SPEC_CONSTANT,
    OP_SPEC_CONSTANT_OP,
];

/// Decoration-group opcodes that could hide `NonUniform` from [`bound_indices`].
const OP_DECORATION_GROUP: u32 = 73;
const OP_GROUP_DECORATE: u32 = 74;
const OP_GROUP_MEMBER_DECORATE: u32 = 75;

/// An index into the bindless set: either bounded directly as `select(index < count, index, 0)`
/// or resolved through binding 3 (`texture_slots`) and then bounded by `textures`.
struct Guard {
    /// Where the access chain taking the index is.
    at: usize,
    index: u32,
    /// The final selection's ID, substituted into the access chain.
    select: u32,
    kind: GuardKind,
}

enum GuardKind {
    /// Plain `select(index < count, index, 0)` in `ty`.
    Clamp {
        ty: u32,
        count: u32,
        zero: u32,
        less: u32,
    },
    /// Monotonic 2D texture handle lookup via binding 3 `texture_slots`, then clamp `< textures`.
    TextureSlot {
        /// `Some(id)` when `index` is signed and must be bitcast to unsigned 32-bit int first.
        bitcast: Option<u32>,
        len: u32,
        in_table: u32,
        safe_idx: u32,
        elem_ptr: u32,
        loaded: u32,
        resolved: u32,
        in_set: u32,
    },
}

/// Injected types and variable for set 0, binding 3 (`texture_slots`).
struct SlotTableIds {
    uint_ty: u32,
    new_uint: bool,
    arr_ty: u32,
    blk_ty: u32,
    ptr_blk_ty: u32,
    ptr_u32_ty: u32,
    slots_var: u32,
    u0: u32,
    u_textures: u32,
}

/// `spirv`, a game's shader, with each index into the bindless set bounded by its array's count
/// and each 2D texture handle mapped through set 0, binding 3 (`texture_slots`).
///
/// A draw's parameters can come from another run, and Vulkan leaves a read past the set undefined,
/// which can lose the device.
///
/// - For 2D texture accesses in shaders that don't already declare binding 3, the index is mapped
///   through binding 3 (`OpArrayLength` + `OpLoad`, falling back to 0 when past the table) and
///   then clamped with `OpULessThan` and `OpSelect` against `textures`.
/// - For cubes, volumes, samplers, or shaders that already declare binding 3, `OpULessThan` and
///   `OpSelect` turn an index at or past the count into 0: the white texture, or `LinearClamp`.
/// - The count is `textures` for an array of images, and `samplers` for one of samplers. The
///   element's type picks it, because `samplers[]` and `comparisons[]` share SPIR-V's sampler type.
/// - An index past the count reads 0, not the last, because the last sampler compares.
/// - The final selection takes the original index's `NonUniform` decoration.
/// - SPIR-V without such chains stays as it is.
///
/// Errs, for a breach of the contract to name, with what it can't bound:
///
/// - SPIR-V it can't read;
/// - SPIR-V decoration groups (`OpDecorationGroup`, `OpGroupDecorate` or
///   `OpGroupMemberDecorate`);
/// - an index that isn't a 32-bit integer;
/// - a reach into the set other than by one index, as `OpPtrAccessChain` makes;
/// - IDs past [`MOST_BOUND`] or an `OpEntryPoint` past SPIR-V's 16-bit instruction length.
pub(in crate::shader) fn bound_indices(
    spirv: Vec<u8>,
    textures: u32,
    samplers: u32,
) -> Result<Vec<u8>, String> {
    const UNREADABLE: &str = "it isn't SPIR-V the engine can read";
    let Some(words) = words(&spirv) else {
        return Err(UNREADABLE.to_owned());
    };
    let (mut integers, mut values) = (HashSet::new(), HashMap::new());
    let (mut images_2d, mut images_other, mut sampler_types, mut pointees) = (
        HashSet::new(),
        HashSet::new(),
        HashSet::new(),
        HashMap::new(),
    );
    let (mut sets, mut bindings, mut storage_vars) = (HashMap::new(), HashMap::new(), Vec::new());
    let (mut boolean, mut uint32_ty) = (None, None);
    let (mut non_uniform, mut decorated) = (HashSet::new(), None);
    let (mut last_annotation_end, mut first_global_at) = (None, None);
    let mut entry_points = Vec::new();
    let (mut first_function, mut in_function) = (None, false);
    let mut chains = Vec::new();
    for instruction in instructions(&words) {
        let Some((at, opcode, operands)) = instruction else {
            return Err(UNREADABLE.to_owned());
        };
        let end = at + 1 + operands.len();
        if first_global_at.is_none()
            && matches!(
                opcode,
                // `OpTypeVoid` (19) through `OpTypeForwardPointer` (39).
                19..=39
                    | OP_CONSTANT
                    | OP_CONSTANT_NULL
                    | OP_SPEC_CONSTANT
                    | OP_SPEC_CONSTANT_OP
                    | OP_UNDEF
                    | OP_VARIABLE
                    | OP_FUNCTION
            )
        {
            first_global_at = Some(at);
        }
        match (opcode, operands) {
            (OP_ENTRY_POINT, _) => entry_points.push(at),
            (OP_TYPE_BOOL, &[id]) => {
                boolean.get_or_insert(id);
            }
            (OP_TYPE_INT, &[id, 32, signedness]) => {
                integers.insert(id);
                if signedness == 0 {
                    uint32_ty.get_or_insert(id);
                }
            }
            (OP_TYPE_IMAGE, &[id, _, dim, ..]) => {
                if dim == DIM_2D {
                    images_2d.insert(id);
                } else {
                    images_other.insert(id);
                }
            }
            (OP_TYPE_SAMPLER, &[id]) => {
                sampler_types.insert(id);
            }
            (OP_TYPE_POINTER, &[id, UNIFORM_CONSTANT, pointee]) => {
                pointees.insert(id, pointee);
            }
            (OP_VARIABLE, &[_, id, STORAGE_BUFFER, ..]) => {
                storage_vars.push(id);
            }
            (OP_DECORATE, &[id, NON_UNIFORM]) => {
                non_uniform.insert(id);
                decorated.get_or_insert(end);
                last_annotation_end = Some(end);
            }
            (OP_DECORATE, &[id, DESCRIPTOR_SET, set]) => {
                sets.insert(id, set);
                last_annotation_end = Some(end);
            }
            (OP_DECORATE, &[id, BINDING, binding]) => {
                bindings.insert(id, binding);
                last_annotation_end = Some(end);
            }
            (OP_DECORATE | OP_MEMBER_DECORATE, _) => {
                last_annotation_end = Some(end);
            }
            (OP_DECORATION_GROUP | OP_GROUP_DECORATE | OP_GROUP_MEMBER_DECORATE, _) => {
                return Err(
                    "it uses SPIR-V decoration groups (`OpDecorationGroup`, `OpGroupDecorate` or \
                     `OpGroupMemberDecorate`), which the engine can't bound"
                        .to_owned(),
                );
            }
            (OP_FUNCTION, _) => {
                first_function.get_or_insert(at);
                in_function = true;
            }
            (OP_FUNCTION_END, _) => in_function = false,
            (
                OP_ACCESS_CHAIN
                | OP_IN_BOUNDS_ACCESS_CHAIN
                | OP_PTR_ACCESS_CHAIN
                | OP_IN_BOUNDS_PTR_ACCESS_CHAIN,
                &[pointer, _, _, ref indices @ ..],
            ) => chains.push((at, opcode, pointer, indices, in_function)),
            _ => {}
        }
        // A value's type is its instruction's first operand, and its ID the second. In a function,
        // any instruction whose first operand is a type makes a value. Outside, only constants and
        // the like do: types and decorations name a type first too.
        if let &[ty, id, ..] = operands {
            let makes_value = in_function || GLOBAL_INTEGERS.contains(&opcode);
            if makes_value && integers.contains(&ty) {
                values.insert(id, ty);
            }
        }
    }
    let has_texture_slots = storage_vars
        .iter()
        .any(|id| sets.get(id) == Some(&0) && bindings.get(id) == Some(&3));
    // The chains into the set: where each is, its index, the index's type, the count, and whether
    // it remaps a 2D texture handle through binding 3.
    let mut found = Vec::new();
    for (at, opcode, pointer, indices, in_function) in chains {
        let Some(pointee) = pointees.get(&pointer) else {
            continue;
        };
        let (what, count, remap) = if images_2d.contains(pointee) {
            ("textures", textures, !has_texture_slots)
        } else if images_other.contains(pointee) {
            ("textures", textures, false)
        } else if sampler_types.contains(pointee) {
            ("samplers", samplers, false)
        } else {
            continue;
        };
        let index = match (opcode, indices) {
            // A copy of a pointer into the set, whose index was bounded where it was taken.
            (OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN, []) => continue,
            (OP_ACCESS_CHAIN | OP_IN_BOUNDS_ACCESS_CHAIN, &[index]) if in_function => index,
            _ => {
                return Err(format!(
                    "it reaches into the bindless set's {what} other than by one index, as \
                     `{what}[i]` does, which the engine can't bound"
                ));
            }
        };
        let Some(&ty) = values.get(&index) else {
            return Err(format!(
                "it indexes the bindless set's {what} by %{index}, which isn't a 32-bit integer \
                 the engine can bound"
            ));
        };
        found.push((at, index, ty, count, remap));
    }
    let Some(first_function) = first_function.filter(|_| !found.is_empty()) else {
        return Ok(spirv);
    };
    let needs_slot_table = found.iter().any(|&(_, _, _, _, remap)| remap);
    // SPIR-V 1.4+ requires every statically used global variable (including StorageBuffer) in
    // `OpEntryPoint`'s interface; SPIR-V 1.3 and earlier forbid non-Input/Output variables there.
    let list_slots_in_entry_point =
        needs_slot_table && words.get(1).copied().unwrap_or(0) >= 0x0001_0400;
    if list_slots_in_entry_point {
        for &ep_at in &entry_points {
            let ep_words = (words[ep_at] >> 16) as usize;
            if ep_words + 1 > usize::from(u16::MAX) {
                return Err(
                    "its entry point has too many interface variables for the engine to bound its \
                     2D texture handles"
                        .to_owned(),
                );
            }
        }
    }
    let mut next = words[3];
    let alloc = |next: &mut u32| -> u32 {
        let id = *next;
        *next += 1;
        id
    };
    let (boolean, new_boolean) = match boolean {
        Some(boolean) => (boolean, false),
        None => (alloc(&mut next), true),
    };
    let mut constants = Vec::new();
    let slot_table = needs_slot_table.then(|| {
        let (uint_ty, new_uint) = match uint32_ty {
            Some(uint_ty) => (uint_ty, false),
            None => (alloc(&mut next), true),
        };
        let arr_ty = alloc(&mut next);
        let blk_ty = alloc(&mut next);
        let ptr_blk_ty = alloc(&mut next);
        let ptr_u32_ty = alloc(&mut next);
        let slots_var = alloc(&mut next);
        let u0 = constant(&mut constants, &mut next, uint_ty, 0);
        let u_textures = constant(&mut constants, &mut next, uint_ty, textures);
        SlotTableIds {
            uint_ty,
            new_uint,
            arr_ty,
            blk_ty,
            ptr_blk_ty,
            ptr_u32_ty,
            slots_var,
            u0,
            u_textures,
        }
    });
    let mut guards = Vec::with_capacity(found.len());
    for (at, index, ty, count, remap) in found {
        let guard = if remap {
            let st = slot_table.as_ref().expect("slot table allocated");
            let bitcast = (ty != st.uint_ty).then(|| alloc(&mut next));
            let len = alloc(&mut next);
            let in_table = alloc(&mut next);
            let safe_idx = alloc(&mut next);
            let elem_ptr = alloc(&mut next);
            let loaded = alloc(&mut next);
            let resolved = alloc(&mut next);
            let in_set = alloc(&mut next);
            let select = alloc(&mut next);
            Guard {
                at,
                index,
                select,
                kind: GuardKind::TextureSlot {
                    bitcast,
                    len,
                    in_table,
                    safe_idx,
                    elem_ptr,
                    loaded,
                    resolved,
                    in_set,
                },
            }
        } else {
            let count = constant(&mut constants, &mut next, ty, count);
            let zero = constant(&mut constants, &mut next, ty, 0);
            let less = alloc(&mut next);
            let select = alloc(&mut next);
            Guard {
                at,
                index,
                select,
                kind: GuardKind::Clamp {
                    ty,
                    count,
                    zero,
                    less,
                },
            }
        };
        if next > MOST_BOUND {
            return Err(format!(
                "it takes too many IDs for the engine to bound its indices into the bindless set: \
                 more than SPIR-V's {MOST_BOUND}"
            ));
        }
        guards.push(guard);
    }
    if next > MOST_BOUND {
        return Err(format!(
            "it takes too many IDs for the engine to bound its indices into the bindless set: \
             more than SPIR-V's {MOST_BOUND}"
        ));
    }
    let mut decorations = Vec::new();
    if let Some(st) = &slot_table {
        decorations.extend([
            (4 << 16) | OP_DECORATE,
            st.arr_ty,
            ARRAY_STRIDE,
            4,
            (3 << 16) | OP_DECORATE,
            st.blk_ty,
            BLOCK,
            (5 << 16) | OP_MEMBER_DECORATE,
            st.blk_ty,
            0,
            OFFSET,
            0,
            (4 << 16) | OP_DECORATE,
            st.slots_var,
            DESCRIPTOR_SET,
            0,
            (4 << 16) | OP_DECORATE,
            st.slots_var,
            BINDING,
            3,
            (3 << 16) | OP_DECORATE,
            st.slots_var,
            NON_WRITABLE,
        ]);
    }
    decorations.extend(
        (guards.iter())
            .filter(|guard| non_uniform.contains(&guard.index))
            .flat_map(|guard| [(3 << 16) | OP_DECORATE, guard.select, NON_UNIFORM]),
    );
    // Insert decorations after the first NonUniform decoration if no slot-table decorations were
    // added (preserving exact placement), else after the last annotation or before the first
    // global/type instruction.
    let insert_decorations_after = if slot_table.is_some() {
        last_annotation_end
    } else {
        decorated.or(last_annotation_end)
    };
    let insert_decorations_before = if insert_decorations_after.is_none() {
        Some(first_global_at.unwrap_or(first_function))
    } else {
        None
    };
    let mut patched = Vec::with_capacity(
        words.len() + 32 + 4 * constants.len() + 48 * guards.len() + decorations.len(),
    );
    patched.extend_from_slice(&words[..5]);
    patched[3] = next;
    let mut guards = guards.iter().peekable();
    for instruction in instructions(&words) {
        let (at, opcode, operands) = instruction.expect("read once already");
        let end = at + 1 + operands.len();
        if Some(at) == insert_decorations_before && !decorations.is_empty() {
            patched.extend_from_slice(&decorations);
        }
        if at == first_function {
            if new_boolean {
                patched.extend([(2 << 16) | OP_TYPE_BOOL, boolean]);
            }
            if let Some(st) = &slot_table {
                if st.new_uint {
                    patched.extend([(4 << 16) | OP_TYPE_INT, st.uint_ty, 32, 0]);
                }
                patched.extend([(3 << 16) | OP_TYPE_RUNTIME_ARRAY, st.arr_ty, st.uint_ty]);
                patched.extend([(3 << 16) | OP_TYPE_STRUCT, st.blk_ty, st.arr_ty]);
                patched.extend([
                    (4 << 16) | OP_TYPE_POINTER,
                    st.ptr_blk_ty,
                    STORAGE_BUFFER,
                    st.blk_ty,
                ]);
                patched.extend([
                    (4 << 16) | OP_TYPE_POINTER,
                    st.ptr_u32_ty,
                    STORAGE_BUFFER,
                    st.uint_ty,
                ]);
            }
            for &[ty, id, value] in &constants {
                patched.extend([(4 << 16) | OP_CONSTANT, ty, id, value]);
            }
            if let Some(st) = &slot_table {
                patched.extend([
                    (4 << 16) | OP_VARIABLE,
                    st.ptr_blk_ty,
                    st.slots_var,
                    STORAGE_BUFFER,
                ]);
            }
        }
        if let Some(st) = &slot_table
            && list_slots_in_entry_point
            && opcode == OP_ENTRY_POINT
        {
            let count = u16::try_from(end - at + 1).expect("entry point length checked");
            patched.push((u32::from(count) << 16) | opcode);
            patched.extend_from_slice(operands);
            patched.push(st.slots_var);
        } else if let Some(guard) = guards.next_if(|guard| guard.at == at) {
            match guard.kind {
                GuardKind::Clamp {
                    ty,
                    count,
                    zero,
                    less,
                } => {
                    patched.extend([
                        (5 << 16) | OP_U_LESS_THAN,
                        boolean,
                        less,
                        guard.index,
                        count,
                    ]);
                    patched.extend([
                        (6 << 16) | OP_SELECT,
                        ty,
                        guard.select,
                        less,
                        guard.index,
                        zero,
                    ]);
                }
                GuardKind::TextureSlot {
                    bitcast,
                    len,
                    in_table,
                    safe_idx,
                    elem_ptr,
                    loaded,
                    resolved,
                    in_set,
                } => {
                    let st = slot_table.as_ref().expect("slot table allocated");
                    let idx_u = match bitcast {
                        Some(cast) => {
                            patched.extend([(4 << 16) | OP_BITCAST, st.uint_ty, cast, guard.index]);
                            cast
                        }
                        None => guard.index,
                    };
                    patched.extend([
                        (5 << 16) | OP_ARRAY_LENGTH,
                        st.uint_ty,
                        len,
                        st.slots_var,
                        0,
                    ]);
                    patched.extend([(5 << 16) | OP_U_LESS_THAN, boolean, in_table, idx_u, len]);
                    patched.extend([
                        (6 << 16) | OP_SELECT,
                        st.uint_ty,
                        safe_idx,
                        in_table,
                        idx_u,
                        st.u0,
                    ]);
                    patched.extend([
                        (6 << 16) | OP_ACCESS_CHAIN,
                        st.ptr_u32_ty,
                        elem_ptr,
                        st.slots_var,
                        st.u0,
                        safe_idx,
                    ]);
                    patched.extend([(4 << 16) | OP_LOAD, st.uint_ty, loaded, elem_ptr]);
                    patched.extend([
                        (6 << 16) | OP_SELECT,
                        st.uint_ty,
                        resolved,
                        in_table,
                        loaded,
                        st.u0,
                    ]);
                    patched.extend([
                        (5 << 16) | OP_U_LESS_THAN,
                        boolean,
                        in_set,
                        resolved,
                        st.u_textures,
                    ]);
                    patched.extend([
                        (6 << 16) | OP_SELECT,
                        st.uint_ty,
                        guard.select,
                        in_set,
                        resolved,
                        st.u0,
                    ]);
                }
            }
            // The chain's words up to its index, the selection in the index's place, and the
            // words after.
            patched.extend_from_slice(&words[at..at + 4]);
            patched.push(guard.select);
            patched.extend_from_slice(&words[at + 5..end]);
        } else {
            patched.extend_from_slice(&words[at..end]);
        }
        if Some(end) == insert_decorations_after && !decorations.is_empty() {
            patched.extend_from_slice(&decorations);
        }
    }
    Ok(patched.iter().flat_map(|word| word.to_le_bytes()).collect())
}

/// The ID of the constant `value` of type `ty` among `constants`, as `[ty, id, value]`.
///
/// A constant not there yet takes ID `next`, which moves on.
fn constant(constants: &mut Vec<[u32; 3]>, next: &mut u32, ty: u32, value: u32) -> u32 {
    let found = constants.iter().find(|&&[t, _, v]| (t, v) == (ty, value));
    if let Some(&[_, id, _]) = found {
        return id;
    }
    constants.push([ty, *next, value]);
    *next += 1;
    *next - 1
}

/// `spirv` with each sampled image made of a `NonUniform` image or sampler decorated `NonUniform`
/// too.
///
/// Vulkan requires the decoration on the operand reaching the resource. For a sample, that operand
/// is the sampled image (VUID-RuntimeSpirv-subgroupSize-10149). slangc before Slang 2026.11,
/// including the Vulkan SDK 1.4.335's, decorates only the image's and sampler's loads
/// (shader-slang/slang#10525). A driver reading the decoration where Vulkan puts it may then sample
/// one instance's texture for a whole subgroup. This function can go once the engine requires Slang
/// 2026.11 or later, such as the Vulkan SDK 1.4.363's. SPIR-V it can't read stays as it is, for
/// Vulkan to refuse.
pub(in crate::shader) fn decorate_non_uniform(spirv: Vec<u8>) -> Vec<u8> {
    let Some(mut words) = words(&spirv) else {
        return spirv;
    };
    // Gathers the IDs decorated NonUniform, where the first such decoration ends (where more go),
    // and each sampled image with its image and sampler.
    let mut non_uniform = HashSet::new();
    let mut end = None;
    let mut sampled = Vec::new();
    for instruction in instructions(&words) {
        let Some((at, opcode, operands)) = instruction else {
            return spirv;
        };
        match (opcode, operands) {
            (OP_DECORATE, &[id, NON_UNIFORM]) => {
                non_uniform.insert(id);
                end.get_or_insert(at + 1 + operands.len());
            }
            (OP_SAMPLED_IMAGE, &[_, id, image, sampler]) => sampled.push([id, image, sampler]),
            _ => {}
        }
    }
    let decorations: Vec<u32> = sampled
        .into_iter()
        .filter(|[id, image, sampler]| {
            !non_uniform.contains(id)
                && (non_uniform.contains(image) || non_uniform.contains(sampler))
        })
        .flat_map(|[id, ..]| [(3 << 16) | OP_DECORATE, id, NON_UNIFORM])
        .collect();
    let Some(end) = end.filter(|_| !decorations.is_empty()) else {
        return spirv;
    };
    words.splice(end..end, decorations);
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// `spirv` with `fragment_main` returning zeros at location 2, the motion, if it returns nothing
/// there.
///
/// Pipelines of depth-writing shaders write the view's motion: the motion of what owns the depth.
/// A fragment shader returning no motion would leave the motion of what drew behind it. Its pixels
/// would then take their history by that motion. Zeros move them only with the camera. Blending
/// shaders' pipelines don't write the motion, but lavapipe may (`GraphicsDesc::format` in gg-gpu).
/// lavapipe then blends the zeros as the color blends, which leaves the motion unchanged.
///
/// The motion is a float4, like the contract has the color at location 0, and takes that output's
/// pointer type. SPIR-V stays as it is if it can't be read, if its fragment shader already
/// returns something at location 2 or nothing at location 0, or if adding the motion would push
/// the module past [`MOST_BOUND`] or `OpEntryPoint` past SPIR-V's 16-bit instruction length.
pub(in crate::shader) fn return_no_motion(spirv: Vec<u8>) -> Vec<u8> {
    let Some(words) = words(&spirv) else {
        return spirv;
    };
    // Gathers the fragment shader's entry point: where it is, its function and its interface. Also
    // each decorated location with where its decoration ends, each output's pointer type, each
    // pointer's pointee, where the first function starts, and where the entry point's function
    // returns.
    let mut entry = None;
    let mut locations = HashMap::new();
    let (mut outputs, mut pointees) = (HashMap::new(), HashMap::new());
    let mut first_function = None;
    let (mut returns, mut in_entry) = (Vec::new(), false);
    for instruction in instructions(&words) {
        let Some((at, opcode, operands)) = instruction else {
            return spirv;
        };
        match (opcode, operands) {
            (OP_ENTRY_POINT, &[FRAGMENT, function, ref named @ ..]) => {
                let Some((name, taken)) = string(named) else {
                    return spirv;
                };
                if name == "fragment_main" {
                    entry = Some((at, function, named[taken..].to_vec()));
                }
            }
            (OP_DECORATE, &[id, LOCATION, location]) => {
                locations.insert(id, (location, at + 1 + operands.len()));
            }
            (OP_TYPE_POINTER, &[id, OUTPUT, pointee]) => {
                pointees.insert(id, pointee);
            }
            (OP_VARIABLE, &[ty, id, OUTPUT, ..]) => {
                outputs.insert(id, ty);
            }
            (OP_FUNCTION, &[_, id, ..]) => {
                first_function.get_or_insert(at);
                in_entry = entry
                    .as_ref()
                    .is_some_and(|&(_, function, _)| function == id);
            }
            (OP_FUNCTION_END, _) => in_entry = false,
            (OP_RETURN, _) if in_entry => returns.push(at),
            _ => {}
        }
    }
    let (Some((entry_at, _, interface)), Some(first_function)) = (entry, first_function) else {
        return spirv;
    };
    let output = |location| {
        let at = |id: &&u32| locations.get(*id).map(|&(at, _)| at) == Some(location);
        (interface.iter())
            .filter(|id| outputs.contains_key(*id))
            .find(at)
            .copied()
    };
    let Some(color) = output(0).filter(|_| output(2).is_none()) else {
        return spirv;
    };
    let pointer = outputs[&color];
    let Some(&float4) = pointees.get(&pointer) else {
        return spirv;
    };
    let (_, decorated) = locations[&color];
    // Adding two new IDs must stay within `MOST_BOUND`, and appending the motion variable to
    // `OpEntryPoint` must fit in SPIR-V's 16-bit instruction word count.
    let entry_words = (words[entry_at] >> 16) as usize;
    if words[3] > MOST_BOUND - 2 || entry_words + 1 > usize::from(u16::MAX) {
        return spirv;
    }
    // Two new IDs: the zeros, and the motion's variable.
    let (zeros, motion) = (words[3], words[3] + 1);
    let mut patched = Vec::with_capacity(words.len() + 16);
    patched.extend_from_slice(&words[..5]);
    patched[3] = motion + 1;
    for instruction in instructions(&words) {
        let (at, opcode, operands) = instruction.expect("read once already");
        let end = at + 1 + operands.len();
        if at == first_function {
            patched.extend([(3 << 16) | OP_CONSTANT_NULL, float4, zeros]);
            patched.extend([(4 << 16) | OP_VARIABLE, pointer, motion, OUTPUT]);
        }
        if returns.contains(&at) {
            patched.extend([(3 << 16) | OP_STORE, motion, zeros]);
        }
        if at == entry_at {
            // Its interface lists every global variable it uses, including the motion's.
            let count = u16::try_from(end - at + 1).expect("entry point length checked");
            patched.push((u32::from(count) << 16) | opcode);
            patched.extend_from_slice(operands);
            patched.push(motion);
        } else {
            patched.extend_from_slice(&words[at..end]);
        }
        if end == decorated {
            patched.extend([(4 << 16) | OP_DECORATE, motion, LOCATION, 2]);
        }
    }
    patched.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// `spirv` with `fragment_main` returning an unlit mask at location 3 if it returns nothing there.
///
/// Custom game shaders write color at location 0, ID at location 1 and optionally motion at
/// location 2, leaving location 3 to this patcher so auto-exposure treats them as unlit:
///
/// - [`Blend::Opaque`], [`Blend::Summed`] and [`Blend::Added`]: constant `float4(0, 0, 0, 0)`.
/// - [`Blend::Multiply`]: constant `float4(1, 1, 1, 1)`.
/// - [`Blend::Alpha`], [`Blend::PremultipliedAlpha`] and [`Blend::Through`]:
///   `float4(0, 0, 0, color.w)` via `OpCompositeExtract` and `OpCompositeConstruct` beside each
///   `OpStore` to location 0, or constant zeros if none is found.
///
/// SPIR-V stays as it is if it can't be read, if `fragment_main` already returns something at
/// location 3 or nothing at location 0, or if adding the new IDs would exceed [`MOST_BOUND`] or
/// push `OpEntryPoint` past SPIR-V's 16-bit instruction length.
pub(in crate::shader) fn return_unlit(spirv: Vec<u8>, blend: Blend) -> Vec<u8> {
    let Some(words) = words(&spirv) else {
        return spirv;
    };
    let mut entry = None;
    let mut locations = HashMap::new();
    let (mut outputs, mut pointees) = (HashMap::new(), HashMap::new());
    let (mut float32s, mut vec4_components) = (HashSet::new(), HashMap::new());
    let mut first_function = None;
    let (mut returns, mut stores, mut in_entry) = (Vec::new(), Vec::new(), false);
    for instruction in instructions(&words) {
        let Some((at, opcode, operands)) = instruction else {
            return spirv;
        };
        match (opcode, operands) {
            (OP_ENTRY_POINT, &[FRAGMENT, function, ref named @ ..]) => {
                let Some((name, taken)) = string(named) else {
                    return spirv;
                };
                if name == "fragment_main" {
                    entry = Some((at, function, named[taken..].to_vec()));
                }
            }
            (OP_DECORATE, &[id, LOCATION, location]) => {
                locations.insert(id, (location, at + 1 + operands.len()));
            }
            (OP_TYPE_FLOAT, &[id, 32]) => {
                float32s.insert(id);
            }
            (OP_TYPE_VECTOR, &[id, component, 4]) => {
                vec4_components.insert(id, component);
            }
            (OP_TYPE_POINTER, &[id, OUTPUT, pointee]) => {
                pointees.insert(id, pointee);
            }
            (OP_VARIABLE, &[ty, id, OUTPUT, ..]) => {
                outputs.insert(id, ty);
            }
            (OP_FUNCTION, &[_, id, ..]) => {
                first_function.get_or_insert(at);
                in_entry = entry
                    .as_ref()
                    .is_some_and(|&(_, function, _)| function == id);
            }
            (OP_FUNCTION_END, _) => in_entry = false,
            (OP_RETURN, _) if in_entry => returns.push(at),
            (OP_STORE, &[ptr, val, ..]) if in_entry => stores.push((at, ptr, val)),
            _ => {}
        }
    }
    let (Some((entry_at, _, interface)), Some(first_function)) = (entry, first_function) else {
        return spirv;
    };
    let output = |location| {
        let at = |id: &&u32| locations.get(*id).map(|&(at, _)| at) == Some(location);
        (interface.iter())
            .filter(|id| outputs.contains_key(*id))
            .find(at)
            .copied()
    };
    let Some(color) = output(0).filter(|_| output(3).is_none()) else {
        return spirv;
    };
    let pointer = outputs[&color];
    let Some(&float4) = pointees.get(&pointer) else {
        return spirv;
    };
    let (_, decorated) = locations[&color];
    let float_ty = || {
        vec4_components
            .get(&float4)
            .copied()
            .filter(|ty| float32s.contains(ty))
    };

    enum UnlitMode {
        Zero {
            zeros: u32,
            lit: u32,
        },
        One {
            float_ty: u32,
            one: u32,
            ones: u32,
            lit: u32,
        },
        ColorAlpha {
            float_ty: u32,
            zero_f: u32,
            lit: u32,
            stores: Vec<(usize, u32, u32, u32)>,
        },
    }

    let base = words[3];
    let (mode, end_bound) = match blend {
        Blend::Opaque | Blend::Summed | Blend::Added => {
            let Some(end_bound) = base.checked_add(2) else {
                return spirv;
            };
            (
                UnlitMode::Zero {
                    zeros: base,
                    lit: base + 1,
                },
                end_bound,
            )
        }
        Blend::Multiply => {
            let Some(float_ty) = float_ty() else {
                return spirv;
            };
            let Some(end_bound) = base.checked_add(3) else {
                return spirv;
            };
            (
                UnlitMode::One {
                    float_ty,
                    one: base,
                    ones: base + 1,
                    lit: base + 2,
                },
                end_bound,
            )
        }
        Blend::Alpha | Blend::PremultipliedAlpha | Blend::Through => {
            let color_stores: Vec<(usize, u32)> = stores
                .into_iter()
                .filter(|&(_, ptr, _)| ptr == color)
                .map(|(at, _, val)| (at, val))
                .collect();
            if color_stores.is_empty() {
                let Some(end_bound) = base.checked_add(2) else {
                    return spirv;
                };
                (
                    UnlitMode::Zero {
                        zeros: base,
                        lit: base + 1,
                    },
                    end_bound,
                )
            } else {
                let Some(float_ty) = float_ty() else {
                    return spirv;
                };
                let Some(needed) = color_stores
                    .len()
                    .checked_mul(2)
                    .and_then(|n| n.checked_add(2))
                    .and_then(|n| u32::try_from(n).ok())
                else {
                    return spirv;
                };
                let Some(end_bound) = base.checked_add(needed) else {
                    return spirv;
                };
                let zero_f = base;
                let lit = base + 1;
                let mut next = base + 2;
                let mapped = color_stores
                    .into_iter()
                    .map(|(at, val)| {
                        let alpha = next;
                        let unlit = next + 1;
                        next += 2;
                        (at, val, alpha, unlit)
                    })
                    .collect();
                (
                    UnlitMode::ColorAlpha {
                        float_ty,
                        zero_f,
                        lit,
                        stores: mapped,
                    },
                    end_bound,
                )
            }
        }
    };
    let entry_words = (words[entry_at] >> 16) as usize;
    if end_bound > MOST_BOUND || entry_words + 1 > usize::from(u16::MAX) {
        return spirv;
    }
    let lit = match &mode {
        UnlitMode::Zero { lit, .. }
        | UnlitMode::One { lit, .. }
        | UnlitMode::ColorAlpha { lit, .. } => *lit,
    };
    let extra_words = match &mode {
        UnlitMode::Zero { .. } => 16 + 3 * returns.len(),
        UnlitMode::One { .. } => 24 + 3 * returns.len(),
        UnlitMode::ColorAlpha { stores, .. } => 16 + 15 * stores.len(),
    };
    let mut patched = Vec::with_capacity(words.len() + extra_words);
    patched.extend_from_slice(&words[..5]);
    patched[3] = end_bound;
    let mut alpha_stores = match &mode {
        UnlitMode::ColorAlpha { stores, .. } => stores.as_slice(),
        _ => &[],
    }
    .iter()
    .peekable();
    for instruction in instructions(&words) {
        let (at, opcode, operands) = instruction.expect("read once already");
        let end = at + 1 + operands.len();
        if at == first_function {
            match mode {
                UnlitMode::Zero { zeros, lit } => {
                    patched.extend([(3 << 16) | OP_CONSTANT_NULL, float4, zeros]);
                    patched.extend([(4 << 16) | OP_VARIABLE, pointer, lit, OUTPUT]);
                }
                UnlitMode::One {
                    float_ty,
                    one,
                    ones,
                    lit,
                } => {
                    patched.extend([(4 << 16) | OP_CONSTANT, float_ty, one, 1.0_f32.to_bits()]);
                    patched.extend([
                        (7 << 16) | OP_CONSTANT_COMPOSITE,
                        float4,
                        ones,
                        one,
                        one,
                        one,
                        one,
                    ]);
                    patched.extend([(4 << 16) | OP_VARIABLE, pointer, lit, OUTPUT]);
                }
                UnlitMode::ColorAlpha {
                    float_ty,
                    zero_f,
                    lit,
                    ..
                } => {
                    patched.extend([(4 << 16) | OP_CONSTANT, float_ty, zero_f, 0.0_f32.to_bits()]);
                    patched.extend([(4 << 16) | OP_VARIABLE, pointer, lit, OUTPUT]);
                }
            }
        }
        if returns.contains(&at) {
            match mode {
                UnlitMode::Zero { zeros, lit } => {
                    patched.extend([(3 << 16) | OP_STORE, lit, zeros]);
                }
                UnlitMode::One { ones, lit, .. } => {
                    patched.extend([(3 << 16) | OP_STORE, lit, ones]);
                }
                UnlitMode::ColorAlpha { .. } => {}
            }
        }
        if at == entry_at {
            let count = u16::try_from(end - at + 1).expect("entry point length checked");
            patched.push((u32::from(count) << 16) | opcode);
            patched.extend_from_slice(operands);
            patched.push(lit);
        } else {
            patched.extend_from_slice(&words[at..end]);
        }
        if let UnlitMode::ColorAlpha {
            float_ty,
            zero_f,
            lit,
            ..
        } = mode
            && let Some(&(_, val, alpha, unlit)) =
                alpha_stores.next_if(|&&(store_at, ..)| store_at == at)
        {
            patched.extend([(5 << 16) | OP_COMPOSITE_EXTRACT, float_ty, alpha, val, 3]);
            patched.extend([
                (7 << 16) | OP_COMPOSITE_CONSTRUCT,
                float4,
                unlit,
                zero_f,
                zero_f,
                zero_f,
                alpha,
            ]);
            patched.extend([(3 << 16) | OP_STORE, lit, unlit]);
        }
        if end == decorated {
            patched.extend([(4 << 16) | OP_DECORATE, lit, LOCATION, 3]);
        }
    }
    patched.iter().flat_map(|word| word.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::super::{MAGIC, fragment_locations};
    use super::*;

    fn assemble(bound: u32, body: &[Vec<u32>]) -> Vec<u8> {
        let mut out = vec![MAGIC, 0x0001_0500, 0, bound, 0];
        for instruction in body {
            let (opcode, operands) = instruction.split_first().expect("an opcode");
            let count = u16::try_from(1 + operands.len()).expect("instruction fits in u16");
            out.push((u32::from(count) << 16) | opcode);
            out.extend_from_slice(operands);
        }
        out.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn fragment_module(bound: u32, extra_interface: usize) -> Vec<u8> {
        let mut entry = vec![
            OP_ENTRY_POINT,
            FRAGMENT,
            10,
            u32::from_le_bytes(*b"frag"),
            u32::from_le_bytes(*b"ment"),
            u32::from_le_bytes(*b"_mai"),
            u32::from_le_bytes(*b"n\0\0\0"),
            5,
        ];
        entry.resize(entry.len() + extra_interface, 99);
        assemble(
            bound,
            &[
                entry,
                vec![OP_DECORATE, 5, LOCATION, 0],
                vec![OP_TYPE_FLOAT, 1, 32],
                vec![OP_TYPE_VECTOR, 2, 1, 4],
                vec![OP_TYPE_POINTER, 3, OUTPUT, 2],
                vec![OP_VARIABLE, 3, 5, OUTPUT],
                vec![OP_FUNCTION, 6, 10, 0, 7],
                vec![OP_RETURN],
                vec![OP_FUNCTION_END],
            ],
        )
    }

    /// `return_no_motion` leaves SPIR-V unchanged when adding its two IDs would exceed
    /// `MOST_BOUND` or appending the motion variable would overflow `OpEntryPoint`'s 16-bit word
    /// count, and patches normally right up to both limits.
    #[test]
    fn return_no_motion_guards_bound_and_entry_point_word_count() {
        // Right at `MOST_BOUND - 2`: adding 2 IDs reaches `MOST_BOUND` cleanly.
        let fits = return_no_motion(fragment_module(MOST_BOUND - 2, 0));
        let fits_words = words(&fits).expect("valid SPIR-V");
        assert_eq!(fits_words[3], MOST_BOUND);
        assert_eq!(fragment_locations(&fits), [0, 2]);

        // Past `MOST_BOUND - 2`: stays unchanged rather than exceeding `MOST_BOUND`.
        for bound in [MOST_BOUND - 1, MOST_BOUND] {
            let spirv = fragment_module(bound, 0);
            assert_eq!(return_no_motion(spirv.clone()), spirv);
        }

        // `OpEntryPoint` with 0xFFFE words (8 base + 0xFFF6 extra): adding motion reaches 0xFFFF.
        let base_words = 8;
        let max_fit = fragment_module(100, usize::from(u16::MAX) - 1 - base_words);
        let patched = return_no_motion(max_fit);
        let patched_words = words(&patched).expect("valid SPIR-V");
        assert_eq!(patched_words[5] >> 16, u32::from(u16::MAX));
        assert!(instructions(&patched_words).all(|inst| inst.is_some()));
        assert_eq!(fragment_locations(&patched), [0, 2]);

        // `OpEntryPoint` already at 0xFFFF words: stays unchanged rather than wrapping to 0.
        let overflow = fragment_module(100, usize::from(u16::MAX) - base_words);
        assert_eq!(return_no_motion(overflow.clone()), overflow);
    }

    /// `bound_indices` refuses SPIR-V decoration groups rather than risking missed `NonUniform`
    /// decorations.
    #[test]
    fn bound_indices_refuses_decoration_groups() {
        let cases = [
            vec![OP_DECORATION_GROUP, 30],
            vec![OP_GROUP_DECORATE, 30, 19],
            vec![OP_GROUP_MEMBER_DECORATE, 30, 12, 0],
        ];
        for instruction in cases {
            let spirv = assemble(64, &[instruction]);
            let error = bound_indices(spirv, 65_536, 10).expect_err("refused");
            assert!(error.contains("decoration groups"), "{error}");
        }
    }

    /// An annotation-free module starting its types section with `OpTypeVoid` receives injected
    /// binding-3 decorations before `OpTypeVoid`, and appends the storage-buffer variable to
    /// `OpEntryPoint` only for SPIR-V 1.4+.
    #[test]
    fn bound_indices_places_decorations_before_op_type_void_and_gates_entry_point_on_spirv_1_4() {
        const OP_TYPE_VOID: u32 = 19;
        const OP_TYPE_FUNCTION: u32 = 33;

        let assemble_version = |version: u32, body: &[Vec<u32>]| -> Vec<u8> {
            let mut out = vec![MAGIC, version, 0, 23, 0];
            for instruction in body {
                let (opcode, operands) = instruction.split_first().expect("an opcode");
                let count = u16::try_from(1 + operands.len()).expect("instruction fits in u16");
                out.push((u32::from(count) << 16) | opcode);
                out.extend_from_slice(operands);
            }
            out.iter().flat_map(|word| word.to_le_bytes()).collect()
        };

        let body = [
            vec![
                OP_ENTRY_POINT,
                FRAGMENT,
                17,
                u32::from_le_bytes(*b"frag"),
                u32::from_le_bytes(*b"ment"),
                u32::from_le_bytes(*b"_mai"),
                u32::from_le_bytes(*b"n\0\0\0"),
            ],
            // Annotation-free: types section opens directly with `OpTypeVoid`.
            vec![OP_TYPE_VOID, 15],
            vec![OP_TYPE_FUNCTION, 16, 15],
            vec![OP_TYPE_INT, 2, 32, 0],
            vec![OP_TYPE_FLOAT, 3, 32],
            vec![OP_TYPE_IMAGE, 4, 3, DIM_2D, 0, 0, 0, 1, 0],
            vec![OP_TYPE_RUNTIME_ARRAY, 6, 4],
            vec![OP_TYPE_POINTER, 8, UNIFORM_CONSTANT, 6],
            vec![OP_TYPE_POINTER, 10, UNIFORM_CONSTANT, 4],
            vec![OP_CONSTANT, 2, 12, 1],
            vec![OP_VARIABLE, 8, 13, UNIFORM_CONSTANT],
            vec![OP_FUNCTION, 15, 17, 0, 16],
            vec![OP_ACCESS_CHAIN, 10, 20, 13, 12],
            vec![OP_RETURN],
            vec![OP_FUNCTION_END],
        ];

        for (version, expect_in_entry_point) in [(0x0001_0300, false), (0x0001_0400, true)] {
            let spirv = assemble_version(version, &body);
            let patched = bound_indices(spirv, 65_536, 10).expect("patched");
            let patched_words = words(&patched).expect("valid SPIR-V");
            let mut last_annotation = None;
            let mut type_void_at = None;
            let mut ep_interface: Vec<u32> = Vec::new();
            let mut slots_var = None;
            for inst in instructions(&patched_words) {
                let (at, opcode, operands) = inst.expect("readable instruction");
                match (opcode, operands) {
                    (OP_DECORATE | OP_MEMBER_DECORATE, _) => last_annotation = Some(at),
                    (OP_TYPE_VOID, _) => type_void_at = Some(at),
                    (OP_ENTRY_POINT, &[_, _, ref rest @ ..]) => {
                        let (_, taken) = string(rest).expect("entry name");
                        ep_interface = rest[taken..].to_vec();
                    }
                    (OP_VARIABLE, &[_, id, STORAGE_BUFFER, ..]) => slots_var = Some(id),
                    _ => {}
                }
            }
            let slots_var = slots_var.expect("injected binding-3 variable");
            let last_annotation = last_annotation.expect("injected decorations");
            let type_void_at = type_void_at.expect("OpTypeVoid present");
            assert!(
                last_annotation < type_void_at,
                "version {version:#x}: decorations ({last_annotation}) must precede OpTypeVoid \
                 ({type_void_at})"
            );
            assert_eq!(
                ep_interface.contains(&slots_var),
                expect_in_entry_point,
                "version {version:#x}: entry point interface {ep_interface:?}"
            );
        }
    }

    /// `return_unlit` injects location 3 with constant zeros for `Opaque`/`Summed`, constant ones
    /// for `Multiply`, and `float4(0, 0, 0, color.w)` via `OpCompositeExtract` +
    /// `OpCompositeConstruct` for `Alpha`/`PremultipliedAlpha`/`Through`, while guarding
    /// `MOST_BOUND`, `OpEntryPoint` word count, and existing location-3 outputs.
    #[test]
    fn return_unlit_patches_location_3_for_opaque_and_alpha_blends() {
        let module_with_store = |bound: u32, extra_interface: usize| {
            let mut entry = vec![
                OP_ENTRY_POINT,
                FRAGMENT,
                10,
                u32::from_le_bytes(*b"frag"),
                u32::from_le_bytes(*b"ment"),
                u32::from_le_bytes(*b"_mai"),
                u32::from_le_bytes(*b"n\0\0\0"),
                5,
            ];
            entry.resize(entry.len() + extra_interface, 99);
            assemble(
                bound,
                &[
                    entry,
                    vec![OP_DECORATE, 5, LOCATION, 0],
                    vec![OP_TYPE_FLOAT, 1, 32],
                    vec![OP_TYPE_VECTOR, 2, 1, 4],
                    vec![OP_TYPE_POINTER, 3, OUTPUT, 2],
                    vec![OP_CONSTANT_NULL, 2, 4],
                    vec![OP_VARIABLE, 3, 5, OUTPUT],
                    vec![OP_FUNCTION, 6, 10, 0, 7],
                    vec![OP_STORE, 5, 4],
                    vec![OP_RETURN],
                    vec![OP_FUNCTION_END],
                ],
            )
        };

        // Opaque and Summed inject OpConstantNull stored before OpReturn.
        for blend in [Blend::Opaque, Blend::Summed] {
            let patched = return_unlit(module_with_store(20, 0), blend);
            assert_eq!(fragment_locations(&patched), [0, 3], "{blend:?}");
            let patched_words = words(&patched).expect("valid SPIR-V");
            assert_eq!(patched_words[3], 22);
            let ops: Vec<u32> = instructions(&patched_words)
                .map(|inst| inst.expect("valid").1)
                .collect();
            assert!(!ops.contains(&OP_COMPOSITE_EXTRACT), "{blend:?}");
            assert!(!ops.contains(&OP_CONSTANT_COMPOSITE), "{blend:?}");
            // Idempotent when location 3 already exists.
            assert_eq!(return_unlit(patched.clone(), blend), patched);
        }

        // Multiply injects OpConstant(1.0) + OpConstantComposite(1,1,1,1) stored before OpReturn.
        let mul = return_unlit(module_with_store(20, 0), Blend::Multiply);
        assert_eq!(fragment_locations(&mul), [0, 3]);
        let mul_words = words(&mul).expect("valid SPIR-V");
        assert_eq!(mul_words[3], 23);
        let has_one_composite = instructions(&mul_words).any(|inst| {
            let (_, op, ops) = inst.expect("valid");
            op == OP_CONSTANT_COMPOSITE && ops == [2, 21, 20, 20, 20, 20]
        });
        assert!(has_one_composite, "Multiply must build float4(1, 1, 1, 1)");

        // Alpha, PremultipliedAlpha, and Through extract color.w and construct float4(0,0,0,w).
        for blend in [Blend::Alpha, Blend::PremultipliedAlpha, Blend::Through] {
            let patched = return_unlit(module_with_store(20, 0), blend);
            assert_eq!(fragment_locations(&patched), [0, 3], "{blend:?}");
            let patched_words = words(&patched).expect("valid SPIR-V");
            assert_eq!(patched_words[3], 24);
            let mut extracted = false;
            let mut constructed = false;
            let mut stored_lit = false;
            for inst in instructions(&patched_words) {
                let (_, op, ops) = inst.expect("valid");
                if op == OP_COMPOSITE_EXTRACT && ops == [1, 22, 4, 3] {
                    extracted = true;
                }
                if op == OP_COMPOSITE_CONSTRUCT && ops == [2, 23, 20, 20, 20, 22] {
                    constructed = true;
                }
                if op == OP_STORE && ops == [21, 23] {
                    stored_lit = true;
                }
            }
            assert!(
                extracted && constructed && stored_lit,
                "{blend:?}: expected extract/construct/store sequence"
            );
        }

        // Guards MOST_BOUND and OpEntryPoint 16-bit word-count overflow.
        let alpha_overflow = module_with_store(MOST_BOUND - 3, 0);
        assert_eq!(
            return_unlit(alpha_overflow.clone(), Blend::Alpha),
            alpha_overflow
        );
        let alpha_fits = return_unlit(module_with_store(MOST_BOUND - 4, 0), Blend::Alpha);
        assert_eq!(fragment_locations(&alpha_fits), [0, 3]);
        assert_eq!(words(&alpha_fits).expect("valid")[3], MOST_BOUND);

        let base_words = 8;
        let ep_overflow = module_with_store(100, usize::from(u16::MAX) - base_words);
        assert_eq!(
            return_unlit(ep_overflow.clone(), Blend::Opaque),
            ep_overflow
        );
    }
}
