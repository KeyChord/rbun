use proc_macro2::{Ident, TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Error, Field, Fields, GenericParam, Lifetime, Result, parse_quote};

/// The lifetime of the context in the type's own generics, or a new one.
fn js_lifetime_of(item: &DeriveInput) -> Result<(Lifetime, bool)> {
    let mut lifetimes = item.generics.lifetimes();
    let first = lifetimes.next();
    if let Some(second) = lifetimes.next() {
        return Err(Error::new(second.span(), "the type can only have one lifetime, that of the context"));
    }
    Ok(first.map_or_else(|| (parse_quote!('js), false), |param| (param.lifetime.clone(), true)))
}

fn is_traced(field: &Field) -> Result<bool> {
    let mut traced = true;
    for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("qjs")) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("skip_trace") {
                return Err(meta.error("expected `skip_trace`"));
            }
            traced = false;
            Ok(())
        })?;
    }
    Ok(traced)
}

/// Whether a field's type refers to the type that has it.
fn mentions(tokens: TokenStream, name: &Ident) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == *name || ident == "Self",
        TokenTree::Group(group) => mentions(group.stream(), name),
        _ => false,
    })
}

pub fn trace(item: &DeriveInput) -> Result<TokenStream> {
    let ident = &item.ident;
    let (js, own) = js_lifetime_of(item)?;
    let mut traced_types = Vec::new();
    // A pattern for the traced fields, and what to do with them.
    let mut arm = |fields: &Fields| -> Result<(TokenStream, TokenStream)> {
        let mut patterns = Vec::new();
        let mut calls = Vec::new();
        for (index, field) in fields.iter().enumerate() {
            if !is_traced(field)? {
                continue;
            }
            let member = field.ident.clone().map_or_else(|| syn::Member::from(index), syn::Member::from);
            let binding = format_ident!("__field{index}");
            let ty = &field.ty;
            patterns.push(quote!(#member: #binding));
            calls.push(quote_spanned!(ty.span()=> <#ty as ::rbun::Trace<#js>>::trace(#binding, __tracer);));
            // `TRACES` of a recursive type cannot ask for its own.
            traced_types.push(if mentions(ty.to_token_stream(), ident) { None } else { Some(ty.clone()) });
        }
        Ok((quote!({ #(#patterns,)* .. }), quote!({ #(#calls)* })))
    };
    let arms = match &item.data {
        Data::Struct(data) => {
            let (pattern, body) = arm(&data.fields)?;
            vec![quote!(#ident #pattern => #body)]
        }
        Data::Enum(data) => data
            .variants
            .iter()
            .map(|variant| {
                let name = &variant.ident;
                let (pattern, body) = arm(&variant.fields)?;
                Ok(quote!(#ident::#name #pattern => #body))
            })
            .collect::<Result<_>>()?,
        Data::Union(data) => return Err(Error::new(data.union_token.span(), "a union cannot be traced")),
    };
    let body = if arms.is_empty() { quote!(match *self {}) } else { quote!(match self { #(#arms)* }) };

    let mut generics = item.generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(param) = param {
            param.bounds.push(parse_quote!(::rbun::Trace<#js>));
        }
    }
    if !own {
        generics.params.insert(0, parse_quote!(#js));
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let (_, ty_generics, _) = item.generics.split_for_impl();
    let traces = traced_types.iter().map(|ty| match ty {
        Some(ty) => quote!(<#ty as ::rbun::Trace<#js>>::TRACES),
        None => quote!(true),
    });
    Ok(quote! {
        // SAFETY: it passes on what its fields own, and does nothing else.
        #[automatically_derived]
        unsafe impl #impl_generics ::rbun::Trace<#js> for #ident #ty_generics #where_clause {
            const TRACES: bool = false #(|| #traces)*;

            fn trace<'__a>(&self, __tracer: ::rbun::Tracer<'__a, #js>) {
                #body
            }
        }
    })
}

pub fn js_lifetime(item: &DeriveInput) -> Result<TokenStream> {
    let ident = &item.ident;
    let (js, own) = js_lifetime_of(item)?;
    let args = item.generics.params.iter().map(|param| match param {
        GenericParam::Lifetime(_) => quote!('__to),
        GenericParam::Type(param) => {
            let ident = &param.ident;
            quote!(#ident)
        }
        GenericParam::Const(param) => {
            let ident = &param.ident;
            quote!(#ident)
        }
    });
    let args: Vec<_> = args.collect();

    let mut generics = item.generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(param) = param {
            param.bounds.push(parse_quote!('static));
        }
    }
    if !own {
        generics.params.insert(0, parse_quote!(#js));
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let (_, ty_generics, _) = item.generics.split_for_impl();
    Ok(quote! {
        // SAFETY: the same type with another lifetime.
        #[automatically_derived]
        unsafe impl #impl_generics ::rbun::JsLifetime<#js> for #ident #ty_generics #where_clause {
            type Changed<'__to> = #ident <#(#args),*>;
        }
    })
}
