use proc_macro::TokenStream;
use quote::quote;
use std::collections::BTreeSet;
use syn::{parse_macro_input, Data, DeriveInput, Fields, Ident, Type};

/// Derive typed JSON path readers/mutators and implement `jshift::JsonView`.
///
/// Same as [`JsonView`] — kept for backward compatibility.
///
/// # Structs
/// Named fields with `#[json(path = "...")]` (optional `default`, `jmes`,
/// `flatten`, `nested`, `map`, `from_slice`).
///
/// * **Scalars** — built-in `FromJsonSlice` types; custom newtypes need
///   `#[json(from_slice)]`
/// * **Nested** — serde-like default: non-scalar types are nested `JsonView`
///   at path (`{"meta":{...}}`); force with `#[json(nested)]`
/// * **Maps** — `HashMap<String, V>` / `BTreeMap<String, V>` (`V: FromJsonSlice`)
/// * **Flatten** — `#[json(flatten)]` spreads a child view into the parent object
///
/// # Enums (external default; internal / adjacent / untagged via `#[json(…)]`)
/// * Unit → JSON string (`"Ready"`)
/// * Newtype → `{"Tag": <payload>}` (`FromJsonSlice` payload)
/// * Struct → `{"Tag":{...}}` (flat top-level field keys)
/// * `#[json(rename = "...")]` on variants
#[proc_macro_derive(JsonMutatorSchema, attributes(json))]
pub fn derive_json_mutator_schema(input: TokenStream) -> TokenStream {
    derive_inner(input)
}

/// Alias for [`JsonMutatorSchema`]: a Rust type is a projection of JSON bytes.
///
/// Prefer this name when thinking in views / partial records (prost-like messages).
/// Supports **structs** (scalars, nested views, maps, flatten) and **enums**
/// (external / internal / adjacent / untagged — see `jshift::enums` / API guide).
#[proc_macro_derive(JsonView, attributes(json))]
pub fn derive_json_view(input: TokenStream) -> TokenStream {
    derive_inner(input)
}

fn derive_inner(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand_derive(&input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand_derive(input: &DeriveInput) -> Result<proc_macro2::TokenStream, syn::Error> {
    match &input.data {
        Data::Struct(_) => expand_struct(input),
        Data::Enum(_) => expand_enum(input),
        Data::Union(_) => Err(syn::Error::new_spanned(
            input,
            "JsonMutatorSchema / JsonView cannot be derived on unions",
        )),
    }
}

fn expand_struct(input: &DeriveInput) -> Result<proc_macro2::TokenStream, syn::Error> {
    let struct_name = &input.ident;
    let mutator_name = Ident::new(&format!("{}Mutator", struct_name), struct_name.span());

    let data = match &input.data {
        Data::Struct(s) => s,
        _ => unreachable!(),
    };

    let fields = match &data.fields {
        Fields::Named(f) => &f.named,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "JsonMutatorSchema / JsonView can only be derived on structs with named fields",
            ));
        }
    };

    let mut field_reads = Vec::new();
    let mut field_reads_indexed = Vec::new();
    let mut field_reads_doc = Vec::new();
    let mut mutator_setters = Vec::new();
    let mut path_statics = Vec::new();
    let mut write_fields = Vec::new();
    let mut field_path_lits = Vec::new();
    let mut field_jmes_lits = Vec::new();
    let mut has_any_jmes = false;
    let mut array_prefixes: BTreeSet<String> = BTreeSet::new();
    // Single-key paths for one-pass ObjectBuilder schema emit (0.6).
    enum SchemaEmit {
        Key { key: String, fname: Ident },
        Flatten { fname: Ident, is_option: bool },
        /// Nested JsonView → raw_field(key, to_schema_bytes)
        Nested {
            key: String,
            fname: Ident,
            is_option: bool,
        },
        /// HashMap/BTreeMap → encode object at key
        Map {
            key: String,
            fname: Ident,
            is_option: bool,
            kind: MapKind,
        },
    }
    let mut schema_emits: Vec<SchemaEmit> = Vec::new();
    let mut all_paths_flat = true;
    let mut has_flatten = false;
    let mut flatten_child_types: Vec<Type> = Vec::new();
    // For multi-select hash project: only non-flatten fields participate by name.
    let mut project_hash_names: Vec<String> = Vec::new();
    let mut project_hash_jmes: Vec<String> = Vec::new();

    for field in fields {
        let field_name = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "JsonMutatorSchema requires named fields")
        })?;
        let field_type = &field.ty;
        let attrs = get_json_attrs(field)?;

        // ── flatten ─────────────────────────────────────────────────────────
        if attrs.flatten {
            has_flatten = true;
            if attrs.jmes.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[json(flatten)] cannot be combined with jmes",
                ));
            }
            if attrs.path_explicit {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[json(flatten)] does not use path= (child paths are relative to the parent object)",
                ));
            }
            let is_option = is_option_type(field_type);
            let child_ty: &Type = if is_option {
                option_inner_type(field_type).ok_or_else(|| {
                    syn::Error::new_spanned(field, "Option flatten requires Option<T>")
                })?
            } else {
                field_type
            };
            flatten_child_types.push(child_ty.clone());
            schema_emits.push(SchemaEmit::Flatten {
                fname: field_name.clone(),
                is_option,
            });

            if is_option {
                field_reads.push(quote! {
                    #field_name: jshift::read_flattened_opt::<#child_ty>(json)?
                });
                field_reads_indexed.push(quote! {
                    #field_name: jshift::read_flattened_opt::<#child_ty>(doc.as_bytes())?
                });
                field_reads_doc.push(quote! {
                    #field_name: jshift::read_flattened_opt::<#child_ty>(doc.as_bytes())?
                });
                write_fields.push(quote! {
                    jshift::write_flattened_opt(json, self.#field_name.as_ref())?;
                });
            } else if attrs.use_default {
                field_reads.push(quote! {
                    #field_name: match jshift::read_flattened::<#field_type>(json) {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                field_reads_indexed.push(quote! {
                    #field_name: match jshift::read_flattened::<#field_type>(doc.as_bytes()) {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                field_reads_doc.push(quote! {
                    #field_name: match jshift::read_flattened::<#field_type>(doc.as_bytes()) {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                write_fields.push(quote! {
                    jshift::write_flattened(json, &self.#field_name)?;
                });
            } else {
                field_reads.push(quote! {
                    #field_name: jshift::read_flattened::<#field_type>(json)?
                });
                field_reads_indexed.push(quote! {
                    #field_name: jshift::read_flattened::<#field_type>(doc.as_bytes())?
                });
                field_reads_doc.push(quote! {
                    #field_name: jshift::read_flattened::<#field_type>(doc.as_bytes())?
                });
                write_fields.push(quote! {
                    jshift::write_flattened(json, &self.#field_name)?;
                });
            }

            let setter_name = Ident::new(&format!("set_{}", field_name), field_name.span());
            if is_option {
                mutator_setters.push(quote! {
                    /// Flatten-write `Some(child)` into the parent object (open upsert).
                    pub fn #setter_name(
                        &mut self,
                        val: Option<&#child_ty>,
                    ) -> Result<(), jshift::Error> {
                        jshift::write_flattened_opt(self.json, val)
                    }
                });
            } else {
                mutator_setters.push(quote! {
                    /// Flatten-write this child view into the parent object (open upsert).
                    pub fn #setter_name(&mut self, val: &#field_type) -> Result<(), jshift::Error> {
                        jshift::write_flattened(self.json, val)
                    }
                });
            }
            continue;
        }

        // ── normal path field ───────────────────────────────────────────────
        let raw_path = attrs.path.clone();
        let jmes_opt = attrs.jmes.clone();
        let use_default = attrs.use_default;
        if jmes_opt.is_some() {
            has_any_jmes = true;
        }

        let path_segments = parse_path_segments(&raw_path).map_err(|msg| {
            syn::Error::new_spanned(
                field,
                format!("invalid #[json(path = ...)] value `{raw_path}`: {msg}"),
            )
        })?;

        let path_const_name = Ident::new(
            &format!("__JSHIFT_PATH_{}", field_name.to_string().to_uppercase()),
            field_name.span(),
        );
        let jmes_const_name = Ident::new(
            &format!("__JSHIFT_JMES_{}", field_name.to_string().to_uppercase()),
            field_name.span(),
        );
        let jmes_expr = jmes_opt.clone().unwrap_or_else(|| raw_path.clone());

        let seg_tokens: Vec<_> = path_segments
            .iter()
            .map(|s| match s {
                DerSegment::Key(k) => quote! { jshift::PathSegment::Key(#k) },
                DerSegment::Index(i) => quote! { jshift::PathSegment::Index(#i) },
            })
            .collect();

        path_statics.push(quote! {
            const #path_const_name: &'static [jshift::PathSegment<'static>] = &[
                #(#seg_tokens),*
            ];
            const #jmes_const_name: &'static str = #jmes_expr;
        });

        for pref in static_array_prefixes_from_segments(&path_segments) {
            array_prefixes.insert(pref);
        }

        let is_option = is_option_type(field_type);
        let setter_name = Ident::new(&format!("set_{}", field_name), field_name.span());

        // ── map field (HashMap/BTreeMap<String, V>) ──────────────────────────
        let map_ty = if is_option {
            option_inner_type(field_type)
        } else {
            Some(field_type)
        };
        let map_info = map_ty.and_then(map_string_value_type);
        let treat_as_map = attrs.map || map_info.is_some();
        if treat_as_map {
            if jmes_opt.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "#[json(map)] cannot be combined with jmes",
                ));
            }
            let (kind, val_ty) = map_info.ok_or_else(|| {
                syn::Error::new_spanned(
                    field,
                    "#[json(map)] requires HashMap<String, V> or BTreeMap<String, V> (V: FromJsonSlice)",
                )
            })?;
            field_path_lits.push(raw_path.clone());
            field_jmes_lits.push(raw_path.clone());
            project_hash_names.push(field_name.to_string());
            project_hash_jmes.push(raw_path.clone());

            if let [DerSegment::Key(k)] = path_segments.as_slice() {
                schema_emits.push(SchemaEmit::Map {
                    key: k.clone(),
                    fname: field_name.clone(),
                    is_option,
                    kind,
                });
            } else {
                all_paths_flat = false;
            }

            let (read_fn, write_fn) = match kind {
                MapKind::HashMap => (
                    quote! { jshift::read_hashmap_at },
                    quote! { jshift::write_hashmap_at },
                ),
                MapKind::BTreeMap => (
                    quote! { jshift::read_btreemap_at },
                    quote! { jshift::write_btreemap_at },
                ),
            };

            if is_option {
                // Shared null/missing policy with nested Option (PathNotFound | null → None).
                let map_opt_read = quote! {
                    {
                        match jshift::find_value(__json, Self::#path_const_name) {
                            Ok(slice) => {
                                let start = {
                                    let mut p = 0usize;
                                    while p < slice.len()
                                        && matches!(slice[p], b' ' | b'\t' | b'\n' | b'\r')
                                    {
                                        p += 1;
                                    }
                                    p
                                };
                                let mut end = slice.len();
                                while end > start
                                    && matches!(slice[end - 1], b' ' | b'\t' | b'\n' | b'\r')
                                {
                                    end -= 1;
                                }
                                if &slice[start..end] == b"null" {
                                    None
                                } else {
                                    Some(#read_fn::<#val_ty>(__json, Self::#path_const_name)?)
                                }
                            }
                            Err(jshift::Error::PathNotFound) => None,
                            Err(e) => return Err(e),
                        }
                    }
                };
                field_reads.push(quote! {
                    #field_name: {
                        let __json = json;
                        #map_opt_read
                    }
                });
                field_reads_indexed.push(quote! {
                    #field_name: {
                        let __json = doc.as_bytes();
                        #map_opt_read
                    }
                });
                field_reads_doc.push(quote! {
                    #field_name: {
                        let __json = doc.as_bytes();
                        #map_opt_read
                    }
                });
                write_fields.push(quote! {
                    if let Some(ref m) = self.#field_name {
                        #write_fn(json, Self::#path_const_name, m)?;
                    }
                });
                let map_inner_ty = option_inner_type(field_type).unwrap_or(field_type);
                mutator_setters.push(quote! {
                    /// Replace the map object at this path (`None` = no-op).
                    pub fn #setter_name(
                        &mut self,
                        val: Option<&#map_inner_ty>,
                    ) -> Result<(), jshift::Error> {
                        if let Some(m) = val {
                            #write_fn(self.json, #struct_name::#path_const_name, m)?;
                        }
                        Ok(())
                    }
                });
            } else if use_default {
                field_reads.push(quote! {
                    #field_name: match #read_fn::<#val_ty>(json, Self::#path_const_name) {
                        Ok(m) => m,
                        Err(jshift::Error::PathNotFound) => Default::default(),
                        Err(e) => return Err(e),
                    }
                });
                field_reads_indexed.push(quote! {
                    #field_name: match #read_fn::<#val_ty>(doc.as_bytes(), Self::#path_const_name) {
                        Ok(m) => m,
                        Err(jshift::Error::PathNotFound) => Default::default(),
                        Err(e) => return Err(e),
                    }
                });
                field_reads_doc.push(quote! {
                    #field_name: match #read_fn::<#val_ty>(doc.as_bytes(), Self::#path_const_name) {
                        Ok(m) => m,
                        Err(jshift::Error::PathNotFound) => Default::default(),
                        Err(e) => return Err(e),
                    }
                });
                write_fields.push(quote! {
                    #write_fn(json, Self::#path_const_name, &self.#field_name)?;
                });
                mutator_setters.push(quote! {
                    /// Replace the map object at this path.
                    pub fn #setter_name(&mut self, val: &#field_type) -> Result<(), jshift::Error> {
                        #write_fn(self.json, #struct_name::#path_const_name, val)
                    }
                });
            } else {
                field_reads.push(quote! {
                    #field_name: #read_fn::<#val_ty>(json, Self::#path_const_name)?
                });
                field_reads_indexed.push(quote! {
                    #field_name: #read_fn::<#val_ty>(doc.as_bytes(), Self::#path_const_name)?
                });
                field_reads_doc.push(quote! {
                    #field_name: #read_fn::<#val_ty>(doc.as_bytes(), Self::#path_const_name)?
                });
                write_fields.push(quote! {
                    #write_fn(json, Self::#path_const_name, &self.#field_name)?;
                });
                mutator_setters.push(quote! {
                    /// Replace the map object at this path.
                    pub fn #setter_name(&mut self, val: &#field_type) -> Result<(), jshift::Error> {
                        #write_fn(self.json, #struct_name::#path_const_name, val)
                    }
                });
            }
            continue;
        }

        // ── nested JsonView at path ─────────────────────────────────────────
        let inner_for_nested = if is_option {
            option_inner_type(field_type).unwrap_or(field_type)
        } else {
            field_type
        };
        // Serde-like default: unknown types are nested JsonView objects at `path`.
        // Compile-time `T: JsonView` (via read_view_at) fails with a diagnostic note.
        // Custom FromJsonSlice newtypes must opt out with `#[json(from_slice)]`.
        let treat_as_nested = attrs.nested
            || (!attrs.from_slice
                && !attrs.map
                && !is_from_json_slice_type(field_type)
                && map_string_value_type(inner_for_nested).is_none());
        if treat_as_nested {
            if jmes_opt.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "nested JsonView fields cannot use jmes (use path to the child object)",
                ));
            }
            field_path_lits.push(raw_path.clone());
            field_jmes_lits.push(raw_path.clone());
            project_hash_names.push(field_name.to_string());
            project_hash_jmes.push(raw_path.clone());

            if let [DerSegment::Key(k)] = path_segments.as_slice() {
                schema_emits.push(SchemaEmit::Nested {
                    key: k.clone(),
                    fname: field_name.clone(),
                    is_option,
                });
            } else {
                all_paths_flat = false;
            }

            let nest_ty = if is_option {
                option_inner_type(field_type).ok_or_else(|| {
                    syn::Error::new_spanned(field, "Option nested requires Option<T: JsonView>")
                })?
            } else {
                field_type
            };

            if is_option {
                field_reads.push(quote! {
                    #field_name: jshift::read_view_at_opt::<#nest_ty>(json, Self::#path_const_name)?
                });
                field_reads_indexed.push(quote! {
                    #field_name: jshift::read_view_at_opt::<#nest_ty>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    )?
                });
                field_reads_doc.push(quote! {
                    #field_name: jshift::read_view_at_opt::<#nest_ty>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    )?
                });
                write_fields.push(quote! {
                    jshift::write_view_at_opt(
                        json,
                        Self::#path_const_name,
                        self.#field_name.as_ref(),
                    )?;
                });
                mutator_setters.push(quote! {
                    /// Upsert nested view schema at this path (`None` = no-op).
                    pub fn #setter_name(
                        &mut self,
                        val: Option<&#nest_ty>,
                    ) -> Result<(), jshift::Error> {
                        jshift::write_view_at_opt(self.json, #struct_name::#path_const_name, val)
                    }
                });
            } else if use_default {
                field_reads.push(quote! {
                    #field_name: match jshift::read_view_at::<#field_type>(json, Self::#path_const_name)
                    {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                field_reads_indexed.push(quote! {
                    #field_name: match jshift::read_view_at::<#field_type>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    ) {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                field_reads_doc.push(quote! {
                    #field_name: match jshift::read_view_at::<#field_type>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    ) {
                        Ok(v) => v,
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                });
                write_fields.push(quote! {
                    jshift::write_view_at(json, Self::#path_const_name, &self.#field_name)?;
                });
                mutator_setters.push(quote! {
                    pub fn #setter_name(&mut self, val: &#field_type) -> Result<(), jshift::Error> {
                        jshift::write_view_at(self.json, #struct_name::#path_const_name, val)
                    }
                });
            } else {
                field_reads.push(quote! {
                    #field_name: jshift::read_view_at::<#field_type>(json, Self::#path_const_name)?
                });
                field_reads_indexed.push(quote! {
                    #field_name: jshift::read_view_at::<#field_type>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    )?
                });
                field_reads_doc.push(quote! {
                    #field_name: jshift::read_view_at::<#field_type>(
                        doc.as_bytes(),
                        Self::#path_const_name,
                    )?
                });
                write_fields.push(quote! {
                    jshift::write_view_at(json, Self::#path_const_name, &self.#field_name)?;
                });
                mutator_setters.push(quote! {
                    pub fn #setter_name(&mut self, val: &#field_type) -> Result<(), jshift::Error> {
                        jshift::write_view_at(self.json, #struct_name::#path_const_name, val)
                    }
                });
            }
            continue;
        }

        // ── scalar FromJsonSlice field ──────────────────────────────────────
        field_path_lits.push(raw_path.clone());
        field_jmes_lits.push(jmes_expr.clone());
        project_hash_names.push(field_name.to_string());
        project_hash_jmes.push(jmes_expr.clone());

        match path_segments.as_slice() {
            [DerSegment::Key(k)] => {
                schema_emits.push(SchemaEmit::Key {
                    key: k.clone(),
                    fname: field_name.clone(),
                });
            }
            _ => {
                all_paths_flat = false;
            }
        }

        let uses_jmes_read = jmes_opt.is_some();

        if is_option {
            if uses_jmes_read {
                field_reads.push(quote! {
                    #field_name: {
                        match jshift::project_jmespath(json, Self::#jmes_const_name) {
                            Ok(bytes) => {
                                if bytes == b"null" {
                                    None
                                } else {
                                    jshift::FromJsonSlice::from_json_slice(&bytes)
                                        .ok_or(jshift::Error::TypeMismatch {
                                            expected: stringify!(#field_type),
                                            found: "invalid format",
                                        })?
                                }
                            }
                            Err(jshift::Error::PathNotFound) => None,
                            Err(e) => return Err(e),
                        }
                    }
                });
            } else {
                field_reads.push(quote! {
                    #field_name: {
                        match jshift::find_value(json, Self::#path_const_name) {
                            Ok(slice) => {
                                jshift::FromJsonSlice::from_json_slice(slice)
                                    .ok_or(jshift::Error::TypeMismatch {
                                        expected: stringify!(#field_type),
                                        found: "invalid format",
                                    })?
                            }
                            Err(jshift::Error::PathNotFound) => None,
                            Err(e) => return Err(e),
                        }
                    }
                });
            }
            field_reads_indexed.push(quote! {
                #field_name: {
                    match doc.find(Self::#path_const_name) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#field_type),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => None,
                        Err(e) => return Err(e),
                    }
                }
            });
            field_reads_doc.push(quote! {
                #field_name: {
                    match doc.find(Self::#path_const_name) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#field_type),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => None,
                        Err(e) => return Err(e),
                    }
                }
            });
        } else if uses_jmes_read {
            field_reads.push(quote! {
                #field_name: {
                    let bytes = jshift::project_jmespath(json, Self::#jmes_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(&bytes)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
            field_reads_indexed.push(quote! {
                #field_name: {
                    let bytes = jshift::project_jmespath(doc.as_bytes(), Self::#jmes_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(&bytes)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
            field_reads_doc.push(quote! {
                #field_name: {
                    let bytes = jshift::project_jmespath(doc.as_bytes(), Self::#jmes_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(&bytes)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
        } else if use_default {
            field_reads.push(quote! {
                #field_name: {
                    match jshift::find_value(json, Self::#path_const_name) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#field_type),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
            field_reads_indexed.push(quote! {
                #field_name: {
                    match doc.find(Self::#path_const_name) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#field_type),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
            field_reads_doc.push(quote! {
                #field_name: {
                    match doc.find(Self::#path_const_name) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#field_type),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => {
                            <#field_type as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
        } else {
            field_reads.push(quote! {
                #field_name: {
                    let slice = jshift::find_value(json, Self::#path_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(slice)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
            field_reads_indexed.push(quote! {
                #field_name: {
                    let slice = doc.find(Self::#path_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(slice)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
            field_reads_doc.push(quote! {
                #field_name: {
                    let slice = doc.find(Self::#path_const_name)?;
                    jshift::FromJsonSlice::from_json_slice(slice)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#field_type),
                            found: "invalid format",
                        })?
                }
            });
        }

        write_fields.push(quote! {
            {
                let bytes = jshift::ToJsonBytes::to_json_bytes(&self.#field_name);
                jshift::upsert_at_path(json, Self::#path_const_name, &bytes)?;
            }
        });

        mutator_setters.push(quote! {
            pub fn #setter_name(&mut self, val: &(impl jshift::ToJsonBytes + ?Sized)) -> Result<(), jshift::Error> {
                let bytes = jshift::ToJsonBytes::to_json_bytes(val);
                jshift::mutate_value(self.json, #struct_name::#path_const_name, &bytes)
            }
        });

        if let Some((parent_segs, last_key)) = parent_and_last_key(&path_segments) {
            let delete_name = Ident::new(&format!("delete_{}", field_name), field_name.span());
            let parent_tokens: Vec<_> = parent_segs
                .iter()
                .map(|s| match s {
                    DerSegment::Key(k) => quote! { jshift::PathSegment::Key(#k) },
                    DerSegment::Index(i) => quote! { jshift::PathSegment::Index(#i) },
                })
                .collect();
            mutator_setters.push(quote! {
                /// Remove this field’s object member (`delete_key` on parent + last key).
                ///
                /// Early keys in a large document still **memmove the buffer tail** —
                /// prefer trailing keys / sparse open-view edits when possible.
                /// See [`jshift::delete_key`].
                pub fn #delete_name(&mut self) -> Result<(), jshift::Error> {
                    const PARENT: &[jshift::PathSegment<'static>] = &[#(#parent_tokens),*];
                    jshift::delete_key(self.json, PARENT, #last_key)
                }
            });
        }

        if is_vec_type(field_type) {
            let append_name = Ident::new(&format!("append_{}", field_name), field_name.span());
            let prepend_name = Ident::new(&format!("prepend_{}", field_name), field_name.span());
            let insert_name = Ident::new(&format!("insert_{}", field_name), field_name.span());
            let delete_at_name =
                Ident::new(&format!("delete_{}_at", field_name), field_name.span());
            mutator_setters.push(quote! {
                pub fn #append_name(&mut self, val: &(impl jshift::ToJsonBytes + ?Sized)) -> Result<(), jshift::Error> {
                    let bytes = jshift::ToJsonBytes::to_json_bytes(val);
                    jshift::append_to_array(self.json, #struct_name::#path_const_name, &bytes)
                }

                pub fn #prepend_name(&mut self, val: &(impl jshift::ToJsonBytes + ?Sized)) -> Result<(), jshift::Error> {
                    let bytes = jshift::ToJsonBytes::to_json_bytes(val);
                    jshift::prepend_to_array(self.json, #struct_name::#path_const_name, &bytes)
                }

                pub fn #insert_name(
                    &mut self,
                    index: usize,
                    val: &(impl jshift::ToJsonBytes + ?Sized),
                ) -> Result<(), jshift::Error> {
                    let bytes = jshift::ToJsonBytes::to_json_bytes(val);
                    jshift::insert_array_element(
                        self.json,
                        #struct_name::#path_const_name,
                        index,
                        &bytes,
                    )
                }

                /// Remove element `index` from this `Vec` field’s JSON array.
                ///
                /// Shifts the buffer tail after the removed span (cheaper near the
                /// array end). See [`jshift::delete_index`].
                pub fn #delete_at_name(&mut self, index: usize) -> Result<(), jshift::Error> {
                    jshift::delete_index(self.json, #struct_name::#path_const_name, index)
                }
            });
        }
    }

    let array_path_lits: Vec<_> = array_prefixes.iter().map(|s| quote! { #s }).collect();
    let field_path_tokens: Vec<_> = field_path_lits.iter().map(|s| quote! { #s }).collect();
    let field_jmes_tokens: Vec<_> = field_jmes_lits.iter().map(|s| quote! { #s }).collect();
    let project_hash_name_tokens: Vec<_> =
        project_hash_names.iter().map(|s| quote! { #s }).collect();
    let project_hash_jmes_tokens: Vec<_> =
        project_hash_jmes.iter().map(|s| quote! { #s }).collect();

    let flatten_child_path_refs: Vec<_> = flatten_child_types
        .iter()
        .map(|ty| quote! { #ty::FIELD_PATHS })
        .collect();

    let project_plan_body = if has_any_jmes && has_flatten {
        return Err(syn::Error::new_spanned(
            input,
            "#[json(jmes)] and #[json(flatten)] on the same struct are not supported together yet",
        ));
    } else if has_any_jmes {
        quote! {
            {
                let mut fields = Vec::new();
                let names: &[&str] = &[#(#project_hash_name_tokens),*];
                let exprs: &[&str] = &[#(#project_hash_jmes_tokens),*];
                for (name, expr) in names.iter().zip(exprs.iter()) {
                    let sel = jshift::parse_jmespath_expr(expr)
                        .expect("FIELD_JMES entries must be valid JMESPath");
                    fields.push(jshift::HashField::new((*name).to_string(), sel));
                }
                jshift::ProjectPlan::from_select(jshift::SelectExpr::MultiSelectHash(fields))
            }
        }
    } else if has_flatten {
        quote! {
            jshift::project_plan_with_flatten(
                Self::FIELD_PATHS,
                &[#(#flatten_child_path_refs),*],
            )
            .expect("FIELD_PATHS + flattened FIELD_PATHS must be valid project paths")
        }
    } else {
        quote! {
            jshift::ProjectPlan::from_paths(Self::FIELD_PATHS)
                .expect("FIELD_PATHS must be valid project paths")
        }
    };

    // One-pass ObjectBuilder when every non-flatten path is a single key
    // (flatten members are raw-copied from child schema objects).
    let schema_bytes_override = if all_paths_flat && !schema_emits.is_empty() {
        let builder_stmts: Vec<_> = schema_emits
            .iter()
            .map(|e| match e {
                SchemaEmit::Key { key, fname } => {
                    quote! { b = b.field(#key, &self.#fname); }
                }
                SchemaEmit::Flatten { fname, is_option: false } => {
                    quote! {
                        b = b.flatten_view(&self.#fname)?;
                    }
                }
                SchemaEmit::Flatten { fname, is_option: true } => {
                    quote! {
                        if let Some(ref child) = self.#fname {
                            b = b.flatten_view(child)?;
                        }
                    }
                }
                SchemaEmit::Nested {
                    key,
                    fname,
                    is_option: false,
                } => {
                    quote! {
                        b = b.raw_field(#key, &self.#fname.to_schema_bytes()?);
                    }
                }
                SchemaEmit::Nested {
                    key,
                    fname,
                    is_option: true,
                } => {
                    quote! {
                        if let Some(ref child) = self.#fname {
                            b = b.raw_field(#key, &child.to_schema_bytes()?);
                        }
                    }
                }
                SchemaEmit::Map {
                    key,
                    fname,
                    is_option: false,
                    kind,
                } => {
                    let write_local = match kind {
                        MapKind::HashMap => quote! {
                            {
                                let mut mb = jshift::ObjectBuilder::new();
                                for (k, v) in &self.#fname {
                                    mb = mb.field(k, v);
                                }
                                mb.finish()
                            }
                        },
                        MapKind::BTreeMap => quote! {
                            {
                                let mut mb = jshift::ObjectBuilder::new();
                                for (k, v) in &self.#fname {
                                    mb = mb.field(k, v);
                                }
                                mb.finish()
                            }
                        },
                    };
                    quote! {
                        b = b.raw_field(#key, &#write_local);
                    }
                }
                SchemaEmit::Map {
                    key,
                    fname,
                    is_option: true,
                    ..
                } => {
                    quote! {
                        if let Some(ref m) = self.#fname {
                            let mut mb = jshift::ObjectBuilder::new();
                            for (k, v) in m {
                                mb = mb.field(k, v);
                            }
                            b = b.raw_field(#key, &mb.finish());
                        }
                    }
                }
            })
            .collect();
        quote! {
            /// Single-pass schema emit (flat keys + byte-level flatten spreads).
            #[inline]
            fn to_schema_bytes(&self) -> Result<Vec<u8>, jshift::Error> {
                let mut b = jshift::ObjectBuilder::new();
                #(#builder_stmts)*
                Ok(b.finish())
            }
        }
    } else {
        quote! {}
    };

    Ok(quote! {
        impl #struct_name {
            #(#path_statics)*

            /// All `#[json(path = ...)]` paths for this view (schema surface).
            pub const FIELD_PATHS: &'static [&'static str] = &[
                #(#field_path_tokens),*
            ];

            /// Per-field JMESPath (or path fallback) used for schema projection.
            ///
            /// Set with `#[json(jmes = "...")]`. When unset, equals the path string.
            pub const FIELD_JMES: &'static [&'static str] = &[
                #(#field_jmes_tokens),*
            ];

            /// Static array path prefixes inferred from field paths (for auto-index).
            ///
            /// e.g. `products[0].title` contributes `"products"`.
            /// Schema-complete index plan: runtime only builds what paths need.
            pub const INDEXED_ARRAY_PATHS: &'static [&'static str] = &[
                #(#array_path_lits),*
            ];

            pub fn read_from_json(json: &[u8]) -> Result<Self, jshift::Error> {
                Ok(Self {
                    #(#field_reads),*
                })
            }

            /// Build an [`jshift::IndexedDocument`] for this schema's array paths
            /// (Stage-1 structural + array side-tables).
            pub fn indexed_document(json: &[u8]) -> Result<jshift::IndexedDocument<'_>, jshift::Error> {
                let mut doc = jshift::IndexedDocument::empty(json);
                doc.index_structural()?;
                for p in Self::INDEXED_ARRAY_PATHS {
                    doc.index_array_str(p)?;
                }
                Ok(doc)
            }

            /// Schema-guided prepare: same as [`Self::indexed_document`].
            #[inline]
            pub fn prepare(json: &[u8]) -> Result<jshift::IndexedDocument<'_>, jshift::Error> {
                Self::indexed_document(json)
            }

            /// Like [`Self::read_from_json`] but uses [`Self::indexed_document`] so
            /// paths through large arrays jump via side-tables.
            pub fn read_from_json_indexed(json: &[u8]) -> Result<Self, jshift::Error> {
                let doc = Self::indexed_document(json)?;
                Ok(Self {
                    #(#field_reads_indexed),*
                })
            }

            /// Read using a pre-built index (reuses side-tables across views).
            ///
            /// Prefer [`jshift::JsonView::read_from_doc`] in generic code.
            pub fn from_indexed_document(
                doc: &jshift::IndexedDocument<'_>,
            ) -> Result<Self, jshift::Error> {
                Ok(Self {
                    #(#field_reads_doc),*
                })
            }

            /// Upsert all schema fields into `json` (unmentioned paths preserved).
            pub fn write_into_json(&self, json: &mut Vec<u8>) -> Result<(), jshift::Error> {
                #(#write_fields)*
                Ok(())
            }

            /// Build a new buffer with only this schema’s fields (0.6 schema writer).
            ///
            /// Flat top-level paths: single-pass [`jshift::ObjectBuilder`]. Nested paths:
            /// upsert onto `{}` + project keep-list.
            #[inline]
            pub fn to_schema_json(&self) -> Result<Vec<u8>, jshift::Error> {
                jshift::JsonView::to_schema_bytes(self)
            }

            /// Rough projected size if only this schema's fields were kept.
            pub fn estimate_projected_len(json: &[u8]) -> Result<usize, jshift::Error> {
                jshift::estimate_projected_len(json, Self::FIELD_PATHS)
            }

            /// Schema project plan: keep-list paths, or multi-select hash when any
            /// field uses `#[json(jmes = "...")]`.
            pub fn schema_project_plan() -> jshift::ProjectPlan {
                #project_plan_body
            }

            /// Project a document down to this schema (new buffer).
            pub fn project_json(json: &[u8]) -> Result<Vec<u8>, jshift::Error> {
                jshift::project(json, &Self::schema_project_plan())
            }

            /// Project using a shared [`jshift::IndexedDocument`] snapshot.
            pub fn project_indexed(doc: &jshift::IndexedDocument<'_>) -> Result<Vec<u8>, jshift::Error> {
                jshift::project_indexed(doc, &Self::schema_project_plan())
            }

            /// Index arrays from the schema plan (if missing), then project.
            pub fn project_indexed_prepare(
                doc: &mut jshift::IndexedDocument<'_>,
            ) -> Result<Vec<u8>, jshift::Error> {
                jshift::project_indexed_prepare(doc, &Self::schema_project_plan())
            }

            /// One-shot: build plan indexes + project (see [`jshift::project_auto_indexed`]).
            pub fn project_auto_indexed(json: &[u8]) -> Result<Vec<u8>, jshift::Error> {
                jshift::project_auto_indexed(json, &Self::schema_project_plan())
            }

            pub fn mutator(json: &mut Vec<u8>) -> #mutator_name {
                #mutator_name { json }
            }
        }

        impl jshift::JsonView for #struct_name {
            #[inline]
            fn read_from(json: &[u8]) -> Result<Self, jshift::Error> {
                Self::read_from_json(json)
            }

            #[inline]
            fn read_from_indexed(json: &[u8]) -> Result<Self, jshift::Error> {
                Self::read_from_json_indexed(json)
            }

            #[inline]
            fn read_from_doc(doc: &jshift::IndexedDocument<'_>) -> Result<Self, jshift::Error> {
                Self::from_indexed_document(doc)
            }

            #[inline]
            fn write_into(&self, json: &mut Vec<u8>) -> Result<(), jshift::Error> {
                self.write_into_json(json)
            }

            #[inline]
            fn project_plan() -> jshift::ProjectPlan {
                Self::schema_project_plan()
            }

            #[inline]
            fn project_bytes(json: &[u8]) -> Result<Vec<u8>, jshift::Error> {
                Self::project_json(json)
            }

            #schema_bytes_override
        }

        pub struct #mutator_name<'a> {
            json: &'a mut Vec<u8>,
        }

        impl<'a> #mutator_name<'a> {
            #(#mutator_setters)*
        }
    })
}

struct JsonFieldAttrs {
    path: String,
    jmes: Option<String>,
    use_default: bool,
    flatten: bool,
    /// Force nested `JsonView` at `path` (also auto when type is not a scalar/map).
    nested: bool,
    /// Force map decode (`HashMap`/`BTreeMap`); usually auto-detected.
    map: bool,
    /// Force `FromJsonSlice` (custom newtypes that are not built-in scalars).
    from_slice: bool,
    /// True when `path = "..."` was written explicitly (not field-name default).
    path_explicit: bool,
}

/// Parse `#[json(...)]` on a field.
///
/// * `path` — defaults to the field name
/// * `jmes` — optional JMESPath read
/// * `default` — `PathNotFound` → `Default::default()`
/// * `flatten` — byte-level serde-style flatten (`T: JsonView` on same parent object)
/// * `nested` — nested `JsonView` at path (`{"meta":{...}}`)
/// * `map` — string-key map (`HashMap`/`BTreeMap`) at path
/// * `from_slice` — decode with `FromJsonSlice` (custom scalar newtypes)
fn get_json_attrs(field: &syn::Field) -> Result<JsonFieldAttrs, syn::Error> {
    let mut path_str = None;
    let mut jmes_str = None;
    let mut use_default = false;
    let mut flatten = false;
    let mut nested = false;
    let mut map = false;
    let mut from_slice = false;
    for attr in &field.attrs {
        if attr.path().is_ident("json") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("path") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    path_str = Some(lit.value());
                    Ok(())
                } else if meta.path.is_ident("jmes") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    jmes_str = Some(lit.value());
                    Ok(())
                } else if meta.path.is_ident("default") {
                    use_default = true;
                    Ok(())
                } else if meta.path.is_ident("flatten") {
                    flatten = true;
                    Ok(())
                } else if meta.path.is_ident("nested") {
                    nested = true;
                    Ok(())
                } else if meta.path.is_ident("map") {
                    map = true;
                    Ok(())
                } else if meta.path.is_ident("from_slice") {
                    from_slice = true;
                    Ok(())
                } else {
                    Err(meta.error(
                        "unsupported json attribute; expected `path`, `jmes`, `default`, `flatten`, `nested`, `map`, or `from_slice`",
                    ))
                }
            })?;
        }
    }

    if nested && from_slice {
        return Err(syn::Error::new_spanned(
            field,
            "`nested` and `from_slice` are mutually exclusive",
        ));
    }
    if flatten && (nested || from_slice || map) {
        return Err(syn::Error::new_spanned(
            field,
            "`flatten` cannot be combined with `nested`, `from_slice`, or `map`",
        ));
    }

    let path_explicit = path_str.is_some();
    let path = path_str.unwrap_or_else(|| {
        field
            .ident
            .as_ref()
            .expect("named field")
            .to_string()
    });
    Ok(JsonFieldAttrs {
        path,
        jmes: jmes_str,
        use_default,
        flatten,
        nested,
        map,
        from_slice,
        path_explicit,
    })
}

/// Inner type of `Option<T>`, if any.
fn option_inner_type(ty: &Type) -> Option<&Type> {
    type_path_last(ty).and_then(|seg| {
        if seg.ident == "Option" {
            first_type_arg(seg)
        } else {
            None
        }
    })
}

fn type_path_last(ty: &Type) -> Option<&syn::PathSegment> {
    match ty {
        Type::Path(type_path) => type_path.path.segments.last(),
        _ => None,
    }
}

fn first_type_arg(seg: &syn::PathSegment) -> Option<&Type> {
    if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
        for arg in &args.args {
            if let syn::GenericArgument::Type(inner) = arg {
                return Some(inner);
            }
        }
    }
    None
}

fn type_args(seg: &syn::PathSegment) -> Vec<&Type> {
    let mut out = Vec::new();
    if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
        for arg in &args.args {
            if let syn::GenericArgument::Type(inner) = arg {
                out.push(inner);
            }
        }
    }
    out
}

fn is_string_type(ty: &Type) -> bool {
    type_path_last(ty).is_some_and(|s| s.ident == "String")
}

/// Scalar / container types that use `FromJsonSlice` (not nested JsonView).
fn is_from_json_slice_type(ty: &Type) -> bool {
    if let Some(inner) = option_inner_type(ty) {
        return is_from_json_slice_type(inner);
    }
    if is_vec_type(ty) {
        if let Some(seg) = type_path_last(ty) {
            if let Some(inner) = first_type_arg(seg) {
                return is_from_json_slice_type(inner);
            }
        }
        return false;
    }
    let Some(seg) = type_path_last(ty) else {
        return false;
    };
    matches!(
        seg.ident.to_string().as_str(),
        "String"
            | "bool"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "f32"
            | "f64"
            | "RawJson"
    )
}

#[derive(Clone, Copy)]
enum MapKind {
    HashMap,
    BTreeMap,
}

/// `HashMap<String, V>` / `BTreeMap<String, V>` → (kind, V).
fn map_string_value_type(ty: &Type) -> Option<(MapKind, &Type)> {
    let seg = type_path_last(ty)?;
    let kind = if seg.ident == "HashMap" {
        MapKind::HashMap
    } else if seg.ident == "BTreeMap" {
        MapKind::BTreeMap
    } else {
        return None;
    };
    let args = type_args(seg);
    if args.len() != 2 {
        return None;
    }
    if !is_string_type(args[0]) {
        return None;
    }
    Some((kind, args[1]))
}

fn is_vec_type(ty: &Type) -> bool {
    type_last_ident(ty).is_some_and(|id| id == "Vec")
}

fn is_option_type(ty: &Type) -> bool {
    type_last_ident(ty).is_some_and(|id| id == "Option")
}

fn type_last_ident(ty: &Type) -> Option<&syn::Ident> {
    if let Type::Path(type_path) = ty {
        type_path.path.segments.last().map(|s| &s.ident)
    } else {
        None
    }
}

enum DerSegment {
    Key(String),
    Index(usize),
}

fn parse_path_segments(s: &str) -> Result<Vec<DerSegment>, &'static str> {
    let mut rest = s;
    let mut segments = Vec::new();
    while !rest.is_empty() {
        if rest.starts_with('.') {
            rest = &rest[1..];
            continue;
        }
        if rest.starts_with('[') {
            match rest.find(']') {
                Some(end_idx) => {
                    let idx_str = &rest[1..end_idx];
                    if idx_str.is_empty() {
                        return Err("empty array index brackets");
                    }
                    if !idx_str.bytes().all(|b| b.is_ascii_digit()) {
                        return Err("non-numeric array index");
                    }
                    let idx = idx_str
                        .parse::<usize>()
                        .map_err(|_| "array index out of range for usize")?;
                    segments.push(DerSegment::Index(idx));
                    rest = &rest[end_idx + 1..];
                }
                None => return Err("unclosed array index bracket '['"),
            }
        } else {
            let end_key = rest.find(['.', '[']).unwrap_or(rest.len());
            let key = &rest[..end_key];
            if !key.is_empty() {
                segments.push(DerSegment::Key(key.to_string()));
            }
            rest = &rest[end_key..];
        }
    }
    Ok(segments)
}

fn static_array_prefixes_from_segments(segs: &[DerSegment]) -> Vec<String> {
    let mut out = Vec::new();
    let mut keys: Vec<&str> = Vec::new();
    for s in segs {
        match s {
            DerSegment::Key(k) => keys.push(k.as_str()),
            DerSegment::Index(_) => {
                if !keys.is_empty() {
                    out.push(keys.join("."));
                }
                break;
            }
        }
    }
    out
}

/// Split `a.b.c` → parent `[a, b]` + key `"c"` for `jshift::delete_key`.
/// Returns `None` when the path is empty or does not end in a key segment.
fn parent_and_last_key(segs: &[DerSegment]) -> Option<(Vec<&DerSegment>, String)> {
    let last = segs.last()?;
    let DerSegment::Key(key) = last else {
        return None;
    };
    Some((segs[..segs.len() - 1].iter().collect(), key.clone()))
}

/// Enum tagging (serde-compatible shapes).
///
/// | Attribute on enum | Wire |
/// | --- | --- |
/// | (default) | external: `"Ready"` / `{"Click":{…}}` |
/// | `#[json(tag = "type")]` | internal: `{"type":"Click","x":1}` |
/// | `#[json(tag = "t", content = "c")]` | adjacent: `{"t":"Click","c":{…}}` |
/// | `#[json(untagged)]` | try variants in declaration order |
///
/// Struct-variant fields: single top-level key paths. Newtype: `FromJsonSlice`.
/// Internal tagging does not support newtype variants (serde same limit).
fn expand_enum(input: &DeriveInput) -> Result<proc_macro2::TokenStream, syn::Error> {
    let enum_name = &input.ident;
    let data = match &input.data {
        Data::Enum(e) => e,
        _ => unreachable!(),
    };
    let repr = get_enum_repr(input)?;

    let mut read_unit_arms = Vec::new();
    let mut read_obj_arms = Vec::new();
    let mut read_internal_arms = Vec::new();
    let mut read_adj_arms = Vec::new();
    let mut untagged_try = Vec::new();
    let mut write_arms = Vec::new();
    let mut has_unit = false;
    let mut has_obj = false;

    for variant in &data.variants {
        let v_ident = &variant.ident;
        let tag = variant_rename(variant)?.unwrap_or_else(|| v_ident.to_string());

        match &variant.fields {
            Fields::Unit => {
                has_unit = true;
                read_unit_arms.push(quote! { #tag => Some(Self::#v_ident), });
                read_internal_arms.push(quote! {
                    #tag => Ok(Self::#v_ident),
                });
                read_adj_arms.push(quote! {
                    (#tag, None) => Ok(Self::#v_ident),
                });
                untagged_try.push(quote! {
                    |j: &[u8]| {
                        jshift::read_external_unit(j, |n| {
                            if n == #tag { Some(Self::#v_ident) } else { None }
                        })
                    }
                });
                match &repr {
                    EnumRepr::External => {
                        write_arms.push(quote! {
                            Self::#v_ident => {
                                jshift::write_external_unit(out, #tag);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Internal { tag: tk } => {
                        write_arms.push(quote! {
                            Self::#v_ident => {
                                jshift::write_internal_unit(out, #tk, #tag);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Adjacent { tag: tk, .. } => {
                        write_arms.push(quote! {
                            Self::#v_ident => {
                                jshift::write_adjacent_unit(out, #tk, #tag);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Untagged => {
                        write_arms.push(quote! {
                            Self::#v_ident => {
                                jshift::write_external_unit(out, #tag);
                                Ok(())
                            }
                        });
                    }
                }
            }
            Fields::Unnamed(f) if f.unnamed.len() == 1 => {
                if matches!(repr, EnumRepr::Internal { .. }) {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "newtype variants are not supported with #[json(tag = …)] internal tagging (use adjacent content or external)",
                    ));
                }
                has_obj = true;
                let ty = &f.unnamed[0].ty;
                read_obj_arms.push(quote! {
                    #tag => {
                        let v = <#ty as jshift::FromJsonSlice>::from_json_slice(payload)
                            .ok_or(jshift::Error::TypeMismatch {
                                expected: stringify!(#ty),
                                found: "invalid format",
                            })?;
                        Ok(Self::#v_ident(v))
                    }
                });
                read_adj_arms.push(quote! {
                    (#tag, Some(payload)) => {
                        let v = <#ty as jshift::FromJsonSlice>::from_json_slice(payload)
                            .ok_or(jshift::Error::TypeMismatch {
                                expected: stringify!(#ty),
                                found: "invalid format",
                            })?;
                        Ok(Self::#v_ident(v))
                    }
                });
                untagged_try.push(quote! {
                    |j: &[u8]| {
                        let v = <#ty as jshift::FromJsonSlice>::from_json_slice(j)
                            .ok_or(jshift::Error::TypeMismatch {
                                expected: stringify!(#ty),
                                found: "invalid format",
                            })?;
                        Ok(Self::#v_ident(v))
                    }
                });
                match &repr {
                    EnumRepr::External => {
                        write_arms.push(quote! {
                            Self::#v_ident(v) => {
                                let payload = jshift::ToJsonBytes::to_json_bytes(v);
                                jshift::write_external_object(out, #tag, &payload);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Adjacent { tag: tk, content: ck } => {
                        write_arms.push(quote! {
                            Self::#v_ident(v) => {
                                let payload = jshift::ToJsonBytes::to_json_bytes(v);
                                jshift::write_adjacent_content(out, #tk, #tag, #ck, &payload);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Untagged => {
                        write_arms.push(quote! {
                            Self::#v_ident(v) => {
                                out.extend_from_slice(&jshift::ToJsonBytes::to_json_bytes(v));
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Internal { .. } => unreachable!(),
                }
            }
            Fields::Named(named) => {
                has_obj = true;
                let (field_reads, field_write_stmts, field_pats, field_keys) =
                    enum_struct_fields(named)?;
                let field_reads_payload = field_reads.clone();
                let field_reads_obj = field_reads;

                read_obj_arms.push(quote! {
                    #tag => Ok(Self::#v_ident {
                        #(#field_reads_payload),*
                    }),
                });
                // Internal: fields live on the same object as the tag.
                read_internal_arms.push(quote! {
                    #tag => Ok(Self::#v_ident {
                        #(#field_reads_obj),*
                    }),
                });
                read_adj_arms.push(quote! {
                    (#tag, Some(payload)) => Ok(Self::#v_ident {
                        #(#field_reads_payload),*
                    }),
                });
                untagged_try.push(quote! {
                    |payload: &[u8]| {
                        Ok(Self::#v_ident {
                            #(#field_reads_payload),*
                        })
                    }
                });

                match &repr {
                    EnumRepr::External => {
                        write_arms.push(quote! {
                            Self::#v_ident { #(#field_pats),* } => {
                                let mut b = jshift::ObjectBuilder::new();
                                #(#field_write_stmts)*
                                let payload = b.finish();
                                jshift::write_external_object(out, #tag, &payload);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Internal { tag: tk } => {
                        write_arms.push(quote! {
                            Self::#v_ident { #(#field_pats),* } => {
                                let mut b = jshift::ObjectBuilder::new();
                                #(#field_write_stmts)*
                                let fields = b.finish();
                                jshift::write_internal_fields(out, #tk, #tag, &fields);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Adjacent { tag: tk, content: ck } => {
                        write_arms.push(quote! {
                            Self::#v_ident { #(#field_pats),* } => {
                                let mut b = jshift::ObjectBuilder::new();
                                #(#field_write_stmts)*
                                let payload = b.finish();
                                jshift::write_adjacent_content(out, #tk, #tag, #ck, &payload);
                                Ok(())
                            }
                        });
                    }
                    EnumRepr::Untagged => {
                        let _ = field_keys;
                        write_arms.push(quote! {
                            Self::#v_ident { #(#field_pats),* } => {
                                let mut b = jshift::ObjectBuilder::new();
                                #(#field_write_stmts)*
                                out.extend_from_slice(&b.finish());
                                Ok(())
                            }
                        });
                    }
                }
            }
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    variant,
                    "tuple variants with != 1 field are not supported (use newtype or named fields)",
                ));
            }
        }
    }

    if data.variants.is_empty() {
        return Err(syn::Error::new_spanned(input, "enum has no variants"));
    }

    let read_from_body = match &repr {
        EnumRepr::External => {
            if has_unit && !has_obj {
                quote! {
                    jshift::read_external_unit(json, |name| match name {
                        #(#read_unit_arms)*
                        _ => None,
                    })
                }
            } else if !has_unit && has_obj {
                quote! {
                    jshift::read_external_object(json, |name, payload| match name {
                        #(#read_obj_arms)*
                        other => Err(jshift::Error::Decode {
                            path: other.to_string(),
                            expected: "known enum variant",
                            found: "unknown variant",
                            pos: None,
                        }),
                    })
                }
            } else {
                quote! {
                    jshift::read_external(
                        json,
                        |name| match name {
                            #(#read_unit_arms)*
                            _ => None,
                        },
                        |name, payload| match name {
                            #(#read_obj_arms)*
                            other => Err(jshift::Error::Decode {
                                path: other.to_string(),
                                expected: "known enum variant",
                                found: "unknown variant",
                                pos: None,
                            }),
                        },
                    )
                }
            }
        }
        EnumRepr::Internal { tag: tk } => {
            quote! {
                jshift::read_internal(json, #tk, |name, payload| match name {
                    #(#read_internal_arms)*
                    other => Err(jshift::Error::Decode {
                        path: other.to_string(),
                        expected: "known enum variant",
                        found: "unknown variant",
                        pos: None,
                    }),
                })
            }
        }
        EnumRepr::Adjacent { tag: tk, content: ck } => {
            quote! {
                jshift::read_adjacent(json, #tk, #ck, |name, content| match (name, content) {
                    #(#read_adj_arms)*
                    (other, _) => Err(jshift::Error::Decode {
                        path: other.to_string(),
                        expected: "known enum variant",
                        found: "unknown variant",
                        pos: None,
                    }),
                })
            }
        }
        EnumRepr::Untagged => {
            quote! {
                jshift::read_untagged(json, [
                    #(#untagged_try),*
                ])
            }
        }
    };

    Ok(quote! {
        impl #enum_name {
            /// Encode this enum to a new JSON buffer (tagging style from `#[json(…)]`).
            pub fn to_schema_json(&self) -> Result<Vec<u8>, jshift::Error> {
                let mut out = Vec::with_capacity(32);
                self.write_tagged_to(&mut out)?;
                Ok(out)
            }

            #[inline]
            fn write_tagged_to(&self, out: &mut Vec<u8>) -> Result<(), jshift::Error> {
                match self {
                    #(#write_arms),*
                }
            }
        }

        impl jshift::JsonView for #enum_name {
            #[inline]
            fn read_from(json: &[u8]) -> Result<Self, jshift::Error> {
                #read_from_body
            }

            fn write_into(&self, json: &mut Vec<u8>) -> Result<(), jshift::Error> {
                let bytes = self.to_schema_json()?;
                json.clear();
                json.extend_from_slice(&bytes);
                Ok(())
            }

            #[inline]
            fn to_schema_bytes(&self) -> Result<Vec<u8>, jshift::Error> {
                self.to_schema_json()
            }

            fn project_plan() -> jshift::ProjectPlan {
                jshift::ProjectPlan::identity()
            }
        }
    })
}

enum EnumRepr {
    External,
    Internal { tag: String },
    Adjacent { tag: String, content: String },
    Untagged,
}

fn get_enum_repr(input: &DeriveInput) -> Result<EnumRepr, syn::Error> {
    let mut tag: Option<String> = None;
    let mut content: Option<String> = None;
    let mut untagged = false;
    for attr in &input.attrs {
        if !attr.path().is_ident("json") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tag") {
                let value = meta.value()?;
                let lit: syn::LitStr = value.parse()?;
                tag = Some(lit.value());
                Ok(())
            } else if meta.path.is_ident("content") {
                let value = meta.value()?;
                let lit: syn::LitStr = value.parse()?;
                content = Some(lit.value());
                Ok(())
            } else if meta.path.is_ident("untagged") {
                untagged = true;
                Ok(())
            } else {
                Err(meta.error(
                    "unsupported enum json attribute; expected `tag`, `content`, or `untagged`",
                ))
            }
        })?;
    }
    if untagged && (tag.is_some() || content.is_some()) {
        return Err(syn::Error::new_spanned(
            input,
            "`untagged` cannot be combined with `tag` / `content`",
        ));
    }
    if let Some(c) = content {
        let Some(t) = tag else {
            return Err(syn::Error::new_spanned(
                input,
                "`content` requires `tag` (adjacent tagging)",
            ));
        };
        return Ok(EnumRepr::Adjacent { tag: t, content: c });
    }
    if let Some(t) = tag {
        return Ok(EnumRepr::Internal { tag: t });
    }
    if untagged {
        return Ok(EnumRepr::Untagged);
    }
    Ok(EnumRepr::External)
}

/// Per-variant parts built by [`enum_struct_fields`]: field reads, field
/// write statements, binding names and JSON keys.
type EnumStructFields<'a> = (
    Vec<proc_macro2::TokenStream>,
    Vec<proc_macro2::TokenStream>,
    Vec<&'a syn::Ident>,
    Vec<String>,
);

/// Shared struct-variant field decode/encode for enums.
fn enum_struct_fields(named: &syn::FieldsNamed) -> Result<EnumStructFields<'_>, syn::Error> {
    let mut field_reads = Vec::new();
    let mut field_write_stmts = Vec::new();
    let mut field_pats = Vec::new();
    let mut field_keys = Vec::new();
    for field in &named.named {
        let fname = field.ident.as_ref().unwrap();
        field_pats.push(fname);
        let attrs = get_json_attrs(field)?;
        if attrs.flatten {
            return Err(syn::Error::new_spanned(
                field,
                "#[json(flatten)] is not supported inside enum struct variants",
            ));
        }
        let path_segs = parse_path_segments(&attrs.path)
            .map_err(|msg| syn::Error::new_spanned(field, format!("invalid path: {msg}")))?;
        if path_segs.len() != 1 {
            return Err(syn::Error::new_spanned(
                field,
                "enum struct-variant fields must use a single top-level key path",
            ));
        }
        let DerSegment::Key(k) = &path_segs[0] else {
            return Err(syn::Error::new_spanned(
                field,
                "enum struct-variant fields must use a single top-level key path",
            ));
        };
        field_keys.push(k.clone());
        let seg_tokens: Vec<_> = path_segs
            .iter()
            .map(|s| match s {
                DerSegment::Key(key) => quote! { jshift::PathSegment::Key(#key) },
                DerSegment::Index(i) => quote! { jshift::PathSegment::Index(#i) },
            })
            .collect();
        let fty = &field.ty;
        let is_option = is_option_type(fty);
        let use_default = attrs.use_default;
        // `payload` is the name used in generated match arms (object or content).
        if is_option {
            field_reads.push(quote! {
                #fname: {
                    const P: &[jshift::PathSegment<'static>] = &[#(#seg_tokens),*];
                    match jshift::find_value(payload, P) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#fty),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => None,
                        Err(e) => return Err(e),
                    }
                }
            });
        } else if use_default {
            field_reads.push(quote! {
                #fname: {
                    const P: &[jshift::PathSegment<'static>] = &[#(#seg_tokens),*];
                    match jshift::find_value(payload, P) {
                        Ok(slice) => {
                            jshift::FromJsonSlice::from_json_slice(slice)
                                .ok_or(jshift::Error::TypeMismatch {
                                    expected: stringify!(#fty),
                                    found: "invalid format",
                                })?
                        }
                        Err(jshift::Error::PathNotFound) => {
                            <#fty as core::default::Default>::default()
                        }
                        Err(e) => return Err(e),
                    }
                }
            });
        } else {
            field_reads.push(quote! {
                #fname: {
                    const P: &[jshift::PathSegment<'static>] = &[#(#seg_tokens),*];
                    let slice = jshift::find_value(payload, P)?;
                    jshift::FromJsonSlice::from_json_slice(slice)
                        .ok_or(jshift::Error::TypeMismatch {
                            expected: stringify!(#fty),
                            found: "invalid format",
                        })?
                }
            });
        }
        field_write_stmts.push(quote! {
            b = b.field(#k, #fname);
        });
    }
    Ok((field_reads, field_write_stmts, field_pats, field_keys))
}

fn variant_rename(variant: &syn::Variant) -> Result<Option<String>, syn::Error> {
    let mut rename = None;
    for attr in &variant.attrs {
        if attr.path().is_ident("json") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    rename = Some(lit.value());
                    Ok(())
                } else {
                    Err(meta.error(
                        "unsupported enum variant attribute; expected `rename = \"...\"`",
                    ))
                }
            })?;
        }
    }
    Ok(rename)
}
