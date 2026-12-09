use quote::ToTokens;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use syn::{visit::Visit, GenericArgument, Item, PathArguments, Type};

#[path = "record_policies.rs"]
mod policies;

pub enum Codec {
    Column(&'static str),
    MissingNone,
    Json,
    JsonColumn(&'static str),
    Helper(&'static str),
    BorrowedHelper(&'static str),
    ValueHelper(&'static str),
    ParseDefault(&'static str),
    BoolInteger,
    LegacyRollback,
    EmptyStringNone,
}

pub enum WriteCodec {
    Reserved,
    EmptyString,
}

pub struct Write {
    pub name: &'static str,
    pub table: &'static str,
    pub verb: &'static str,
    pub numbered: bool,
    pub conflict: &'static [&'static str],
    pub encoded: &'static [&'static str],
    pub enum_helper: Option<&'static str>,
    pub codecs: &'static [(&'static str, WriteCodec)],
}

impl Write {
    fn insert(name: &'static str, table: &'static str) -> Self {
        Self {
            name,
            table,
            verb: "INSERT",
            numbered: true,
            conflict: &[],
            encoded: &[],
            enum_helper: None,
            codecs: &[],
        }
    }
}

pub enum Select {
    Columns(&'static str),
    Macro(&'static str, &'static str),
}

pub struct Record {
    pub source: &'static str,
    pub name: &'static str,
    pub module: &'static str,
    pub mapper: Option<&'static str>,
    pub shape: &'static str,
    pub owned: bool,
    pub infallible: bool,
    pub try_get: bool,
    pub relaxed_dates: bool,
    pub flat_dates: bool,
    pub flat_ids: bool,
    pub parse_types: &'static [&'static str],
    pub codecs: &'static [(&'static str, Codec)],
    pub writes: Vec<Write>,
    pub select: Option<Select>,
}

impl Record {
    fn new(
        source: &'static str,
        name: &'static str,
        module: &'static str,
        mapper: &'static str,
        shape: &'static str,
    ) -> Self {
        Self {
            source,
            name,
            module,
            mapper: Some(mapper),
            shape,
            owned: false,
            infallible: false,
            try_get: false,
            relaxed_dates: false,
            flat_dates: false,
            flat_ids: false,
            parse_types: &[],
            codecs: &[],
            writes: Vec::new(),
            select: None,
        }
    }
}

struct Field {
    name: String,
    kind: String,
    optional: bool,
    ty: String,
}

fn base_type(ty: &Type) -> (String, bool) {
    let Type::Path(path) = ty else {
        panic!("unsupported record field type")
    };
    let last = path.path.segments.last().unwrap();
    if last.ident == "Option" {
        let PathArguments::AngleBracketed(args) = &last.arguments else {
            unreachable!()
        };
        let GenericArgument::Type(inner) = args.args.first().unwrap() else {
            unreachable!()
        };
        let (kind, optional) = base_type(inner);
        assert!(!optional, "nested Option requires an explicit codec");
        return (kind, true);
    }
    (last.ident.to_string(), false)
}

fn fields(root: &Path, record: &Record) -> Vec<Field> {
    let path = root.join(record.source);
    println!("cargo:rerun-if-changed={}", path.display());
    let file = syn::parse_file(&fs::read_to_string(path).unwrap()).unwrap();
    let mut matching = file.items.into_iter().filter_map(|item| match item {
        Item::Struct(item) if item.ident == record.name => Some(item),
        _ => None,
    });
    let item = matching.next().expect("canonical record");
    assert!(matching.next().is_none(), "ambiguous canonical record");
    let fields = item
        .fields
        .into_iter()
        .map(|field| {
            let (kind, optional) = base_type(&field.ty);
            Field {
                name: field.ident.expect("named field").to_string(),
                kind,
                optional,
                ty: field.ty.to_token_stream().to_string(),
            }
        })
        .collect::<Vec<_>>();
    let shape = fields
        .iter()
        .map(|f| format!("{}:{};", f.name, f.ty.replace(' ', "")))
        .collect::<String>();
    assert_eq!(format!("{:x}", Sha256::digest(shape.as_bytes())), record.shape, "record shape changed; review its persisted codecs and SQL schema before updating the fingerprint");
    for (_, codec) in record.codecs {
        if let Codec::Helper(path)
        | Codec::BorrowedHelper(path)
        | Codec::ValueHelper(path)
        | Codec::ParseDefault(path) = codec
        {
            syn::parse_str::<syn::Path>(path).expect("codec names must be Rust paths");
        }
    }
    for (name, _) in record.codecs {
        assert!(
            fields.iter().any(|f| f.name == *name),
            "unknown codec field: {name}"
        );
    }
    fields
}

fn native(kind: &str) -> bool {
    matches!(kind, "String" | "bool" | "i64" | "f64")
}

fn id(kind: &str) -> bool {
    matches!(
        kind,
        "Uuid"
            | "RunId"
            | "IdeaId"
            | "AgentExecutionId"
            | "StageExecutionId"
            | "ArtifactId"
            | "ApprovalId"
            | "DynamicMaterializationId"
            | "SystemExecutionId"
            | "RoutingReceiptId"
    )
}

fn codec<'a>(record: &'a Record, field: &Field) -> Option<&'a Codec> {
    record
        .codecs
        .iter()
        .find(|(name, _)| *name == field.name)
        .map(|(_, codec)| codec)
}

fn context(record: &Record, field: &Field, expression: String, flat: bool) -> String {
    let label = format!("decode {}.{}", record.name, field.name);
    assert!(
        !["locked", "busy", "pool timed out"]
            .iter()
            .any(|needle| label.to_lowercase().contains(needle)),
        "codec context changes retry classification"
    );
    if flat {
        format!("{expression}.map_err(|error| anyhow::anyhow!(\"{{}}: {{error}}\", {label:?}))?")
    } else {
        format!("anyhow::Context::context({expression}, {label:?})?")
    }
}

fn decode(record: &Record, field: &Field) -> String {
    let codec = codec(record, field);
    let column = match codec {
        Some(Codec::Column(name) | Codec::JsonColumn(name)) => *name,
        Some(Codec::LegacyRollback) => "rollback_disposition_json",
        _ => &field.name,
    };
    let integer = field.kind == "bool" && matches!(codec, Some(Codec::BoolInteger));
    let kind = if integer {
        "i64"
    } else if native(&field.kind) {
        &field.kind
    } else {
        "String"
    };
    let raw_type = if matches!(codec, Some(Codec::EmptyStringNone | Codec::LegacyRollback)) {
        "String".into()
    } else if field.optional {
        format!("Option<{kind}>")
    } else {
        kind.into()
    };
    let raw = if matches!(codec, Some(Codec::LegacyRollback)) {
        format!("row.try_get::<String, _>({column:?}).unwrap_or_else(|_| default_rollback_disposition_json())")
    } else if matches!(codec, Some(Codec::MissingNone)) {
        assert!(field.optional, "missing-column default requires Option");
        format!("row.try_get::<{raw_type}, _>({column:?}).unwrap_or(None)")
    } else if record.try_get {
        context(
            record,
            field,
            format!("row.try_get::<{raw_type}, _>({column:?})"),
            false,
        )
    } else {
        format!("row.get::<{raw_type}, _>({column:?})")
    };
    match codec {
        Some(Codec::EmptyStringNone) => {
            return format!("Some({raw}).filter(|value| !value.is_empty())")
        }
        Some(Codec::Helper(helper)) => return format!("{helper}({raw})?"),
        Some(Codec::BorrowedHelper(helper)) => return format!("{helper}(&{raw})?"),
        Some(Codec::ValueHelper(helper)) => return format!("{helper}({raw})"),
        Some(Codec::ParseDefault(default)) => return format!("{raw}.parse().unwrap_or({default})"),
        _ => {}
    }
    if integer {
        return format!("{raw} != 0");
    }
    if native(&field.kind) {
        return raw;
    }
    let value = if field.optional {
        "value".into()
    } else {
        raw.clone()
    };
    let expression = if matches!(
        codec,
        Some(Codec::Json | Codec::JsonColumn(_) | Codec::LegacyRollback)
    ) {
        format!("serde_json::from_str(&{value})")
    } else if field.kind == "DateTime" {
        if record.relaxed_dates {
            format!("{value}.parse::<chrono::DateTime<chrono::Utc>>()")
        } else {
            format!("chrono::DateTime::parse_from_rfc3339(&{value}).map(|value| value.with_timezone(&chrono::Utc))")
        }
    } else if id(&field.kind) {
        format!(
            "{value}.parse::<{}>()",
            if field.kind == "Uuid" {
                "uuid::Uuid".to_string()
            } else {
                format!("domain::ids::{}", field.kind)
            }
        )
    } else {
        assert!(
            record.parse_types.contains(&field.kind.as_str()),
            "unsupported codec: {}.{} ({})",
            record.name,
            field.name,
            field.ty
        );
        format!(
            "{value}.parse::<{}>().map_err(|error| anyhow::anyhow!(error))",
            field.kind
        )
    };
    let flat =
        (id(&field.kind) && record.flat_ids) || (field.kind == "DateTime" && record.flat_dates);
    if field.optional {
        context(
            record,
            field,
            format!("{raw}.map(|value| {expression}).transpose()"),
            flat,
        )
    } else {
        context(record, field, expression, flat)
    }
}

fn mapper(record: &Record, fields: &[Field]) -> String {
    let Some(mapper) = record.mapper else {
        return String::new();
    };
    let result = if record.infallible {
        record.name.into()
    } else {
        format!("Result<{}>", record.name)
    };
    let mut out = format!(
        "fn {}(row: {}sqlx::sqlite::SqliteRow) -> {result} {{ use sqlx::Row; {}{} {{",
        mapper,
        if record.owned { "" } else { "&" },
        if record.infallible { "" } else { "Ok(" },
        record.name
    );
    for field in fields {
        out += &format!("{}: {},", field.name, decode(record, field));
    }
    out += if record.infallible { "}}\n" } else { "})}\n" };
    out
}

fn bind(record: &Record, write: &Write, field: &Field) -> String {
    let value = format!("record.{}", field.name);
    if let Some((_, codec)) = write.codecs.iter().find(|(name, _)| *name == field.name) {
        return match codec {
            WriteCodec::Reserved => "\"reserved\"".into(),
            WriteCodec::EmptyString => format!("{value}.as_deref().unwrap_or(\"\")"),
        };
    }
    if write.encoded.contains(&field.name.as_str()) {
        return format!("encoded_{}", field.name);
    }
    if field.kind == "bool" && matches!(codec(record, field), Some(Codec::BoolInteger)) {
        return format!("{value} as i64");
    }
    if field.kind == "DateTime" {
        return if field.optional {
            format!("{value}.map(|value| value.to_rfc3339())")
        } else {
            format!("{value}.to_rfc3339()")
        };
    }
    if native(&field.kind) {
        return if field.kind == "String" || field.optional {
            format!("&{value}")
        } else {
            value
        };
    }
    if let Some(helper) = write.enum_helper {
        return format!("{helper}(&{value})");
    }
    assert!(
        id(&field.kind) || record.parse_types.contains(&field.kind.as_str()),
        "explicit write codec required: {}",
        field.ty
    );
    if field.optional {
        format!("{value}.as_ref().map(ToString::to_string)")
    } else {
        format!("{value}.to_string()")
    }
}

fn insert(record: &Record, write: &Write, fields: &[Field]) -> String {
    let columns = fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>();
    let placeholders = (1..=fields.len())
        .map(|i| {
            if write.numbered {
                format!("?{i}")
            } else {
                "?".into()
            }
        })
        .collect::<Vec<_>>();
    let mut sql = format!(
        "{} INTO {} ({}) VALUES ({})",
        write.verb,
        write.table,
        columns.join(", "),
        placeholders.join(", ")
    );
    if !write.conflict.is_empty() {
        for key in write.conflict {
            assert!(columns.contains(key), "unknown conflict key")
        }
        let updates = columns
            .iter()
            .filter(|column| !write.conflict.contains(column))
            .map(|column| format!("{column} = excluded.{column}"))
            .collect::<Vec<_>>();
        sql += &format!(
            " ON CONFLICT({}) DO UPDATE SET {}",
            write.conflict.join(", "),
            updates.join(", ")
        );
    }
    let extra = write
        .encoded
        .iter()
        .map(|f| format!(", encoded_{f}: &'a String"))
        .collect::<String>();
    let mut out = format!(
        "fn {}<'a>(record: &'a {}{extra}) -> super::WriteQuery<'a> {{ sqlx::query({sql:?})",
        write.name, record.name
    );
    for field in fields {
        out += &format!(".bind({})", bind(record, write, field));
    }
    out += "}\n";
    out
}

fn select(record: &Record, fields: &[Field]) -> String {
    let columns = fields
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    match record.select {
        Some(Select::Columns(name)) => format!("const {name}: &str = {columns:?};\n"),
        Some(Select::Macro(name, table)) => format!(
            "macro_rules! {name} {{ ($clause:literal) => {{ concat!({prefix:?}, $clause) }}; }}\n",
            prefix = format!("SELECT {columns} FROM {table} ")
        ),
        None => String::new(),
    }
}

pub fn generate(root: &Path, output: &Path) {
    let output = output.join("record-adapters");
    if output.exists() {
        fs::remove_dir_all(&output).unwrap();
    }
    fs::create_dir(&output).unwrap();
    let mut modules = BTreeMap::<_, String>::new();
    let mut symbols = BTreeSet::new();
    for record in policies::records() {
        let fields = fields(root, &record);
        let source = modules.entry(record.module).or_default();
        for name in record
            .mapper
            .into_iter()
            .chain(record.writes.iter().map(|w| w.name))
            .chain(record.select.as_ref().map(|select| match select {
                Select::Columns(name) | Select::Macro(name, _) => *name,
            }))
        {
            assert!(
                symbols.insert((record.module, name)),
                "duplicate generated symbol: {name}"
            );
        }
        *source += &select(&record, &fields);
        *source += &mapper(&record, &fields);
        for write in &record.writes {
            *source += &insert(&record, write, &fields);
        }
    }
    for (module, source) in modules {
        validate_passive_adapter(&source);
        fs::write(output.join(format!("{module}.rs")), source).unwrap();
    }
}
fn validate_passive_adapter(source: &str) {
    fn check(name: &str) {
        assert!(
            !["execute", "fetch", "begin"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && name != "raw_sql",
            "generated adapter contains an execution sink: {name}"
        );
    }
    struct Passive;
    impl<'ast> Visit<'ast> for Passive {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            check(&call.method.to_string());
            syn::visit::visit_expr_method_call(self, call);
        }
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(path) = &*call.func {
                check(&path.path.segments.last().unwrap().ident.to_string());
            }
            syn::visit::visit_expr_call(self, call);
        }
        fn visit_expr_await(&mut self, _: &'ast syn::ExprAwait) {
            panic!("generated adapter awaits execution")
        }
        fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {
            panic!("generated adapter starts async execution")
        }
        fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
            assert!(
                function.sig.asyncness.is_none(),
                "generated adapter is async"
            );
            syn::visit::visit_item_fn(self, function);
        }
    }
    Passive.visit_file(&syn::parse_file(source).expect("generated Rust syntax"));
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_adapter_cannot_hide_execution_from_source_guards() {
        super::validate_passive_adapter("fn allowed() { let raw_sql = \"raw_sql\"; }");
        for source in [
            "fn forbidden() { query.execute(pool); }",
            "fn forbidden() { sqlx::Executor::execute(pool, query); }",
            "fn forbidden() { sqlx::raw_sql(sql); }",
            "fn forbidden() { async { query.fetch_one(pool).await }; }",
            "async fn forbidden() {}",
        ] {
            assert!(
                std::panic::catch_unwind(|| super::validate_passive_adapter(source)).is_err(),
                "{source}"
            );
        }
    }
}
