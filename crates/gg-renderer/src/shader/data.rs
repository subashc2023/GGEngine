//! The data shaders read by address, and how Rust lays it out, for the check to compare with a
//! shader's structs.

use gg_core::math::{
    Affine3, I8Vec2, I8Vec3, I8Vec4, I16Vec2, I16Vec3, I16Vec4, IVec2, IVec3, IVec4, Mat2, Mat3,
    Mat4, Quat, U8Vec2, U8Vec3, U8Vec4, U16Vec2, U16Vec3, U16Vec4, UVec2, UVec3, UVec4, Vec2, Vec3,
    Vec4,
};

/// Makes a `#[repr(C)]` struct, or an enum of a set size, [`ShaderData`].
pub use gg_macros::ShaderData;

/// Plain data that a shader reads: a mesh's vertex, or a draw's parameters.
///
/// `#[derive(Clone, Copy, ShaderData)]` makes a `#[repr(C)]` struct of such data more of it, if it
/// has no padding. It does the same for an enum without fields whose number's type is set, as by
/// `#[repr(u32)]`. Numbers, glam's vectors and matrices, [`Texture`](crate::Texture) and arrays of
/// such data are it already. `()` is none.
///
/// The derive lists the fields, which [`Shaders::add`](crate::Shaders::add) compares with those of
/// the shader's struct. It implements bytemuck's `NoUninit` too, by which meshes and draws take the
/// data's bytes. So a type that derives `NoUninit` or `Pod` itself conflicts with it.
///
/// # Safety
///
/// Every byte of a value is set, so it holds no padding.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't data that a shader reads",
    note = "a `#[repr(C)]` struct becomes it with `#[derive(Clone, Copy, gg_engine::ShaderData)]`, \
            in place of bytemuck's `NoUninit`, if its fields are numbers, glam's vectors and \
            matrices, `Texture`s, arrays or other such structs"
)]
pub unsafe trait ShaderData: Copy + 'static {
    /// How it's laid out.
    const LAYOUT: DataLayout;
}

/// How a type of [`ShaderData`] is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataLayout {
    /// An `f32`.
    Float,
    /// So many bytes of anything else, such as an integer, a texture's handle or a packed color.
    Bits(usize),
    /// So many of a type, back to back.
    Array(&'static DataLayout, usize),
    /// A struct's fields, in order.
    Struct(&'static [DataField]),
}

/// A field of a struct of [`ShaderData`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataField {
    pub name: &'static str,
    /// Its type, as the source writes it.
    pub ty: &'static str,
    /// In bytes, from the struct's start.
    pub offset: usize,
    pub layout: DataLayout,
}

impl DataLayout {
    /// In bytes. Its types have no padding.
    pub(super) fn size(&self) -> usize {
        match self {
            Self::Float => size_of::<f32>(),
            Self::Bits(bytes) => *bytes,
            Self::Array(element, count) => element.size() * count,
            Self::Struct(fields) => fields.iter().map(|field| field.layout.size()).sum(),
        }
    }
}

macro_rules! laid_out {
    ($($layout:expr => $($ty:ty),+;)+) => {
        // SAFETY: numbers, and glam's types of them back to back, hold no padding.
        $($(unsafe impl ShaderData for $ty {
            const LAYOUT: DataLayout = $layout;
        })+)+
    };
}

laid_out! {
    DataLayout::Float => f32;
    DataLayout::Bits(size_of::<Self>()) =>
        (), bool, u8, i8, u16, i16, u32, i32, u64, i64, f64, U8Vec2, U8Vec3, U8Vec4, I8Vec2, I8Vec3,
        I8Vec4, U16Vec2, U16Vec3, U16Vec4, I16Vec2, I16Vec3, I16Vec4, UVec2, UVec3, UVec4, IVec2,
        IVec3, IVec4;
    DataLayout::Array(&DataLayout::Float, size_of::<Self>() / size_of::<f32>()) =>
        Vec2, Vec3, Vec4, Quat, Mat2, Mat3, Mat4, Affine3;
}

// SAFETY: an array holds its elements back to back, and their every byte is set.
unsafe impl<T: ShaderData, const N: usize> ShaderData for [T; N] {
    const LAYOUT: DataLayout = DataLayout::Array(&T::LAYOUT, N);
}
