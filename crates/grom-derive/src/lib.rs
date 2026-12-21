//! The `#[schema]` attribute. Use it through `grom`, which documents it.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::{
    Error, Fields, Ident, ItemStruct, Result, Token,
    ext::IdentExt,
    parenthesized,
    parse::{ParseStream, Parser},
    punctuated::Punctuated,
    spanned::Spanned,
};

#[proc_macro_attribute]
pub fn schema(
    args: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    expand(args.into(), item.into())
        .unwrap_or_else(Error::into_compile_error)
        .into()
}

fn expand(args: TokenStream, item: TokenStream) -> Result<TokenStream> {
    let indexes = parse_indexes.parse2(args)?;
    let item: ItemStruct = syn::parse2(item)?;
    if !item.generics.params.is_empty() {
        let message = "a schema describes one concrete struct, so it cannot be generic";
        return Err(Error::new(item.generics.span(), message));
    }
    let Fields::Named(fields) = &item.fields else {
        let message = "a schema needs named fields, because columns are looked up by name";
        return Err(Error::new(item.ident.span(), message));
    };

    let (ident, vis) = (&item.ident, &item.vis);
    let name = ident.unraw().to_string();
    let columns = format_ident!("{}Columns", ident.unraw());
    let mut widths = Vec::new();
    let mut declarations = Vec::new();
    let mut initializers = Vec::new();
    let mut descriptions = Vec::new();
    let mut encoders = Vec::new();
    for field in &fields.named {
        let (ident, vis, ty) = (&field.ident, &field.vis, &field.ty);
        let name = ident.as_ref().map(|ident| ident.unraw().to_string());
        // Spanned to the type, so that an unsupported one is what the compiler points at.
        let column = quote_spanned!(ty.span()=> <#ty as ::grom::Column>);
        widths.push(quote_spanned!(ty.span()=> #column::WIDTH));
        declarations.push(quote_spanned!(ty.span()=> #vis #ident: #column::Columns<__Table>));
        initializers
            .push(quote_spanned!(ty.span()=> #ident: #column::columns_from::<__Table>(next)));
        descriptions
            .push(quote_spanned!(ty.span()=> ::std::format!("{}: {}", #name, #column::describe())));
        encoders.push(quote_spanned! {ty.span()=>
            if column < #column::WIDTH {
                return #column::encode(&archived.#ident, column, out);
            }
            column -= #column::WIDTH;
        });
    }
    // Naming the type makes the compiler say that it wanted a single column, if it is not one.
    let indexes = indexes.iter().map(|path| {
        quote_spanned! {path.span()=>
            ::grom::Col::number(::grom::columns::<Self>().#path)
        }
    });

    let doc = format!("The columns of [`{name}`] in the table `__Table`.");
    Ok(quote! {
        #[derive(::grom::rkyv::Archive, ::grom::rkyv::Serialize, ::grom::rkyv::Deserialize)]
        #[rkyv(crate = ::grom::rkyv)]
        #item

        const _: () = {
            #[doc = #doc]
            #[allow(dead_code, missing_docs)]
            #vis struct #columns<__Table> {
                #(#declarations,)*
                __table: ::core::marker::PhantomData<fn(&__Table)>,
            }

            #[automatically_derived]
            impl ::grom::Schema for #ident {
                const NAME: &'static str = #name;

                fn indexes() -> ::std::vec::Vec<u32> {
                    ::std::vec![#(#indexes),*]
                }
            }

            #[automatically_derived]
            impl ::grom::Column for #ident {
                const WIDTH: u32 = 0 #(+ #widths)*;
                type Columns<__Table> = #columns<__Table>;

                fn columns_from<__Table>(next: &mut u32) -> #columns<__Table> {
                    #columns {
                        #(#initializers,)*
                        __table: ::core::marker::PhantomData,
                    }
                }

                fn describe() -> ::std::string::String {
                    let fields: ::std::vec::Vec<::std::string::String> =
                        ::std::vec![#(#descriptions),*];
                    ::std::format!("{{ {} }}", fields.join(", "))
                }

                // A list has no columns, which makes the check for it `column < 0`.
                #[allow(clippy::absurd_extreme_comparisons, unused_comparisons)]
                fn encode(
                    archived: &<Self as ::grom::rkyv::Archive>::Archived,
                    mut column: u32,
                    out: &mut ::std::vec::Vec<u8>,
                ) {
                    #(#encoders)*
                    ::core::unreachable!("column {column} is past the end of `{}`", #name)
                }
            }
        };
    })
}

/// Parses `index(field, field.nested)`, or nothing.
fn parse_indexes(
    input: ParseStream,
) -> Result<Punctuated<Punctuated<Ident, Token![.]>, Token![,]>> {
    syn::custom_keyword!(index);
    if input.is_empty() {
        return Ok(Punctuated::new());
    }
    input.parse::<index>()?;
    let paths;
    parenthesized!(paths in input);
    paths.parse_terminated(Punctuated::parse_separated_nonempty, Token![,])
}
