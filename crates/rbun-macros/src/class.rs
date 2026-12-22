use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::Parser;
use syn::{ItemStruct, LitStr, Result};

pub fn expand(attr: TokenStream, item: ItemStruct) -> Result<TokenStream> {
    let ident = &item.ident;
    let mut name = ident.to_string();
    let mut frozen = false;
    syn::meta::parser(|meta| {
        if meta.path.is_ident("rename") {
            name = meta.value()?.parse::<LitStr>()?.value();
        } else if meta.path.is_ident("frozen") {
            frozen = true;
        } else {
            return Err(meta.error("expected `rename = \"..\"` or `frozen`"));
        }
        Ok(())
    })
    .parse2(attr)?;

    let mutability = if frozen { quote!(Readable) } else { quote!(Writable) };
    let (impl_generics, ty_generics, where_clause) = item.generics.split_for_impl();
    Ok(quote! {
        #item

        #[automatically_derived]
        impl #impl_generics ::rbun::class::ClassInfo for #ident #ty_generics #where_clause {
            const NAME: &'static str = #name;
            type Mutable = ::rbun::class::#mutability;
        }
    })
}
