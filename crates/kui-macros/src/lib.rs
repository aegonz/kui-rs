//! Procedural macros for the KUI framework.
//!
//! Provides:
//! - `#[derive(Animatable)]` for product types — decomposes a struct
//!   into a tuple of its field's animatable data and re-composes on
//!   the way out.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, parse_macro_input};

/// Derive [`kui::Animatable`] for a struct whose fields are all
/// `Animatable`. The associated `Data` type becomes a nested tuple of
/// the field data types — readable and easy to print in compiler errors.
///
/// Tuple structs and named structs are both supported. Empty structs and
/// enums are rejected with a compile error.
///
/// ```ignore
/// use kui::Animatable;
///
/// #[derive(Clone, PartialEq, Animatable)]
/// struct Transform {
///     translation: kui::Point,
///     scale: f32,
///     rotation: f32,
/// }
/// ```
#[proc_macro_derive(Animatable)]
pub fn derive_animatable(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(data_struct) => match &data_struct.fields {
            Fields::Named(named) => named_struct_body(name, &named.named),
            Fields::Unnamed(unnamed) => tuple_struct_body(name, &unnamed.unnamed),
            Fields::Unit => quote! {
                compile_error!("#[derive(Animatable)] does not support unit structs.");
            },
        },
        Data::Enum(_) | Data::Union(_) => quote! {
            compile_error!("#[derive(Animatable)] only supports structs.");
        },
    };

    let expanded = quote! {
        impl #impl_generics ::kui::Animatable for #name #ty_generics #where_clause {
            #body
        }
    };

    TokenStream::from(expanded)
}

fn named_struct_body(
    _name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
) -> TokenStream2 {
    if fields.is_empty() {
        return quote! {
            compile_error!("#[derive(Animatable)] requires at least one field.");
        };
    }
    let field_names: Vec<&syn::Ident> = fields.iter().filter_map(|f| f.ident.as_ref()).collect();
    let field_types: Vec<&syn::Type> = fields.iter().map(|f| &f.ty).collect();
    let nested_data_type = nest_types(&field_types);
    let nested_to_data = nest_named_to_data(&field_names);
    let (data_pattern, field_constructors) = nest_named_from_data(&field_names);

    quote! {
        type Data = #nested_data_type;

        #[inline]
        fn to_animatable_data(&self) -> Self::Data {
            #nested_to_data
        }

        #[inline]
        fn from_animatable_data(data: Self::Data) -> Self {
            let #data_pattern = data;
            Self {
                #(#field_constructors),*
            }
        }
    }
}

fn tuple_struct_body(
    _name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
) -> TokenStream2 {
    if fields.is_empty() {
        return quote! {
            compile_error!("#[derive(Animatable)] requires at least one field.");
        };
    }
    let field_indices: Vec<syn::Index> = (0..fields.len()).map(syn::Index::from).collect();
    let temp_idents: Vec<syn::Ident> = (0..fields.len()).map(|i| format_ident!("v{}", i)).collect();
    let field_types: Vec<&syn::Type> = fields.iter().map(|f| &f.ty).collect();
    let nested_data_type = nest_types(&field_types);
    let nested_to_data = nest_indexed_to_data(&field_indices);
    let (data_pattern, _) = nest_named_from_data(&temp_idents);

    quote! {
        type Data = #nested_data_type;

        #[inline]
        fn to_animatable_data(&self) -> Self::Data {
            #nested_to_data
        }

        #[inline]
        fn from_animatable_data(data: Self::Data) -> Self {
            let #data_pattern = data;
            Self(
                #(<#field_types as ::kui::Animatable>::from_animatable_data(#temp_idents)),*
            )
        }
    }
}

/// Build a right-leaning nested tuple type:
/// `[A, B, C]` → `(A::Data, (B::Data, (C::Data, ())))`.
fn nest_types(types: &[&syn::Type]) -> TokenStream2 {
    if types.is_empty() {
        return quote! { () };
    }
    let head = types[0];
    let tail = nest_types(&types[1..]);
    quote! { ( <#head as ::kui::Animatable>::Data, #tail ) }
}

fn nest_named_to_data(idents: &[&syn::Ident]) -> TokenStream2 {
    if idents.is_empty() {
        return quote! { () };
    }
    let head = idents[0];
    let tail = nest_named_to_data(&idents[1..]);
    quote! {
        (
            ::kui::Animatable::to_animatable_data(&self.#head),
            #tail
        )
    }
}

fn nest_indexed_to_data(indices: &[syn::Index]) -> TokenStream2 {
    if indices.is_empty() {
        return quote! { () };
    }
    let head = &indices[0];
    let tail = nest_indexed_to_data(&indices[1..]);
    quote! {
        (
            ::kui::Animatable::to_animatable_data(&self.#head),
            #tail
        )
    }
}

fn nest_named_from_data<I>(idents: &[I]) -> (TokenStream2, Vec<TokenStream2>)
where
    I: quote::ToTokens,
{
    let pattern = nest_pattern_idents(idents);
    let constructors: Vec<TokenStream2> = idents
        .iter()
        .map(|ident| {
            quote! {
                #ident: ::kui::Animatable::from_animatable_data(#ident)
            }
        })
        .collect();
    (pattern, constructors)
}

fn nest_pattern_idents<I>(idents: &[I]) -> TokenStream2
where
    I: quote::ToTokens,
{
    if idents.is_empty() {
        return quote! { () };
    }
    let head = &idents[0];
    let tail = nest_pattern_idents(&idents[1..]);
    quote! { ( #head, #tail ) }
}
