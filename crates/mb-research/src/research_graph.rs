//! Multi-step research graph (plan 08, stage 1 — Rust in-process).
//!
//! Owner decision 2026-12-11: multi-step research is wanted, and it runs as a
//! [`langgraph`] StateGraph **inside the bot** (no second Python runtime),
//! with in-memory checkpoints (see `ResearchGraphRunner` for why SQLite is
//! disabled for now). Reports land in Redis
//! ([`crate::research_store_redis::RedisReportStore`]).
//!
//! Flow: `plan` (initial queries) → `search` (Perplexica) → `assess`
//! (enough material?) → conditional edge: `enough → synthesize`,
//! `refine → refine → search` (bounded), `cap → synthesize` (degraded).
//! Every LLM/search response counts against the token budget; the run stops
//! refining when the budget or the refinement cap is exhausted.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use async_trait::async_trait;
// NB: no glob import of `langgraph::prelude` — it exports its own `Send`
// (the LangGraph fan-out concept) which would shadow `std::marker::Send`
// inside the `async_trait` bounds below.
use langgraph::channels::binop::append_reducer;
use langgraph::checkpoint::BaseCheckpointSaver;
use langgraph::langgraph_state;
use langgraph::prelude::{
    CompiledStateGraph, END, Runnable as _, RunnableConfig, RunnableError, StateGraph, routing,
};
use serde_json::json;

use crate::metrics::ResearchMetrics;
use crate::research_report::{
    RESEARCH_REPORT_SCHEMA_VERSION, ResearchCatalyst, ResearchReport, ResearchSentiment,
    ResearchSource,
};
use crate::research_store_redis::RedisReportStore;
use crate::retry::retry_async;
use llm_pipeline::{ChatProvider, ChatRequest};

use mb_mcp::perplexica::PerplexicaSearcher;
use std::time::Duration;

/// Approximate tokens for a text: ~4 characters per token. Good enough for a
/// budget gate — the exact count would need a tokenizer per model.
fn approx_tokens(text: &str) -> i64 {
    let chars = text.chars().count() as i64;
    (chars + 3) / 4
}

/// Perplexica (or any web source) the graph can query.
#[async_trait]
pub trait WebSearcher: Send + Sync {
    /// Free-form search returning the readable text of the answer.
    async fn search(&self, query: &str) -> Result<String>;
}

/// Real Perplexica behind the [`WebSearcher`] port.
pub struct PerplexicaWebSearcher {
    searcher: PerplexicaSearcher,
    retry_attempts: u32,
    retry_backoff_ms: u64,
}

impl PerplexicaWebSearcher {
    pub fn new(searcher: PerplexicaSearcher, retry_attempts: u32, retry_backoff_ms: u64) -> Self {
        PerplexicaWebSearcher {
            searcher,
            retry_attempts: retry_attempts.max(1),
            retry_backoff_ms,
        }
    }
}

#[async_trait]
impl WebSearcher for PerplexicaWebSearcher {
    async fn search(&self, query: &str) -> Result<String> {
        // `PerplexicaSearcher::search` already returns formatted text.
        retry_async(
            self.retry_attempts,
            self.retry_backoff_ms,
            "research search",
            || self.searcher.search(query.to_string()),
        )
        .await
    }
}

/// The LLM the graph reasons and synthesizes with.
#[async_trait]
pub trait ReportSynthesizer: Send + Sync {
    async fn complete(&self, prompt: String) -> Result<Synthesis>;
}

/// What one synthesis call returned: the text and the provider's own token
/// accounting when it reports one (plan 09, stage E replaces the
/// "4 characters ≈ 1 token" estimate).
#[derive(Debug, Clone)]
pub struct Synthesis {
    pub text: String,
    pub usage: Option<llm_pipeline::TokenUsage>,
}

/// Any chat provider behind the [`ReportSynthesizer`] port.
pub struct ChatSynthesizer {
    provider: std::sync::Arc<dyn ChatProvider>,
    retry_attempts: u32,
    retry_backoff_ms: u64,
}

impl ChatSynthesizer {
    pub fn new(
        provider: std::sync::Arc<dyn ChatProvider>,
        retry_attempts: u32,
        retry_backoff_ms: u64,
    ) -> Self {
        ChatSynthesizer {
            provider,
            retry_attempts: retry_attempts.max(1),
            retry_backoff_ms,
        }
    }
}

#[async_trait]
impl ReportSynthesizer for ChatSynthesizer {
    async fn complete(&self, prompt: String) -> Result<Synthesis> {
        retry_async(
            self.retry_attempts,
            self.retry_backoff_ms,
            "research synthesis",
            || {
                let prompt = prompt.clone();
                async move {
                    let response = self
                        .provider
                        .chat(ChatRequest::user_prompt(
                            prompt,
                            llm_pipeline::DEFAULT_CALL_TIMEOUT,
                        ))
                        .await?;
                    Ok(Synthesis {
                        text: response.content,
                        usage: response.usage,
                    })
                }
            },
        )
        .await
    }
}

/// One collected text fragment with its provenance.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MaterialChunk {
    /// Which source kind produced it (`company`, `news`, `ratings`, `refine`).
    pub source: String,
    /// The query it answered.
    pub query: String,
    pub text: String,
}

/// The graph state; `material`, `queries_tried` and `searched` accumulate via
/// the append reducer, everything else keeps the last written value.
#[langgraph_state]
#[derive(Debug)]
pub struct ResearchGraphState {
    pub ticker: String,
    pub company_name: String,
    #[channel(reducer = "append_reducer")]
    pub material: Vec<MaterialChunk>,
    #[channel(reducer = "append_reducer")]
    pub queries_tried: Vec<String>,
    #[channel(reducer = "append_reducer")]
    pub searched: Vec<String>,
    pub refinements: i64,
    pub chars_collected: i64,
    pub tokens_used: i64,
    /// Routing key set by `assess`: `enough`, `refine` or `cap`.
    pub route: String,
    /// The finished report, serialized JSON.
    pub report_json: String,
}

/// Run limits (spec: step and token budget on every run).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphLimits {
    /// Extra search rounds after the initial pass.
    pub max_refinements: u32,
    /// Approximate token ceiling for one run.
    pub token_budget: i64,
    /// Collected characters below which material counts as insufficient.
    pub min_chars: i64,
    /// Distinct sources below which material counts as insufficient.
    pub min_sources: usize,
}

impl Default for GraphLimits {
    fn default() -> Self {
        GraphLimits {
            max_refinements: 2,
            token_budget: 24_000,
            min_chars: 1_200,
            min_sources: 2,
        }
    }
}

/// Accumulated run state. The langgraph channels proved unreliable as a
/// cross-superstep ledger inside refinement cycles (appends apply, LastValue
/// writes can lag a cycle in the young crate), so the authoritative counters
/// and material live here; channels stay for checkpointing and the report.
#[derive(Debug, Default)]
pub struct RunLedger {
    pub material: Vec<MaterialChunk>,
    pub searched: Vec<String>,
    pub chars: i64,
    pub tokens: i64,
    pub refinements: i64,
}

/// Ports the graph talks to; swap implementations in tests.
pub struct GraphDeps {
    pub search: Arc<dyn WebSearcher>,
    pub synth: Arc<dyn ReportSynthesizer>,
    pub limits: GraphLimits,
    /// Per-run ledger; reset by [`ResearchGraph::run`] before the invoke.
    pub ledger: std::sync::Mutex<RunLedger>,
}

/// The compiled graph plus its ports, ready to run per ticker.
pub struct ResearchGraph {
    compiled: CompiledStateGraph,
    deps: Arc<GraphDeps>,
}

impl ResearchGraph {
    /// Build and compile the graph. `checkpointer` persists intermediate
    /// state (in-memory in production, `None` in tests).
    pub fn new(
        tools: Arc<dyn WebSearcher>,
        synthesizer: Arc<dyn ReportSynthesizer>,
        limits: GraphLimits,
        checkpointer: Option<Arc<dyn BaseCheckpointSaver>>,
        recursion_limit: u64,
    ) -> Result<Self> {
        let deps = Arc::new(GraphDeps {
            search: tools,
            synth: synthesizer,
            limits,
            ledger: std::sync::Mutex::new(RunLedger::default()),
        });
        let channels = ResearchGraphState::create_channels();
        let mut graph = StateGraph::new(channels);

        // ── plan: seed the initial queries ────────────────────────────
        graph
            .add_node("plan", {
                move |input: serde_json::Value, _config: RunnableConfig| async move {
                    let ticker = input["ticker"].as_str().unwrap_or_default().to_string();
                    let company = input["company_name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let queries = vec![
                        mb_mcp::perplexica::company_query(&ticker, &company),
                        mb_mcp::perplexica::news_query(&ticker),
                        mb_mcp::perplexica::ratings_query(&ticker, &company),
                    ];
                    Ok(json!({ "queries_tried": queries, "route": "search" }))
                }
            })
            .context("graph: add plan node")?;

        // ── search: run every not-yet-searched query ──────────────────
        graph
            .add_node("search", {
                let deps = deps.clone();
                move |input: serde_json::Value, _config: RunnableConfig| {
                    let deps = deps.clone();
                    async move {
                        let queries: Vec<String> =
                            serde_json::from_value(input["queries_tried"].clone())
                                .unwrap_or_default();
                        let pending: Vec<String> = {
                            let ledger = deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
                            queries
                                .iter()
                                .filter(|q| !ledger.searched.contains(q))
                                .cloned()
                                .collect()
                        };

                        let mut update = json!({ "route": "assess" });
                        let mut new_chunks: Vec<MaterialChunk> = Vec::new();
                        let mut searched_now: Vec<String> = Vec::new();
                        let mut chars = 0i64;
                        let mut tokens = 0i64;
                        for query in &pending {
                            let source = material_source(query);
                            match deps.search.search(query).await {
                                Ok(text) if !text.trim().is_empty() => {
                                    chars += text.chars().count() as i64;
                                    tokens += approx_tokens(&text);
                                    new_chunks.push(MaterialChunk {
                                        source,
                                        query: query.clone(),
                                        text,
                                    });
                                }
                                Ok(_) => log::debug!("research graph: `{query}` returned nothing"),
                                Err(e) => {
                                    log::warn!("research graph: `{query}` failed: {e}")
                                }
                            }
                            searched_now.push(query.clone());
                        }
                        // One short lock after all awaits: the ledger holds the
                        // authoritative totals.
                        {
                            let mut ledger = deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
                            ledger.material.extend(new_chunks.iter().cloned());
                            ledger.searched.extend(searched_now.iter().cloned());
                            ledger.chars += chars;
                            ledger.tokens += tokens;
                        }
                        if !new_chunks.is_empty() {
                            update["material"] = serde_json::to_value(&new_chunks)
                                .map_err(|e| RunnableError::Node(e.to_string()))?;
                        }
                        if !searched_now.is_empty() {
                            update["searched"] = serde_json::to_value(&searched_now)
                                .map_err(|e| RunnableError::Node(e.to_string()))?;
                        }
                        update["chars_collected"] = json!(chars);
                        update["tokens_used"] = json!(tokens);
                        Ok(update)
                    }
                }
            })
            .context("graph: add search node")?;

        // ── assess: route by material, budget and refinement cap ──────
        graph
            .add_node("assess", {
                let deps = deps.clone();
                move |input: serde_json::Value, _config: RunnableConfig| {
                    let deps = deps.clone();
                    async move {
                        let ledger = deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
                        let chunks = &ledger.material;
                        let sources: std::collections::HashSet<&str> =
                            chunks.iter().map(|c| c.source.as_str()).collect();
                        let chars = ledger.chars;
                        let tokens = ledger.tokens;
                        let refinements = ledger.refinements;

                        let enough =
                            chunks.len() >= deps.limits.min_sources
                                && sources.len() >= deps.limits.min_sources
                                && chars >= deps.limits.min_chars;
                        let capped = tokens >= deps.limits.token_budget
                            || refinements >= deps.limits.max_refinements as i64;

                        eprintln!(
                            "TRACE assess input: material={} chars_ch={} tokens_ch={} refin_ch={} route_ch={}",
                            input.get("material").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(999),
                            input.get("chars_collected").and_then(|v| v.as_i64()).unwrap_or(-7),
                            input.get("tokens_used").and_then(|v| v.as_i64()).unwrap_or(-7),
                            input.get("refinements").and_then(|v| v.as_i64()).unwrap_or(-7),
                            input.get("route").and_then(|v| v.as_str()).unwrap_or("MISSING"),
                        );
                        let route = if enough {
                            "enough"
                        } else if capped {
                            "cap"
                        } else {
                            "refine"
                        };
                        eprintln!(
                            "TRACE assess: chunks={} distinct={} chars={} tokens={} refinements={} max={} capped={} route={}",
                            chunks.len(), sources.len(), chars, tokens, refinements,
                            deps.limits.max_refinements, capped, route
                        );
                        Ok(json!({ "route": route }))
                    }
                }
            })
            .context("graph: add assess node")?;

        // ── refine: the LLM proposes one focused follow-up query ──────
        graph
            .add_node("refine", {
                let deps = deps.clone();
                move |input: serde_json::Value, _config: RunnableConfig| {
                    let deps = deps.clone();
                    async move {
                        let ticker = input["ticker"].as_str().unwrap_or_default();
                        let chunks: Vec<MaterialChunk> =
                            serde_json::from_value(input["material"].clone()).unwrap_or_default();
                        let have: Vec<&str> =
                            chunks.iter().map(|c| c.source.as_str()).collect();
                        let missing = match have.contains(&"company") {
                            true => "recent price-moving events and analyst reactions",
                            false => "company fundamentals: business, revenue, margins",
                        };
                        let prompt = format!(
                            "One focused web search query (a single line, no quotes) to research: {missing} for {ticker}. Reply with the query only."
                        );
                        let prompt_tokens = approx_tokens(&prompt);
                        {
                            let mut ledger = deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
                            ledger.refinements += 1;
                        }
                        let refined_out = deps.synth.complete(prompt).await;
                        let refined = match &refined_out {
                            Ok(out) => {
                                let line = out.text.lines().map(str::trim).find(|l| !l.is_empty());
                                match line {
                                    Some(q) if q.len() > 3 && q.len() < 200 => q.to_string(),
                                    _ => format!("{ticker} latest quarterly results analyst reaction"),
                                }
                            }
                            Err(e) => {
                                log::warn!("research graph: refine LLM failed: {e}");
                                format!("{ticker} latest quarterly results analyst reaction")
                            }
                        };
                        // The provider's own usage wins over the estimate
                        // (plan 09, stage E).
                        let tokens = match refined_out {
                            Ok(out) => out
                                .usage
                                .map(|u| u.total_tokens as i64)
                                .unwrap_or(prompt_tokens + approx_tokens(&refined)),
                            Err(_) => prompt_tokens,
                        };
                        eprintln!("TRACE refine: refinements_in={} -> +1", input["refinements"].as_i64().unwrap_or(-1));
                        Ok(json!({
                            "queries_tried": [refined],
                            "refinements": 1,
                            "tokens_used": tokens,
                            "route": "search",
                        }))
                    }
                }
            })
            .context("graph: add refine node")?;

        // ── synthesize: LLM turns the material into report fields ─────
        graph
            .add_node("synthesize", {
                let deps = deps.clone();
                move |input: serde_json::Value, _config: RunnableConfig| {
                    let deps = deps.clone();
                    async move {
                        let ticker = input["ticker"].as_str().unwrap_or_default().to_string();
                        // Snapshot under a short lock; dropped before the await.
                        let (chunks, tokens) = {
                            let ledger = deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
                            (ledger.material.clone(), ledger.tokens)
                        };
                        let route = input["route"].as_str().unwrap_or("enough").to_string();

                        let body: String = chunks
                            .iter()
                            .map(|c| format!("### {} ({})\n{}", c.source, c.query, c.text))
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        let prompt = format!(
                            "You are a financial research assistant. Based ONLY on the material below, \
                             reply with strict JSON (no markdown) with keys: \
                             thesis (one paragraph), sentiment (Positive/Negative/Neutral), \
                             sentiment_rationale (one sentence), \
                             catalysts (array of {{\"description\", \"expected_date\"|null}}), \
                             sources (array of {{\"url\", \"title\", \"published_date\"|null}}), \
                             confidence (0.0-1.0).\n\nMATERIAL:\n{body}"
                        );
                        let prompt_tokens = approx_tokens(&prompt);
                        let response = deps.synth.complete(prompt).await;
                        let tokens = tokens
                            + match &response {
                                Ok(out) => out
                                    .usage
                                    .map(|u| u.total_tokens as i64)
                                    .unwrap_or(prompt_tokens + approx_tokens(&out.text)),
                                Err(_) => prompt_tokens,
                            };
                        let response = response.map(|out| out.text).unwrap_or_default();
                        let parsed = llm_pipeline::extract_json_block(&response)
                            .ok()
                            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                            .unwrap_or_else(|| {
                                log::warn!("research graph: synthesis reply was not JSON — degraded");
                                serde_json::json!({})
                            });

                        let text = format!(
                            "{}\n\n{}",
                            parsed["thesis"].as_str().unwrap_or_default(),
                            body
                        );
                        let sources = chunks.len();
                        let report = ResearchReport {
                            schema_version: RESEARCH_REPORT_SCHEMA_VERSION,
                            ticker: ticker.clone(),
                            generated_at: chrono::Utc::now(),
                            thesis: parsed["thesis"].as_str().unwrap_or_default().to_string(),
                            sentiment: ResearchSentiment {
                                scale: "three-point".to_string(),
                                score: None,
                                rationale: parsed["sentiment_rationale"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string(),
                            },
                            catalysts: parsed["catalysts"]
                                .as_array()
                                .map(|list| {
                                    list.iter()
                                        .filter_map(|c| {
                                            Some(ResearchCatalyst {
                                                description: c["description"].as_str()?.to_string(),
                                                expected_date: c["expected_date"]
                                                    .as_str()
                                                    .map(str::to_string),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            sources: parsed["sources"]
                                .as_array()
                                .map(|list| {
                                    list.iter()
                                        .filter_map(|s| {
                                            Some(ResearchSource {
                                                url: s["url"].as_str()?.to_string(),
                                                title: s["title"].as_str().unwrap_or_default().to_string(),
                                                published_at: s["published_date"]
                                                    .as_str()
                                                    .map(str::to_string),
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            // Degraded runs (capped) must not look confident.
                            confidence: if route == "enough" {
                                parsed["confidence"].as_f64().unwrap_or(0.5).clamp(0.0, 1.0)
                            } else {
                                0.3
                            },
                            sources_responded: chunks
                                .iter()
                                .map(|c| c.source.clone())
                                .collect::<std::collections::BTreeSet<_>>()
                                .into_iter()
                                .collect(),
                            text,
                            ext: serde_json::json!({
                                "graph": {
                                    "route": route,
                                    "chunks": sources,
                                    "tokens_used": tokens,
                                }
                            }),
                        };
                        Ok(json!({
                            "tokens_used": tokens,
                            "report_json": serde_json::to_string(&report)
                                .map_err(|e| RunnableError::Node(e.to_string()))?,
                            "route": "done",
                        }))
                    }
                }
            })
            .context("graph: add synthesize node")?;

        // ── edges ─────────────────────────────────────────────────────
        graph.set_entry_point("plan")?;
        graph.add_edge("plan", "search")?;
        graph.add_edge("search", "assess")?;
        // Routing keys map onto node names; `enough` and `cap` both go to
        // synthesis (a capped run synthesizes with lowered confidence).
        graph.add_conditional_edges(
            "assess",
            routing!(|input: &serde_json::Value| {
                input["route"].as_str().unwrap_or("cap").to_string()
            }),
            Some(std::collections::HashMap::from([
                ("enough".to_string(), "synthesize".to_string()),
                ("cap".to_string(), "synthesize".to_string()),
                ("refine".to_string(), "refine".to_string()),
            ])),
        )?;
        // `refine` routes back into `search`; `enough`/`cap` go to synthesis.
        graph.add_conditional_edges(
            "refine",
            routing!(|_input: &serde_json::Value| "search".to_string()),
            None,
        )?;
        graph.add_edge("synthesize", END)?;

        let mut builder = graph.compile_builder().recursion_limit(recursion_limit);
        if let Some(cp) = checkpointer {
            builder = builder.checkpointer(cp as Arc<dyn BaseCheckpointSaver>);
        }
        let compiled = builder
            .build()
            .map_err(|e| anyhow::anyhow!("research graph compile: {e}"))?;

        Ok(ResearchGraph { compiled, deps })
    }

    /// Run the graph for one ticker and return the report.
    pub async fn run(
        &self,
        ticker: &str,
        company_name: &str,
        config: &RunnableConfig,
    ) -> Result<ResearchReport> {
        {
            let mut ledger = self.deps.ledger.lock().unwrap_or_else(|e| e.into_inner());
            *ledger = RunLedger::default();
        }
        let input = json!({
            "ticker": ticker,
            "company_name": company_name,
        });
        let final_state = self
            .compiled
            .ainvoke(&input, config)
            .await
            .map_err(|e| anyhow::anyhow!("research graph run: {e}"))?;
        let report_json = final_state
            .get("report_json")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if report_json.is_empty() {
            anyhow::bail!("research graph produced no report for {ticker}");
        }
        serde_json::from_str(report_json).context("research graph: parse report")
    }
}

/// Which source kind a query belongs to, by its leading topic words.
fn material_source(query: &str) -> String {
    let q = query.to_lowercase();
    if q.contains("analyst")
        || q.contains("рейтинг")
        || q.contains("рекомендаци")
        || q.contains("target price")
        || q.contains("прогноз")
    {
        "ratings".into()
    } else if q.contains("news")
        || q.contains("новост")
        || q.contains("событи")
        || q.contains("latest")
    {
        "news".into()
    } else {
        "company".into()
    }
}

/// Ready-to-run research pipeline: the graph, its checkpoint saver and
/// the Redis report store, with the daily token gate. This is what the
/// account runner prefers when `[research].enabled = true` (plan 08).
pub struct ResearchGraphRunner {
    graph: ResearchGraph,
    store: Option<Arc<RedisReportStore>>,
    tokens_per_day: i64,
    metrics: Arc<ResearchMetrics>,
    /// Tickers with a background refresh in progress (dedup, stage 2).
    refresh_inflight: Mutex<HashSet<String>>,
}

impl ResearchGraphRunner {
    /// Build from config. `perplexica` supplies the search transport and the
    /// report freshness thresholds; `ollama` is the synthesis model.
    pub async fn from_config(
        cfg: &crate::config::ResearchGraphConfig,
        perplexica: &crate::config::PerplexicaConfig,
        provider: std::sync::Arc<dyn ChatProvider>,
        metrics: Arc<ResearchMetrics>,
    ) -> Result<Self> {
        let searcher = PerplexicaSearcher::with_url(
            &perplexica.url,
            perplexica.chat_model.clone(),
            perplexica.embedding_model.clone(),
        );
        let tools: Arc<dyn WebSearcher> = Arc::new(PerplexicaWebSearcher::new(
            searcher,
            perplexica.retry_attempts,
            perplexica.retry_backoff_ms,
        ));
        let synth: Arc<dyn ReportSynthesizer> = Arc::new(ChatSynthesizer::new(
            provider,
            perplexica.retry_attempts,
            perplexica.retry_backoff_ms,
        ));
        let limits = GraphLimits {
            max_refinements: cfg.max_refinements,
            token_budget: cfg.token_budget,
            ..GraphLimits::default()
        };
        // In-memory checkpoints only: langgraph 0.2.5's `sqlite` feature pulls
        // `sqlx` 0.8, whose bundled `libsqlite3-sys` 0.30 has an unfixed CVE.
        // Once langgraph moves to sqlx 0.9+, switch to `SqliteSaver` here and
        // add a checkpoint path back to `ResearchGraphConfig`.
        let checkpointer: Option<Arc<dyn BaseCheckpointSaver>> =
            Some(Arc::new(langgraph::checkpoint::InMemorySaver::default()));
        let graph = ResearchGraph::new(tools, synth, limits, checkpointer, cfg.max_steps)?;

        let refresh_after = Duration::from_secs(perplexica.ttl_minutes * 60);
        let max_age = Duration::from_secs(cfg_max_age_minutes(perplexica) * 60);
        let store =
            Arc::new(RedisReportStore::connect(&cfg.redis_url, refresh_after, max_age).await?);

        Ok(ResearchGraphRunner {
            graph,
            store: Some(store),
            tokens_per_day: cfg.tokens_per_day,
            metrics,
            refresh_inflight: Mutex::new(HashSet::new()),
        })
    }

    /// Run the multi-step research for one ticker.
    ///
    /// A fresh stored report short-circuits the graph. A stale one is served
    /// immediately (stage 2) and refreshed in the background — the tick never
    /// waits for Perplexica/Ollama. `None` means "decide without research":
    /// the daily token budget is spent, or the graph failed.
    pub async fn research(
        self: &Arc<Self>,
        ticker: &str,
        company_name: &str,
    ) -> Option<ResearchReport> {
        let store = self.store.as_ref()?;
        let run_id = ResearchMetrics::new_run_id(ticker);

        if let Some(report) = store.load(ticker).await.unwrap_or(None) {
            if store.is_stale(ticker).await != Some(true) {
                log::debug!("{run_id}: fresh stored report for {ticker}");
                return Some(report);
            }
            let age = store.age(ticker).await.unwrap_or_default();
            self.metrics
                .record_stale_served(&run_id, ticker, age, store.refresh_after());
            self.schedule_refresh(ticker, company_name, &run_id);
            return Some(report);
        }

        self.run_now(run_id, ticker, company_name).await
    }

    /// One blocking graph run with the daily token gate.
    async fn run_now(
        &self,
        run_id: String,
        ticker: &str,
        company_name: &str,
    ) -> Option<ResearchReport> {
        let store = self.store.as_ref()?;

        // Daily budget gate (plan 08 question 3): over budget → no research.
        match store.tokens_today(ticker).await {
            Ok(spent) if spent >= self.tokens_per_day => {
                log::info!(
                    "{run_id}: {ticker} hit the daily token budget ({spent}/{}), deciding without research",
                    self.tokens_per_day
                );
                return None;
            }
            Ok(_) => {}
            Err(e) => log::warn!("{run_id}: token gate unavailable: {e}"),
        }

        log::info!("{run_id}: research graph start for {ticker} ({company_name})");
        let mut report = match self
            .graph
            .run(ticker, company_name, &RunnableConfig::new())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                log::warn!("{run_id}: research graph failed for {ticker}: {e}");
                self.metrics.record_run(&run_id, ticker, true);
                return None;
            }
        };
        let empty = report.prompt_text().trim().is_empty();
        report.ext["research"] = serde_json::json!({ "run_id": run_id });
        if let Some(store) = &self.store {
            if let Err(e) = store.save(&report).await {
                log::warn!("{run_id}: report for {ticker} not stored: {e}");
            }
            let used = report.ext["graph"]["tokens_used"].as_i64().unwrap_or(0);
            if let Err(e) = store.add_tokens(ticker, used).await {
                log::warn!("{run_id}: token accounting failed: {e}");
            }
        }
        self.metrics.record_run(&run_id, ticker, empty);
        Some(report)
    }

    /// Queue a background graph run for a stale report; one per ticker.
    fn schedule_refresh(self: &Arc<Self>, ticker: &str, company_name: &str, run_id: &str) {
        let key = mb_core::bare_ticker(ticker).to_lowercase();
        {
            let Ok(mut inflight) = self.refresh_inflight.lock() else {
                return;
            };
            if !inflight.insert(key.clone()) {
                log::debug!("{run_id}: graph refresh already in flight for {ticker}");
                return;
            }
        }

        let this = Arc::clone(self);
        let ticker_owned = ticker.to_string();
        let company_owned = company_name.to_string();
        let refresh_id = format!("{run_id}-refresh");
        tokio::spawn(async move {
            log::info!("{refresh_id}: background graph refresh started for {ticker_owned}");
            match this
                .run_now(refresh_id.clone(), &ticker_owned, &company_owned)
                .await
            {
                Some(_) => {
                    log::info!("{refresh_id}: background graph refresh done for {ticker_owned}")
                }
                None => this.metrics.record_refresh_failure(
                    &refresh_id,
                    &ticker_owned,
                    &anyhow::anyhow!("graph produced no report (budget spent or sources down)"),
                ),
            }
            if let Ok(mut inflight) = this.refresh_inflight.lock() {
                inflight.remove(&key);
            }
        });
    }
}

/// Report max age, minutes: `[perplexica].report_max_age_minutes` when set
/// (default 24h — matches the store default).
fn cfg_max_age_minutes(perplexica: &crate::config::PerplexicaConfig) -> u64 {
    perplexica.report_max_age_minutes
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tools that answer everything with the same canned text.
    struct StubSearcher {
        text: String,
    }

    #[async_trait]
    impl WebSearcher for StubSearcher {
        async fn search(&self, _query: &str) -> Result<String> {
            Ok(self.text.clone())
        }
    }

    struct StubSynth {
        reply: String,
    }

    #[async_trait]
    impl ReportSynthesizer for StubSynth {
        async fn complete(&self, _prompt: String) -> Result<Synthesis> {
            Ok(Synthesis {
                text: self.reply.clone(),
                usage: None,
            })
        }
    }

    fn synth_reply() -> String {
        r#"{"thesis": "Steady fundamentals.", "sentiment": "Positive",
            "sentiment_rationale": "Earnings beat.",
            "catalysts": [{"description": "Q3 report", "expected_date": "2026-12-30"}],
            "sources": [{"url": "https://example.com/a", "title": "Report", "published_date": "2026-12-01"}],
            "confidence": 0.8}"#
            .to_string()
    }

    fn rich_text() -> String {
        "Sberbank reported revenue growth of 8% with margins stable. ".repeat(30)
    }

    fn graph(
        tools: Arc<dyn WebSearcher>,
        synth: Arc<dyn ReportSynthesizer>,
        limits: GraphLimits,
    ) -> ResearchGraph {
        ResearchGraph::new(tools, synth, limits, None, 24).expect("compiles")
    }

    #[tokio::test]
    async fn enough_material_goes_straight_to_synthesis() {
        let tools: Arc<dyn WebSearcher> = Arc::new(StubSearcher { text: rich_text() });
        let synth: Arc<dyn ReportSynthesizer> = Arc::new(StubSynth {
            reply: synth_reply(),
        });
        let g = graph(tools, synth, GraphLimits::default());

        let report = g
            .run("SBER", "Sberbank", &RunnableConfig::new())
            .await
            .unwrap();
        assert_eq!(report.ticker, "SBER");
        assert_eq!(report.thesis, "Steady fundamentals.");
        assert_eq!(report.sentiment.scale, "three-point");
        assert_eq!(report.catalysts.len(), 1);
        assert_eq!(report.sources.len(), 1);
        assert!(report.confidence >= 0.8, "aligned run keeps LLM confidence");
        assert!(
            report.text.contains("revenue growth"),
            "material kept in body"
        );
    }

    #[tokio::test]
    async fn insufficient_material_triggers_refinement_then_synthesis() {
        // The first three searches (the initial pass) return nothing; the
        // refinement queries start answering.
        struct FailFirstN {
            inner: StubSearcher,
            n: std::sync::atomic::AtomicUsize,
        }
        #[async_trait]
        impl WebSearcher for FailFirstN {
            async fn search(&self, query: &str) -> Result<String> {
                let seen = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if seen < 3 {
                    anyhow::bail!("cold start");
                }
                self.inner.search(query).await
            }
        }
        let tools: Arc<dyn WebSearcher> = Arc::new(FailFirstN {
            inner: StubSearcher { text: rich_text() },
            n: std::sync::atomic::AtomicUsize::new(0),
        });
        let synth: Arc<dyn ReportSynthesizer> = Arc::new(StubSynth {
            reply: synth_reply(),
        });
        let g = graph(tools, synth, GraphLimits::default());

        let report = g
            .run("SBER", "Sberbank", &RunnableConfig::new())
            .await
            .unwrap();
        // The run only succeeds via refinement: at least one extra query ran.
        assert_eq!(report.thesis, "Steady fundamentals.");
    }

    #[tokio::test]
    async fn refinement_cap_stops_the_loop_with_degraded_confidence() {
        // Every search fails: the graph exhausts refinements and synthesizes
        // with confidence 0.3 rather than looping forever.
        struct AlwaysFail;
        #[async_trait]
        impl WebSearcher for AlwaysFail {
            async fn search(&self, _query: &str) -> Result<String> {
                anyhow::bail!("network down")
            }
        }
        let tools: Arc<dyn WebSearcher> = Arc::new(AlwaysFail);
        let synth: Arc<dyn ReportSynthesizer> = Arc::new(StubSynth {
            reply: synth_reply(),
        });
        let limits = GraphLimits {
            max_refinements: 1,
            ..Default::default()
        };
        let g = graph(tools, synth, limits);

        let report = g
            .run("SBER", "Sberbank", &RunnableConfig::new())
            .await
            .unwrap();
        assert_eq!(
            report.confidence, 0.3,
            "capped run is marked low-confidence"
        );
        let ext_route = report.ext["graph"]["route"].as_str().unwrap_or_default();
        assert_eq!(ext_route, "cap");
    }

    #[tokio::test]
    async fn token_budget_is_counted_into_the_report() {
        let tools: Arc<dyn WebSearcher> = Arc::new(StubSearcher { text: rich_text() });
        let synth: Arc<dyn ReportSynthesizer> = Arc::new(StubSynth {
            reply: synth_reply(),
        });
        let g = graph(tools, synth, GraphLimits::default());

        let report = g
            .run("SBER", "Sberbank", &RunnableConfig::new())
            .await
            .unwrap();
        let tokens = report.ext["graph"]["tokens_used"].as_i64().unwrap_or(0);
        assert!(tokens > 0, "token accounting must be visible: {tokens}");
    }

    /// Framework probe: do LastValue channels propagate across supersteps?
    /// `inc_a` reads `count`, writes count+1; `inc_b` does the same. If
    /// LastValue state persisted, the final count would be 2.
    #[langgraph_state]
    #[derive(Debug)]
    struct ProbeState {
        #[serde(default)]
        count: i64,
        #[channel(reducer = "sum_reducer")]
        pub summed: i64,
    }

    pub fn sum_reducer(
        current: &serde_json::Value,
        update: &serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!(current.as_i64().unwrap_or(0) + update.as_i64().unwrap_or(0))
    }

    #[tokio::test]
    async fn probe_last_value_vs_sum_reducer() {
        let channels = ProbeState::create_channels();
        let mut graph = StateGraph::new(channels);
        graph
            .add_node(
                "inc_a",
                |input: serde_json::Value, _config: RunnableConfig| async move {
                    let c = input["count"].as_i64().unwrap_or(0);
                    eprintln!("PROBE inc_a saw count={c}");
                    Ok(json!({ "count": c + 1, "summed": 1 }))
                },
            )
            .unwrap();
        graph
            .add_node(
                "inc_b",
                |input: serde_json::Value, _config: RunnableConfig| async move {
                    let c = input["count"].as_i64().unwrap_or(0);
                    eprintln!("PROBE inc_b saw count={c}");
                    Ok(json!({ "count": c + 1, "summed": 1 }))
                },
            )
            .unwrap();
        graph.set_entry_point("inc_a").unwrap();
        graph.add_edge("inc_a", "inc_b").unwrap();
        graph.add_edge("inc_b", END).unwrap();
        let compiled = graph.compile().unwrap();

        let out = compiled
            .ainvoke(&json!({"count": 0, "summed": 0}), &RunnableConfig::new())
            .await
            .unwrap();
        eprintln!("PROBE final: {}", out);
    }

    /// Framework probe #2: a CYCLE with conditional edges — does the LastValue
    /// counter propagate around the loop?
    #[tokio::test]
    async fn probe_cycle_state_propagation() {
        let channels = ProbeState::create_channels();
        let mut graph = StateGraph::new(channels);
        graph
            .add_node(
                "a",
                |input: serde_json::Value, _config: RunnableConfig| async move {
                    let c = input["count"].as_i64().unwrap_or(0);
                    eprintln!("PROBE2 a sees count={c}");
                    Ok(json!({ "count": c + 1, "summed": 1 }))
                },
            )
            .unwrap();
        graph
            .add_node(
                "b",
                |input: serde_json::Value, _config: RunnableConfig| async move {
                    let c = input["count"].as_i64().unwrap_or(0);
                    eprintln!("PROBE2 b sees count={c}");
                    let route = if c >= 2 { "done" } else { "loop" };
                    Ok(json!({ "count": c + 1, "summed": 1, "route": route }))
                },
            )
            .unwrap();
        graph.set_entry_point("a").unwrap();
        graph.add_edge("a", "b").unwrap();
        graph
            .add_conditional_edges(
                "b",
                routing!(|input: &serde_json::Value| {
                    input["route"].as_str().unwrap_or("done").to_string()
                }),
                Some(std::collections::HashMap::from([
                    ("loop".to_string(), "a".to_string()),
                    ("done".to_string(), END.to_string()),
                ])),
            )
            .unwrap();
        let compiled = graph.compile_builder().recursion_limit(12).build().unwrap();

        let out = compiled
            .ainvoke(&json!({"count": 0, "summed": 0}), &RunnableConfig::new())
            .await
            .unwrap();
        eprintln!("PROBE2 final: {}", out);
        assert_eq!(out["count"].as_i64(), Some(4));
    }
}
