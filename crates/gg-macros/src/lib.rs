//! The derives that `gg-world` and `gg-renderer` re-export beside their traits of the same names,
//! and `gg-engine` with them.
//!
//! `Reflect` describes a type to the engine's reflection. `Component` also makes the type a
//! component that code changes. Either describes a struct of another crate through a mirror of it
//! (`#[reflect(remote = path)]`). `ShaderData` makes a struct plain data that shaders read, and
//! lists its fields.
//!
//! A derive must be a crate of its own. Games use these through `gg-engine`, such as
//! `#[derive(Clone, gg_engine::Component)]`. So the code the derives write names everything through
//! `::gg_engine`, which `gg-world` and `gg-renderer` name themselves too.

use proc_macro2::{Literal, Span, TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, Ident, Lit, LitStr, Member, Meta, Token};

/// Describes the type to the engine's reflection. `gg_engine::reflect::Reflect` says how.
#[proc_macro_derive(Reflect, attributes(reflect))]
pub fn derive_reflect(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    let expanded = expand(&input, false);
    expanded
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes the type a component that code changes, and describes it like `Reflect`.
/// `gg_engine::Component` says how.
#[proc_macro_derive(Component, attributes(reflect))]
pub fn derive_component(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    let expanded = expand(&input, true);
    expanded
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Makes a struct or enum plain data that shaders read. `gg_engine::ShaderData` says how.
#[proc_macro_derive(ShaderData)]
pub fn derive_shader_data(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as DeriveInput);
    let expanded = shader_data(&input);
    expanded
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// What `#[derive(ShaderData)]` writes for `input`.
///
/// It refuses what could hold bytes that aren't set, which its impls promise there are none of: a
/// struct with padding, a union, and an enum with fields.
fn shader_data(input: &DeriveInput) -> syn::Result<TokenStream> {
    if let Some(param) = input.generics.params.first() {
        return Err(syn::Error::new_spanned(
            param,
            "`#[derive(ShaderData)]` doesn't take generic types: a shader's struct has one \
             layout; use a type without parameters for each",
        ));
    }
    let mut reprs: Vec<Ident> = Vec::new();
    for attr in (input.attrs.iter()).filter(|attr| attr.path().is_ident("repr")) {
        attr.parse_nested_meta(|meta| {
            reprs.extend(meta.path.get_ident().cloned());
            // `align(N)` and `packed(N)`.
            if meta.input.peek(syn::token::Paren) {
                let inner;
                syn::parenthesized!(inner in meta.input);
                inner.parse::<TokenStream>()?;
            }
            Ok(())
        })?;
    }
    let ident = &input.ident;
    // The types it holds, and how it's laid out.
    let (types, layout) = match &input.data {
        Data::Struct(data) => {
            if !(reprs.iter()).any(|repr| repr == "C" || repr == "transparent") {
                return Err(syn::Error::new_spanned(
                    ident,
                    "`#[derive(ShaderData)]` takes a struct with `#[repr(C)]`: Rust may put any \
                     other's fields in another order than a shader reads them in",
                ));
            }
            let types: Vec<_> = (data.fields.iter())
                .map(|field| field.ty.to_token_stream())
                .collect();
            let fields = data.fields.members().zip(&types).map(|(member, ty)| {
                let name = match &member {
                    Member::Named(name) => name.unraw().to_string(),
                    Member::Unnamed(index) => index.index.to_string(),
                };
                quote! {
                    ::gg_engine::DataField {
                        name: #name,
                        ty: ::std::stringify!(#ty),
                        offset: ::std::mem::offset_of!(#ident, #member),
                        layout: <#ty as ::gg_engine::ShaderData>::LAYOUT,
                    }
                }
            });
            let layout = quote!(::gg_engine::DataLayout::Struct(&[#(#fields),*]));
            (types, layout)
        }
        Data::Enum(data) => {
            let mut variants = data.variants.iter();
            if let Some(variant) = variants.find(|variant| !variant.fields.is_empty()) {
                return Err(syn::Error::new_spanned(
                    variant,
                    "`#[derive(ShaderData)]` takes an enum whose variants have no fields: a \
                     shader reads the number of one",
                ));
            }
            let sized = |repr: &&Ident| {
                let repr = repr.to_string();
                repr.starts_with(['u', 'i']) && !repr.ends_with("size")
            };
            let Some(repr) = reprs.iter().find(sized) else {
                return Err(syn::Error::new_spanned(
                    ident,
                    "`#[derive(ShaderData)]` takes an enum whose number's type is set, as by \
                     `#[repr(u32)]`",
                ));
            };
            let layout = quote!(<#repr as ::gg_engine::ShaderData>::LAYOUT);
            (vec![repr.to_token_stream()], layout)
        }
        Data::Union(data) => {
            return Err(syn::Error::new(
                data.union_token.span,
                "`#[derive(ShaderData)]` doesn't take unions: their bytes needn't all be set",
            ));
        }
    };
    let padded = format!(
        "`{}` has padding, whose bytes a shader can't be given: put fields of its own there",
        ident.unraw()
    );
    Ok(quote! {
        const _: () = ::std::assert!(
            ::std::mem::size_of::<#ident>() == 0 #(+ ::std::mem::size_of::<#types>())*,
            #padded
        );

        // SAFETY: its every byte is set. It has no padding, and `LAYOUT` names the types it holds
        // as `ShaderData`, whose every byte is.
        unsafe impl ::gg_engine::NoUninit for #ident {}

        // SAFETY: as above.
        unsafe impl ::gg_engine::ShaderData for #ident {
            const LAYOUT: ::gg_engine::DataLayout = #layout;
        }
    })
}

/// gg-engine's reflection module, through which the derives' code names most items.
fn reflect() -> TokenStream {
    quote!(::gg_engine::reflect)
}

/// What `#[derive(Reflect)]`, or `#[derive(Component)]` if `component`, writes for `input`.
///
/// Each name it binds starts with `__`. A const of that name where the type is would make the
/// binding a pattern of the const, and that doesn't compile.
fn expand(input: &DeriveInput, component: bool) -> syn::Result<TokenStream> {
    let derive = if component { "Component" } else { "Reflect" };
    if let Some(param) = input.generics.params.first() {
        return Err(syn::Error::new_spanned(
            param,
            format!(
                "`#[derive({derive})]` doesn't take generic types: reflection describes each \
                 type once, by name, and a generic type is a type for each of its arguments; \
                 use a type without parameters for each"
            ),
        ));
    }
    if let Data::Union(data) = &input.data {
        return Err(syn::Error::new(
            data.union_token.span,
            format!(
                "`#[derive({derive})]` doesn't take unions: reflection can't tell which of a \
                 union's fields holds its value; use an enum"
            ),
        ));
    }
    let hints = TypeHints::parse(&input.attrs)?;
    if let (true, Some(hint)) = (component, hints.component) {
        return Err(syn::Error::new(
            hint,
            "`#[derive(Component)]` makes the type a component already: `component` is for a type \
             that derives `Reflect` and implements `Component` by hand",
        ));
    }
    // A component implemented by hand is a component's own fields' type too.
    let component_fields = component || hints.component.is_some();
    let ident = &input.ident;
    let mut checks = Vec::new();
    // The type the impls are for: the struct mirrored, or the type itself.
    let target = match &hints.remote {
        Some(remote) => {
            let Data::Struct(data) = &input.data else {
                return Err(syn::Error::new_spanned(
                    remote,
                    "`remote` mirrors a struct: an enum of another crate is described by hand",
                ));
            };
            if let Some(hint) = hints.opaque {
                return Err(syn::Error::new(
                    hint,
                    "a mirror lists the fields reflection reads, so it isn't `opaque`",
                ));
            }
            checks.push(mirrored(ident, remote, &data.fields));
            remote.to_token_stream()
        }
        None => ident.to_token_stream(),
    };
    let name = match (&hints.name, &hints.remote) {
        (Some(name), _) => name.value(),
        (None, Some(remote)) => {
            let last = remote.segments.last().expect("a path has a segment");
            last.ident.unraw().to_string()
        }
        (None, None) => ident.unraw().to_string(),
    };
    let doc = doc(&input.attrs);
    let methods = match (&input.data, hints.opaque) {
        (data, Some(hint)) => {
            unread(data)?;
            opaque(&name, &doc, hint)
        }
        (Data::Struct(data), None) => {
            structure(&name, &doc, &data.fields, component_fields, &mut checks)?
        }
        (Data::Enum(data), None) => enumeration(&name, &doc, &data.variants, &mut checks)?,
        (Data::Union(_), None) => unreachable!("unions are refused above"),
    };
    let r = reflect();
    let component = component.then(|| {
        quote! {
            impl ::gg_engine::Component for #target {}
            impl ::gg_engine::ecs::Writable for #target {}
        }
    });
    Ok(quote! {
        #(#checks)*

        impl #r::Reflect for #target {
            #methods

            fn set_value(&mut self, __value: &#r::Value) -> #r::Result<()> {
                *self = <Self as #r::Reflect>::with_value(self, __value)?;
                ::std::result::Result::Ok(())
            }
        }

        #component
    })
}

/// Checks that the struct `mirror`'s `fields` are `remote`'s, each of its type. It also makes and
/// reads the mirror, which nothing else does, so the mirror isn't dead code.
///
/// A closure in a const, never called, takes a remote apart into a mirror, and the mirror apart.
/// Each names every field. So a field that one struct has and the other lacks fails to compile, as
/// does a field of another type.
fn mirrored(mirror: &Ident, remote: &syn::Path, fields: &Fields) -> TokenStream {
    let members: Vec<_> = (0u32..)
        .zip(fields)
        .map(|(index, field)| match &field.ident {
            Some(ident) => Member::Named(ident.clone()),
            None => Member::Unnamed(syn::Index {
                index,
                span: at_type(&field.ty),
            }),
        })
        .collect();
    let bindings: Vec<_> = (0..fields.len())
        .map(|i| format_ident!("__field{}", i))
        .collect();
    // Spanned at the mirror's types, so that a type that differs is reported there.
    let typed = fields.iter().zip(&bindings).map(|(field, binding)| {
        let mut binding = binding.clone();
        binding.set_span(at_type(&field.ty));
        binding
    });
    quote! {
        const _: () = {
            let _ = |__remote: #remote| {
                let #remote { #(#members: #bindings),* } = __remote;
                let #mirror { #(#members: #bindings),* } = #mirror { #(#members: #typed),* };
            };
        };
    }
}

/// Refuses hints on the fields and variants of an opaque type, because reflection doesn't read it.
fn unread(data: &Data) -> syn::Result<()> {
    let why = "an opaque type isn't read, so its fields and variants take no hints";
    let unhinted = |fields: &Fields| fields.iter().try_for_each(|f| no_hints(&f.attrs, why));
    match data {
        Data::Struct(data) => unhinted(&data.fields),
        Data::Enum(data) => data.variants.iter().try_for_each(|variant| {
            no_hints(&variant.attrs, why)?;
            unhinted(&variant.fields)
        }),
        Data::Union(_) => Ok(()),
    }
}

/// Refuses a `#[reflect(...)]` among `attrs`, with an error at that attribute that says `why`.
fn no_hints(attrs: &[Attribute], why: &str) -> syn::Result<()> {
    match attrs.iter().find(|attr| attr.path().is_ident("reflect")) {
        Some(attr) => Err(syn::Error::new_spanned(attr, why)),
        None => Ok(()),
    }
}

/// The methods of a type marked `#[reflect(opaque)]` at `hint`. Reflection keeps such a type
/// unread.
fn opaque(name: &str, doc: &str, hint: Span) -> TokenStream {
    let r = reflect();
    // Spanned at the hint, so that a type that isn't `Clone` is reported there.
    let at = Span::call_site().located_at(hint);
    let keep = quote_spanned!(at=> ::gg_engine::reflect::keep(self, __value));
    let cloned = quote_spanned!(at=> ::core::clone::Clone::clone(self));
    let copy_from = quote_spanned!(at=> ::core::clone::Clone::clone_from(self, __other));
    quote! {
        fn describe(__types: &mut #r::Types) -> #r::Result<#r::Type> {
            __types.add::<Self>(
                ::std::borrow::Cow::Borrowed(#name),
                ::std::borrow::Cow::Borrowed(#doc),
                |_| ::std::result::Result::Ok(#r::Shape::Opaque),
            )
        }

        fn to_value(&self) -> #r::Value {
            #r::Value::Opaque
        }

        fn from_value(__value: &#r::Value) -> #r::Result<Self> {
            #r::make_opaque(__value)
        }

        fn with_value(&self, __value: &#r::Value) -> #r::Result<Self> {
            #keep
        }

        fn part(&self, _: ::core::primitive::u32) -> ::std::option::Option<&dyn #r::Reflect> {
            ::std::option::Option::None
        }

        fn part_mut(
            &mut self,
            _: ::core::primitive::u32,
        ) -> ::std::option::Option<&mut dyn #r::Reflect> {
            ::std::option::Option::None
        }

        fn digest(&self, _: &mut #r::Digest<'_>) {}

        fn entities_mut(&mut self, _: &mut dyn ::core::ops::FnMut(&mut ::gg_engine::Entity)) {}

        fn placeholder() -> #r::Result<Self> {
            #r::make_opaque(&#r::Value::Opaque)
        }

        fn clone_reflected(&self) -> #r::Result<Self> {
            ::std::result::Result::Ok(#cloned)
        }

        fn copy_from_reflected(&mut self, __source: &dyn #r::Reflect) -> #r::Result<()> {
            let __other = #r::downcast_ref::<Self>(__source)?;
            #copy_from;
            ::std::result::Result::Ok(())
        }
    }
}

/// A struct's methods. They describe, read, make and keep its fields by name, and reach them by
/// index.
///
/// Only a `component`'s own fields may be `hashed_when_set`.
fn structure(
    name: &str,
    doc: &str,
    fields: &Fields,
    component: bool,
    checks: &mut Vec<TokenStream>,
) -> syn::Result<TokenStream> {
    let r = reflect();
    let tuple = matches!(fields, Fields::Unnamed(_));
    let fields = Field::all(fields, checks)?;
    for field in &fields {
        if let Some(hint) = field.hints.hashed_when_set
            && !(component && word(field.ty))
        {
            return Err(syn::Error::new(
                hint,
                "`hashed_when_set` is for a component's own integer, bool and Sampler fields: in a type \
                 nested in another, a field left out can't be told from the next field's words, \
                 as a list's, and a float's default equals its other zero, -0.0, which the hash \
                 tells apart",
            ));
        }
    }
    let described = fields.iter().map(Field::describe);
    let values = fields.iter().map(|field| {
        let member = &field.member;
        field.to_value(&quote!(&self.#member))
    });
    let bindings: Vec<_> = fields.iter().map(|field| &field.binding).collect();
    let names: Vec<_> = fields.iter().map(|field| &field.name).collect();
    let members: Vec<_> = fields.iter().map(|field| &field.member).collect();
    let made = fields.iter().map(Field::make);
    let kept = fields.iter().map(|field| {
        let member = &field.member;
        field.keep(&quote!(&self.#member))
    });
    let read: Vec<_> = (0u32..)
        .zip(&fields)
        .filter(|(_, field)| field.hints.opaque.is_none())
        .collect();
    let indices: Vec<_> = read
        .iter()
        .map(|(index, _)| Literal::u32_unsuffixed(*index))
        .collect();
    // Spanned at the field's type, like its tuple index, so that an unreflected type is reported
    // there and not at the derive. Its other uses are reported there too.
    let parts = read.iter().map(|(_, field)| {
        let member = &field.member;
        quote_spanned!(at_type(field.ty)=> &self.#member as &dyn #r::Reflect)
    });
    let parts_mut = read.iter().map(|(_, field)| {
        let member = &field.member;
        quote_spanned!(at_type(field.ty)=> &mut self.#member as &mut dyn #r::Reflect)
    });
    let digested = read.iter().map(|(index, field)| {
        let Field { member, ty, .. } = field;
        let digest =
            quote_spanned!(at_type(ty)=> <#ty as #r::Reflect>::digest(&self.#member, __to));
        match (&field.hints.hashed_when_set, &field.hints.default) {
            // Hashes the field's index first, so that two such fields set alike hash apart.
            (Some(_), Some(default)) => {
                let index = Literal::u32_unsuffixed(*index);
                quote! {
                    if self.#member != { let __default: #ty = #default; __default } {
                        <::core::primitive::u32 as #r::Reflect>::digest(&#index, __to);
                        #digest
                    }
                }
            }
            _ => digest,
        }
    });
    let reached = read.iter().map(|(_, field)| {
        let Field { member, ty, .. } = field;
        quote_spanned!(at_type(ty)=> <#ty as #r::Reflect>::entities_mut(&mut self.#member, __each))
    });
    let placeholders = fields.iter().map(Field::placeholder);
    let cloned = fields.iter().map(|field| {
        let member = &field.member;
        field.clone_field(&quote!(&self.#member))
    });
    let copied = fields.iter().map(|field| {
        let member = &field.member;
        field.copy_field(&quote!(&mut self.#member), &quote!(&__other.#member))
    });
    Ok(quote! {
        fn describe(__types: &mut #r::Types) -> #r::Result<#r::Type> {
            __types.add::<Self>(
                ::std::borrow::Cow::Borrowed(#name),
                ::std::borrow::Cow::Borrowed(#doc),
                |__types| ::std::result::Result::Ok(#r::Shape::Struct {
                    fields: ::std::vec![#(#described),*],
                    tuple: #tuple,
                }),
            )
        }

        fn to_value(&self) -> #r::Value {
            #r::Value::Struct(::std::vec![#(#values),*])
        }

        fn from_value(__value: &#r::Value) -> #r::Result<Self> {
            let [#(#bindings),*] = #r::fields(__value, [#(#names),*])?;
            ::std::result::Result::Ok(Self { #(#members: #made),* })
        }

        fn with_value(&self, __value: &#r::Value) -> #r::Result<Self> {
            let [#(#bindings),*] = #r::fields(__value, [#(#names),*])?;
            ::std::result::Result::Ok(Self { #(#members: #kept),* })
        }

        fn part(
            &self,
            __index: ::core::primitive::u32,
        ) -> ::std::option::Option<&dyn #r::Reflect> {
            match __index {
                #(#indices => ::std::option::Option::Some(#parts),)*
                _ => ::std::option::Option::None,
            }
        }

        fn part_mut(
            &mut self,
            __index: ::core::primitive::u32,
        ) -> ::std::option::Option<&mut dyn #r::Reflect> {
            match __index {
                #(#indices => ::std::option::Option::Some(#parts_mut),)*
                _ => ::std::option::Option::None,
            }
        }

        fn digest(&self, __to: &mut #r::Digest<'_>) {
            #(#digested;)*
        }

        fn entities_mut(
            &mut self,
            __each: &mut dyn ::core::ops::FnMut(&mut ::gg_engine::Entity),
        ) {
            #(#reached;)*
        }

        fn placeholder() -> #r::Result<Self> {
            ::std::result::Result::Ok(Self { #(#members: #placeholders),* })
        }

        fn clone_reflected(&self) -> #r::Result<Self> {
            ::std::result::Result::Ok(Self { #(#members: #cloned),* })
        }

        fn copy_from_reflected(&mut self, __source: &dyn #r::Reflect) -> #r::Result<()> {
            let __other = #r::downcast_ref::<Self>(__source)?;
            let _ = __other;
            #(#copied;)*
            ::std::result::Result::Ok(())
        }
    })
}

/// Whether `ty` is an integer, a bool or a `Sampler`, as written. Such a type is one word of the
/// hash, and its `==` compares its bits.
fn word(ty: &syn::Type) -> bool {
    const WORDS: [&str; 14] = [
        "bool", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
        "isize", "Sampler",
    ];
    match ty {
        syn::Type::Path(path) if path.qself.is_none() => {
            (path.path.get_ident()).is_some_and(|ident| WORDS.iter().any(|word| ident == word))
        }
        _ => false,
    }
}

/// An enum's methods. They describe, read and make its variants by name, and keep a variant's
/// fields while a value keeps its variant.
///
/// An enum is set whole, so it has no parts.
fn enumeration(
    name: &str,
    doc: &str,
    variants: &syn::punctuated::Punctuated<syn::Variant, Token![,]>,
    checks: &mut Vec<TokenStream>,
) -> syn::Result<TokenStream> {
    let r = reflect();
    let mut described = Vec::new();
    let mut read = Vec::new();
    let mut made = Vec::new();
    let mut kept = Vec::new();
    let mut names = Vec::new();
    let mut digested = Vec::new();
    let mut reached = Vec::new();
    let mut called = Vec::new();
    let mut set_variants = Vec::new();
    let mut variant_parts = Vec::new();
    let mut cloned_arms = Vec::new();
    let mut copy_arms = Vec::new();
    let mut first_placeholder = None;
    let mut fallback_placeholder = None;
    for (index, variant) in (0u32..).zip(variants) {
        no_hints(
            &variant.attrs,
            "a variant takes no hints: they go on its fields",
        )?;
        let ident = &variant.ident;
        let name = ident.unraw().to_string();
        let tuple = matches!(variant.fields, Fields::Unnamed(_));
        let fields = Field::all(&variant.fields, checks)?;
        if let Some(hint) = fields.iter().find_map(|field| field.hints.hashed_when_set) {
            return Err(syn::Error::new(
                hint,
                "`hashed_when_set` is for a struct's fields: a variant's are hashed whole, as its \
                 index tells which are there",
            ));
        }
        let members: Vec<_> = fields.iter().map(|field| &field.member).collect();
        let bindings: Vec<_> = fields.iter().map(|field| &field.binding).collect();
        let field_names: Vec<_> = fields.iter().map(|field| &field.name).collect();

        let placeholders: Vec<_> = fields.iter().map(Field::placeholder).collect();
        let variant_placeholder = quote! {
            ::std::result::Result::Ok(Self::#ident { #(#members: #placeholders),* })
        };
        if fallback_placeholder.is_none() {
            fallback_placeholder = Some(variant_placeholder.clone());
        }
        if first_placeholder.is_none() && fields.iter().all(|f| f.hints.opaque.is_none()) {
            first_placeholder = Some(variant_placeholder);
        }

        let variant_index = Literal::usize_unsuffixed(index as usize);
        set_variants.push(quote! {
            #variant_index => {
                if !::core::matches!(self, Self::#ident { .. }) {
                    *self = Self::#ident { #(#members: #placeholders),* };
                }
                ::std::result::Result::Ok(())
            }
        });

        let fields_described = fields.iter().map(Field::describe);
        described.push(quote! {
            #r::Variant {
                name: ::std::borrow::Cow::Borrowed(#name),
                fields: ::std::vec![#(#fields_described),*],
                tuple: #tuple,
            }
        });

        let patterns: Vec<_> = fields
            .iter()
            .map(|field| match field.hints.opaque {
                Some(_) => quote!(_),
                None => {
                    let binding = &field.binding;
                    quote!(ref #binding)
                }
            })
            .collect();
        let values = fields.iter().map(|field| field.to_value(&field.binding));
        read.push(quote! {
            Self::#ident { #(#members: #patterns),* } => #r::Value::Variant(
                ::std::borrow::Cow::Borrowed(#name),
                ::std::vec![#(#values),*],
            ),
        });

        called.push(quote! {
            Self::#ident { .. } => ::std::option::Option::Some(#name),
        });

        // Hashes the variant's index like a `u32`, so that the derive needs nothing more of
        // `Digest`.
        let index = Literal::u32_unsuffixed(index);
        let fields_digested = fields
            .iter()
            .filter(|field| field.hints.opaque.is_none())
            .map(|Field { ty, binding, .. }| quote!(<#ty as #r::Reflect>::digest(#binding, __to)));
        digested.push(quote! {
            Self::#ident { #(#members: #patterns),* } => {
                <::core::primitive::u32 as #r::Reflect>::digest(&#index, __to);
                #(#fields_digested;)*
            }
        });

        let patterns_mut: Vec<_> = fields
            .iter()
            .map(|field| match field.hints.opaque {
                Some(_) => quote!(_),
                None => {
                    let binding = &field.binding;
                    quote!(ref mut #binding)
                }
            })
            .collect();
        let fields_reached = fields
            .iter()
            .filter(|field| field.hints.opaque.is_none())
            .map(|Field { ty, binding, .. }| {
                quote!(<#ty as #r::Reflect>::entities_mut(#binding, __each))
            });
        reached.push(quote! {
            Self::#ident { #(#members: #patterns_mut),* } => {
                #(#fields_reached;)*
            }
        });

        let readable: Vec<_> = (0u32..)
            .zip(&fields)
            .filter(|(_, field)| field.hints.opaque.is_none())
            .collect();
        let read_indices = readable.iter().map(|(i, _)| Literal::u32_unsuffixed(*i));
        let read_parts_mut = readable.iter().map(|(_, field)| {
            let binding = &field.binding;
            quote_spanned!(at_type(field.ty)=> #binding as &mut dyn #r::Reflect)
        });
        variant_parts.push(quote! {
            Self::#ident { #(#members: #patterns_mut),* } => match __index {
                #(#read_indices => ::std::option::Option::Some(#read_parts_mut),)*
                _ => ::std::option::Option::None,
            },
        });

        let all_ref_patterns = fields.iter().map(|field| {
            let binding = &field.binding;
            quote!(ref #binding)
        });
        let cloned_fields = fields
            .iter()
            .map(|field| field.clone_field(&field.binding.to_token_stream()));
        cloned_arms.push(quote! {
            Self::#ident { #(#members: #all_ref_patterns),* } => {
                ::std::result::Result::Ok(Self::#ident { #(#members: #cloned_fields),* })
            }
        });

        let making = fields.iter().map(Field::make);
        made.push(quote! {
            #name => {
                let [#(#bindings),*] = #r::pick(__given, [#(#field_names),*])?;
                ::std::result::Result::Ok(Self::#ident { #(#members: #making),* })
            }
        });

        if !fields.is_empty() {
            let current: Vec<_> = (0..fields.len())
                .map(|i| format_ident!("__self{}", i))
                .collect();
            let keeping = fields
                .iter()
                .zip(&current)
                .map(|(field, current)| field.keep(&current.to_token_stream()));
            kept.push(quote! {
                (Self::#ident { #(#members: #current),* }, #name) => {
                    let [#(#bindings),*] = #r::pick(__given, [#(#field_names),*])?;
                    ::std::result::Result::Ok(Self::#ident { #(#members: #keeping),* })
                }
            });
            let copying = fields.iter().zip(&current).map(|(field, current)| {
                field.copy_field(&current.to_token_stream(), &field.binding.to_token_stream())
            });
            copy_arms.push(quote! {
                (Self::#ident { #(#members: #current),* }, Self::#ident { #(#members: #bindings),* }) => {
                    #(#copying;)*
                    ::std::result::Result::Ok(())
                }
            });
        }
        names.push(name);
    }
    let placeholder_body = first_placeholder
        .or(fallback_placeholder)
        .unwrap_or_else(|| quote!(::std::result::Result::Err(#r::no_variant("", &[]))));
    let with_value = if kept.is_empty() {
        quote!(<Self as #r::Reflect>::from_value(__value))
    } else {
        quote! {
            let (__name, __given) = #r::variant(__value)?;
            match (self, __name) {
                #(#kept)*
                _ => <Self as #r::Reflect>::from_value(__value),
            }
        }
    };
    Ok(quote! {
        fn describe(__types: &mut #r::Types) -> #r::Result<#r::Type> {
            __types.add::<Self>(
                ::std::borrow::Cow::Borrowed(#name),
                ::std::borrow::Cow::Borrowed(#doc),
                |__types| ::std::result::Result::Ok(#r::Shape::Enum(::std::vec![#(#described),*])),
            )
        }

        fn to_value(&self) -> #r::Value {
            match *self {
                #(#read)*
            }
        }

        fn from_value(__value: &#r::Value) -> #r::Result<Self> {
            let (__name, __given) = #r::variant(__value)?;
            match __name {
                #(#made)*
                _ => ::std::result::Result::Err(#r::no_variant(__name, &[#(#names),*])),
            }
        }

        fn with_value(&self, __value: &#r::Value) -> #r::Result<Self> {
            #with_value
        }

        fn part(&self, _: ::core::primitive::u32) -> ::std::option::Option<&dyn #r::Reflect> {
            ::std::option::Option::None
        }

        fn part_mut(
            &mut self,
            _: ::core::primitive::u32,
        ) -> ::std::option::Option<&mut dyn #r::Reflect> {
            ::std::option::Option::None
        }

        fn variant_name(&self) -> ::std::option::Option<&'static ::core::primitive::str> {
            match *self {
                #(#called)*
            }
        }

        fn digest(&self, __to: &mut #r::Digest<'_>) {
            match *self {
                #(#digested)*
            }
        }

        fn entities_mut(
            &mut self,
            __each: &mut dyn ::core::ops::FnMut(&mut ::gg_engine::Entity),
        ) {
            match *self {
                #(#reached)*
            }
        }

        fn placeholder() -> #r::Result<Self> {
            #placeholder_body
        }

        fn clone_reflected(&self) -> #r::Result<Self> {
            match *self {
                #(#cloned_arms)*
            }
        }

        fn copy_from_reflected(&mut self, __source: &dyn #r::Reflect) -> #r::Result<()> {
            let __other = #r::downcast_ref::<Self>(__source)?;
            match (self, __other) {
                #(#copy_arms)*
                (__ours, __theirs) => {
                    *__ours = <Self as #r::Reflect>::clone_reflected(__theirs)?;
                    ::std::result::Result::Ok(())
                }
            }
        }

        fn set_variant(&mut self, __variant: ::core::primitive::usize) -> #r::Result<()> {
            match __variant {
                #(#set_variants)*
                _ => ::std::result::Result::Err(#r::no_variant(
                    &::std::string::ToString::to_string(&__variant),
                    &[#(#names),*],
                )),
            }
        }

        fn variant_part_mut(
            &mut self,
            __index: ::core::primitive::u32,
        ) -> ::std::option::Option<&mut dyn #r::Reflect> {
            match *self {
                #(#variant_parts)*
            }
        }
    })
}

/// A span located at `ty` for errors, but resolved at the derive.
///
/// Everything the derive writes resolves at the derive, so that `self` is the method's own even in
/// a type a macro wrote.
fn at_type(ty: &syn::Type) -> Span {
    Span::call_site().located_at(ty.span())
}

/// A struct's or a variant's field.
struct Field<'a> {
    member: Member,
    /// Its name in descriptions and values: its own, or its index, such as `0`.
    name: String,
    ty: &'a syn::Type,
    /// What the written code binds its value to.
    binding: Ident,
    hints: FieldHints,
    doc: String,
}

impl<'a> Field<'a> {
    /// Collects `fields`, each with its hints. The checks of each field's type go in `checks`.
    fn all(fields: &'a Fields, checks: &mut Vec<TokenStream>) -> syn::Result<Vec<Self>> {
        let mut all = Vec::new();
        for (i, field) in fields.iter().enumerate() {
            let hints = FieldHints::parse(&field.attrs)?;
            hints.check(&field.ty, checks);
            let (member, name) = match &field.ident {
                Some(ident) => (Member::Named(ident.clone()), ident.unraw().to_string()),
                None => {
                    if let Some(alias) = hints.aliases.first() {
                        return Err(syn::Error::new(
                            alias.span(),
                            "a tuple's fields are read by their places, not their names, so they \
                             take no alias",
                        ));
                    }
                    let index = syn::Index {
                        index: i as u32,
                        span: at_type(&field.ty),
                    };
                    (Member::Unnamed(index), i.to_string())
                }
            };
            all.push(Self {
                member,
                name,
                ty: &field.ty,
                binding: format_ident!("__field{}", i),
                hints,
                doc: doc(&field.attrs),
            });
        }
        // Text names a field by its name or an alias, so each name is one field's.
        for (i, field) in all.iter().enumerate() {
            for alias in &field.hints.aliases {
                let alias_name = alias.value();
                let earlier = |other: &&Self| {
                    (other.hints.aliases.iter()).any(|theirs| theirs.value() == alias_name)
                };
                let why = if alias_name == field.name {
                    "is the field's own name".to_owned()
                } else if let Some(other) = all.iter().find(|other| other.name == alias_name) {
                    format!("is the name of field `{}`", other.name)
                } else if let Some(other) = all[..i].iter().find(earlier) {
                    format!("is an alias of field `{}` too", other.name)
                } else {
                    continue;
                };
                return Err(syn::Error::new(
                    alias.span(),
                    format!(
                        "the alias `{alias_name}` {why}, but text names each field by names of its \
                         own"
                    ),
                ));
            }
        }
        Ok(all)
    }

    fn describe(&self) -> TokenStream {
        let r = reflect();
        let Self { name, ty, doc, .. } = self;
        let aliases = &self.hints.aliases;
        let default = match &self.hints.default {
            // Bound to the field's type first, so that a default of another type is reported there
            // as a mismatch.
            Some(expr) => quote! {
                ::std::option::Option::Some({
                    let __default: #ty = #expr;
                    <#ty as #r::Reflect>::to_value(&__default)
                })
            },
            None => quote!(::std::option::Option::None),
        };
        let ty = match self.hints.opaque {
            Some(_) => quote!(#r::Type::Opaque),
            None => quote!(<#ty as #r::Reflect>::describe(__types)?),
        };
        let bound = |bound: &Option<Bound>| match bound {
            Some(bound) => {
                let tokens = &bound.tokens;
                quote!(::std::option::Option::Some(#tokens))
            }
            None => quote!(::std::option::Option::None),
        };
        let (min, max) = (bound(&self.hints.min), bound(&self.hints.max));
        let show = if self.hints.degrees.is_some() {
            quote!(#r::Show::Degrees)
        } else if self.hints.color.is_some() {
            quote!(#r::Show::Color)
        } else {
            quote!(#r::Show::Plain)
        };
        quote! {
            #r::Field {
                name: ::std::borrow::Cow::Borrowed(#name),
                ty: #ty,
                meta: #r::Meta {
                    min: #min,
                    max: #max,
                    show: #show,
                    doc: ::std::borrow::Cow::Borrowed(#doc),
                },
                default: #default,
                aliases: &[#(#aliases),*],
            }
        }
    }

    /// The field's name and value, read through `place`, a reference to the field.
    fn to_value(&self, place: &impl ToTokens) -> TokenStream {
        let r = reflect();
        let Self { name, ty, .. } = self;
        let value = match self.hints.opaque {
            Some(_) => quote!(#r::Value::Opaque),
            None => quote!(<#ty as #r::Reflect>::to_value(#place)),
        };
        quote!((::std::borrow::Cow::Borrowed(#name), #value))
    }

    /// Makes the field from the value `binding` holds.
    fn make(&self) -> TokenStream {
        let r = reflect();
        let Self {
            name, ty, binding, ..
        } = self;
        let made = match self.hints.opaque {
            Some(_) => quote!(#r::make_opaque(#binding)),
            None => quote!(<#ty as #r::Reflect>::from_value(#binding)),
        };
        quote!(#made.map_err(|__error| #r::within(__error, #name))?)
    }

    /// The field as `place`, a reference to it, is with the value `binding` holds.
    fn keep(&self, place: &TokenStream) -> TokenStream {
        let r = reflect();
        let Self {
            name, ty, binding, ..
        } = self;
        let kept = match self.hints.opaque {
            // Spanned at the field's type, so that a type that isn't `Clone` is reported there.
            Some(_) => {
                let place = respanned(place.clone(), ty.span());
                quote_spanned!(at_type(ty)=> ::gg_engine::reflect::keep(#place, #binding))
            }
            None => quote!(<#ty as #r::Reflect>::with_value(#place, #binding)),
        };
        quote!(#kept.map_err(|__error| #r::within(__error, #name))?)
    }

    /// Makes a scratch placeholder for in-place deserialization.
    fn placeholder(&self) -> TokenStream {
        let r = reflect();
        let Self { name, ty, .. } = self;
        let made = match self.hints.opaque {
            Some(_) => quote!(#r::make_opaque(&#r::Value::Opaque)),
            None => quote_spanned!(at_type(ty)=> <#ty as #r::Reflect>::placeholder()),
        };
        quote!(#made.map_err(|__error| #r::within(__error, #name))?)
    }

    /// Clones `place` through reflection (or `Clone` when `opaque`).
    fn clone_field(&self, place: &TokenStream) -> TokenStream {
        let r = reflect();
        let ty = self.ty;
        match self.hints.opaque {
            Some(_) => {
                let place = respanned(place.clone(), ty.span());
                quote_spanned!(at_type(ty)=> ::core::clone::Clone::clone(#place))
            }
            None => quote_spanned!(at_type(ty)=> <#ty as #r::Reflect>::clone_reflected(#place)?),
        }
    }

    /// Copies `src` into `dst` through reflection (or `Clone::clone_from` when `opaque`).
    fn copy_field(&self, dst: &TokenStream, src: &TokenStream) -> TokenStream {
        let r = reflect();
        let ty = self.ty;
        match self.hints.opaque {
            Some(_) => {
                let dst = respanned(dst.clone(), ty.span());
                let src = respanned(src.clone(), ty.span());
                quote_spanned!(at_type(ty)=> ::core::clone::Clone::clone_from(#dst, #src))
            }
            None => {
                quote_spanned!(at_type(ty)=> <#ty as #r::Reflect>::copy_from_reflected(#dst, #src)?)
            }
        }
    }
}

/// A type's `#[reflect(...)]` hints, with where `opaque` and `component` are.
#[derive(Default)]
struct TypeHints {
    name: Option<LitStr>,
    opaque: Option<Span>,
    /// Set on a type that derives `Reflect` and implements `Component` by hand, so its own fields
    /// take what a component's do.
    component: Option<Span>,
    /// The struct of another crate that the type mirrors, which the derive describes in its place.
    remote: Option<syn::Path>,
}

impl TypeHints {
    fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut hints = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("reflect")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let name = meta.value()?.parse()?;
                    once(&mut hints.name, name, &meta)
                } else if meta.path.is_ident("opaque") {
                    once(&mut hints.opaque, meta.path.span(), &meta)
                } else if meta.path.is_ident("component") {
                    once(&mut hints.component, meta.path.span(), &meta)
                } else if meta.path.is_ident("remote") {
                    let remote: syn::Path = meta.value()?.parse()?;
                    let generic = remote
                        .segments
                        .iter()
                        .find(|part| !part.arguments.is_none());
                    if let Some(part) = generic {
                        return Err(syn::Error::new_spanned(
                            part,
                            "a remote type is a path without generic arguments: reflection \
                             describes each type once, by name",
                        ));
                    }
                    once(&mut hints.remote, remote, &meta)
                } else {
                    Err(meta.error(
                        "unknown hint: a type takes `name = \"...\"`, which names it in place of \
                         its identifier, `opaque`, which reflection keeps but doesn't read, and \
                         its identifier, `opaque`, which reflection keeps but doesn't read, \
                         `component`, for a component that implements `Component` by hand, and \
                         `remote = path`, a struct of another crate that it mirrors",
                    ))
                }
            })?;
        }
        Ok(hints)
    }
}

/// Sets `hint`, the one `meta` gives, to `value`. Refuses the hint if it's given twice.
fn once<T>(hint: &mut Option<T>, value: T, meta: &ParseNestedMeta) -> syn::Result<()> {
    match hint.replace(value) {
        Some(_) => Err(meta.error(format!(
            "`{}` is given twice, but a hint is given once",
            meta.path.to_token_stream()
        ))),
        None => Ok(()),
    }
}

/// A field's `#[reflect(...)]` hints, with where each is.
#[derive(Default)]
struct FieldHints {
    min: Option<Bound>,
    max: Option<Bound>,
    /// An expression of its type, in its own unit.
    default: Option<Expr>,
    degrees: Option<Span>,
    color: Option<Span>,
    opaque: Option<Span>,
    /// Set when the world's hash reads the field only while it isn't its `default`.
    hashed_when_set: Option<Span>,
    /// The names it had before, in the order given, each once.
    aliases: Vec<LitStr>,
}

impl FieldHints {
    fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut hints = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("reflect")) {
            attr.parse_nested_meta(|meta| {
                let span = meta.path.span();
                if meta.path.is_ident("min") {
                    let bound = Bound::parse(&meta)?;
                    once(&mut hints.min, bound, &meta)
                } else if meta.path.is_ident("max") {
                    let bound = Bound::parse(&meta)?;
                    once(&mut hints.max, bound, &meta)
                } else if meta.path.is_ident("default") {
                    let default = meta.value()?.parse()?;
                    once(&mut hints.default, default, &meta)
                } else if meta.path.is_ident("degrees") {
                    once(&mut hints.degrees, span, &meta)
                } else if meta.path.is_ident("color") {
                    once(&mut hints.color, span, &meta)
                } else if meta.path.is_ident("opaque") {
                    once(&mut hints.opaque, span, &meta)
                } else if meta.path.is_ident("hashed_when_set") {
                    once(&mut hints.hashed_when_set, span, &meta)
                } else if meta.path.is_ident("alias") {
                    let alias: LitStr = meta.value()?.parse()?;
                    let name = alias.value();
                    let mut chars = name.chars();
                    let word = chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
                        && chars.all(|c| c == '_' || c.is_alphanumeric());
                    if !word {
                        return Err(syn::Error::new(
                            alias.span(),
                            "an alias is a name the field had, such as `\"speed\"`",
                        ));
                    }
                    if hints.aliases.iter().any(|given| given.value() == name) {
                        return Err(meta.error(format!("the alias `{name}` is given twice")));
                    }
                    hints.aliases.push(alias);
                    Ok(())
                } else {
                    Err(meta.error(
                        "unknown hint: a field takes `min = ..` and `max = ..`, which bound it, \
                         `default = ..`, its value unless something says otherwise, `degrees` \
                         for an angle in radians, `color` for a linear color, `opaque`, which \
                         reflection keeps but doesn't read, `hashed_when_set`, which the world's \
                         hash reads only while it isn't its default, and `alias = \"...\"`, a \
                         name it had before",
                    ))
                }
            })?;
        }
        if let (Some(_), Some(color)) = (hints.degrees, hints.color) {
            return Err(syn::Error::new(
                color,
                "a field is shown in degrees or as a color, not both",
            ));
        }
        if let Some(hint) = hints.hashed_when_set
            && hints.default.is_none()
        {
            return Err(syn::Error::new(
                hint,
                "`hashed_when_set` needs `default = ..`, the value the hash leaves out",
            ));
        }
        let other = hints.min.is_some()
            || hints.max.is_some()
            || hints.default.is_some()
            || hints.degrees.is_some()
            || hints.color.is_some()
            || hints.hashed_when_set.is_some()
            || !hints.aliases.is_empty();
        if let Some(opaque) = hints.opaque
            && other
        {
            return Err(syn::Error::new(
                opaque,
                "an opaque field isn't read, so it takes no other hint",
            ));
        }
        if let (Some(min), Some(max)) = (&hints.min, &hints.max)
            && min.value.above(max.value)
        {
            return Err(syn::Error::new(max.span, "`max` is below `min`"));
        }
        Ok(hints)
    }

    /// Adds to `checks` a check that each hint suits `ty`.
    ///
    /// Each check is spanned at its hint, so that `degrees` on a `Vec3` fails to compile where it's
    /// written.
    fn check(&self, ty: &syn::Type, checks: &mut Vec<TokenStream>) {
        let bounded = self.min.as_ref().or(self.max.as_ref());
        let hints = [
            (bounded.map(|bound| bound.span), "Ranged"),
            (self.degrees, "Angle"),
            (self.color, "Color"),
        ];
        for (span, marker) in hints {
            let Some(span) = span else { continue };
            let ty = respanned(ty.to_token_stream(), span);
            let span = Span::call_site().located_at(span);
            let marker = Ident::new(marker, span);
            checks.push(quote_spanned! {span=>
                const _: () = {
                    fn hint<T: ?::std::marker::Sized + ::gg_engine::reflect::#marker>() {}
                    let _ = hint::<#ty>;
                };
            });
        }
    }
}

/// `min = ..` or `max = ..`: a number, which may start with `-`.
struct Bound {
    /// The `Bound` it is.
    tokens: TokenStream,
    value: Number,
    span: Span,
}

#[derive(Clone, Copy)]
enum Number {
    Int(i128),
    Float(f64),
}

impl Number {
    fn above(self, other: Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a > b,
            (a, b) => a.float() > b.float(),
        }
    }

    fn float(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(x) => x,
        }
    }
}

impl Bound {
    fn parse(meta: &ParseNestedMeta) -> syn::Result<Self> {
        let r = reflect();
        let input = meta.value()?;
        let minus: Option<Token![-]> = input.parse()?;
        let lit: Lit = input.parse()?;
        let span = lit.span();
        let (tokens, value) = match &lit {
            Lit::Int(int) => {
                let magnitude: i128 = int.base10_parse()?;
                let number = Literal::i128_unsuffixed(magnitude);
                let value = if minus.is_some() {
                    -magnitude
                } else {
                    magnitude
                };
                (quote!(#r::Bound::Int(#minus #number)), Number::Int(value))
            }
            Lit::Float(float) => {
                let magnitude: f64 = float.base10_parse()?;
                if !magnitude.is_finite() {
                    return Err(syn::Error::new(span, "a bound is a finite number"));
                }
                let number = Literal::f64_unsuffixed(magnitude);
                let value = if minus.is_some() {
                    -magnitude
                } else {
                    magnitude
                };
                (
                    quote!(#r::Bound::Float(#minus #number)),
                    Number::Float(value),
                )
            }
            _ => {
                return Err(syn::Error::new(
                    span,
                    "a bound is a number, such as `0`, `1.5` or `-1`",
                ));
            }
        };
        Ok(Self {
            tokens,
            value,
            span,
        })
    }
}

/// Returns `tokens`, each located at `span` for errors but resolved as before.
///
/// Literals, such as an array's length, keep their spans. Lints read a literal's text at its span,
/// so they would take a hint's `0` for a length's `2`.
fn respanned(tokens: TokenStream, span: Span) -> TokenStream {
    tokens
        .into_iter()
        .map(|mut token| {
            if let TokenTree::Group(group) = &token {
                let mut inner =
                    proc_macro2::Group::new(group.delimiter(), respanned(group.stream(), span));
                inner.set_span(group.span().located_at(span));
                token = TokenTree::Group(inner);
            } else if !matches!(token, TokenTree::Literal(_)) {
                token.set_span(token.span().located_at(span));
            }
            token
        })
        .collect()
}

/// The text of `attrs`' doc comments, as paragraphs. Each paragraph's lines are joined by spaces,
/// with a blank line between paragraphs.
fn doc(attrs: &[Attribute]) -> String {
    let mut text = String::new();
    let mut paragraph_ended = false;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("doc")) {
        let Meta::NameValue(pair) = &attr.meta else {
            continue;
        };
        let Expr::Lit(syn::ExprLit {
            lit: Lit::Str(lit), ..
        }) = &pair.value
        else {
            continue;
        };
        // Split, not cut into lines, so that an empty attribute, a bare `///`, ends a paragraph.
        let value = lit.value();
        let lines: Vec<&str> = value.split('\n').map(str::trim).collect();
        // A block comment's later lines may start with a `*`, which rustdoc leaves out.
        let starred = lines.len() > 1
            && lines[1..]
                .iter()
                .all(|line| line.is_empty() || line.starts_with('*'));
        for line in lines {
            let line = match line.strip_prefix('*') {
                Some(rest) if starred => rest.trim_start(),
                _ => line,
            };
            if line.is_empty() {
                paragraph_ended = !text.is_empty();
                continue;
            }
            if !text.is_empty() {
                text.push_str(if paragraph_ended { "\n\n" } else { " " });
            }
            text.push_str(line);
            paragraph_ended = false;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    #[test]
    fn the_derive_refuses_what_reflection_cant_describe() {
        let cases: [(DeriveInput, &str); 22] = [
            (
                parse_quote!(
                    struct Kept {
                        #[reflect(opaque, alias = "old")]
                        a: Handle,
                    }
                ),
                "an opaque field isn't read, so it takes no other hint",
            ),
            (
                parse_quote!(
                    struct Moved(#[reflect(alias = "at")] f32);
                ),
                "a tuple's fields are read by their places",
            ),
            (
                parse_quote!(
                    struct Mover {
                        #[reflect(alias = "speed")]
                        speed: f32,
                    }
                ),
                "the alias `speed` is the field's own name",
            ),
            (
                parse_quote!(
                    enum Motion {
                        Run {
                            #[reflect(alias = "pace")]
                            speed: f32,
                            pace: f32,
                        },
                    }
                ),
                "the alias `pace` is the name of field `pace`",
            ),
            (
                parse_quote!(
                    struct Paired {
                        #[reflect(alias = "old")]
                        a: f32,
                        #[reflect(alias = "old")]
                        b: f32,
                    }
                ),
                "the alias `old` is an alias of field `a` too",
            ),
            (
                parse_quote!(
                    struct Twice {
                        #[reflect(alias = "old", alias = "old")]
                        a: f32,
                    }
                ),
                "the alias `old` is given twice",
            ),
            (
                parse_quote!(
                    struct Spaced {
                        #[reflect(alias = "old name")]
                        a: f32,
                    }
                ),
                "an alias is a name the field had",
            ),
            (
                parse_quote!(
                    struct Pair<T>(T, T);
                ),
                "`#[derive(Component)]` doesn't take generic types",
            ),
            (
                parse_quote!(union Bits { float: f32, int: u32 }),
                "`#[derive(Component)]` doesn't take unions",
            ),
            (
                parse_quote!(
                    struct Speed(#[reflect(fast)] f32);
                ),
                "unknown hint: a field takes",
            ),
            (
                parse_quote!(
                    struct Bounded(#[reflect(min = 0, min = 1)] f32);
                ),
                "`min` is given twice",
            ),
            (
                parse_quote!(
                    struct Held(#[reflect(opaque, default = 0)] u32);
                ),
                "an opaque field isn't read, so it takes no other hint",
            ),
            (
                parse_quote!(
                    enum Shape {
                        #[reflect(opaque)]
                        Held(u32),
                    }
                ),
                "a variant takes no hints",
            ),
            (
                parse_quote!(
                    #[reflect(opaque)]
                    struct Sealed(#[reflect(min = 0)] u32);
                ),
                "an opaque type isn't read, so its fields and variants take no hints",
            ),
            (
                parse_quote!(
                    struct Layers(#[reflect(hashed_when_set)] u32);
                ),
                "`hashed_when_set` needs `default = ..`",
            ),
            (
                parse_quote!(
                    enum Mask {
                        Bits(#[reflect(default = 1, hashed_when_set)] u32),
                    }
                ),
                "`hashed_when_set` is for a struct's fields",
            ),
            (
                parse_quote!(
                    struct Scale(#[reflect(default = 1.0, hashed_when_set)] f32);
                ),
                "`hashed_when_set` is for a component's own integer, bool and Sampler fields",
            ),
            (
                parse_quote!(
                    struct Inner(#[reflect(default = 1, hashed_when_set)] u32);
                ),
                "`hashed_when_set` is for a component's own integer, bool and Sampler fields",
            ),
            (
                parse_quote!(
                    #[reflect(remote = elsewhere::Mode)]
                    enum ModeMirror {
                        Idle,
                    }
                ),
                "`remote` mirrors a struct",
            ),
            (
                parse_quote!(
                    #[reflect(opaque, remote = elsewhere::Sealed)]
                    struct SealedMirror(u8);
                ),
                "a mirror lists the fields reflection reads, so it isn't `opaque`",
            ),
            (
                parse_quote!(
                    #[reflect(remote = elsewhere::Pair<f32>)]
                    struct PairMirror(f32, f32);
                ),
                "a remote type is a path without generic arguments",
            ),
            (
                parse_quote!(
                    #[reflect(remote = elsewhere::Gauge, remote = elsewhere::Meter)]
                    struct GaugeMirror(f32);
                ),
                "`remote` is given twice",
            ),
        ];
        for (input, says) in cases {
            let name = input.ident.to_string();
            // `Inner` stands for a type nested in a component, which derives only `Reflect`.
            let error = expand(&input, name != "Inner").expect_err(&name);
            assert!(error.to_string().starts_with(says), "{name}: {error}");
        }
    }
}
