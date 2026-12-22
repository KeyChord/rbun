use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::Parser;
use syn::spanned::Spanned;
use syn::{Attribute, Error, Expr, FnArg, Ident, ImplItem, ImplItemFn, ItemImpl, Lit, LitStr, Result, Type};

/// The `#[qjs(..)]` options of a function.
#[derive(Default)]
struct Options {
    constructor: bool,
    is_static: bool,
    skip: bool,
    get: bool,
    set: bool,
    enumerable: bool,
    rename: Option<Expr>,
}

impl Options {
    /// Takes the attributes that are ours out of `attrs`.
    fn take(attrs: &mut Vec<Attribute>) -> Result<Self> {
        let mut options = Options::default();
        let mut error: Option<Error> = None;
        attrs.retain(|attr| {
            if !attr.path().is_ident("qjs") {
                return true;
            }
            let parsed = attr.parse_nested_meta(|meta| {
                let flag = match meta.path.get_ident().map(Ident::to_string).as_deref() {
                    Some("constructor") => &mut options.constructor,
                    Some("static") => &mut options.is_static,
                    Some("skip") => &mut options.skip,
                    Some("get") => &mut options.get,
                    Some("set") => &mut options.set,
                    Some("enumerable") => &mut options.enumerable,
                    // Everything is, as in a class of JavaScript.
                    Some("configurable") => return Ok(()),
                    Some("rename") => {
                        options.rename = Some(meta.value()?.parse()?);
                        return Ok(());
                    }
                    _ => {
                        return Err(meta.error(
                            "expected `constructor`, `static`, `get`, `set`, `enumerable`, `configurable`, `rename = ..` or `skip`",
                        ));
                    }
                };
                *flag = true;
                Ok(())
            });
            if let Err(new) = parsed {
                match &mut error {
                    Some(error) => error.combine(new),
                    None => error = Some(new),
                }
            }
            false
        });
        error.map_or(Ok(()), Err)?;
        if options.enumerable && !(options.get || options.set) {
            return Err(Error::new(proc_macro2::Span::call_site(), "`enumerable` is for `get` and `set`"));
        }
        if options.get && options.set {
            return Err(Error::new(
                proc_macro2::Span::call_site(),
                "a function is either the getter or the setter: write two, with the same `rename`",
            ));
        }
        Ok(options)
    }
}

#[derive(Clone, Copy)]
enum RenameAll {
    Camel,
    Pascal,
    Snake,
    ScreamingSnake,
}

impl RenameAll {
    fn parse(name: &LitStr) -> Result<Self> {
        Ok(match name.value().as_str() {
            "camelCase" => RenameAll::Camel,
            "PascalCase" => RenameAll::Pascal,
            "snake_case" => RenameAll::Snake,
            "SCREAMING_SNAKE_CASE" => RenameAll::ScreamingSnake,
            _ => {
                return Err(Error::new(
                    name.span(),
                    "expected \"camelCase\", \"PascalCase\", \"snake_case\" or \"SCREAMING_SNAKE_CASE\"",
                ));
            }
        })
    }

    fn apply(self, name: &str) -> String {
        match self {
            RenameAll::Snake => return name.to_owned(),
            RenameAll::ScreamingSnake => return name.to_uppercase(),
            RenameAll::Camel | RenameAll::Pascal => {}
        }
        let mut upper = matches!(self, RenameAll::Pascal);
        // `_private` keeps what makes it private.
        let start = name.len() - name.trim_start_matches('_').len();
        let mut out = name[..start].to_owned();
        for char in name[start..].chars() {
            if char == '_' {
                upper = true;
            } else if core::mem::take(&mut upper) {
                out.extend(char.to_uppercase());
            } else {
                out.push(char);
            }
        }
        out
    }
}

/// One property of the prototype or the constructor.
enum Property {
    Method { name: TokenStream, function: TokenStream },
    Accessor { name: TokenStream, get: Option<TokenStream>, set: Option<TokenStream>, enumerable: bool },
}

impl ToTokens for Property {
    fn to_tokens(&self, tokens: &mut TokenStream) {
        tokens.extend(match self {
            Property::Method { name, function } => quote!(let __builder = __builder.method(#name, #function)?;),
            Property::Accessor { name, get, set, enumerable } => {
                let none = || quote!(::rbun::class::NoAccessor);
                let get = get.clone().unwrap_or_else(none);
                let set = set.clone().unwrap_or_else(none);
                quote!(let __builder = __builder.accessor(#name, #get, #set, #enumerable)?;)
            }
        });
    }
}

fn add_accessor(properties: &mut Vec<Property>, name: TokenStream, function: TokenStream, options: &Options) -> Result<()> {
    let key = name.to_string();
    let existing = properties.iter_mut().find_map(|property| match property {
        Property::Accessor { name, get, set, enumerable } if name.to_string() == key => Some((get, set, enumerable)),
        _ => None,
    });
    let Some((get, set, enumerable)) = existing else {
        let (get, set) = if options.get { (Some(function), None) } else { (None, Some(function)) };
        properties.push(Property::Accessor { name, get, set, enumerable: options.enumerable });
        return Ok(());
    };
    let half = if options.get { get } else { set };
    if half.is_some() {
        return Err(Error::new(name.span(), format!("{key} has two {}s", if options.get { "getter" } else { "setter" })));
    }
    *half = Some(function);
    *enumerable |= options.enumerable;
    Ok(())
}

pub fn expand(attr: TokenStream, mut item: ItemImpl) -> Result<TokenStream> {
    if let Some((_, path, _)) = &item.trait_ {
        return Err(Error::new(path.span(), "#[rbun::methods] is for the methods of the type itself, not of a trait"));
    }
    let mut rename_all = RenameAll::Snake;
    syn::meta::parser(|meta| {
        if !meta.path.is_ident("rename_all") {
            return Err(meta.error("expected `rename_all = \"..\"`"));
        }
        rename_all = RenameAll::parse(&meta.value()?.parse()?)?;
        Ok(())
    })
    .parse2(attr)?;

    let self_ty = (*item.self_ty).clone();
    let mut constructor = None;
    let mut prototype = Vec::new();
    let mut statics = Vec::new();

    for item in &mut item.items {
        let ImplItem::Fn(method) = item else { continue };
        let options = Options::take(&mut method.attrs).map_err(|error| at(method, error))?;
        if options.skip {
            continue;
        }
        let name = match &options.rename {
            Some(Expr::Lit(literal)) if matches!(literal.lit, Lit::Str(_)) => literal.to_token_stream(),
            Some(rename) => rename.to_token_stream(),
            None => {
                let name = rename_all.apply(&method.sig.ident.unraw().to_string());
                LitStr::new(&name, method.sig.ident.span()).to_token_stream()
            }
        };
        if options.constructor {
            if constructor.is_some() {
                return Err(Error::new(method.sig.ident.span(), "a class has one constructor"));
            }
            constructor = Some(constructor_function(&self_ty, method)?);
            continue;
        }
        let function = function(&self_ty, method, options.is_static)?;
        let properties = if options.is_static || method.sig.receiver().is_none() { &mut statics } else { &mut prototype };
        if options.get || options.set {
            add_accessor(properties, name, function, &options)?;
        } else {
            properties.push(Property::Method { name, function });
        }
    }

    let constructor = match constructor {
        Some(function) => Some(quote!(::rbun::Constructor::new_class::<#self_ty, _, _>(*ctx, #function)?)),
        // They need something to be on.
        None if !statics.is_empty() => Some(quote!(::rbun::class::not_constructible::<#self_ty>(ctx)?)),
        None => None,
    };
    let constructor = constructor.map(|constructor| {
        let statics = (!statics.is_empty()).then(|| {
            quote! {
                let __builder = ::rbun::PrototypeBuilder::extend(__constructor.as_object().clone());
                #(#statics)*
                __builder.build();
            }
        });
        quote! {
            fn constructor(ctx: &::rbun::Ctx<'js>) -> ::rbun::Result<::core::option::Option<::rbun::Constructor<'js>>> {
                let __constructor = #constructor;
                #statics
                ::core::result::Result::Ok(::core::option::Option::Some(__constructor))
            }
        }
    });

    let mut generics = item.generics.clone();
    if !generics.lifetimes().any(|param| param.lifetime.ident == "js") {
        generics.params.insert(0, syn::parse_quote!('js));
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    Ok(quote! {
        #item

        #[automatically_derived]
        #[allow(clippy::redundant_closure)]
        impl #impl_generics ::rbun::JsClass<'js> for #self_ty #where_clause {
            const NAME: &'static str = <Self as ::rbun::class::ClassInfo>::NAME;
            type Mutable = <Self as ::rbun::class::ClassInfo>::Mutable;

            fn prototype(ctx: &::rbun::Ctx<'js>) -> ::rbun::Result<::core::option::Option<::rbun::Object<'js>>> {
                let __builder = ::rbun::PrototypeBuilder::new(ctx)?;
                #(#prototype)*
                ::core::result::Result::Ok(::core::option::Option::Some(__builder.build()))
            }

            #constructor
        }
    })
}

/// Errors of `Options::take` that are not about one option have no place yet.
fn at(method: &ImplItemFn, error: Error) -> Error {
    if error.span().source_text().is_some_and(|text| text.starts_with("#[")) {
        Error::new(method.sig.ident.span(), error)
    } else {
        error
    }
}

/// The parameters after `self`, under names that cannot clash with ours.
fn parameters(method: &ImplItemFn) -> (Vec<Ident>, Vec<&Type>) {
    method
        .sig
        .inputs
        .iter()
        .filter_map(|arg| match arg {
            FnArg::Typed(arg) => Some(&*arg.ty),
            FnArg::Receiver(_) => None,
        })
        .enumerate()
        .map(|(index, ty)| (format_ident!("__arg{index}"), ty))
        .unzip()
}

fn constructor_function(self_ty: &Type, method: &ImplItemFn) -> Result<TokenStream> {
    if let Some(receiver) = method.sig.receiver() {
        return Err(Error::new(receiver.span(), "a constructor has no `self`: it returns the instance"));
    }
    if let Some(asyncness) = method.sig.asyncness {
        return Err(Error::new(asyncness.span(), "a constructor cannot be async"));
    }
    let name = &method.sig.ident;
    let (args, types) = parameters(method);
    Ok(quote_spanned! {name.span()=>
        |__ctx: ::rbun::Ctx<'js>, #(#args: #types),*| -> ::rbun::Result<::rbun::Class<'js, #self_ty>> {
            let __instance = ::rbun::class::IntoClassResult::<#self_ty>::into_class_result(<#self_ty>::#name(#(#args),*))?;
            ::rbun::Class::instance(__ctx, __instance)
        }
    })
}

fn function(self_ty: &Type, method: &ImplItemFn, is_static: bool) -> Result<TokenStream> {
    let name = &method.sig.ident;
    let (args, types) = parameters(method);
    let Some(receiver) = method.sig.receiver() else {
        let call = quote_spanned!(name.span()=> |#(#args: #types),*| <#self_ty>::#name(#(#args),*));
        return Ok(if method.sig.asyncness.is_some() { quote!(::rbun::Async(#call)) } else { call });
    };
    if is_static {
        return Err(Error::new(receiver.span(), "a `static` function has no `self`"));
    }
    if let Some(asyncness) = method.sig.asyncness {
        return Err(Error::new(
            asyncness.span(),
            "a method cannot be async, because the instance would stay borrowed: \
             take what the future needs out of `self`, and return `rbun::Promised(async move { .. })`",
        ));
    }
    if receiver.reference.is_none() {
        return Err(Error::new(receiver.span(), "a method takes `&self` or `&mut self`: the object owns the instance"));
    }
    let with = if receiver.mutability.is_some() { quote!(with_mut) } else { quote!(with_ref) };
    Ok(quote_spanned! {name.span()=>
        |__this: ::rbun::This<::rbun::Value<'js>>, #(#args: #types),*| -> ::rbun::Result<::rbun::Value<'js>> {
            ::rbun::class::#with::<#self_ty, _>(&__this.0, |__instance| {
                ::rbun::IntoJs::into_js(<#self_ty>::#name(__instance, #(#args),*), __this.0.ctx())
            })?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::RenameAll;

    #[test]
    fn rename_all() {
        assert_eq!(RenameAll::Camel.apply("to_json_string"), "toJsonString");
        assert_eq!(RenameAll::Camel.apply("_private_name"), "_privateName");
        assert_eq!(RenameAll::Pascal.apply("to_json"), "ToJson");
        assert_eq!(RenameAll::Snake.apply("to_json"), "to_json");
        assert_eq!(RenameAll::ScreamingSnake.apply("to_json"), "TO_JSON");
    }
}
