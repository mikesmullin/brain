//! mcp.rs — Model Context Protocol over stdio.
//!
//! A thin adapter over the same query surface the CLI uses: one tool per mode,
//! the same arguments, the same results. Nothing here can see the graph except
//! through the engine, so an agent driving brain over MCP has exactly the same
//! guarantee a human at the CLI does — a slug in a result is a slug in the
//! index.

use anyhow::Result;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::Global;
use crate::commands::Ctx;
use crate::query;

const PROTOCOL: &str = "2025-06-18";

fn tools() -> Value {
    json!([
      {"name":"crawl","description":"Answer a natural-language question by walking the graph, one typed decision per hop. Requires a running decision-slot engine; prefer `ontology` when one is not available.",
       "inputSchema":{"type":"object","properties":{"question":{"type":"string"},"kind":{"type":"string","description":"force the answer's class"}},"required":["question"]}},
      {"name":"search","description":"Hybrid keyword+vector search over entities.",
       "inputSchema":{"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"},"strategy":{"type":"string","enum":["hybrid","keyword","vector"]}},"required":["query"]}},
      {"name":"think","description":"Retrieve, then synthesise a grounded answer with citations and gaps.",
       "inputSchema":{"type":"object","properties":{"question":{"type":"string"},"limit":{"type":"integer"}},"required":["question"]}},
      {"name":"ontology","description":"Agentic typed traversal for multi-hop relational questions. The default and usually the right choice: needs only the chat model.",
       "inputSchema":{"type":"object","properties":{"question":{"type":"string"}},"required":["question"]}},
      {"name":"graph","description":"Deterministic structural match. Mermaid-ish: 'Team -->|SUPPORTS| Product', '*', '**', '*N', --shortest, --undirected.",
       "inputSchema":{"type":"object","properties":{"pattern":{"type":"string"}},"required":["pattern"]}},
      {"name":"graphql","description":"Deterministic projection from a known root: 'Person/jdoe { identity { name }, REPORTS_TO { identity { name } } }'.",
       "inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}},
      {"name":"get_entity","description":"Read one entity and its edges.",
       "inputSchema":{"type":"object","properties":{"slug":{"type":"string"},"links":{"type":"boolean"}},"required":["slug"]}},
      {"name":"put_entity","description":"Create or update one entity. Components are lowercase aliases; relations are ALL_CAPS.",
       "inputSchema":{"type":"object","properties":{"slug":{"type":"string"},"components":{"type":"object"},"relations":{"type":"object"},"dry_run":{"type":"boolean"}},"required":["slug"]}},
      {"name":"delete_entity","description":"Remove one entity.",
       "inputSchema":{"type":"object","properties":{"slug":{"type":"string"}},"required":["slug"]}},
      {"name":"schema","description":"The T-box: classes, components, relations, and the OWL axioms on them.",
       "inputSchema":{"type":"object","properties":{"format":{"type":"string","enum":["json","turtle","tsv"]}}}},
      {"name":"validate","description":"Schema + lint findings for every entity.",
       "inputSchema":{"type":"object","properties":{"errors_only":{"type":"boolean"}}}},
      {"name":"schema_methods","description":"The component methods callable on a class — name, description and typed parameters.",
       "inputSchema":{"type":"object","properties":{"class":{"type":"string"}}}},
      {"name":"method_invoke","description":"Invoke a component method on an entity. A validated, typed write path: the method decides what changes, so a malformed date or a broken list cannot be written.",
       "inputSchema":{"type":"object","properties":{"slug":{"type":"string"},"method":{"type":"string"},"params":{"type":"object"}},"required":["slug","method"]}}
    ])
}

fn http_tools(dbs: &[String], fixed_db: Option<&str>) -> Value {
    let db_prop = |extra_desc: &str| {
        if fixed_db.is_some() {
            return None;
        }
        let mut prop = json!({
            "type": "string",
            "description": format!("Target brain database ({}). {extra_desc}", dbs.join(", "))
        });
        if !dbs.is_empty() {
            prop["enum"] = json!(dbs);
        }
        Some(prop)
    };
    let with_db = |mut props: serde_json::Map<String, Value>, extra_desc: &str| {
        if let Some(p) = db_prop(extra_desc) {
            props.insert("db".into(), p);
        }
        Value::Object(props)
    };
    let mut search_props = serde_json::Map::new();
    search_props.insert("query".into(), json!({"type":"string"}));
    search_props.insert("limit".into(), json!({"type":"integer"}));
    search_props.insert("strategy".into(), json!({"type":"string","enum":["hybrid","keyword","vector"]}));
    if fixed_db.is_none() {
        let mut all_enum = dbs.to_vec();
        all_enum.push("all".into());
        search_props.insert(
            "db".into(),
            json!({
                "type": "string",
                "enum": all_enum,
                "description": format!("Target brain database ({}), or 'all' (default) to search every brain.", dbs.join(", "))
            }),
        );
    }

    let mut list = Vec::new();
    if fixed_db.is_none() {
        list.push(json!({
            "name": "list_brains",
            "description": "List every knowledgebase brain hosted by this server (alias, ontology, entity/edge counts, git SHA).",
            "inputSchema": {"type": "object", "properties": {}}
        }));
    }
    list.extend([
      json!({"name":"search","description":"Hybrid keyword+vector search over knowledgebase entities. Omit `db` (or pass 'all') to search across all brains.",
       "inputSchema":{"type":"object","properties":Value::Object(search_props),"required":["query"]}}),
      json!({"name":"ontology","description":"Agentic typed graph traversal for multi-hop relational questions. The default and usually the best tool for natural-language questions.",
       "inputSchema":{"type":"object","properties":with_db(
           [("question".into(), json!({"type":"string"}))].into_iter().collect(),
           "Omit to auto-select the best matching brain."
       ),"required":["question"]}}),
      json!({"name":"think","description":"Retrieve relevant entities, then synthesise a grounded answer with citations and gaps.",
       "inputSchema":{"type":"object","properties":with_db(
           [("question".into(), json!({"type":"string"})), ("limit".into(), json!({"type":"integer"}))].into_iter().collect(),
           "Omit to auto-select the best matching brain."
       ),"required":["question"]}}),
      json!({"name":"crawl","description":"Answer a natural-language question by walking the graph, one typed decision per hop. Requires a running decision-slot engine; prefer `ontology` when unsure.",
       "inputSchema":{"type":"object","properties":with_db(
           [("question".into(), json!({"type":"string"})), ("kind".into(), json!({"type":"string","description":"force the answer's class"}))].into_iter().collect(),
           "Omit to auto-select the best matching brain."
       ),"required":["question"]}}),
      json!({"name":"get_entity","description":"Read one entity's full Markdown and optional incoming edges. Slugs are Class/id (e.g. Service/starport).",
       "inputSchema":{"type":"object","properties":with_db(
           [("slug".into(), json!({"type":"string"})), ("links".into(), json!({"type":"boolean"}))].into_iter().collect(),
           "Omit to look up the slug across all brains."
       ),"required":["slug"]}}),
      json!({"name":"graph","description":"Deterministic structural match. Mermaid-ish: 'Team -->|SUPPORTS| Product', '*', '**', '*N', --shortest, --undirected.",
       "inputSchema":{"type":"object","properties":with_db(
           [("pattern".into(), json!({"type":"string"}))].into_iter().collect(),
           "Omit to use the default brain."
       ),"required":["pattern"]}}),
      json!({"name":"graphql","description":"Deterministic projection from a known root: 'Person/jdoe { identity { name }, REPORTS_TO { identity { name } } }'.",
       "inputSchema":{"type":"object","properties":with_db(
           [("query".into(), json!({"type":"string"}))].into_iter().collect(),
           "Omit to use the default brain."
       ),"required":["query"]}}),
      json!({"name":"schema","description":"The T-box: classes, components, relations, and the OWL axioms on them.",
       "inputSchema":{"type":"object","properties":with_db(
           [("format".into(), json!({"type":"string","enum":["json","turtle","tsv"]}))].into_iter().collect(),
           "Omit to use the default brain."
       )}}),
      json!({"name":"schema_methods","description":"The component methods callable on a class — name, description and typed parameters.",
       "inputSchema":{"type":"object","properties":with_db(
           [("class".into(), json!({"type":"string"}))].into_iter().collect(),
           "Omit to use the default brain."
       )}}),
    ]);
    Value::Array(list)
}

/// Response envelope for `POST /mcp` (and `POST /<db>/mcp`) in `brain serve`.
pub struct HttpReply {
    pub status: u16,
    pub body: Option<Value>,
}

/// Read-only Streamable-HTTP MCP (JSON-RPC 2.0) handler over a `Multi` brain
/// server. Exposes search/query/read tools only — never mutation tools
/// (`put_entity`, `delete_entity`, `method_invoke`) on an unauthenticated port.
pub async fn handle_http(
    multi: &crate::web::Multi,
    body: &[u8],
    fixed_db: Option<&str>,
) -> HttpReply {
    if let Some(db) = fixed_db {
        if multi.ctx(Some(db)).is_err() {
            return HttpReply {
                status: 404,
                body: Some(json!({"error": format!("no such brain: {db}")})),
            };
        }
    }
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => {
            return HttpReply {
                status: 200,
                body: Some(json!({
                    "jsonrpc": "2.0", "id": null,
                    "error": {"code": -32700, "message": format!("parse error: {e}")}
                })),
            };
        }
    };
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req["method"].as_str().unwrap_or("");
    let is_notification = id.is_null() && (method.starts_with("notifications/") || req.get("id").is_none());
    if is_notification {
        return HttpReply { status: 202, body: None };
    }
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let res = handle_http_method(multi, fixed_db, method, &params).await;
    let payload = match res {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": format!("{e}")}}),
    };
    HttpReply { status: 200, body: Some(payload) }
}

fn sorted_dbs(multi: &crate::web::Multi) -> Vec<String> {
    let default = multi.default_db();
    let mut dbs: Vec<String> = multi.snapshot().into_iter().map(|(db, _, _)| db).collect();
    dbs.sort_by(|a, b| (a != &default).cmp(&(b != &default)).then_with(|| a.cmp(b)));
    dbs
}

/// Choose the best brain for a natural-language question when `db` was omitted:
/// runs a fast keyword probe across every served brain and returns the brain
/// with the strongest top hit (falling back to `multi.default_db()`).
async fn pick_brain_for_question(
    multi: &crate::web::Multi,
    question: &str,
) -> Result<(String, std::sync::Arc<Ctx>)> {
    let snap = multi.snapshot();
    if snap.len() <= 1 {
        let db = multi.default_db();
        let ctx = multi.ctx(Some(&db)).map_err(|d| anyhow::anyhow!("no such brain: {d}"))?;
        return Ok((db, ctx));
    }
    let default_db = multi.default_db();
    let mut best: Option<(f64, String, std::sync::Arc<Ctx>)> = None;
    for (db, ctx, _) in snap {
        let score = query::search::run(
            &ctx.store,
            None,
            question,
            &query::search::SearchOpts {
                limit: 3,
                strategy: query::search::Strategy::Keyword,
                snippets: false,
                expand: false,
                ..Default::default()
            },
        )
        .await
        .ok()
        .and_then(|r| r.hits.first().map(|h| h.score))
        .unwrap_or(0.0);
        let better = match &best {
            None => true,
            Some((bs, bdb, _)) => {
                score > *bs || (score == *bs && db == default_db && *bdb != default_db)
            }
        };
        if better {
            best = Some((score, db, ctx));
        }
    }
    match best {
        Some((_, db, ctx)) => Ok((db, ctx)),
        None => {
            let ctx = multi.ctx(Some(&default_db)).map_err(|d| anyhow::anyhow!("no such brain: {d}"))?;
            Ok((default_db, ctx))
        }
    }
}

fn resolve_db_ctx(
    multi: &crate::web::Multi,
    fixed_db: Option<&str>,
    arg_db: Option<&str>,
) -> Result<(String, std::sync::Arc<Ctx>)> {
    let requested = fixed_db.or_else(|| arg_db.map(str::trim).filter(|s| !s.is_empty()));
    let db = requested
        .map(str::to_string)
        .unwrap_or_else(|| multi.default_db());
    let ctx = multi
        .ctx(Some(&db))
        .map_err(|missing| anyhow::anyhow!("no such brain: {missing} (available: {})", sorted_dbs(multi).join(", ")))?;
    Ok((db, ctx))
}

async fn handle_http_method(
    multi: &crate::web::Multi,
    fixed_db: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let dbs = sorted_dbs(multi);
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "brain", "version": crate::cli::VERSION},
            "instructions": match fixed_db {
                Some(db) => format!(
                    "Read-only knowledge graph MCP for brain `{db}`. Prefer `ontology` for natural-language questions, `search` for fast keyword/vector lookup, and `get_entity` to read a specific Class/id slug."
                ),
                None => format!(
                    "Read-only knowledge graph MCP hosting brains: {} (default: {}). Prefer `ontology` for natural-language questions, `search` for fast keyword/vector lookup (searches all brains when `db` is omitted), and `get_entity` to read a specific Class/id slug.",
                    dbs.join(", "),
                    multi.default_db()
                ),
            }
        })),
        "tools/list" => Ok(json!({"tools": http_tools(&dbs, fixed_db)})),
        "ping" => Ok(json!({})),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let a = &params["arguments"];
            let arg_db = a["db"].as_str().map(str::trim).filter(|s| !s.is_empty());
            match name {
                "list_brains" => text(multi.list().await),
                "search" => {
                    let q = a["query"].as_str().unwrap_or("");
                    let limit = a["limit"].as_i64().unwrap_or(10).clamp(1, 50);
                    let strategy = a["strategy"]
                        .as_str()
                        .and_then(query::search::Strategy::parse)
                        .unwrap_or(query::search::Strategy::Hybrid);
                    let specific = fixed_db.or_else(|| arg_db.filter(|d| !d.eq_ignore_ascii_case("all")));
                    if let Some(db) = specific {
                        let (db, ctx) = resolve_db_ctx(multi, Some(db), None)?;
                        let r = query::search::run(
                            &ctx.store,
                            ctx.embedder.as_ref(),
                            q,
                            &query::search::SearchOpts {
                                limit,
                                strategy,
                                snippets: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                        text(json!({"db": db, "query": r.query, "strategy": r.strategy, "hits": r.hits, "ms": r.ms}))
                    } else {
                        let mut merged: Vec<(f64, Value)> = Vec::new();
                        let mut searched = Vec::new();
                        for (db, ctx, _) in multi.snapshot() {
                            searched.push(db.clone());
                            if let Ok(r) = query::search::run(
                                &ctx.store,
                                ctx.embedder.as_ref(),
                                q,
                                &query::search::SearchOpts {
                                    limit,
                                    strategy,
                                    snippets: true,
                                    ..Default::default()
                                },
                            )
                            .await
                            {
                                for h in r.hits {
                                    let score = h.score;
                                    let mut v = serde_json::to_value(&h)?;
                                    if let Some(obj) = v.as_object_mut() {
                                        obj.insert("db".into(), json!(db));
                                    }
                                    merged.push((score, v));
                                }
                            }
                        }
                        merged.sort_by(|a, b| b.0.total_cmp(&a.0));
                        let hits: Vec<Value> = merged.into_iter().take(limit as usize).map(|(_, v)| v).collect();
                        searched.sort();
                        text(json!({"dbs": searched, "query": q, "strategy": strategy.as_str(), "hits": hits}))
                    }
                }
                "ontology" => {
                    let q = a["question"].as_str().unwrap_or("");
                    let (db, ctx) = match fixed_db.or(arg_db) {
                        Some(d) => resolve_db_ctx(multi, Some(d), None)?,
                        None => pick_brain_for_question(multi, q).await?,
                    };
                    let r = query::ontology::run(&ctx.store, &ctx.tbox, &ctx.chat, q, None).await?;
                    let mut v = serde_json::to_value(&r)?;
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("db".into(), json!(db));
                    }
                    text(v)
                }
                "think" => {
                    let q = a["question"].as_str().unwrap_or("");
                    let limit = a["limit"].as_i64().unwrap_or(8).clamp(1, 30);
                    let (db, ctx) = match fixed_db.or(arg_db) {
                        Some(d) => resolve_db_ctx(multi, Some(d), None)?,
                        None => pick_brain_for_question(multi, q).await?,
                    };
                    let r = query::think::run(&ctx.store, ctx.embedder.as_ref(), &ctx.chat, q, limit).await?;
                    let mut v = serde_json::to_value(&r)?;
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("db".into(), json!(db));
                    }
                    text(v)
                }
                "crawl" => {
                    let q = a["question"].as_str().unwrap_or("");
                    let (db, ctx) = match fixed_db.or(arg_db) {
                        Some(d) => resolve_db_ctx(multi, Some(d), None)?,
                        None => pick_brain_for_question(multi, q).await?,
                    };
                    let r = query::crawl::run(
                        &ctx.store,
                        &ctx.tbox,
                        &ctx.slot,
                        Some(&ctx.chat),
                        ctx.embedder.as_ref(),
                        q,
                        &query::crawl::CrawlOpts {
                            kind: a["kind"].as_str().map(|s| s.to_string()),
                            ..Default::default()
                        },
                    )
                    .await?;
                    text(json!({
                        "db": db, "answer": r.answer, "slugs": r.collected, "labels": r.labels,
                        "kind": r.kind, "mode": r.mode, "steps": r.steps.len(), "ms": r.ms
                    }))
                }
                "get_entity" => {
                    let raw_slug = a["slug"].as_str().unwrap_or("");
                    let links = a["links"].as_bool().unwrap_or(false);
                    if let Some(d) = fixed_db.or(arg_db) {
                        let (db, ctx) = resolve_db_ctx(multi, Some(d), None)?;
                        let slug = ctx.resolve_slug(raw_slug).await?;
                        match crate::store::hydrate(&ctx.store, &slug).await? {
                            None => text(json!({"db": db, "error": "not found"})),
                            Some((e, incoming)) => text(json!({
                                "db": db, "slug": e.slug(), "label": e.label(), "markdown": e.to_markdown(),
                                "incoming": if links {
                                    json!(incoming.iter().map(|l| json!({"rel": l.rel, "from": l.from})).collect::<Vec<_>>())
                                } else { Value::Null }
                            })),
                        }
                    } else {
                        for db in &dbs {
                            if let Ok(ctx) = multi.ctx(Some(db)) {
                                if let Ok(slug) = ctx.resolve_slug(raw_slug).await {
                                    if let Ok(Some((e, incoming))) = crate::store::hydrate(&ctx.store, &slug).await {
                                        return text(json!({
                                            "db": db, "slug": e.slug(), "label": e.label(), "markdown": e.to_markdown(),
                                            "incoming": if links {
                                                json!(incoming.iter().map(|l| json!({"rel": l.rel, "from": l.from})).collect::<Vec<_>>())
                                            } else { Value::Null }
                                        }));
                                    }
                                }
                            }
                        }
                        text(json!({"error": "not found", "slug": raw_slug, "searched": dbs}))
                    }
                }
                "graph" | "graphql" | "schema" | "schema_methods" => {
                    let (_db, ctx) = resolve_db_ctx(multi, fixed_db, arg_db)?;
                    handle(&ctx, "tools/call", params).await
                }
                other => anyhow::bail!("unknown or read-only-disallowed tool: {other}"),
            }
        }
        other => anyhow::bail!("unknown method: {other}"),
    }
}

pub async fn run(g: &Global) -> Result<i32> {
    let ctx = Ctx::open(g).await?;
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut out = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                reply(&mut out, json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":format!("{e}")}})).await?;
                continue;
            }
        };
        let id = req["id"].clone();
        let method = req["method"].as_str().unwrap_or("").to_string();
        // notifications carry no id and expect no reply
        let is_notification = id.is_null() && method.starts_with("notifications/");
        let result = handle(&ctx, &method, &req["params"]).await;
        if is_notification {
            continue;
        }
        let msg = match result {
            Ok(r) => json!({"jsonrpc":"2.0","id":id,"result":r}),
            Err(e) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":format!("{e}")}}),
        };
        reply(&mut out, msg).await?;
    }
    Ok(0)
}

async fn reply(out: &mut tokio::io::Stdout, v: Value) -> Result<()> {
    out.write_all(format!("{v}\n").as_bytes()).await?;
    out.flush().await?;
    Ok(())
}

fn text(v: impl serde::Serialize) -> Result<Value> {
    Ok(json!({"content":[{"type":"text","text": serde_json::to_string_pretty(&v)?}]}))
}

async fn handle(ctx: &Ctx, method: &str, params: &Value) -> Result<Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "brain", "version": crate::cli::VERSION},
            "instructions": format!(
                "A knowledge graph of {} classes. Prefer `crawl` for a question in words; \
`graph`/`graphql` when you already know the slug or the pattern. Slugs are always Class/id.",
                ctx.tbox.classes.len())
        })),
        "tools/list" => Ok(json!({"tools": tools()})),
        "ping" => Ok(json!({})),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let a = &params["arguments"];
            match name {
                "crawl" => {
                    let r = query::crawl::run(
                        &ctx.store, &ctx.tbox, &ctx.slot, Some(&ctx.chat), ctx.embedder.as_ref(),
                        a["question"].as_str().unwrap_or(""),
                        &query::crawl::CrawlOpts {
                            kind: a["kind"].as_str().map(|s| s.to_string()),
                            ..Default::default()
                        },
                    ).await?;
                    text(json!({
                        "answer": r.answer, "slugs": r.collected, "labels": r.labels,
                        "kind": r.kind, "mode": r.mode, "steps": r.steps.len(), "ms": r.ms
                    }))
                }
                "search" => {
                    let strategy = a["strategy"].as_str().and_then(query::search::Strategy::parse)
                        .unwrap_or(query::search::Strategy::Hybrid);
                    let r = query::search::run(&ctx.store, ctx.embedder.as_ref(),
                        a["query"].as_str().unwrap_or(""),
                        &query::search::SearchOpts {
                            limit: a["limit"].as_i64().unwrap_or(10), strategy, snippets: true,
                            ..Default::default()
                        }).await?;
                    text(r)
                }
                "think" => text(query::think::run(&ctx.store, ctx.embedder.as_ref(), &ctx.chat,
                    a["question"].as_str().unwrap_or(""), a["limit"].as_i64().unwrap_or(8)).await?),
                "ontology" => text(query::ontology::run(&ctx.store, &ctx.tbox, &ctx.chat,
                    a["question"].as_str().unwrap_or(""), None).await?),
                "graph" => text(query::graph::run(&ctx.store, &ctx.tbox, a["pattern"].as_str().unwrap_or("")).await?),
                "graphql" => text(query::graphql::run(&ctx.store, a["query"].as_str().unwrap_or("")).await?),
                "get_entity" => {
                    let slug = ctx.resolve_slug(a["slug"].as_str().unwrap_or("")).await?;
                    match crate::store::hydrate(&ctx.store, &slug).await? {
                        None => text(json!({"error": "not found"})),
                        Some((e, incoming)) => text(json!({
                            "slug": e.slug(), "label": e.label(), "markdown": e.to_markdown(),
                            "incoming": if a["links"].as_bool().unwrap_or(false) {
                                json!(incoming.iter().map(|l| json!({"rel": l.rel, "from": l.from})).collect::<Vec<_>>())
                            } else { Value::Null }
                        })),
                    }
                }
                "put_entity" => {
                    let payload = json!({"entities": [{
                        "slug": a["slug"], "components": a["components"], "relations": a["relations"]
                    }]});
                    if a["dry_run"].as_bool().unwrap_or(false) {
                        // Report the class shape rather than writing, so a caller
                        // can see what a valid entity of this class looks like.
                        let s = crate::slug::parse(a["slug"].as_str().unwrap_or(""))?;
                        let shape = ctx.tbox.class_fields(&s.cls);
                        return text(json!({"dry_run": true, "class": s.cls,
                            "components": shape.iter().map(|(alias,(comp,f))| json!({
                                "alias": alias, "component": comp,
                                "fields": f.keys().cloned().collect::<Vec<_>>()
                            })).collect::<Vec<_>>()}));
                    }
                    let n = crate::convert::write_entities_json(ctx, &payload).await?;
                    text(json!({"written": n}))
                }
                "delete_entity" => {
                    let slug = ctx.resolve_slug(a["slug"].as_str().unwrap_or("")).await?;
                    let gone = ctx.store.delete(&slug).await?;
                    let s = crate::slug::parse(&slug)?;
                    std::fs::remove_file(ctx.brain.db_root.join(&s.cls).join(format!("{}.md", s.id))).ok();
                    text(json!({"deleted": gone, "slug": slug}))
                }
                "schema" => match a["format"].as_str().unwrap_or("json") {
                    "turtle" => Ok(json!({"content":[{"type":"text","text": ctx.tbox.to_turtle()}]})),
                    "tsv" => Ok(json!({"content":[{"type":"text","text": ctx.tbox.to_tsv()}]})),
                    _ => text(json!({
                        "ontology": ctx.tbox.ontology,
                        "classes": ctx.tbox.classes.keys().collect::<Vec<_>>(),
                        "components": ctx.tbox.components.iter().map(|(k,v)| json!({
                            "name": k, "fields": v.fields.keys().collect::<Vec<_>>()})).collect::<Vec<_>>(),
                        "relations": ctx.tbox.relations.iter().map(|(k,v)| json!({
                            "name": k, "domain": v.domain, "range": v.range,
                            "cardinality": v.cardinality.as_str(),
                            "transitive": v.transitive, "symmetric": v.symmetric,
                            "inverseOf": v.inverse_of, "chain": v.chain})).collect::<Vec<_>>(),
                    })),
                },
                "validate" => {
                    let f = crate::index::validate(&ctx.brain, &ctx.tbox)?;
                    let errors_only = a["errors_only"].as_bool().unwrap_or(false);
                    text(json!({
                        "errors": f.iter().filter(|x| x.severity == crate::index::Severity::Error).count(),
                        "findings": f.iter()
                            .filter(|x| !errors_only || x.severity == crate::index::Severity::Error)
                            .take(500).map(|x| format!("{x}")).collect::<Vec<_>>()
                    }))
                }
                "schema_methods" => {
                    let classes: Vec<String> = match a["class"].as_str() {
                        Some(c) => vec![ctx.tbox.resolve_class(c).unwrap_or(c).to_string()],
                        None => ctx.tbox.classes.keys().cloned().collect(),
                    };
                    let mut out = Vec::new();
                    for cls in classes {
                        for (alias, comp, m) in crate::ecs::methods_of(ctx, &cls)? {
                            out.push(json!({ "class": cls, "alias": alias, "component": comp,
                                             "name": m["name"], "description": m["description"],
                                             "parameters": m["parameters"], "required": m["required"] }));
                        }
                    }
                    text(json!({ "methods": out }))
                }
                "method_invoke" => text(
                    crate::ecs::invoke(
                        ctx,
                        a["slug"].as_str().unwrap_or(""),
                        a["method"].as_str().unwrap_or(""),
                        a.get("params").cloned().unwrap_or(json!({})),
                    )
                    .await?,
                ),
                other => anyhow::bail!("unknown tool: {other}"),
            }
        }
        other => anyhow::bail!("unknown method: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_tools_are_read_only_and_carry_db_enum() {
        let dbs = vec!["scr".to_string(), "db2".to_string(), "hero".to_string()];
        let list = http_tools(&dbs, None);
        let arr = list.as_array().unwrap();
        let names: Vec<&str> = arr.iter().filter_map(|t| t["name"].as_str()).collect();
        for want in ["list_brains", "search", "ontology", "think", "crawl", "get_entity", "graph", "graphql", "schema"] {
            assert!(names.contains(&want), "missing read tool {want}");
        }
        for forbidden in ["put_entity", "delete_entity", "method_invoke"] {
            assert!(!names.contains(&forbidden), "HTTP MCP must not expose write tool {forbidden}");
        }
        let search = arr.iter().find(|t| t["name"] == "search").unwrap();
        assert_eq!(search["inputSchema"]["properties"]["db"]["enum"], json!(["scr", "db2", "hero", "all"]));

        let scoped = http_tools(&dbs, Some("db2"));
        let s_arr = scoped.as_array().unwrap();
        assert!(!s_arr.iter().any(|t| t["name"] == "list_brains"));
        let s_search = s_arr.iter().find(|t| t["name"] == "search").unwrap();
        assert!(s_search["inputSchema"]["properties"].get("db").is_none());
    }
}
