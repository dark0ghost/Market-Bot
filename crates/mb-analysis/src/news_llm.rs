use super::news::Sentiment;
use anyhow::Result;
use async_trait::async_trait;
use llm_pipeline::{ChatProvider, ChatRequest};
use std::sync::Arc;

/// Trait abstracting news sentiment analysis (Ollama or FinBERT).
#[async_trait]
pub trait NewsSentimentAnalyzer: Send + Sync {
    async fn analyze_news_batch(
        &self,
        ticker: &str,
        company_name: &str,
        news_items: &[NewsItem],
    ) -> Result<BatchSentimentResult>;

    /// Model identity stored with every persisted sentiment score (plan 09,
    /// stage C): which model produced a label must be readable later.
    fn model_info(&self) -> (&str, &str) {
        ("unknown", "0")
    }
}

/// Service for LLM news analysis
pub struct NewsLlmService {
    llm_provider: Arc<dyn ChatProvider>,
    model_name: String,
    call_timeout: std::time::Duration,
}

impl NewsLlmService {
    pub fn new(llm_provider: Arc<dyn ChatProvider>, model_name: impl Into<String>) -> Self {
        NewsLlmService {
            llm_provider,
            model_name: model_name.into(),
            call_timeout: llm_pipeline::DEFAULT_CALL_TIMEOUT,
        }
    }

    /// Per-request wall-clock budget from the config (plan 09, stage E).
    pub fn with_call_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// One chat call with the thinking blocks stripped before parsing.
    async fn complete(&self, prompt: String) -> Result<String> {
        let response = self
            .llm_provider
            .chat(ChatRequest::user_prompt(prompt, self.call_timeout))
            .await?;
        Ok(llm_pipeline::strip_think_blocks(&response.content))
    }

    /// Analyze news sentiment
    pub async fn analyze_sentiment(
        &self,
        title: &str,
        content: &str,
    ) -> Result<NewsSentimentResult> {
        let prompt = self.build_sentiment_prompt(title, content);

        let content = self.complete(prompt).await?;
        let result = self.parse_sentiment_response(&content)?;

        Ok(result)
    }

    /// Analyze a batch of news for an instrument
    pub async fn analyze_news_batch(
        &self,
        ticker: &str,
        company_name: &str,
        news_items: &[NewsItem],
    ) -> Result<BatchSentimentResult> {
        let prompt = self.build_batch_prompt(ticker, company_name, news_items);

        let content = self.complete(prompt).await?;
        let result = self.parse_batch_response(&content)?;

        Ok(result)
    }

    /// Build prompt for analyzing a single news item
    fn build_sentiment_prompt(&self, title: &str, content: &str) -> String {
        format!(
            r#"You are a financial analyst. Analyze the news and determine its sentiment for investors.

Title: {}
Content: {}

Rate the sentiment on a scale from -1.0 to 1.0:
- -1.0 = extremely negative for the company's stock
- 0.0 = neutral
- 1.0 = extremely positive for the company's stock

Also extract key events from the news.

Respond in JSON format:
{{
    "sentiment_score": number from -1.0 to 1.0,
    "sentiment": "Positive" | "Negative" | "Neutral",
    "key_events": ["event 1", "event 2"],
    "confidence": number from 0.0 to 1.0,
    "explanation": "brief explanation"
}}"#,
            title, content
        )
    }

    /// Build prompt for analyzing a batch of news items
    fn build_batch_prompt(
        &self,
        ticker: &str,
        company_name: &str,
        news_items: &[NewsItem],
    ) -> String {
        let mut news_text = String::new();
        for (i, item) in news_items.iter().enumerate() {
            news_text.push_str(&format!("{}. [{}] {}\n", i + 1, item.source, item.title));
        }

        format!(
            r#"You are a professional trading analyst. Analyze the news background for company {} (ticker: {}).

Latest news:
{}

Tasks:
1. Determine the overall news sentiment for the company's stock
2. Identify key events that may affect the stock price
3. Assess the degree of news impact on investment attractiveness

Respond in JSON format:
{{
    "overall_sentiment": "Positive" | "Negative" | "Neutral",
    "sentiment_score": number from -1.0 to 1.0,
    "key_events": ["event 1", "event 2"],
    "risks": ["risk 1", "risk 2"],
    "opportunities": ["opportunity 1", "opportunity 2"],
    "summary": "brief summary of the news background",
    "confidence": number from 0.0 to 1.0
}}"#,
            company_name, ticker, news_text
        )
    }

    /// Parse response for a single news item
    fn parse_sentiment_response(&self, content: &str) -> Result<NewsSentimentResult> {
        let parsed = parse_json_reply(content)?;

        let sentiment = parsed["sentiment"]
            .as_str()
            .map(sentiment_from_label)
            .unwrap_or(Sentiment::Neutral);

        let score = parsed["sentiment_score"].as_f64().unwrap_or(0.0);
        let confidence = parsed["confidence"].as_f64().unwrap_or(0.5);
        let explanation = parsed["explanation"].as_str().unwrap_or("").to_string();

        let key_events = parsed["key_events"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        Ok(NewsSentimentResult {
            sentiment,
            sentiment_score: score,
            confidence,
            key_events,
            explanation,
        })
    }

    /// Parse response for a batch of news items
    fn parse_batch_response(&self, content: &str) -> Result<BatchSentimentResult> {
        let parsed = parse_json_reply(content)?;

        let overall_sentiment = parsed["overall_sentiment"]
            .as_str()
            .map(sentiment_from_label)
            .unwrap_or(Sentiment::Neutral);

        let score = parsed["sentiment_score"].as_f64().unwrap_or(0.0);
        let confidence = parsed["confidence"].as_f64().unwrap_or(0.5);
        let summary = parsed["summary"].as_str().unwrap_or("").to_string();

        let key_events = parsed["key_events"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let risks = parsed["risks"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let opportunities = parsed["opportunities"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        Ok(BatchSentimentResult {
            overall_sentiment,
            sentiment_score: score,
            confidence,
            key_events,
            risks,
            opportunities,
            summary,
        })
    }
}

#[async_trait]
impl NewsSentimentAnalyzer for NewsLlmService {
    async fn analyze_news_batch(
        &self,
        ticker: &str,
        company_name: &str,
        news_items: &[NewsItem],
    ) -> Result<BatchSentimentResult> {
        self.analyze_news_batch(ticker, company_name, news_items)
            .await
    }

    fn model_info(&self) -> (&str, &str) {
        ("ollama", &self.model_name)
    }
}

/// The gateway-off stand-in (plan 09, stage E): answers with an error, which
/// the news pipeline already tolerates by falling back to the base analysis.
/// Decisions go rule-based and research stays off when the transport is not
/// built at all.
pub struct DisabledSentiment;

#[async_trait]
impl NewsSentimentAnalyzer for DisabledSentiment {
    async fn analyze_news_batch(
        &self,
        _ticker: &str,
        _company_name: &str,
        _items: &[NewsItem],
    ) -> Result<BatchSentimentResult> {
        Err(anyhow::anyhow!("LLM gateway is disabled"))
    }
}

/// Parse a JSON object out of an LLM reply, or `Err` when there is none.
///
/// A junk reply used to degrade to an all-defaults object, which is
/// indistinguishable from a genuine "Neutral / 0.0 / confidence 0.5" verdict —
/// the callers then fed a fake neutral signal into the decision. Failing here
/// lets each caller decide (the batch path keeps neutral on `Err`).
fn parse_json_reply(content: &str) -> Result<serde_json::Value> {
    let json = llm_pipeline::extract_json_block(content)
        .map_err(|e| anyhow::anyhow!("LLM sentiment reply has no JSON block ({e}): {content:?}"))?;
    let parsed: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| anyhow::anyhow!("LLM sentiment reply is not valid JSON: {e}"))?;
    if !parsed.is_object() {
        return Err(anyhow::anyhow!(
            "LLM sentiment reply is not a JSON object: {:?}",
            parsed
        ));
    }
    Ok(parsed)
}

/// Map a sentiment label to [`Sentiment`], case-insensitively.
///
/// The prompt asks for "Positive"/"Negative"/"Neutral" but models emit
/// "POSITIVE", "positive" and "bullish" alike; an exact match sent everything
/// but the canonical spelling to Neutral.
fn sentiment_from_label(label: &str) -> Sentiment {
    match label.trim().to_lowercase().as_str() {
        "positive" | "bullish" => Sentiment::Positive,
        "negative" | "bearish" => Sentiment::Negative,
        _ => Sentiment::Neutral,
    }
}

/// Result of analyzing a single news item
#[derive(Debug, Clone)]
pub struct NewsSentimentResult {
    pub sentiment: Sentiment,
    pub sentiment_score: f64,
    pub confidence: f64,
    pub key_events: Vec<String>,
    pub explanation: String,
}

/// Result of analyzing a batch of news items
#[derive(Debug, Clone)]
pub struct BatchSentimentResult {
    pub overall_sentiment: Sentiment,
    pub sentiment_score: f64,
    pub confidence: f64,
    pub key_events: Vec<String>,
    pub risks: Vec<String>,
    pub opportunities: Vec<String>,
    pub summary: String,
}

/// News item for analysis
#[derive(Debug, Clone)]
pub struct NewsItem {
    pub title: String,
    pub content: String,
    pub source: String,
    pub url: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm_pipeline::OllamaProvider;

    fn service() -> NewsLlmService {
        NewsLlmService::new(
            std::sync::Arc::new(OllamaProvider::new(
                "test-model".to_string(),
                "http://localhost".to_string(),
                11434,
            )),
            "test-model",
        )
    }

    #[test]
    fn parses_a_well_formed_sentiment_reply() {
        let json = r#"{"sentiment":"Positive","sentiment_score":0.6,"confidence":0.8,
            "explanation":"strong earnings","key_events":["earnings beat"]}"#;
        let r = service().parse_sentiment_response(json).unwrap();
        assert_eq!(r.sentiment, Sentiment::Positive);
        assert_eq!(r.sentiment_score, 0.6);
        assert_eq!(r.confidence, 0.8);
        assert_eq!(r.key_events, vec!["earnings beat"]);
    }

    #[test]
    fn tolerates_extra_fields_around_the_json() {
        let reply = format!(
            "Sure, here's my analysis:\n```json\n{}\n```\nLet me know if you need more.",
            r#"{"sentiment":"Negative","sentiment_score":-0.4,"confidence":0.7,"explanation":"lawsuit"}"#
        );
        let r = service().parse_sentiment_response(&reply).unwrap();
        assert_eq!(r.sentiment, Sentiment::Negative);
        assert_eq!(r.explanation, "lawsuit");
    }

    #[test]
    fn errors_when_reply_has_no_json() {
        // A junk reply used to come back as a neutral verdict, indistinguishable
        // from a real "no signal" assessment.
        assert!(
            service()
                .parse_sentiment_response("I cannot analyze that.")
                .is_err()
        );
    }

    #[test]
    fn errors_on_truncated_json() {
        assert!(
            service()
                .parse_sentiment_response(r#"{"sentiment":"Positive", "sentiment_sc"#)
                .is_err()
        );
    }

    #[test]
    fn errors_when_json_is_not_an_object() {
        assert!(service().parse_sentiment_response("[1, 2, 3]").is_err());
    }

    #[test]
    fn sentiment_label_is_case_insensitive() {
        for (reply, want) in [
            (r#"{"sentiment":"POSITIVE"}"#, Sentiment::Positive),
            (r#"{"sentiment":"positive"}"#, Sentiment::Positive),
            (r#"{"sentiment":"Negative"}"#, Sentiment::Negative),
            (r#"{"sentiment":"NEGATIVE"}"#, Sentiment::Negative),
            (r#"{"sentiment":"Neutral"}"#, Sentiment::Neutral),
            (r#"{"sentiment":"anything else"}"#, Sentiment::Neutral),
        ] {
            let r = service().parse_sentiment_response(reply).unwrap();
            assert_eq!(r.sentiment, want, "reply: {reply}");
        }
    }

    #[test]
    fn parses_a_well_formed_batch_reply() {
        let json = r#"{"overall_sentiment":"Positive","sentiment_score":0.5,"confidence":0.9,
            "summary":"good quarter","key_events":["e1","e2"],"risks":["r1"],"opportunities":["o1"]}"#;
        let r = service().parse_batch_response(json).unwrap();
        assert_eq!(r.overall_sentiment, Sentiment::Positive);
        assert_eq!(r.key_events, vec!["e1", "e2"]);
        assert_eq!(r.risks, vec!["r1"]);
        assert_eq!(r.opportunities, vec!["o1"]);
        assert_eq!(r.summary, "good quarter");
    }

    #[test]
    fn batch_reply_defaults_missing_arrays_to_empty() {
        let json = r#"{"overall_sentiment":"Neutral","sentiment_score":0.0,"confidence":0.5}"#;
        let r = service().parse_batch_response(json).unwrap();
        assert!(r.key_events.is_empty());
        assert!(r.risks.is_empty());
        assert!(r.opportunities.is_empty());
    }

    #[test]
    fn batch_reply_errors_when_not_json() {
        assert!(service().parse_batch_response("not json at all").is_err());
    }

    #[test]
    fn batch_sentiment_label_is_case_insensitive() {
        let r = service()
            .parse_batch_response(r#"{"overall_sentiment":"POSITIVE"}"#)
            .unwrap();
        assert_eq!(r.overall_sentiment, Sentiment::Positive);
    }
}
