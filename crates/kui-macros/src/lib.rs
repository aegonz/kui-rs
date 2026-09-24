//! Procedural macros for the KUI framework.
//!
//! Provides:
//! - `#[derive(Animatable)]` for product types — decomposes a struct
//!   into a tuple of its field's animatable data and re-composes on
//!   the way out.
//! - `#[derive(FormGroupState)]` for struct-shaped form groups —
//!   generates a `FormGroupState::visit` implementation that walks
//!   every field with its declared name.
//! - `#[kui::preview]` attribute for component preview registration.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    Data, DeriveInput, Fields, ItemFn, Lit, Meta, MetaNameValue, Token, parse_macro_input,
    punctuated::Punctuated,
};

/// Derive [`kui::forms::FormGroupState`] for a struct whose every field
/// implements [`kui::forms::AnyFormControl`] (`FormControl<T>`,
/// `FormGroup<S>`, or `FormArray<T>`).
///
/// Generates a `visit` impl that walks each field once and passes the
/// field's declared name as the path component.
///
/// ```ignore
/// use kui::forms::{FormControl, FormGroupState};
///
/// #[derive(FormGroupState)]
/// struct LoginForm {
///     username: FormControl<String>,
///     password: FormControl<String>,
/// }
/// ```
#[proc_macro_derive(FormGroupState)]
pub fn derive_form_group_state(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let name = &input.ident;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let visits = match &input.data {
        Data::Struct(data_struct) => match &data_struct.fields {
            Fields::Named(named) => {
                let visits: Vec<TokenStream2> = named
                    .named
                    .iter()
                    .map(|f| {
                        let ident = f.ident.as_ref().expect("named field has an ident");
                        let name_lit = ident.to_string();
                        quote! {
                            visit(#name_lit, &self.#ident);
                        }
                    })
                    .collect();
                quote! { #(#visits)* }
            }
            Fields::Unnamed(_) => quote! {
                compile_error!("#[derive(FormGroupState)] requires named fields");
            },
            Fields::Unit => quote! {
                compile_error!("#[derive(FormGroupState)] does not support unit structs");
            },
        },
        Data::Enum(_) | Data::Union(_) => quote! {
            compile_error!("#[derive(FormGroupState)] only supports structs");
        },
    };

    let expanded = quote! {
        impl #impl_generics ::kui::forms::FormGroupState for #name #ty_generics #where_clause {
            fn visit(
                &self,
                visit: &mut dyn FnMut(&str, &dyn ::kui::forms::AnyFormControl),
            ) {
                #visits
            }
        }
    };

    TokenStream::from(expanded)
}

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

/// Register a function as a KUI preview.
///
/// The wrapped function must take no arguments and return a `View`. The
/// macro emits the original function unchanged plus a `pub static
/// <NAME_UPPER>_PREVIEW: ::kui::preview::PreviewEntry` containing the
/// metadata a host harness needs to enumerate and render previews.
///
/// `module_path` is captured at the call site via the standard
/// `module_path!()` macro. `name` defaults to the title-cased function
/// identifier; pass `#[preview(name = "Custom Label")]` to override.
///
/// ```ignore
/// use kui::{TextView, View};
///
/// #[kui::preview]
/// fn small_label() -> impl View {
///     TextView::new("Hello")
/// }
///
/// // Generated alongside:
/// // pub static SMALL_LABEL_PREVIEW: ::kui::preview::PreviewEntry = ...;
/// ```
#[proc_macro_attribute]
pub fn preview(attr: TokenStream, item: TokenStream) -> TokenStream {
    let name_override = match parse_preview_attrs(attr) {
        Ok(name) => name,
        Err(err) => return err.to_compile_error().into(),
    };

    let func = parse_macro_input!(item as ItemFn);
    let fn_ident = &func.sig.ident;
    let const_ident = format_ident!("{}_PREVIEW", fn_ident.to_string().to_uppercase());

    let display_name = name_override.unwrap_or_else(|| title_case(&fn_ident.to_string()));

    let expanded = quote! {
        #func

        #[allow(non_upper_case_globals)]
        pub static #const_ident: ::kui::preview::PreviewEntry = ::kui::preview::PreviewEntry {
            name: #display_name,
            module_path: ::std::module_path!(),
            factory: || ::kui::preview::make_preview_view(#fn_ident),
        };
    };

    TokenStream::from(expanded)
}

fn parse_preview_attrs(attr: TokenStream) -> Result<Option<String>, syn::Error> {
    if attr.is_empty() {
        return Ok(None);
    }
    let attr2: TokenStream2 = attr.into();
    let parsed: Punctuated<Meta, Token![,]> =
        syn::parse::Parser::parse2(Punctuated::parse_terminated, attr2)?;
    let mut name = None;
    for meta in parsed {
        match meta {
            Meta::NameValue(MetaNameValue {
                path,
                value:
                    syn::Expr::Lit(syn::ExprLit {
                        lit: Lit::Str(s), ..
                    }),
                ..
            }) if path.is_ident("name") => {
                name = Some(s.value());
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "unsupported attribute; only `name = \"...\"` is recognised",
                ));
            }
        }
    }
    Ok(name)
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut next_upper = true;
    for c in s.chars() {
        if c == '_' {
            out.push(' ');
            next_upper = true;
        } else if next_upper {
            out.extend(c.to_uppercase());
            next_upper = false;
        } else {
            out.push(c);
        }
    }
    out
}
