//! Typed command views of a single execution namespace. Only the migration
//! role installs this catalog. Identifiers, predicates and types are compiled
//! into the binary. The daemon never discovers a schema or runs DDL.
use serde::Deserialize;
use std::fmt::Write;
use sqlx::{AssertSqlSafe, PgConnection, PgPool};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    name: String,
    columns: Vec<String>,
    key: Vec<String>,
    native: Option<String>,
    ordinal: Option<String>,
    ordinal_source: Option<String>,
    auto: Option<String>,
    #[serde(default)] parts: Vec<Part>,
    #[serde(default)] checks: Vec<String>,
    #[serde(default)] unique: Vec<Unique>,
    #[serde(default)] references: Vec<Reference>,
    #[serde(default)] before: Vec<String>,
    #[serde(default)] after: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    relation: String,
    columns: Option<Vec<String>>,
    key: Option<Vec<String>>,
    when: Option<String>,
}

#[derive(Deserialize)]
struct Unique { columns: Vec<String>, when: Option<String> }

#[derive(Deserialize)]
struct Reference {
    local: Vec<String>, target: String, foreign: Vec<String>, on_delete: String,
}

fn catalog() -> &'static [Table] {
    static DATA: std::sync::OnceLock<Vec<Table>>=std::sync::OnceLock::new();
    DATA.get_or_init(||serde_json::from_str(include_str!("relational/catalog.json"))
        .expect("compiled execution catalog"))
}

const READ_ONLY:&[&str]=&["workflow_git_push_holds","review_protected_runs",
    "human_pinned_proposals","p039_agent_run_owners","p039_run_resources","p039_run_resource_peers","workflow_native_release_holds"];

pub(crate) fn names() -> Vec<String> {
    catalog().iter().map(|t|t.name.clone()).chain(READ_ONLY.iter().map(|v|v.to_string())).collect()
}

fn keys(names:&[String])->String {
    format!("ARRAY['{}']::text[]",names.join("','"))
}

fn linked(left:&str, cols:&[String], right:&str, other:&[String])->String {
    assert_eq!(cols.len(),other.len());
    cols.iter().zip(other).map(|(a,b)|format!(r#"{left}."{a}"={right}."{b}""#))
        .collect::<Vec<_>>().join(" AND ")
}

// Syntax in the static catalog is "name type[!][=default]". The ! marks a
// required column. Defaults are evaluated by PostgreSQL before a row trigger.
struct Column<'a> {
    name:&'a str, ty:&'a str, required:bool, default:Option<&'a str>,
}

impl Table {
    fn fields(&self)->impl Iterator<Item=Column<'_>> {
        self.columns.iter().map(|s|{
            let (name,def)=s.split_once(' ').unwrap();
            let (ty,default)=def.split_once('=').map_or((def,None),|(a,b)|(a,Some(b)));
            Column{name,ty:ty.trim_end_matches('!'),required:ty.ends_with('!'),default}
        })
    }

    fn view(&self, out:&mut String) {
        let t=&self.name;
        let mut select=Vec::new();
        let mut from=String::new();
        if let Some(native)=&self.native {
            for c in self.fields() {
                let k=c.name;
                let expression=if k=="inline_body" {
                    format!("decode(r.\"{k}\",'hex')")
                } else {format!("r.\"{k}\"::{}",c.ty)};
                select.push(format!("{expression} AS \"{k}\""));
            }
            if let Some(order)=&self.ordinal {select.push(format!("r.{order} AS rowid"));}
            write!(from,"public.{native} r WHERE r.store_id=current_setting('chainworks.store_id')").unwrap();
        } else {
            from.push_str("public.publication_guards g0");
            for (i,p) in self.parts.iter().enumerate().skip(1) {
                if p.key.is_some() {continue;}
                write!(from," LEFT JOIN public.publication_guards g{i}
                    ON g{i}.store_id=g0.store_id AND g{i}.relation='{}' AND g{i}.identity=g0.identity",p.relation).unwrap();
            }
            for c in self.fields() {
                let k=c.name;
                let i=self.parts.iter().position(|p|p.key.is_none() &&
                    p.columns.as_ref().is_none_or(|names|names.iter().any(|n|n==k)))
                    .expect("every exposed column has a source");
                let field=if t=="agent_executions" && k=="status" {"lifecycle_status"}else{k};
                let expr=if self.parts[i].key.is_none() && self.key.len()==1
                    && self.key[0]==k && self.parts[i].relation.starts_with("detail_") {
                    "g0.identity".to_owned()
                } else {format!("g{i}.facts->>'{field}'")};
                select.push(format!("({expr})::{} AS \"{k}\"",c.ty));
            }
            if let (Some(k),Some(source))=(&self.ordinal,&self.ordinal_source) {
                let i=self.parts.iter().position(|p|p.relation==*source).unwrap();
                select.push(format!("(g{i}.facts->>'{k}')::bigint AS rowid"));
            }
            write!(from," WHERE g0.store_id=current_setting('chainworks.store_id') AND g0.relation='{}'",
                self.parts[0].relation).unwrap();
        }
        writeln!(out,"CREATE OR REPLACE VIEW forge.{t} WITH (security_invoker=true) AS SELECT {} FROM {from};",
            select.join(",")).unwrap();
        for c in self.fields(){
            if let Some(default)=c.default {
                writeln!(out,"ALTER VIEW forge.{t} ALTER COLUMN \"{}\" SET DEFAULT {default};",c.name).unwrap();
            }
        }
    }

    fn validate(&self,out:&mut String) {
        let t=&self.name;
        for c in self.fields().filter(|c|c.required) {
            let k=c.name;
            writeln!(out,"IF NEW.\"{k}\" IS NULL THEN RAISE EXCEPTION '{t}.{k} required' USING ERRCODE='23502'; END IF;").unwrap();
        }
        for (i,q) in self.checks.iter().enumerate() {
            writeln!(out,"IF (SELECT ({q}) IS FALSE FROM (SELECT (NEW).*) AS incoming) THEN
                RAISE EXCEPTION '{t} check {i}' USING ERRCODE='23514'; END IF;").unwrap();
        }
        for fk in &self.references {
            let active=fk.local.iter().map(|n|format!("NEW.\"{n}\" IS NOT NULL")).collect::<Vec<_>>().join(" AND ");
            let present=linked("x",&fk.foreign,"NEW",&fk.local);
            let parent=&fk.target;
            let same=if parent==t {format!(" AND NOT ({})",linked("NEW",&fk.foreign,"NEW",&fk.local))}else{String::new()};
            writeln!(out,"IF {active}{same} AND NOT EXISTS(SELECT 1 FROM forge.{parent} x WHERE {present}) THEN
                RAISE EXCEPTION 'missing parent {parent} for {t}' USING ERRCODE='23503'; END IF;").unwrap();
        }
        for u in &self.unique {
            let pred=u.when.as_deref().unwrap_or("true");
            let matches=if u.columns.is_empty(){"true".into()}else{linked("x",&u.columns,"NEW",&u.columns)};
            let old=linked("x",&self.key,"OLD",&self.key);
            writeln!(out,"IF (SELECT ({pred}) FROM (SELECT (NEW).*) AS incoming)
                AND EXISTS(SELECT 1 FROM forge.{t} x WHERE ({pred}) AND {matches}
                    AND (TG_OP='INSERT' OR NOT ({old}))) THEN
                RAISE EXCEPTION 'duplicate {t}' USING ERRCODE='23505'; END IF;").unwrap();
        }
    }

    fn cascade(&self,out:&mut String) {
        for child in catalog() {
            for fk in child.references.iter().filter(|f| f.target==self.name) {
                let name=&child.name;
                let pred=linked("x",&fk.local,"OLD",&fk.foreign);
                match fk.on_delete.as_str() {
                    "cascade"=>writeln!(out,"DELETE FROM forge.{name} x WHERE {pred};"),
                    "null"=>{
                        let set=fk.local.iter().map(|k|format!("\"{k}\"=NULL")).collect::<Vec<_>>().join(",");
                        writeln!(out,"UPDATE forge.{name} x SET {set} WHERE {pred};")
                    }
                    "restrict"=>writeln!(out,"IF EXISTS(SELECT 1 FROM forge.{name} x WHERE {pred}) THEN
                         RAISE EXCEPTION 'referenced by {name}' USING ERRCODE='23503'; END IF;"),
                    _=>unreachable!()
                }.unwrap();
            }
        }
    }

    fn native_write(&self,native:&str,out:&mut String) {
        let condition=linked("x",&self.key,"OLD",&self.key);
        let mut cols=vec!["store_id".to_owned()];
        let mut data=vec!["v_store".to_owned()];
        let mut update=Vec::new();
        for c in self.fields() {
            let k=c.name;
            let col=format!("\"{k}\"");
            let value=if k=="inline_body" {format!("encode(NEW.{col},'hex')")}else{format!("NEW.{col}")};
            if !self.key.iter().any(|key|key==k){update.push(format!("{col}={value}"));}
            cols.push(col);
            data.push(value);
        }
        if let Some(k)=&self.ordinal {cols.push(k.clone());data.push("NEW.rowid".to_string());}
        if update.is_empty() {update.push("store_id=v_store".to_string());}
        writeln!(out,"IF TG_OP='INSERT' THEN
            INSERT INTO public.{native}({}) VALUES ({});
        ELSIF TG_OP='UPDATE' THEN
            UPDATE public.{native} x SET {} WHERE x.store_id=v_store AND {condition};
        ELSE
            DELETE FROM public.{native} x WHERE x.store_id=v_store AND {condition};
        END IF;
        IF NOT FOUND THEN RAISE EXCEPTION 'native_row_changed' USING ERRCODE='P0001'; END IF;",
            cols.join(","),data.join(","),update.join(",")).unwrap();
    }

    fn write_parts(&self,out:&mut String) {
        for p in &self.parts {
            let k=keys(p.key.as_ref().unwrap_or(&self.key));
            let kind=&p.relation;
            let fields=p.columns.as_deref().map(keys).unwrap_or_else(||"NULL::text[]".to_string());
            let image=|doc:&str,row:&str|{
                let mut expr=format!("forge.fact('{kind}',{doc},{fields})");
                if let Some(filter)=&p.when {
                    expr=format!("CASE WHEN {doc} IS NOT NULL AND (SELECT {filter} FROM (SELECT ({row}).*) AS filtered) THEN {expr} END");
                }
                if kind=="review_source_access_policies" {
                    expr=format!("coalesce({expr},forge.unconfigured_policy(coalesce(NEW.run_id,OLD.run_id)))");
                }
                expr
            };
            let old=image("v_old","OLD");
            let new=image("v_new","NEW");
            writeln!(out,"PERFORM forge.write_fact(v_store,'{kind}',forge.identity_of(coalesce(v_new,v_old),{k}),{old},{new});").unwrap();
        }
        if self.name=="runs" {
            out.push_str("IF TG_OP='INSERT' THEN
                PERFORM forge.write_fact(v_store,'review_source_access_policies',NEW.id,NULL,forge.unconfigured_policy(NEW.id));
            ELSIF TG_OP='DELETE' THEN
                PERFORM forge.write_fact(v_store,'review_source_access_policies',OLD.id,forge.unconfigured_policy(OLD.id),NULL);
            END IF;\n");
        }
    }

    fn write(&self,out:&mut String) {
        let t=&self.name;
        let old=linked("x",&self.key,"OLD",&self.key);
        let same=linked("NEW",&self.key,"OLD",&self.key);
        writeln!(out,"CREATE OR REPLACE FUNCTION forge.save_{t}() RETURNS trigger
          LANGUAGE plpgsql SET search_path=pg_catalog,forge,public AS $body$
          DECLARE v_store text:=forge.control_lock(); v_old jsonb; v_new jsonb; v_current jsonb; v_next bigint;
          BEGIN
          IF TG_OP<>'INSERT' THEN
            v_old:=to_jsonb(OLD);").unwrap();
        if let Some(native)=&self.native {
            writeln!(out,"PERFORM 1 FROM public.{native} x WHERE x.store_id=v_store AND {old} FOR UPDATE;").unwrap();
        } else {
            let kind=&self.parts[0].relation;
            writeln!(out,"PERFORM 1 FROM public.publication_guards WHERE store_id=v_store
                AND relation='{kind}' AND identity=forge.identity_of(v_old,{}) FOR UPDATE;",keys(&self.key)).unwrap();
        }
        writeln!(out,"SELECT to_jsonb(x) INTO STRICT v_current FROM forge.{t} x WHERE {old};
            IF v_current IS DISTINCT FROM v_old THEN RAISE EXCEPTION 'stale {t}' USING ERRCODE='P0001'; END IF;
            IF TG_OP='UPDATE' AND ({same}) IS NOT TRUE THEN RAISE EXCEPTION 'immutable {t} key'; END IF;
          END IF;").unwrap();
        if t=="review_storage_routes" {
            // A new run creates its route inside the same transaction. No
            // route may appear or disappear between the backup cutoff and
            // promotion. Restore may only consume its own recorded epochs.
            out.push_str("IF EXISTS (
              SELECT 1 FROM forge.review_storage_backup_windows w
               WHERE w.state IN ('backup_freezing','capturing','verifying')
                 AND NOT (TG_OP='UPDATE' AND (
                    NEW IS NOT DISTINCT FROM OLD OR (
                    w.error_code IS NOT DISTINCT FROM 'restore_in_progress'
                    AND OLD.state='active' AND NEW.state='held' AND NEW.epoch=OLD.epoch+1
                    AND EXISTS (SELECT 1 FROM forge.review_storage_restore_basis b
                         WHERE b.restore_id=w.backup_id AND b.run_id=NEW.run_id
                           AND b.held_epoch=NEW.epoch)))))
              THEN RAISE EXCEPTION 'review_storage_lifecycle_busy' USING ERRCODE='P0001';
            END IF;\n");
        }
        if t=="agent_executions" {
            out.push_str("IF TG_OP='INSERT' AND NEW.rowid IS NOT NULL THEN
                RAISE EXCEPTION 'agent_order_is_managed'; END IF;\n");
        }
        if let Some(key)=&self.auto {
            // Counter survives deletion of a high row and participates in the
            // same archive as the event. Explicit imports cannot move it back.
            // Only the first allocation can need a scan of a restored table.
            // Native acceptances can also be added by the publication path.
            let initial = format!("coalesce((SELECT max({key}) FROM forge.{t}),0)+1");
            let candidate = if self.native.is_some() {
                initial
            } else {
                format!("CASE WHEN EXISTS (SELECT 1 FROM public.publication_guards g
                    WHERE g.store_id=v_store AND g.relation='ordinal' AND g.identity='{t}')
                    THEN 1 ELSE {initial} END")
            };
            writeln!(out,"IF TG_OP='INSERT' THEN
                INSERT INTO public.publication_guards AS prior(store_id,relation,identity,facts)
                VALUES (v_store,'ordinal','{t}',jsonb_build_object('value',coalesce(NEW.{key},{candidate})))
                ON CONFLICT(store_id,relation,identity) DO UPDATE SET facts=jsonb_build_object('value',
                    greatest((EXCLUDED.facts->>'value')::bigint,(prior.facts->>'value')::bigint+
                      CASE WHEN NEW.{key} IS NULL THEN 1 ELSE 0 END))
                RETURNING (facts->>'value')::bigint INTO v_next;
                NEW.{key}:=coalesce(NEW.{key},v_next);
            END IF;").unwrap();
        }
        if t=="work_items" {
            out.push_str(include_str!("relational/completion.sql"));
            out.push('\n');
            // Queue allocation is shared with native enqueue and publication.
            // AdvanceRun uses the high range. Native attempt fences depend
            // on this distinction, including after cold restore.
            writeln!(out,"IF TG_OP='INSERT' THEN
                IF NEW.rowid IS NOT NULL THEN RAISE EXCEPTION 'queue_order_is_managed'; END IF;
                PERFORM pg_advisory_xact_lock(hashtextextended(v_store,2));
                IF NEW.kind='advance_run' THEN
                    SELECT greatest(4611686018427387904,coalesce(max(queue_rowid),0)+1)
                       INTO NEW.rowid FROM public.work_items WHERE store_id=v_store;
                ELSE
                    SELECT greatest(0,coalesce(max(queue_rowid),0))+1 INTO NEW.rowid
                       FROM public.work_items WHERE store_id=v_store AND queue_rowid<4611686018427387904;
                    IF NEW.rowid>=4611686018427387904 THEN RAISE EXCEPTION 'queue_order_exhausted'; END IF;
                END IF;
            ELSIF TG_OP='UPDATE' AND (OLD.rowid IS DISTINCT FROM NEW.rowid
                              OR OLD.kind IS DISTINCT FROM NEW.kind) THEN
                RAISE EXCEPTION 'immutable queue order'; END IF;
            IF TG_OP='UPDATE' AND NEW.kind<>'invoke_agent'
               AND OLD.status='pending' AND NEW.status='running' AND EXISTS (
                 SELECT 1 FROM public.work_items w
                  WHERE w.store_id=v_store AND w.kind='advance_run'
                    AND w.status='running' AND w.queue_rowid>=4611686018427387904
                    AND (NEW.kind='startup_repair' OR
                         ARRAY[w.run_id,CASE WHEN forge.valid_json(w.payload_json)
                            THEN forge.field(w.payload_json,'$.run_id') END] &&
                         ARRAY[NEW.run_id,CASE WHEN forge.valid_json(NEW.payload_json)
                            THEN forge.field(NEW.payload_json,'$.run_id') END])
               ) THEN RAISE EXCEPTION 'coordinator_already_claimed'; END IF;
            IF TG_OP<>'DELETE' AND NEW.kind IN ('advance_run','invoke_agent')
               AND NEW.status IN ('pending','running') AND
               (TG_OP='INSERT' OR OLD.status IS DISTINCT FROM NEW.status
                    OR OLD.attempt_count IS DISTINCT FROM NEW.attempt_count) THEN
                PERFORM set_config('chainworks.dispatching','1',true);
            END IF;").unwrap();
        } else if self.ordinal.is_some(){
            writeln!(out,"IF TG_OP='INSERT' AND NEW.rowid IS NULL THEN
                SELECT coalesce(max(rowid),0)+1 INTO NEW.rowid FROM forge.{t};
            ELSIF TG_OP='UPDATE' AND OLD.rowid IS DISTINCT FROM NEW.rowid THEN
                RAISE EXCEPTION 'immutable {t} order'; END IF;").unwrap();
        }
        for stmt in &self.before {writeln!(out,"{stmt}").unwrap();}
        out.push_str("IF TG_OP<>'DELETE' THEN\n");
        // These are derived on the server for every write, including
        // changes made by a nested trigger. A caller cannot supply a valid
        // recipient marker for a malformed or cross-run identity.
        match t.as_str() {
            "review_source_release_admissions"=>out.push_str("
                NEW.recipient_shape_valid:=CASE WHEN forge.valid_json(NEW.recipient_json) THEN
                    coalesce((jsonb_typeof(NEW.recipient_json::jsonb->'run_id')='string'
                        AND NEW.recipient_json::jsonb->>'run_id'=NEW.run_id
                        AND CASE NEW.recipient_json::jsonb->>'kind'
                        WHEN 'agent' THEN
                            jsonb_typeof(NEW.recipient_json::jsonb->'agent_execution_id')='string'
                            AND length(NEW.recipient_json::jsonb->>'agent_execution_id')>0
                            AND jsonb_typeof(NEW.recipient_json::jsonb->'stage_execution_id')='string'
                            AND length(NEW.recipient_json::jsonb->>'stage_execution_id')>0
                            AND jsonb_typeof(NEW.recipient_json::jsonb->'role_id')='string'
                            AND length(NEW.recipient_json::jsonb->>'role_id')>0
                        WHEN 'principal' THEN
                            jsonb_typeof(NEW.recipient_json::jsonb->'principal_id')='string'
                            AND length(NEW.recipient_json::jsonb->>'principal_id')>0
                        ELSE false END)::int,0)
                    ELSE 0 END;
            "),
            "cancel_late_output_overflow"=>out.push_str("
                NEW.normalized_run_id:=lower(trim(coalesce(NEW.run_id,'')));
                NEW.normalized_provider_session_id:=lower(trim(coalesce(NEW.provider_session_id,'')));
            "),
            _=>{}
        }
        self.validate(out);
        out.push_str("v_new:=to_jsonb(NEW); ELSE\n");
        self.cascade(out);
        out.push_str("NULL; END IF;\n");
        if let Some(native)=&self.native { self.native_write(native,out); } else { self.write_parts(out); }
        for stmt in &self.after {writeln!(out,"{stmt}").unwrap();}
        writeln!(out,"IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
            END $body$;
            CREATE OR REPLACE TRIGGER save_row INSTEAD OF INSERT OR UPDATE OR DELETE
            ON forge.{t} FOR EACH ROW EXECUTE FUNCTION forge.save_{t}();").unwrap();
    }
}

pub(super) async fn initialize(pg: &mut PgConnection, owner: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('chainworks.store_id',$1,true),
                        set_config('search_path','pg_catalog,forge,public',true)")
        .bind(owner).execute(&mut *pg).await?;
    sqlx::raw_sql(include_str!("relational/initial.sql")).execute(&mut *pg).await?;
    sqlx::query(
        "INSERT INTO forge.p080_rollout_control_v1
            (class, enabled, phase, generation, updated_at, updated_by_principal_id, reason)
         SELECT class,0,'phase_0',1,$2,'system','startup_seed' FROM unnest($1::text[]) classes(class)",
    ).bind(crate::repos::p080::ROLLOUT_CLASSES)
     .bind(chrono::Utc::now().to_rfc3339()).execute(pg).await?;
    Ok(())
}

/// An empty policy matrix on an existing owner is data loss. Creation is
/// the only point at which the process can supply missing control rows.
pub(super) fn verify_initial(guards:&[serde_json::Value])->anyhow::Result<()> {
    use anyhow::ensure;
    let required = [
        ("control_runtime_health_summary", "id"),
        ("record_review_storage_list_normalization_cursor", "singleton"),
        ("record_review_assignment_normalization_state", "singleton"),
        ("record_review_context_admission", "singleton"),
    ];
    let mut present=std::collections::BTreeSet::new();
    let mut policies=std::collections::BTreeSet::new();
    let mut initial=false;
    for row in guards {
        let relation=row["relation"].as_str().unwrap_or_default();
        let facts=&row["facts"];
        if let Some((_,key))=required.iter().find(|r|r.0==relation) {
            ensure!(row["identity"]=="1" && facts[*key]==1 && present.insert(relation),
                "invalid_control_singleton");
        } else if relation=="record_p080_rollout_control_v1" {
            let name=row["identity"].as_str().unwrap_or_default();
            ensure!(facts["class"]==name && policies.insert(name)
                && matches!(facts["enabled"].as_i64(),Some(0|1))
                && facts["generation"].as_i64().is_some_and(|generation| generation>0),
                "invalid_rollout_matrix");
        } else if relation=="record_p114_rollout_policies" && row["identity"]=="0" {
            ensure!(!initial && facts["revision"]==0 && facts["enabled"]==0,
                "invalid_initial_rollout");
            initial=true;
        }
    }
    ensure!(initial && present.len()==required.len() &&
        policies==crate::repos::p080::ROLLOUT_CLASSES.iter().copied().collect(),
        "incomplete_execution_control");
    Ok(())
}

fn schema_sql() -> String {
    let mut ddl=include_str!("relational/primitives.sql").to_owned();
    for t in catalog(){t.view(&mut ddl);}
    ddl.push_str(include_str!("relational/views.sql"));
    for t in catalog(){t.write(&mut ddl);}
    ddl
}

pub(crate) async fn install(pg:&mut PgConnection)->Result<(),sqlx::Error> {
    // The offline installer creates the namespace before dropping privileges.
    // Only the disposable programmatic installer owns database-level CREATE.
    sqlx::query("CREATE SCHEMA IF NOT EXISTS forge").execute(&mut *pg).await?;
    sqlx::raw_sql(AssertSqlSafe(schema_sql())).execute(pg).await?;
    Ok(())
}

fn functions() -> Vec<String> {
    let mut list=vec!["revision()", "valid_json(text)", "identity_of(jsonb,text[])",
        "json_path(text)", "field(text,text)", "field_type(text,text)", "entries(text,text)",
        "control_lock()", "write_fact(text,text,text,jsonb,jsonb)", "unconfigured_policy(text)",
        "fact(text,jsonb,text[])"].into_iter().map(str::to_string).collect::<Vec<_>>();
    list.extend(catalog().iter().map(|t|format!("save_{}()",t.name)));
    list
}

fn grants(migration: &str, runtime: &str, backup: &str) -> String {
    let mut ddl=format!("ALTER SCHEMA forge OWNER TO {migration};
        REVOKE ALL ON SCHEMA forge FROM PUBLIC,{backup},{runtime};
        GRANT USAGE ON SCHEMA forge TO {runtime};\n");
    for name in names(){
        let actions=if READ_ONLY.contains(&name.as_str()) {"SELECT"}else{"SELECT,INSERT,UPDATE,DELETE"};
        writeln!(ddl,"ALTER VIEW forge.{name} OWNER TO {migration};
            REVOKE ALL ON TABLE forge.{name} FROM PUBLIC,{backup},{runtime};
            GRANT {actions} ON TABLE forge.{name} TO {runtime};").unwrap();
    }
    for f in functions(){
        writeln!(ddl,"ALTER FUNCTION forge.{f} OWNER TO {migration};
            REVOKE ALL ON FUNCTION forge.{f} FROM PUBLIC,{backup};
            GRANT EXECUTE ON FUNCTION forge.{f} TO {runtime};").unwrap();
    }
    ddl
}

fn privileges_sql() -> String {
    grants("review_storage_migration","review_storage_runtime","review_storage_backup")
}

#[cfg(test)]
pub(crate) async fn provision_isolated(pg:&mut PgConnection,suffix:&uuid::Uuid)->Result<(),sqlx::Error> {
    let runtime=format!("cw_rel005_rt_{}",suffix.simple());
    let backup=format!("cw_rel005_bk_{}",suffix.simple());
    // Substitute identifiers at role positions only. The schema also
    // contains names such as review_storage_backup_windows.
    let ddl=grants("CURRENT_USER",&runtime,&backup);
    sqlx::raw_sql(AssertSqlSafe(ddl)).execute(pg).await?;
    Ok(())
}

pub(crate) async fn provision(pg:&mut PgConnection)->Result<(),sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(privileges_sql())).execute(pg).await?;
    Ok(())
}

/// The offline installer emits the same migration and role grants as the
/// programmatic installer. It accepts no SQL, role names or connection data.
pub(super) fn migration_sql() -> String {
    schema_sql() + "\n" + &privileges_sql()
}

pub(crate) async fn verify(pg:&PgPool)->Result<(),sqlx::Error> {
    let valid:bool=sqlx::query_scalar(
      "SELECT pg_get_userbyid(n.nspowner)='review_storage_migration'
        AND has_schema_privilege('review_storage_runtime',n.oid,'USAGE')
        AND NOT has_schema_privilege('review_storage_backup',n.oid,'USAGE')
        AND NOT EXISTS (
          SELECT 1 FROM unnest($1::text[]) v(name)
          LEFT JOIN pg_class c ON c.relnamespace=n.oid AND c.relname=v.name
          WHERE c.oid IS NULL OR c.relkind<>'v' OR c.relowner<>n.nspowner
            OR NOT coalesce(c.reloptions @> ARRAY['security_invoker=true'],false)
            OR has_table_privilege('review_storage_backup',c.oid,'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
            OR has_any_column_privilege('review_storage_backup',c.oid,'SELECT,INSERT,UPDATE,REFERENCES')
            OR has_table_privilege('review_storage_runtime',c.oid,'TRUNCATE,REFERENCES,TRIGGER')
            OR NOT has_table_privilege('review_storage_runtime',c.oid,'SELECT')
            OR (v.name=ANY($2::text[]) AND has_any_column_privilege('review_storage_runtime',c.oid,'INSERT,UPDATE'))
            OR (NOT v.name=ANY($2::text[]) AND NOT EXISTS (
               SELECT 1 FROM pg_trigger tr JOIN pg_proc handler ON tr.tgfoid=handler.oid
                WHERE tr.tgrelid=c.oid AND tr.tgname='save_row' AND tr.tgenabled='O'
                  AND tr.tgtype=93 AND handler.pronamespace=n.oid AND handler.proname='save_'||v.name))
            OR EXISTS (SELECT 1 FROM unnest(ARRAY['INSERT','UPDATE','DELETE']) AS permitted(action)
                WHERE has_table_privilege('review_storage_runtime',c.oid,action)=(v.name=ANY($2::text[]))))
        AND NOT EXISTS (
          SELECT 1 FROM unnest($3::text[]) f(sig)
          LEFT JOIN pg_proc p ON p.pronamespace=n.oid
            AND p.proname||'('||replace(oidvectortypes(p.proargtypes),', ', ',')||')'=f.sig
          WHERE p.oid IS NULL OR p.prosecdef OR p.proowner<>n.nspowner
             OR has_function_privilege('review_storage_backup',p.oid,'EXECUTE')
             OR NOT has_function_privilege('review_storage_runtime',p.oid,'EXECUTE'))
        AND (SELECT count(*) FROM pg_proc WHERE pronamespace=n.oid)=cardinality($3)
       FROM pg_namespace n WHERE n.nspname='forge'")
      .bind(names()).bind(READ_ONLY).bind(functions()).fetch_one(pg).await?;
    if !valid {return Err(sqlx::Error::Protocol("role_separation_execution_views".into()));}
    Ok(())
}
