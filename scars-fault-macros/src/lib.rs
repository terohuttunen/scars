//! Procedural macros for the `scars-fault` crate.
//!
//! This crate provides procedural macros for the `scars-fault` crate:
//! - `#[derive(Fault)]`: Derives the `Fault` trait: the fault's code and
//!   its formatting
//! - `#[derive(FaultContext)]`: Derives the `FaultContext` trait
//! - `#[fault_handler]`: Marks a function as the error handler
//! - `fault!`: Macro for raising faults
//!
//! Formatting backends, selected by feature on this crate (forwarded from
//! `scars-fault`):
//!
//! - `defmt` (embedded targets): the derive emits `defmt::Format` plus the
//!   dyn-safe `Fault::defmt_format` shim. Format strings flow through
//!   `defmt::write!`.
//! - `display` (host targets): the derive emits `core::fmt::Display`.
//!   Format strings flow through `core::write!`.
//! - `codes`: a `Fault` derive drops its messages, and formats as its code
//!   under `defmt` or `display`. Without either, the derive emits no
//!   formatting.
//!
//! `defmt` and `display` are mutually exclusive — picking both is a build
//! error in `scars-fault`.
//!
//! # Codes
//!
//! A `Fault` type names its domain with `#[fault(domain = ...)]`. An enum
//! gives each variant's number as its discriminant, and the derive emits
//! a `FaultCode` constant per variant, named in upper snake case:
//!
//! ```rust,ignore
//! use scars_fault::{Fault, domain};
//!
//! #[derive(Fault)]
//! #[fault(domain = domain::APPLICATION)]
//! #[repr(u16)]
//! enum MyError<'a> {
//!     #[fault("Invalid input: {value}")]
//!     InvalidInput { value: &'a str } = 1,
//!     #[fault("Timeout after {ms}ms")]
//!     Timeout { ms: u32 } = 2,
//! }
//!
//! assert!(MyError::Timeout { ms: 10 }.code() == MyError::TIMEOUT);
//! ```
//!
//! A struct takes its number from `#[fault(number = ...)]`, which also
//! emits the constant `CODE`, or from a field marked `#[fault(number)]`,
//! cast with `as u16`:
//!
//! ```rust,ignore
//! use scars_fault::{Fault, domain};
//!
//! #[derive(Fault)]
//! #[fault(domain = domain::APPLICATION + 1, number = 1)]
//! #[fault("Invalid configuration: {field} = {value}")]
//! struct ConfigError<'a> {
//!     field: &'a str,
//!     value: &'a str,
//! }
//! ```
//!
//! # Messages
//!
//! The format strings name fields with `{field}` or `{field:?}`. A
//! variant without a message formats as its name.

extern crate proc_macro;
use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Token, parse_macro_input};

#[derive(Clone, Copy)]
enum Output {
    #[cfg(feature = "defmt")]
    Defmt,
    #[cfg(feature = "display")]
    Display,
    #[cfg(not(any(feature = "defmt", feature = "display")))]
    None,
}

#[cfg(all(feature = "defmt", not(feature = "display")))]
const OUTPUT: Output = Output::Defmt;
#[cfg(all(feature = "display", not(feature = "defmt")))]
const OUTPUT: Output = Output::Display;
#[cfg(not(any(feature = "defmt", feature = "display")))]
const OUTPUT: Output = Output::None;
#[cfg(all(feature = "defmt", feature = "display"))]
compile_error!("scars-fault-macros: features `defmt` and `display` are mutually exclusive");
#[cfg(not(any(feature = "defmt", feature = "display", feature = "codes")))]
compile_error!("scars-fault-macros: enable one of features `defmt`, `display` or `codes`");

/// A `Fault` derive keeps its messages; under `codes` it formats as its
/// code alone.
const MESSAGES: bool = !cfg!(feature = "codes");

/// Derives the `Fault` trait: its code and a matching formatting impl.
///
/// Under the `defmt` backend the derive emits a `defmt::Format` impl plus
/// the dyn-safe `Fault::defmt_format` shim. Under the `display` backend it
/// emits a `core::fmt::Display` impl. A fault formats as
/// `[<code>] <message>`.
///
/// `#[fault(domain = ...)]` on the type names the code's domain. An enum
/// variant's discriminant is its number, so every variant carries one,
/// and the derive emits a constant of each variant's code. A struct takes
/// `#[fault(number = ...)]` or a field marked `#[fault(number)]`.
///
/// ```rust,ignore
/// use scars_fault::{Fault, domain};
///
/// #[derive(Fault)]
/// #[fault(domain = domain::APPLICATION)]
/// #[repr(u16)]
/// enum MyError<'a> {
///     #[fault("Invalid input: {value}")]
///     InvalidInput { value: &'a str } = 1,
///     #[fault("Timeout after {ms}ms")]
///     Timeout { ms: u32 } = 2,
/// }
/// ```
#[proc_macro_derive(Fault, attributes(fault))]
pub fn derive_fault(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as syn::DeriveInput);
    derive(&input, Derive::Fault)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives the `FaultContext` trait and a matching formatting impl.
///
/// `FaultContext` is the contextual-frame counterpart to [`Fault`]: a
/// type implementing it represents context attached to a propagating
/// fault (running thread, captured registers, backtrace, etc.). It
/// uses the same `#[fault("...")]` format-string attribute as
/// `#[derive(Fault)]`, and carries no code.
#[proc_macro_derive(FaultContext, attributes(fault))]
pub fn derive_fault_context(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as syn::DeriveInput);
    derive(&input, Derive::Context)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Derive {
    Fault,
    Context,
}

/// One argument of a `#[fault(...)]` attribute: a message, a bare flag or
/// a `name = value` pair.
enum FaultArg {
    Message(syn::LitStr),
    Flag(syn::Ident),
    Value(syn::Ident, syn::Expr),
}

impl Parse for FaultArg {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if input.peek(syn::LitStr) {
            return Ok(FaultArg::Message(input.parse()?));
        }
        let name: syn::Ident = input.parse()?;
        if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            Ok(FaultArg::Value(name, input.parse()?))
        } else {
            Ok(FaultArg::Flag(name))
        }
    }
}

/// The `#[fault(...)]` arguments of one item, type, variant or field.
#[derive(Default)]
struct FaultAttrs {
    message: Option<syn::LitStr>,
    domain: Option<syn::Expr>,
    number: Option<syn::Expr>,
    number_field: Option<Span>,
}

#[derive(Clone, Copy)]
enum Position {
    Enum,
    Struct,
    Variant,
    Field,
}

fn fault_attrs(attrs: &[syn::Attribute], position: Position) -> syn::Result<FaultAttrs> {
    let mut out = FaultAttrs::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("fault")) {
        let args = attr.parse_args_with(Punctuated::<FaultArg, Token![,]>::parse_terminated)?;
        for arg in args {
            match (arg, position) {
                (FaultArg::Message(message), Position::Struct | Position::Variant)
                    if out.message.is_none() =>
                {
                    out.message = Some(message)
                }
                (FaultArg::Value(name, domain), Position::Struct | Position::Enum)
                    if name == "domain" && out.domain.is_none() =>
                {
                    out.domain = Some(domain)
                }
                (FaultArg::Value(name, number), Position::Struct)
                    if name == "number" && out.number.is_none() =>
                {
                    out.number = Some(number)
                }
                (FaultArg::Flag(name), Position::Field)
                    if name == "number" && out.number_field.is_none() =>
                {
                    out.number_field = Some(name.span())
                }
                (FaultArg::Message(message), _) => {
                    return Err(syn::Error::new(message.span(), "unexpected fault message"));
                }
                (FaultArg::Flag(name) | FaultArg::Value(name, _), _) => {
                    return Err(syn::Error::new(
                        name.span(),
                        format!("unexpected fault argument `{name}`"),
                    ));
                }
            }
        }
    }
    Ok(out)
}

/// `name` in upper snake case: `LockNotOwned` to `LOCK_NOT_OWNED`.
fn upper_snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|next| next.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                out.push('_');
            }
        }
        out.extend(c.to_uppercase());
    }
    out
}

/// The format string of `message` with each `{field}` and `{field:?}`
/// replaced by a positional `{}` and `{:?}`, and the field names in order.
fn message_fields(message: &str) -> (String, Vec<String>) {
    let fields = regex::Regex::new(r"\{(\w+)(:\?)?\}")
        .unwrap()
        .captures_iter(message)
        .filter_map(|cap| cap.get(1).map(|m| m.as_str().to_string()))
        .collect();
    let format = regex::Regex::new(r"\{(\w+)\}")
        .unwrap()
        .replace_all(message, "{}")
        .to_string();
    let format = regex::Regex::new(r"\{(\w+):\?\}")
        .unwrap()
        .replace_all(&format, "{:?}")
        .to_string();
    (format, fields)
}

/// The write of one fault or frame: `[<code>] ` ahead of the message when
/// `code` is given, and the code alone when a `Fault` drops its messages.
fn write_message(
    code: Option<TokenStream2>,
    message: Option<&syn::LitStr>,
    name: &str,
    field: impl Fn(&str) -> TokenStream2,
) -> TokenStream2 {
    let (mut format, mut args) = match (message, code.is_some() && !MESSAGES) {
        (_, true) => (String::new(), Vec::new()),
        (Some(message), false) => {
            let (format, fields) = message_fields(&message.value());
            (format, fields.iter().map(|name| field(name)).collect())
        }
        (None, false) => (name.to_string(), Vec::new()),
    };
    if let Some(code) = code {
        format = if format.is_empty() {
            "[{}]".to_string()
        } else {
            format!("[{{}}] {format}")
        };
        args.insert(0, code);
    }
    backend_write(&format, &args)
}

fn derive(input: &syn::DeriveInput, kind: Derive) -> syn::Result<TokenStream2> {
    let name = &input.ident;
    let vis = &input.vis;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let position = match &input.data {
        syn::Data::Enum(_) => Position::Enum,
        syn::Data::Struct(_) => Position::Struct,
        syn::Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "fault derives take a struct or an enum",
            ));
        }
    };
    let attrs = fault_attrs(&input.attrs, position)?;
    if kind == Derive::Context {
        if let Some(code) = attrs.domain.as_ref().or(attrs.number.as_ref()) {
            return Err(syn::Error::new(
                code.span(),
                "a fault context carries no code",
            ));
        }
    }
    let domain = match (&attrs.domain, kind) {
        (Some(domain), _) => Some(domain),
        (None, Derive::Fault) => {
            return Err(syn::Error::new(
                input.ident.span(),
                "a fault needs its code's domain: #[fault(domain = ...)]",
            ));
        }
        (None, Derive::Context) => None,
    };

    let mut consts = Vec::new();
    let code_body;
    let format_body;
    match &input.data {
        syn::Data::Enum(data) => {
            let mut code_arms = Vec::new();
            let mut format_arms = Vec::new();
            for variant in &data.variants {
                let variant_name = &variant.ident;
                let variant_attrs = fault_attrs(&variant.attrs, Position::Variant)?;
                let bindings: Vec<syn::Ident> = variant
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(i, field)| {
                        field
                            .ident
                            .clone()
                            .unwrap_or_else(|| format_ident!("__self_{}", i))
                    })
                    .collect();
                let pattern = match &variant.fields {
                    syn::Fields::Named(_) => quote! { { #(#bindings),* } },
                    syn::Fields::Unnamed(_) => quote! { ( #(#bindings),* ) },
                    syn::Fields::Unit => quote! {},
                };

                let code = if let Some(domain) = domain {
                    let Some((_, discriminant)) = &variant.discriminant else {
                        return Err(syn::Error::new(
                            variant_name.span(),
                            format!(
                                "a fault variant needs its number as its discriminant: `{variant_name} = ...`"
                            ),
                        ));
                    };
                    let const_name = format_ident!(
                        "{}",
                        upper_snake_case(&syn::ext::IdentExt::unraw(variant_name).to_string())
                    );
                    if const_name == *variant_name {
                        return Err(syn::Error::new(
                            variant_name.span(),
                            "a fault variant's name in upper snake case names its code constant, \
                             and differs from the variant's name",
                        ));
                    }
                    let doc = format!("The code of [`Self::{variant_name}`].");
                    consts.push(quote! {
                        #[doc = #doc]
                        #vis const #const_name: ::scars_fault::FaultCode =
                            ::scars_fault::FaultCode::new(
                                #domain,
                                ::scars_fault::__fault_number((#discriminant) as i128),
                            );
                    });
                    // Under `codes` no message reads the fields: the arm
                    // binds them so they stay read.
                    if MESSAGES {
                        code_arms.push(quote! {
                            Self::#variant_name { .. } => Self::#const_name,
                        });
                    } else {
                        code_arms.push(quote! {
                            Self::#variant_name #pattern => {
                                let _ = (#(#bindings),*);
                                Self::#const_name
                            }
                        });
                    }
                    Some(quote! { Self::#const_name })
                } else {
                    None
                };

                let write = write_message(
                    code,
                    variant_attrs.message.as_ref(),
                    &variant_name.to_string(),
                    |field| match field.parse::<usize>() {
                        Ok(index) => {
                            let binding = &bindings[index];
                            quote! { #binding }
                        }
                        Err(_) => {
                            let ident = syn::Ident::new(field, Span::call_site());
                            quote! { #ident }
                        }
                    },
                );
                format_arms.push(quote! {
                    #[allow(unused_variables)]
                    Self::#variant_name #pattern => #write,
                });
            }
            code_body = if code_arms.is_empty() {
                quote! { match *self {} }
            } else {
                quote! { match self { #(#code_arms)* } }
            };
            format_body = if format_arms.is_empty() {
                quote! { match *self {} }
            } else {
                quote! { match self { #(#format_arms)* } }
            };
        }
        syn::Data::Struct(data) => {
            let field_access = |field: &syn::Field, i: usize| match &field.ident {
                Some(ident) => quote! { self.#ident },
                None => {
                    let index = syn::Index::from(i);
                    quote! { self.#index }
                }
            };
            let mut number_field = None;
            for (i, field) in data.fields.iter().enumerate() {
                let field_attrs = fault_attrs(&field.attrs, Position::Field)?;
                if let Some(span) = field_attrs.number_field {
                    if number_field.is_some() || attrs.number.is_some() {
                        return Err(syn::Error::new(span, "a fault has one number"));
                    }
                    number_field = Some(field_access(field, i));
                }
            }
            let code = match (domain, &attrs.number, number_field) {
                (None, _, _) => None,
                (Some(domain), Some(number), _) => {
                    consts.push(quote! {
                        /// The code of this fault.
                        #vis const CODE: ::scars_fault::FaultCode =
                            ::scars_fault::FaultCode::new(
                                #domain,
                                ::scars_fault::__fault_number((#number) as i128),
                            );
                    });
                    Some(quote! { Self::CODE })
                }
                (Some(domain), None, Some(field)) => {
                    Some(quote! { ::scars_fault::FaultCode::new(#domain, #field as u16) })
                }
                (Some(_), None, None) => {
                    return Err(syn::Error::new(
                        input.ident.span(),
                        "a fault struct needs #[fault(number = ...)] or a #[fault(number)] field",
                    ));
                }
            };
            let fields: Vec<_> = data
                .fields
                .iter()
                .enumerate()
                .map(|(i, field)| field_access(field, i))
                .collect();
            code_body = match &code {
                // Under `codes` no message reads the fields.
                Some(code) if !MESSAGES => quote! {
                    let _ = (#(&#fields),*);
                    #code
                },
                Some(code) => code.clone(),
                None => quote! { unreachable!() },
            };
            format_body = write_message(
                code.map(|_| quote! { <Self as ::scars_fault::Fault>::code(self) }),
                attrs.message.as_ref(),
                &name.to_string(),
                |field| match field.parse::<usize>() {
                    Ok(index) => {
                        let index = syn::Index::from(index);
                        quote! { self.#index }
                    }
                    Err(_) => {
                        let ident = syn::Ident::new(field, Span::call_site());
                        quote! { self.#ident }
                    }
                },
            );
        }
        syn::Data::Union(_) => unreachable!(),
    };

    let trait_path: syn::Path = match kind {
        Derive::Fault => syn::parse_quote!(::scars_fault::Fault),
        Derive::Context => syn::parse_quote!(::scars_fault::FaultContext),
    };
    let code_fn = match kind {
        Derive::Fault => quote! {
            fn code(&self) -> ::scars_fault::FaultCode {
                #code_body
            }
        },
        Derive::Context => quote! {},
    };
    let consts = if consts.is_empty() {
        quote! {}
    } else {
        quote! {
            impl #impl_generics #name #ty_generics #where_clause {
                #(#consts)*
            }
        }
    };

    let trait_impls = match OUTPUT {
        #[cfg(feature = "defmt")]
        Output::Defmt => quote! {
            impl #impl_generics #trait_path for #name #ty_generics #where_clause {
                #code_fn

                fn defmt_format(&self, __fmt: ::scars_fault::__defmt::Formatter<'_>) {
                    #format_body
                }
            }

            impl #impl_generics ::scars_fault::__defmt::Format for #name #ty_generics #where_clause {
                fn format(&self, __fmt: ::scars_fault::__defmt::Formatter<'_>) {
                    <Self as #trait_path>::defmt_format(self, __fmt)
                }
            }
        },
        #[cfg(feature = "display")]
        Output::Display => quote! {
            impl #impl_generics #trait_path for #name #ty_generics #where_clause {
                #code_fn
            }

            impl #impl_generics ::core::fmt::Display for #name #ty_generics #where_clause {
                fn fmt(&self, __fmt: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    #format_body
                }
            }

            impl #impl_generics ::core::fmt::Debug for #name #ty_generics #where_clause {
                fn fmt(&self, __fmt: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    <Self as ::core::fmt::Display>::fmt(self, __fmt)
                }
            }
        },
        #[cfg(not(any(feature = "defmt", feature = "display")))]
        Output::None => {
            let _ = format_body;
            quote! {
                impl #impl_generics #trait_path for #name #ty_generics #where_clause {
                    #code_fn
                }
            }
        }
    };

    Ok(quote! {
        #consts
        #trait_impls
    })
}

fn backend_write(format_str: &str, args: &[TokenStream2]) -> TokenStream2 {
    match OUTPUT {
        #[cfg(feature = "defmt")]
        Output::Defmt => {
            if args.is_empty() {
                quote! { ::scars_fault::__defmt::write!(__fmt, #format_str) }
            } else {
                quote! { ::scars_fault::__defmt::write!(__fmt, #format_str, #(#args),*) }
            }
        }
        #[cfg(feature = "display")]
        Output::Display => {
            if args.is_empty() {
                quote! { ::core::write!(__fmt, #format_str) }
            } else {
                quote! { ::core::write!(__fmt, #format_str, #(#args),*) }
            }
        }
        #[cfg(not(any(feature = "defmt", feature = "display")))]
        Output::None => {
            let _ = (format_str, args);
            quote! {}
        }
    }
}

/// Marks a function as the fault handler.
///
/// The function must have the signature `fn(&FaultInfo) -> !`. The macro
/// re-exports it under the symbol `_fault_handler`, overriding the weak
/// default provided by `scars-fault`.
///
/// # Examples
///
/// ```rust,ignore
/// use scars_fault::{Fault, FaultInfo, fault_handler};
///
/// #[fault_handler]
/// fn my_handler(info: &FaultInfo) -> ! {
///     if let Some(location) = info.location {
///         // Log error with location
///     }
///     loop {}
/// }
/// ```
#[proc_macro_attribute]
pub fn fault_handler(_attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as syn::ItemFn);
    let fn_block = &input.block;
    let fn_attrs = &input.attrs;
    let fn_vis = &input.vis;
    let fn_sig = &input.sig;
    let fn_ident = &input.sig.ident;

    quote! {
        #(#fn_attrs)*
        #[unsafe(export_name = "_fault_handler")]
        #fn_vis #fn_sig {
            const _: () = {
                let _: fn(&::scars_fault::FaultInfo) -> ! = #fn_ident;
            };
            #fn_block
        }
    }
    .into()
}

/// Raises a fault by passing the given `Fault` value to the registered handler.
///
/// Takes an expression that evaluates to a value implementing `Fault`
/// and forwards it to the handler installed via `#[fault_handler]` (or the
/// weak default in `scars-fault`).
///
/// # Examples
///
/// ```rust,ignore
/// use scars_fault::{Fault, fault};
///
/// #[derive(Fault)]
/// #[fault("My error occurred")]
/// struct MyError;
///
/// fault!(MyError);
/// ```
#[proc_macro]
pub fn fault(input: TokenStream) -> TokenStream {
    let error = parse_macro_input!(input as syn::Expr);

    quote! {
        unsafe {
            ::scars_fault::handle_fault(&#error)
        }
    }
    .into()
}
