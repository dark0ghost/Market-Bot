use anyhow::{Result, anyhow};
use futures::future::join_all;
use quick_xml::Reader;
use quick_xml::events::Event;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// A cached feed result: the parsed articles, or the failure — so a down feed
/// is retried after [`FAILED_FEED_TTL`], not on every instrument's every tick.
#[derive(Clone)]
struct CachedFeed {
    fetched_at: Instant,
    result: CachedFeedResult,
}

#[derive(Clone)]
enum CachedFeedResult {
    Ok(Vec<NewsArticle>),
    Failed,
}

impl CachedFeed {
    /// How long the entry may be reused. A success keeps the usual TTL; a
    /// failure is retried sooner (plan 09, stage B).
    fn ttl(&self) -> Duration {
        match &self.result {
            CachedFeedResult::Ok(_) => FEED_TTL,
            CachedFeedResult::Failed => FAILED_FEED_TTL,
        }
    }

    fn is_fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.fetched_at) < self.ttl()
    }

    fn articles(&self) -> Result<Vec<NewsArticle>> {
        match &self.result {
            CachedFeedResult::Ok(articles) => Ok(articles.clone()),
            CachedFeedResult::Failed => Err(anyhow!("fetch failed recently (cached)")),
        }
    }
}

/// How long a parsed RSS feed is reused before it is fetched again. The
/// pipeline analyses every instrument on every tick, so without this each
/// instrument re-downloads all nine feeds.
const FEED_TTL: Duration = Duration::from_secs(300);
/// A failed feed is retried sooner than a successful one is refreshed: an
/// outage must not be remembered for the full five minutes.
const FAILED_FEED_TTL: Duration = Duration::from_secs(60);

/// News search result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsArticle {
    pub title: String,
    pub content: String,
    pub source: String,
    pub url: String,
    pub published_at: Option<String>,
    pub sentiment: Option<Sentiment>,
}

/// News sentiment
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Sentiment {
    Positive,
    Negative,
    Neutral,
}

impl Sentiment {
    /// Convert to numeric value
    pub const fn to_score(&self) -> f64 {
        match self {
            Sentiment::Positive => 1.0,
            Sentiment::Negative => -1.0,
            Sentiment::Neutral => 0.0,
        }
    }

    /// Convert from numeric value
    pub const fn from_score(score: f64) -> Self {
        if score > 0.2 {
            Sentiment::Positive
        } else if score < -0.2 {
            Sentiment::Negative
        } else {
            Sentiment::Neutral
        }
    }
}

impl std::fmt::Display for Sentiment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Sentiment::Positive => write!(f, "Positive"),
            Sentiment::Negative => write!(f, "Negative"),
            Sentiment::Neutral => write!(f, "Neutral"),
        }
    }
}

/// Aggregated news sentiment by instrument
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsSentiment {
    pub ticker: String,
    pub overall_sentiment: Sentiment,
    pub sentiment_score: f64, // from -1.0 to 1.0
    pub articles_count: usize,
    pub articles: Vec<NewsArticle>,
    pub key_events: Vec<String>,
}

/// An RSS feed source with a stable name and URL.
#[derive(Debug, Clone)]
pub struct RssFeed {
    pub name: String,
    pub url: String,
}

/// Discoverable RSS feeds. Names match the ones used in the training
/// data-collection config (`training/data_collection/config.yaml`).
fn known_feeds() -> Vec<RssFeed> {
    vec![
        RssFeed {
            name: "interfax".to_string(),
            url: "https://www.interfax.ru/rss.asp".to_string(),
        },
        RssFeed {
            name: "cbr_news".to_string(),
            url: "https://www.cbr.ru/rss/RssNews".to_string(),
        },
        RssFeed {
            name: "vedomosti_finance".to_string(),
            url: "https://www.vedomosti.ru/rss/rubric/finance".to_string(),
        },
        RssFeed {
            name: "tass".to_string(),
            url: "https://tass.ru/rss/v2.xml".to_string(),
        },
        RssFeed {
            name: "prime".to_string(),
            url: "https://1prime.ru/export/rss2/index.xml".to_string(),
        },
        RssFeed {
            name: "banki".to_string(),
            url: "https://www.banki.ru/xml/news.rss".to_string(),
        },
        RssFeed {
            name: "smartlab".to_string(),
            url: "https://smart-lab.ru/exchange/rss/".to_string(),
        },
        RssFeed {
            name: "finmarket".to_string(),
            url: "https://www.finmarket.ru/rss/".to_string(),
        },
        RssFeed {
            name: "rbc".to_string(),
            url: "https://www.rbc.ru/rss/".to_string(),
        },
    ]
}

/// Resolve feed URLs from configured source names.
fn resolve_feeds(sources: &[String]) -> Vec<RssFeed> {
    let known = known_feeds();
    sources
        .iter()
        .filter_map(|name| {
            known.iter().find(|f| &f.name == name).cloned().or_else(|| {
                log::warn!("Unknown news source '{}' - ignoring", name);
                None
            })
        })
        .collect()
}

/// News analysis service. Pulls headlines from RSS feeds and filters them
/// by the instrument's ticker/company name.
/// Raw RSS body fetcher (plan 09, stage D): the network call sits behind
/// this trait; parsing (`parse_rss`) and the sentiment computation stay pure
/// functions over the body.
#[async_trait::async_trait]
pub trait RssFetcher: Send + Sync {
    async fn fetch(&self, url: &str) -> Result<String>;
}

/// The production fetcher: reqwest with a 10 s timeout.
pub struct HttpRssFetcher {
    client: Client,
}

impl HttpRssFetcher {
    pub fn new(client: Client) -> Self {
        HttpRssFetcher { client }
    }
}

#[async_trait::async_trait]
impl RssFetcher for HttpRssFetcher {
    async fn fetch(&self, url: &str) -> Result<String> {
        let body = self.client.get(url).send().await?.error_for_status()?;
        Ok(body.text().await?)
    }
}

pub struct NewsAnalyzer {
    fetcher: std::sync::Arc<dyn RssFetcher>,
    feeds: Vec<RssFeed>,
    /// feed name → (fetched at, parsed articles). Failures are not cached: a
    /// feed that was down is retried on the next tick.
    feed_cache: Mutex<HashMap<String, CachedFeed>>,
}

impl NewsAnalyzer {
    pub fn new(sources: Vec<String>) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("AI-Trading-Bot/1.0")
            .build()
            .unwrap_or_default();

        NewsAnalyzer {
            fetcher: std::sync::Arc::new(HttpRssFetcher::new(client)),
            feeds: resolve_feeds(&sources),
            feed_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Inject the raw-body fetcher (plan 09, stage D): the network sits
    /// behind the trait, so tests serve canned RSS and the parse/sentiment
    /// path runs without a socket.
    pub fn with_fetcher(fetcher: std::sync::Arc<dyn RssFetcher>, sources: Vec<String>) -> Self {
        NewsAnalyzer {
            fetcher,
            feeds: resolve_feeds(&sources),
            feed_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Analyze news by instrument
    pub async fn analyze(&self, ticker: &str, company_name: &str) -> Result<NewsSentiment> {
        // Feeds are fetched concurrently (plan 09, stage B): one slow feed must
        // not stretch the wall clock by the sum of the others' timeouts.
        let fetched = join_all(self.feeds.iter().map(|feed| self.fetch_feed(feed))).await;

        let mut articles = Vec::new();
        for (feed, feed_articles) in self.feeds.iter().zip(fetched) {
            let feed_articles = match feed_articles {
                Ok(articles) => articles,
                Err(e) => {
                    log::warn!("RSS fetch failed for {}: {}", feed.name, e);
                    continue;
                }
            };
            // Keep only items that mention the instrument.
            articles.extend(
                feed_articles
                    .into_iter()
                    .filter(|a| matches_instrument(&a.title, ticker, company_name)),
            );
        }

        // Sentiment analysis
        let sentiment_score = self.calculate_sentiment_score(&articles).await?;
        let overall_sentiment = self.score_to_sentiment(sentiment_score);
        let key_events = self.extract_key_events(&articles).await?;

        Ok(NewsSentiment {
            ticker: ticker.to_string(),
            overall_sentiment,
            sentiment_score,
            articles_count: articles.len(),
            articles,
            key_events,
        })
    }

    /// Parsed articles for one feed, from cache when fresh.
    ///
    /// The cache is keyed by feed name and shared across instruments: headlines
    /// are the same for every ticker, only the instrument filter below differs.
    /// A failed fetch is also cached (with a shorter TTL, plan 09, stage B): a
    /// down feed is not re-attempted by every instrument on every tick.
    async fn fetch_feed(&self, feed: &RssFeed) -> Result<Vec<NewsArticle>> {
        let now = Instant::now();
        if let Some(entry) = self.feed_cache.lock().await.get(&feed.name)
            && entry.is_fresh(now)
        {
            return entry.articles();
        }

        let fetched = self.try_fetch(feed).await;
        self.feed_cache.lock().await.insert(
            feed.name.clone(),
            CachedFeed {
                fetched_at: Instant::now(),
                result: match &fetched {
                    Ok(articles) => CachedFeedResult::Ok(articles.clone()),
                    Err(_) => CachedFeedResult::Failed,
                },
            },
        );
        fetched
    }

    /// The actual network fetch of one feed, through the injected fetcher.
    async fn try_fetch(&self, feed: &RssFeed) -> Result<Vec<NewsArticle>> {
        let text = self.fetcher.fetch(&feed.url).await?;
        Ok(parse_rss(&text, &feed.name))
    }

    /// Calculate overall sentiment score
    async fn calculate_sentiment_score(&self, articles: &[NewsArticle]) -> Result<f64> {
        if articles.is_empty() {
            return Ok(0.0);
        }

        let total_score: f64 = articles
            .iter()
            .map(|article| article.sentiment.as_ref().map_or(0.0, Sentiment::to_score))
            .sum();

        Ok(total_score / articles.len() as f64)
    }

    /// Convert score to Sentiment
    fn score_to_sentiment(&self, score: f64) -> Sentiment {
        Sentiment::from_score(score)
    }

    /// Extract key events from news - delegates to the shared `key_events` module
    /// (was duplicated here and in `finbert.rs`).
    async fn extract_key_events(&self, articles: &[NewsArticle]) -> Result<Vec<String>> {
        let combined = articles
            .iter()
            .map(|a| a.title.clone())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(crate::key_events::extract_key_events(&combined))
    }
}

/// True when `title` mentions the ticker or the company name (case-insensitive).
fn matches_instrument(title: &str, ticker: &str, company_name: &str) -> bool {
    let lower = title.to_lowercase();
    let ticker_l = ticker.to_lowercase();
    let name_l = company_name.to_lowercase();
    // Ticker match must be on a word/abbreviation boundary to avoid false
    // positives on short tickers like "T".
    let ticker_hit = ticker_l.len() >= 2
        && lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == ticker_l);
    let name_hit = !name_l.is_empty() && lower.contains(&name_l);
    ticker_hit || name_hit
}

/// Minimal RSS 2.0 parser: extracts title/link/pubDate/description from
/// every `<item>` (also tolerates Atom `<entry>`).
fn parse_rss(xml: &str, source: &str) -> Vec<NewsArticle> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut articles = Vec::new();

    // Current item being accumulated.
    let mut in_item = false;
    let mut in_entry = false;
    let mut cur = NewsArticle {
        title: String::new(),
        content: String::new(),
        source: source.to_string(),
        url: String::new(),
        published_at: None,
        sentiment: None,
    };
    // Active element name inside an item.
    let mut element: Option<String> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "item" {
                    in_item = true;
                } else if name == "entry" {
                    in_entry = true;
                } else if in_item || in_entry {
                    element = Some(name);
                }
            }
            Ok(Event::Text(t)) => {
                if element.is_some() {
                    let text = t.xml10_content().unwrap_or_default().to_string();
                    match element.as_deref() {
                        Some("title") => cur.title.push_str(&text),
                        Some("link") => {
                            // RSS `<link>url</link>` carries the URL as text.
                            if cur.url.is_empty() && !text.is_empty() {
                                cur.url = text;
                            }
                        }
                        Some("description") | Some("summary") => cur.content.push_str(&text),
                        Some("pubDate") | Some("published") | Some("updated")
                            if cur.published_at.is_none() =>
                        {
                            cur.published_at = Some(text);
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "item" || name == "entry" {
                    if !cur.title.is_empty() {
                        articles.push(std::mem::replace(
                            &mut cur,
                            NewsArticle {
                                title: String::new(),
                                content: String::new(),
                                source: source.to_string(),
                                url: String::new(),
                                published_at: None,
                                sentiment: None,
                            },
                        ));
                    }
                    in_item = false;
                    in_entry = false;
                    element = None;
                } else if in_item || in_entry {
                    element = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                log::debug!("RSS parse error in {}: {}", source, e);
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    // Set url from link if present; otherwise fall back to a placeholder.
    for a in &mut articles {
        if a.url.is_empty() {
            a.url = "#".to_string();
        }
    }
    articles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_sentiment_conversion() {
        let analyzer = NewsAnalyzer::new(vec![]);

        assert_eq!(analyzer.score_to_sentiment(0.5), Sentiment::Positive);
        assert_eq!(analyzer.score_to_sentiment(-0.5), Sentiment::Negative);
        assert_eq!(analyzer.score_to_sentiment(0.0), Sentiment::Neutral);
    }

    #[test]
    fn test_sentiment_to_score() {
        assert_eq!(Sentiment::Positive.to_score(), 1.0);
        assert_eq!(Sentiment::Negative.to_score(), -1.0);
        assert_eq!(Sentiment::Neutral.to_score(), 0.0);
    }

    #[test]
    fn test_sentiment_from_score() {
        assert_eq!(Sentiment::from_score(0.5), Sentiment::Positive);
        assert_eq!(Sentiment::from_score(-0.5), Sentiment::Negative);
        assert_eq!(Sentiment::from_score(0.0), Sentiment::Neutral);
        assert_eq!(Sentiment::from_score(0.2), Sentiment::Neutral);
        assert_eq!(Sentiment::from_score(-0.2), Sentiment::Neutral);
        assert_eq!(Sentiment::from_score(0.21), Sentiment::Positive);
        assert_eq!(Sentiment::from_score(-0.21), Sentiment::Negative);
    }

    #[test]
    fn test_sentiment_roundtrip() {
        // Check that from_score(to_score(x)) == x
        assert_eq!(
            Sentiment::from_score(Sentiment::Positive.to_score()),
            Sentiment::Positive
        );
        assert_eq!(
            Sentiment::from_score(Sentiment::Negative.to_score()),
            Sentiment::Negative
        );
        assert_eq!(
            Sentiment::from_score(Sentiment::Neutral.to_score()),
            Sentiment::Neutral
        );
    }

    #[test]
    fn test_sentiment_display() {
        assert_eq!(format!("{}", Sentiment::Positive), "Positive");
        assert_eq!(format!("{}", Sentiment::Negative), "Negative");
        assert_eq!(format!("{}", Sentiment::Neutral), "Neutral");
    }

    /// The injected fetcher serves canned RSS: the analyze path runs end to
    /// end without a socket (plan 09, stage D).
    #[tokio::test]
    async fn the_injected_fetcher_feeds_the_analysis_without_a_socket() {
        struct Canned(&'static str);
        #[async_trait::async_trait]
        impl RssFetcher for Canned {
            async fn fetch(&self, _url: &str) -> Result<String> {
                Ok(self.0.to_string())
            }
        }

        let xml = r#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <item>
    <title>Сбербанк reports record profit</title>
    <link>https://example.com/1</link>
    <description>Strong quarterly results beat guidance.</description>
  </item>
</channel></rss>"#;
        // A source name whose feed URL the stub answers (the URL is ignored).
        let analyzer = NewsAnalyzer::with_fetcher(
            std::sync::Arc::new(Canned(xml)),
            vec!["interfax".to_string()],
        );
        let news = analyzer.analyze("SBER", "Сбербанк").await.unwrap();
        assert_eq!(
            news.articles_count, 1,
            "the canned item reached the pipeline"
        );
        assert!(news.articles[0].title.contains("Сбербанк"));
    }

    #[test]
    fn test_parse_rss_extracts_items() {
        let xml = r#"<?xml version="1.0"?>
<rss version="2.0">
  <channel>
    <item>
      <title>Sberbank reports record profit</title>
      <link>https://example.com/1</link>
      <pubDate>Tue, 01 Oct 2026 10:00:00 GMT</pubDate>
      <description>Strong quarterly results.</description>
    </item>
    <item>
      <title>Another headline</title>
      <link>https://example.com/2</link>
    </item>
  </channel>
</rss>"#;

        let articles = parse_rss(xml, "test");
        assert_eq!(articles.len(), 2);
        assert_eq!(articles[0].title, "Sberbank reports record profit");
        assert_eq!(articles[0].url, "https://example.com/1");
        assert_eq!(
            articles[0].published_at.as_deref(),
            Some("Tue, 01 Oct 2026 10:00:00 GMT")
        );
        assert_eq!(articles[0].source, "test");
        assert_eq!(articles[1].url, "https://example.com/2");
    }

    #[test]
    fn test_parse_rss_skips_empty_items() {
        let xml = r#"<rss><channel><item></item></channel></rss>"#;
        let articles = parse_rss(xml, "test");
        assert!(articles.is_empty());
    }

    #[test]
    fn test_matches_instrument_ticker() {
        assert!(matches_instrument(
            "Sberbank shares rise today",
            "SBER",
            "Sberbank"
        ));
        assert!(matches_instrument(
            "Рост акций Сбербанка",
            "SBER",
            "Сбербанк"
        ));
        // Word-boundary on short ticker to avoid false positives.
        assert!(!matches_instrument(
            "The market is open",
            "T",
            "T-Technologies"
        ));
        assert!(matches_instrument(
            "T-Technologies dividend news",
            "T",
            "T-Technologies"
        ));
        // Company name match.
        assert!(matches_instrument(
            "Gazprom expands pipeline",
            "GAZP",
            "Gazprom"
        ));
        assert!(!matches_instrument("Oil prices fall", "SBER", "Sberbank"));
    }

    #[tokio::test]
    async fn feed_cache_serves_a_fresh_second_call_without_network() {
        // An unreachable URL proves the second call never left the process: it
        // would fail instead of returning the seeded articles.
        let analyzer = NewsAnalyzer::new(vec![]);
        let feed = RssFeed {
            name: "test".to_string(),
            url: "http://127.0.0.1:1/never".to_string(),
        };
        let seeded = vec![NewsArticle {
            title: "seeded headline".to_string(),
            content: String::new(),
            source: "test".to_string(),
            url: "#".to_string(),
            published_at: None,
            sentiment: None,
        }];
        analyzer.feed_cache.lock().await.insert(
            "test".to_string(),
            CachedFeed {
                fetched_at: Instant::now(),
                result: CachedFeedResult::Ok(seeded),
            },
        );

        let articles = analyzer.fetch_feed(&feed).await.expect("from cache");
        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].title, "seeded headline");
    }

    #[tokio::test]
    async fn feed_cache_entry_expires() {
        let analyzer = NewsAnalyzer::new(vec![]);
        let feed = RssFeed {
            name: "test".to_string(),
            url: "http://127.0.0.1:1/never".to_string(),
        };
        // An entry stamped older than the TTL must be refetched — and this URL
        // cannot be fetched, so the call has to fail rather than serve it.
        let stale = Instant::now()
            .checked_sub(FEED_TTL + Duration::from_secs(1))
            .expect("system uptime");
        analyzer.feed_cache.lock().await.insert(
            "test".to_string(),
            CachedFeed {
                fetched_at: stale,
                result: CachedFeedResult::Ok(vec![]),
            },
        );
        assert!(analyzer.fetch_feed(&feed).await.is_err());
    }

    #[tokio::test]
    async fn a_failed_feed_is_negatively_cached_between_ticks() {
        let analyzer = NewsAnalyzer::new(vec![]);
        let feed = RssFeed {
            name: "test".to_string(),
            url: "http://127.0.0.1:1/never".to_string(),
        };
        // First call hits the network and fails; the failure must be recorded.
        let first = analyzer.fetch_feed(&feed).await;
        assert!(first.is_err());
        let cached = analyzer.feed_cache.lock().await.get("test").cloned();
        let cached = cached.expect("failure must be cached");
        assert!(matches!(cached.result, CachedFeedResult::Failed));
        assert!(cached.is_fresh(Instant::now()));
        // A second call within FAILED_FEED_TTL is served from the cache.
        let second = analyzer
            .fetch_feed(&feed)
            .await
            .expect_err("cached failure");
        assert!(second.to_string().contains("cached"), "{second}");

        // The negative entry expires much sooner than a successful one.
        let old = Instant::now()
            .checked_sub(FAILED_FEED_TTL + Duration::from_secs(1))
            .expect("system uptime");
        let stale = CachedFeed {
            fetched_at: old,
            result: CachedFeedResult::Failed,
        };
        assert!(!stale.is_fresh(Instant::now()));
        assert!(FEED_TTL > FAILED_FEED_TTL);
    }
}
