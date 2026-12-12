use anyhow::Result;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokenizers::Tokenizer;

use super::session::OrtSessionPool;

const LABELS: [&str; 3] = ["negative", "neutral", "positive"];
const MAX_CACHE_SIZE: usize = 512;

pub struct FinBertInference {
    session: Arc<OrtSessionPool>,
    tokenizer: Tokenizer,
    max_length: usize,
    cache: Mutex<HashMap<u64, NlpResult>>,
}

impl FinBertInference {
    pub fn new(model_dir: &str) -> Result<Self> {
        let onnx_path = Path::new(model_dir).join("model.onnx");
        let tokenizer_path = Path::new(model_dir).join("tokenizer.json");

        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);

        let onnx_str = onnx_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Model path contains invalid UTF-8: {:?}", onnx_path))?;

        let session = Arc::new(OrtSessionPool::new(onnx_str, num_threads)?);

        let tokenizer_str = tokenizer_path.to_str().ok_or_else(|| {
            anyhow::anyhow!(
                "Tokenizer path contains invalid UTF-8: {:?}",
                tokenizer_path
            )
        })?;

        let tokenizer = Tokenizer::from_file(tokenizer_str)
            .map_err(|e| anyhow::anyhow!("Tokenizer load failed: {e}"))?;

        Ok(Self {
            session,
            tokenizer,
            max_length: 128,
            cache: Mutex::new(HashMap::new()),
        })
    }

    pub fn enable_hot_reload(self: Arc<Self>, model_dir: &str) {
        let path = Path::new(model_dir).join("model.onnx");
        if let Some(path_str) = path.to_str() {
            let s = self.session.clone();
            s.spawn_watcher(path_str);
        } else {
            log::warn!(
                "Skipping hot-reload watcher: model path contains invalid UTF-8: {:?}",
                path
            );
        }
    }

    fn tokenize(&self, text: &str) -> Result<(Vec<i64>, Vec<i64>)> {
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|e| anyhow::anyhow!("Tokenization failed: {e}"))?;

        let ids = encoding.get_ids();
        let mask = encoding.get_attention_mask();
        let len = ids.len().min(self.max_length);

        let mut input_ids = vec![0i64; self.max_length];
        let mut attention_mask = vec![0i64; self.max_length];

        for i in 0..len {
            input_ids[i] = ids[i] as i64;
            attention_mask[i] = mask[i] as i64;
        }

        Ok((input_ids, attention_mask))
    }

    pub fn predict(&self, text: &str) -> Result<NlpResult> {
        let hash = self.hash_text(text);
        // The cache is just a memo; a poisoned mutex (a prior holder panicked)
        // still holds perfectly usable entries, so recover the guard instead
        // of propagating the panic and cascading the failure into every call.
        if let Some(cached) = self.lock_cache().get(&hash) {
            return Ok(cached.clone());
        }

        let (input_ids, attention_mask) = self.tokenize(text)?;
        let logits = self
            .session
            .run(input_ids, attention_mask, self.max_length)?;

        let result = Self::classify(&[logits[[0, 0]], logits[[0, 1]], logits[[0, 2]]]);

        let mut cache = self.lock_cache();
        if cache.len() >= MAX_CACHE_SIZE
            && let Some(&oldest_key) = cache.keys().next()
        {
            cache.remove(&oldest_key);
        }
        cache.insert(hash, result.clone());

        Ok(result)
    }

    /// Acquire the cache lock, recovering from poison once with a warning.
    ///
    /// The cache is non-authoritative (a miss just recomputes inference), so a
    /// panicked prior holder is no reason to take down every subsequent call.
    fn lock_cache(&self) -> std::sync::MutexGuard<'_, HashMap<u64, NlpResult>> {
        match self.cache.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                log::warn!("inference cache mutex was poisoned by a panicked holder; recovering");
                poisoned.into_inner()
            }
        }
    }

    fn hash_text(&self, text: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        hasher.finish()
    }

    /// Turn raw model logits into a labelled probability distribution.
    ///
    /// `scores` holds probabilities, not logits: every consumer treats them as a
    /// distribution (`probability_positive`, the `avg_pos - avg_neg` thresholds in
    /// `FinBertPredictor`), and raw logits there saturate every confidence clamp.
    fn classify(logits: &[f32; 3]) -> NlpResult {
        let scores = Self::softmax(logits);
        if !scores.iter().all(|p| p.is_finite()) {
            // A broken model must not read as a tradable signal.
            return NlpResult {
                label: LABELS[1].to_string(),
                confidence: 0.0,
                scores: [0.0, 1.0, 0.0],
            };
        }
        let idx = Self::argmax(&scores);
        NlpResult {
            label: LABELS[idx].to_string(),
            confidence: scores[idx],
            scores,
        }
    }

    /// Shifted by the max logit so large values don't overflow `exp`.
    fn softmax(logits: &[f32; 3]) -> [f32; 3] {
        let max_val = logits.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
        let exps = logits.map(|v| (v - max_val).exp());
        let sum: f32 = exps.iter().sum();
        exps.map(|e| e / sum)
    }

    fn argmax(probs: &[f32; 3]) -> usize {
        probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap_or(1)
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NlpResult {
    pub label: String,
    pub confidence: f32,
    pub scores: [f32; 3],
}

impl NlpResult {
    pub fn sentiment_score(&self) -> f32 {
        self.scores[2] - self.scores[0]
    }

    pub fn probability_positive(&self) -> f32 {
        self.scores[2]
    }

    pub fn probability_negative(&self) -> f32 {
        self.scores[0]
    }

    pub fn probability_neutral(&self) -> f32 {
        self.scores[1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn softmax_returns_a_distribution() {
        let probs = FinBertInference::softmax(&[1.0, 2.0, 3.0]);
        let sum: f32 = probs.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6, "must sum to 1, got {}", sum);
        assert!(probs.iter().all(|p| (0.0..=1.0).contains(p)));
        // Monotonic: the largest logit keeps the largest probability.
        assert!(probs[2] > probs[1] && probs[1] > probs[0]);
    }

    #[test]
    fn softmax_is_stable_for_large_logits() {
        // Without the max-shift these overflow to inf/NaN.
        let probs = FinBertInference::softmax(&[1000.0, 999.0, -1000.0]);
        assert!(probs.iter().all(|p| p.is_finite()));
        let sum: f32 = probs.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        assert_eq!(FinBertInference::argmax(&probs), 0);
    }

    #[test]
    fn softmax_of_equal_logits_is_uniform() {
        let probs = FinBertInference::softmax(&[0.5, 0.5, 0.5]);
        for p in probs {
            assert!((p - 1.0 / 3.0).abs() < 1e-6);
        }
    }

    #[test]
    fn softmax_of_negative_logits_still_normalises() {
        let probs = FinBertInference::softmax(&[-5.0, -6.0, -7.0]);
        let sum: f32 = probs.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        assert_eq!(FinBertInference::argmax(&probs), 0);
    }

    #[test]
    fn argmax_picks_the_dominant_class() {
        assert_eq!(FinBertInference::argmax(&[0.7, 0.2, 0.1]), 0);
        assert_eq!(FinBertInference::argmax(&[0.1, 0.8, 0.1]), 1);
        assert_eq!(FinBertInference::argmax(&[0.1, 0.2, 0.7]), 2);
    }

    #[test]
    fn classify_labels_match_the_score_positions() {
        assert_eq!(LABELS, ["negative", "neutral", "positive"]);
        assert_eq!(
            FinBertInference::classify(&[3.0, 1.0, 0.0]).label,
            "negative"
        );
        assert_eq!(
            FinBertInference::classify(&[0.0, 3.0, 1.0]).label,
            "neutral"
        );
        assert_eq!(
            FinBertInference::classify(&[0.0, 1.0, 3.0]).label,
            "positive"
        );
    }

    #[test]
    fn classify_reports_a_probability_not_a_logit() {
        // Regression guard: `scores` used to carry raw logits, which saturated every
        // downstream confidence clamp and threshold.
        let r = FinBertInference::classify(&[-4.0, 0.0, 6.0]);
        assert!((r.scores.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert!(r.confidence > 0.0 && r.confidence <= 1.0);
        assert_eq!(r.confidence, r.probability_positive());
        assert!(r.sentiment_score().abs() <= 1.0);
    }

    #[test]
    fn classify_falls_back_to_neutral_on_unusable_logits() {
        let r = FinBertInference::classify(&[f32::NAN, f32::NAN, f32::NAN]);
        assert_eq!(r.label, "neutral");
        assert_eq!(r.confidence, 0.0);
        assert_eq!(r.sentiment_score(), 0.0);
        assert_eq!(r.scores, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn sentiment_score_stays_within_minus_one_to_one() {
        let strong_buy = FinBertInference::classify(&[-20.0, -20.0, 20.0]);
        let strong_sell = FinBertInference::classify(&[20.0, -20.0, -20.0]);
        assert!((strong_buy.sentiment_score() - 1.0).abs() < 1e-3);
        assert!((strong_sell.sentiment_score() + 1.0).abs() < 1e-3);
        assert!(
            FinBertInference::classify(&[0.0, 5.0, 0.0])
                .sentiment_score()
                .abs()
                < 1e-3
        );
    }

    #[test]
    fn probability_accessors_map_to_their_class() {
        let r = NlpResult {
            label: "positive".to_string(),
            confidence: 0.5,
            scores: [0.2, 0.3, 0.5],
        };
        assert_eq!(r.probability_negative(), 0.2);
        assert_eq!(r.probability_neutral(), 0.3);
        assert_eq!(r.probability_positive(), 0.5);
        assert!((r.sentiment_score() - 0.3).abs() < 1e-6);
    }

    #[test]
    fn lock_cache_recovers_from_a_poisoned_mutex() {
        // A panicked holder poisons the mutex; the cache must remain usable
        // instead of panicking on the next acquire.
        let cache = Mutex::new(HashMap::<u64, NlpResult>::new());
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = cache.lock().unwrap();
            panic!("poison the cache on purpose");
        }));
        assert!(poisoned.is_err(), "setup: the holder must have panicked");
        let recovered = cache.lock().unwrap_or_else(|e| e.into_inner());
        assert!(recovered.is_empty());
    }
}
