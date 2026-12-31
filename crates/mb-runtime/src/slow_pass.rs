//! Slow pass (plan 09, stage B): news, sentiment, fundamentals and research on
//! their own schedule, concurrent per instrument, writing one
//! [`SignalSnapshot`] per ticker into a [`SignalStore`].
//!
//! The fast tick never waits for this pass: it reads the snapshot and decides
//! without it when the snapshot is missing or older than `signal_max_age`.
//! Only the `ai` strategy consumes AI inputs at all — for every other strategy
//! the pass is a no-op, so no LLM or Perplexica call is made on their behalf.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use mb_analysis::{
    FundamentalDataService, NewsAnalyzer, NewsItem, NewsSentiment, NewsSentimentAnalyzer,
};
use mb_config::{AccountConfig, InstrumentConfig};
use mb_research::{SignalSnapshot, SignalStore};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::account_runner::{AiInputs, ai_inputs_for};

/// Everything the slow pass needs. All `Arc`s, so a slow-pass task can run on
/// its own tokio task without borrowing the main loop.
#[derive(Clone)]
pub struct SlowServices {
    pub news_analyzer: Arc<NewsAnalyzer>,
    /// Fallback sentiment (Ollama LLM), also used when FinBERT is not requested
    /// for the account or failed to initialize.
    pub news_sentiment: Arc<dyn NewsSentimentAnalyzer>,
    /// FinBERT sentiment, present only when some account opted in.
    pub finbert_sentiment: Option<Arc<dyn NewsSentimentAnalyzer>>,
    pub fundamental_data: Arc<FundamentalDataService>,
    /// Legacy Perplexica agent, present when some account opted in.
    pub research: Option<Arc<mb_decision::agent::ResearchAgent>>,
    /// Plan-08 research graph, preferred over `research` when set.
    pub graph_researcher: Option<Arc<mb_research::research_graph::ResearchGraphRunner>>,
    pub signal_store: Arc<dyn SignalStore>,
}

/// Compute and store one snapshot per enabled instrument that reads AI inputs.
///
/// Instruments are processed concurrently, bounded by `concurrency` — one
/// instrument's slow LLM/Perplexica call does not delay the next instrument.
/// Tasks are joined before returning, so the caller's in-flight flag clears
/// only when the whole pass is done.
pub async fn run_slow_pass(
    account: &AccountConfig,
    svc: &SlowServices,
    concurrency: usize,
) -> Result<()> {
    if !account.strategy.strategy.uses_ai_inputs() {
        return Ok(());
    }
    let aid = account.account_id.as_deref().unwrap_or("").to_string();
    let semaphore = Arc::new(Semaphore::new(concurrency.max(1)));
    let mut tasks: JoinSet<()> = JoinSet::new();

    for instrument in account.instruments.iter().filter(|i| i.enabled) {
        let ai = ai_inputs_for(account, instrument);
        if !ai.news && !ai.fundamentals && !ai.research {
            continue;
        }
        let account = account.clone();
        let instrument = instrument.clone();
        let svc = svc.clone();
        let semaphore = semaphore.clone();
        let aid = aid.clone();
        tasks.spawn(async move {
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return;
            };
            if let Err(e) = compute_one(&account, &instrument, ai, &svc).await {
                log::warn!("[{aid}] [{}] slow pass failed: {e:#}", instrument.ticker);
            }
        });
    }

    while let Some(joined) = tasks.join_next().await {
        if let Err(e) = joined {
            log::error!("[{aid}] slow pass task failed: {e}");
        }
    }
    Ok(())
}

async fn compute_one(
    account: &AccountConfig,
    instrument: &InstrumentConfig,
    ai: AiInputs,
    svc: &SlowServices,
) -> Result<()> {
    let ticker = &instrument.ticker;
    let news = if ai.news {
        get_news_for_instrument(
            instrument,
            svc.news_analyzer.as_ref(),
            sentiment_for(account, svc),
        )
        .await
    } else {
        None
    };
    let fundamentals = if ai.fundamentals {
        svc.fundamental_data
            .get_fundamental_data(ticker, &instrument.name)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let research = if !ai.research {
        None
    } else {
        match &svc.graph_researcher {
            Some(runner) => runner.research(ticker, &instrument.name).await,
            None => match &svc.research {
                Some(research) => research.research(ticker, &instrument.name).await,
                None => None,
            },
        }
    };
    let snapshot = SignalSnapshot {
        ticker: ticker.clone(),
        computed_at: Utc::now(),
        news,
        fundamentals,
        research,
    };
    svc.signal_store.save(&snapshot).await?;
    log::info!(
        "[{}] [{}] slow pass snapshot stored (news {}, fundamentals {}, research {})",
        account.account_id.as_deref().unwrap_or(""),
        ticker,
        snapshot.news.is_some(),
        snapshot.fundamentals.is_some(),
        snapshot.research.is_some()
    );
    Ok(())
}

/// Per-account sentiment: FinBERT only where the account asked for it, the LLM
/// fallback everywhere else (and when FinBERT failed to initialize). This used
/// to be a global flag taken from the first account.
fn sentiment_for<'s>(
    account: &AccountConfig,
    svc: &'s SlowServices,
) -> &'s dyn NewsSentimentAnalyzer {
    let wants_finbert = account
        .strategy
        .parameters
        .ai_config
        .as_ref()
        .is_some_and(|c| c.use_finbert);
    if wants_finbert && let Some(finbert) = &svc.finbert_sentiment {
        return finbert.as_ref();
    }
    svc.news_sentiment.as_ref()
}

/// RSS headlines plus (when there are headlines) sentiment analysis for one
/// instrument.
pub(crate) async fn get_news_for_instrument(
    instrument: &InstrumentConfig,
    analyzer: &NewsAnalyzer,
    news_sentiment: &dyn NewsSentimentAnalyzer,
) -> Option<NewsSentiment> {
    if !instrument.analysis_config.check_news {
        return None;
    }
    let base = analyzer
        .analyze(&instrument.ticker, &instrument.name)
        .await
        .ok()?;
    if base.articles_count == 0 {
        return Some(base);
    }
    let items: Vec<NewsItem> = base
        .articles
        .iter()
        .take(5)
        .map(|a| NewsItem {
            title: a.title.clone(),
            content: a.content.clone(),
            source: a.source.clone(),
            url: a.url.clone(),
        })
        .collect();

    match news_sentiment
        .analyze_news_batch(&instrument.ticker, &instrument.name, &items)
        .await
    {
        Ok(enh) => Some(NewsSentiment {
            ticker: instrument.ticker.clone(),
            overall_sentiment: enh.overall_sentiment,
            sentiment_score: enh.sentiment_score,
            articles_count: base.articles_count,
            articles: base.articles,
            key_events: enh.key_events,
        }),
        Err(e) => {
            log::warn!("News sentiment error: {}", e);
            Some(base)
        }
    }
}

/// Snapshot age check shared by the tick and readiness: `None` when older than
/// `max_age` or stamped in the future.
pub(crate) fn fresh_snapshot(
    snapshot: &SignalSnapshot,
    max_age: Duration,
) -> Option<&SignalSnapshot> {
    let age = snapshot.age(Utc::now())?;
    (age <= max_age).then_some(snapshot)
}
