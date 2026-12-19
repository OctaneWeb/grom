//! The `#[schema]` attribute. Use it through `grom` or `grom-schema`, which document it.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{
    Error, Fields, ItemStruct, Path, Result, Token,
    ext::IdentExt,
    parse::{ParseStream, Parser},
    parse_quote,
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
    let krate = parse_crate_path.parse2(args)?;
    let item: ItemStruct = syn::parse2(item)?;
    if !item.generics.params.is_empty() {
        let message = "a schema describes one concrete struct, so it cannot be generic";
        return Err(Error::new(item.generics.span(), message));
    }
    let Fields::Named(fields) = &item.fields else {
        let message = "a schema needs named fields, because columns are looked up by name";
        return Err(Error::new(item.ident.span(), message));
    };

    let ident = &item.ident;
    let name = ident.unraw().to_string();
    let mut descriptions = Vec::new();
    let mut arms = Vec::new();
    for (index, field) in fields.named.iter().enumerate() {
        let (ident, ty) = (&field.ident, &field.ty);
        let name = ident.as_ref().map(|ident| ident.unraw().to_string());
        // Spanned to the type, so that an unsupported one is what the compiler points at.
        descriptions.push(quote_spanned! {ty.span()=>
            #krate::Field { name: #name, ty: <#ty as #krate::Column>::TYPE }
        });
        arms.push(quote_spanned! {ty.span()=>
            [#index, rest @ ..] => <#ty as #krate::Column>::scalar(&archived.#ident, rest)
        });
    }

    let rkyv_path = quote!(#krate::rkyv);
    Ok(quote! {
        #[derive(#rkyv_path::Archive, #rkyv_path::Serialize, #rkyv_path::Deserialize)]
        #[rkyv(crate = #rkyv_path)]
        #item

        #[automatically_derived]
        impl #krate::Schema for #ident {
            const SCHEMA: #krate::StructType = #krate::StructType {
                name: #name,
                fields: &[#(#descriptions),*],
            };
        }

        #[automatically_derived]
        impl #krate::Column for #ident {
            const TYPE: #krate::Type = #krate::Type::Struct(&<Self as #krate::Schema>::SCHEMA);

            fn scalar<'a>(
                archived: &'a <Self as #rkyv_path::Archive>::Archived,
                path: &[usize],
            ) -> #krate::Scalar<'a> {
                match path {
                    #(#arms,)*
                    _ => ::core::unreachable!("paths are checked against the schema"),
                }
            }
        }
    })
}

/// Parses `crate = some::path`, which says where to find grom-schema's items.
fn parse_crate_path(input: ParseStream) -> Result<Path> {
    if input.is_empty() {
        return Ok(parse_quote!(::grom::schema));
    }
    input.parse::<Token![crate]>()?;
    input.parse::<Token![=]>()?;
    input.call(Path::parse_mod_style)
}
