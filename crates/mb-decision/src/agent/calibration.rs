use crate::agent::Action;
use chrono::Utc;
use mb_store::{CalibrationOutcomeRow, NewCalibrationOutcome};
use std::collections::{HashMap, VecDeque};

/// Minimum resolved records per provider before a Platt model is fitted; below
/// this the raw confidence passes through unchanged (spec: insufficient data =
/// passthrough).
pub const MIN_CALIBRATION_SAMPLES: usize = 30;

/// Platt-scaling parameters: `calibrated = sigmoid(a * logit(raw) + b)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlattModel {
    pub a: f64,
    pub b: f64,
}

impl PlattModel {
    /// Fit `(a, b)` by gradient descent on log loss over `(confidence, correct)`
    /// samples. A few hundred iterations at a small rate converge well enough
    /// for calibration: the loss is convex in `(a, b)`.
    pub fn fit(samples: &[(f64, bool)]) -> Option<PlattModel> {
        if samples.len() < MIN_CALIBRATION_SAMPLES {
            return None;
        }
        let xs: Vec<f64> = samples.iter().map(|(c, _)| logit(*c)).collect();
        let ys: Vec<f64> = samples
            .iter()
            .map(|(_, ok)| if *ok { 1.0 } else { 0.0 })
            .collect();
        // Start at the identity mapping; degenerate all-correct / all-wrong
        // histories still fit (the gradient pushes `b` to the right sign).
        let (mut a, mut b) = (1.0, 0.0);
        let lr = 0.05;
        let iters = 400;
        let n = xs.len() as f64;
        for _ in 0..iters {
            let (mut ga, mut gb) = (0.0, 0.0);
            for (&x, &y) in xs.iter().zip(&ys) {
                let p = sigmoid(a * x + b);
                let err = p - y;
                ga += err * x;
                gb += err;
            }
            a -= lr * ga / n;
            b -= lr * gb / n;
            if !a.is_finite() || !b.is_finite() {
                return None;
            }
        }
        Some(PlattModel { a, b })
    }

    pub fn apply(&self, raw: f64) -> f64 {
        sigmoid(self.a * logit(raw) + self.b).clamp(0.01, 0.99)
    }
}

/// `logit(p)`, with the argument clamped away from 0/1 so extreme confidences
/// stay finite.
fn logit(p: f64) -> f64 {
    let p = p.clamp(1e-6, 1.0 - 1e-6);
    (p / (1.0 - p)).ln()
}

fn sigmoid(z: f64) -> f64 {
    1.0 / (1.0 + (-z).exp())
}

#[derive(Debug, Clone)]
pub struct CalibrationBin {
    pub lower: f64,
    pub upper: f64,
    pub predictions: HashMap<Action, usize>,
    pub correct: usize,
    pub total: usize,
}

impl CalibrationBin {
    pub fn new(lower: f64, upper: f64) -> Self {
        CalibrationBin {
            lower,
            upper,
            predictions: HashMap::new(),
            correct: 0,
            total: 0,
        }
    }

    pub const fn accuracy(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        self.correct as f64 / self.total as f64
    }

    pub const fn mean_confidence(&self) -> f64 {
        (self.lower + self.upper) / 2.0
    }

    pub fn record_prediction(
        &mut self,
        predicted_action: &Action,
        actual_correct: bool,
        _confidence: f64,
    ) {
        *self
            .predictions
            .entry(predicted_action.clone())
            .or_insert(0) += 1;
        self.total += 1;
        if actual_correct {
            self.correct += 1;
        }
    }
}

pub struct PredictionTracker {
    provider_results: HashMap<String, ProviderStats>,
    calibration_bins: Vec<CalibrationBin>,
    recent_predictions: VecDeque<PredictionRecord>,
    max_recent: usize,
    /// Resolved `(confidence, correct)` history per provider, the fit input for
    /// Platt scaling. Capped so a long-running bot keeps fitting on recent
    /// behaviour instead of a frozen distant past.
    provider_history: HashMap<String, Vec<(f64, bool)>>,
    max_history_per_provider: usize,
    /// Fitted models, invalidated (removed) when new outcomes arrive; refitted
    /// lazily by [`PredictionTracker::calibrate`].
    platt_cache: HashMap<String, Option<PlattModel>>,
    /// Outcomes recorded since the last flush, ready to be written to the
    /// `calibration_outcomes` table (plan 09, stage C).
    pending_outcomes: Vec<NewCalibrationOutcome>,
}

#[derive(Debug, Clone)]
pub struct ProviderStats {
    pub total: usize,
    pub correct: usize,
    pub avg_confidence: f64,
}

#[derive(Debug, Clone)]
pub struct PredictionRecord {
    pub provider: String,
    pub ticker: String,
    pub confidence: f64,
    pub conviction: f64,
    pub action: Action,
    pub correct: Option<bool>,
    pub actual_pnl: Option<f64>,
}

impl Default for PredictionTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PredictionTracker {
    pub fn new() -> Self {
        PredictionTracker {
            provider_results: HashMap::new(),
            calibration_bins: Self::default_bins(),
            recent_predictions: VecDeque::new(),
            max_recent: 1000,
            provider_history: HashMap::new(),
            max_history_per_provider: 2000,
            platt_cache: HashMap::new(),
            pending_outcomes: Vec::new(),
        }
    }

    fn default_bins() -> Vec<CalibrationBin> {
        let mut bins = Vec::new();
        let mut lower: f64 = 0.0;
        while lower < 1.0 {
            let upper = (lower + 0.1).min(1.0);
            bins.push(CalibrationBin::new(lower, upper));
            lower = upper;
        }
        bins
    }

    pub fn record_outcome(
        &mut self,
        provider: &str,
        confidence: f64,
        conviction: f64,
        action: Action,
        correct: bool,
        pnl: Option<f64>,
    ) {
        self.record_outcome_for(provider, "", confidence, conviction, action, correct, pnl);
    }

    /// Record a realized outcome for `ticker` and queue a `calibration_outcomes`
    /// row for persistence (plan 09, stage C).
    #[allow(clippy::too_many_arguments)]
    pub fn record_outcome_for(
        &mut self,
        provider: &str,
        ticker: &str,
        confidence: f64,
        conviction: f64,
        action: Action,
        correct: bool,
        pnl: Option<f64>,
    ) {
        let predicted = format!("{action:?}");
        self.apply_outcome(
            provider, ticker, confidence, conviction, action, correct, pnl,
        );
        self.pending_outcomes.push(NewCalibrationOutcome {
            provider: provider.to_string(),
            ticker: ticker.to_string(),
            predicted,
            confidence,
            outcome: correct,
            pnl,
            ts: Utc::now(),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_outcome(
        &mut self,
        provider: &str,
        ticker: &str,
        confidence: f64,
        conviction: f64,
        action: Action,
        correct: bool,
        pnl: Option<f64>,
    ) {
        let stats = self
            .provider_results
            .entry(provider.to_string())
            .or_insert(ProviderStats {
                total: 0,
                correct: 0,
                avg_confidence: 0.0,
            });
        stats.total += 1;
        if correct {
            stats.correct += 1;
        }
        stats.avg_confidence =
            stats.avg_confidence + (confidence - stats.avg_confidence) / stats.total as f64;

        let bin_idx =
            ((confidence * 10.0) as usize).min(self.calibration_bins.len().saturating_sub(1));
        if let Some(bin) = self.calibration_bins.get_mut(bin_idx) {
            bin.record_prediction(&action, correct, confidence);
        }

        self.recent_predictions.push_back(PredictionRecord {
            provider: provider.to_string(),
            ticker: ticker.to_string(),
            confidence,
            conviction,
            action,
            correct: Some(correct),
            actual_pnl: pnl,
        });
        if self.recent_predictions.len() > self.max_recent {
            self.recent_predictions.pop_front();
        }

        let history = self
            .provider_history
            .entry(provider.to_string())
            .or_default();
        history.push((confidence, correct));
        if history.len() > self.max_history_per_provider {
            history.remove(0);
        }
        // New evidence invalidates the cached fit; it is refitted lazily.
        self.platt_cache.remove(provider);
    }

    /// Rows recorded since the last call, in order, for `calibration_outcomes`.
    pub fn take_pending_outcomes(&mut self) -> Vec<NewCalibrationOutcome> {
        std::mem::take(&mut self.pending_outcomes)
    }

    /// Rebuild calibration history from persisted `calibration_outcomes` rows
    /// (loaded at startup, plan 09, stage C). Does not queue new rows.
    pub fn load_outcomes(&mut self, rows: &[CalibrationOutcomeRow]) {
        for row in rows {
            let Some(action) = action_from_label(&row.predicted) else {
                continue;
            };
            self.apply_outcome(
                &row.provider,
                &row.ticker,
                row.confidence,
                row.confidence,
                action,
                row.outcome,
                row.pnl,
            );
        }
    }

    /// Platt-calibrated confidence for `provider`; the raw value passes through
    /// when there is no fitted model yet (fewer than
    /// [`MIN_CALIBRATION_SAMPLES`] resolved records).
    pub fn calibrate(&mut self, provider: &str, raw: f64) -> f64 {
        if !(0.0..=1.0).contains(&raw) {
            return raw;
        }
        let model = if let Some(cached) = self.platt_cache.get(provider) {
            *cached
        } else {
            let fitted = self
                .provider_history
                .get(provider)
                .and_then(|h| PlattModel::fit(h));
            self.platt_cache.insert(provider.to_string(), fitted);
            fitted
        };
        match model {
            Some(m) => m.apply(raw),
            None => raw,
        }
    }

    /// Whether `provider` has a fitted Platt model (enough resolved history).
    pub fn is_calibrated(&mut self, provider: &str) -> bool {
        self.calibrate(provider, 0.5);
        self.platt_cache.get(provider).copied().flatten().is_some()
    }

    /// Fitted Platt parameters for `provider`, if any. Public for tests and
    /// dashboards that want to show the correction.
    pub fn platt_model(&mut self, provider: &str) -> Option<PlattModel> {
        self.calibrate(provider, 0.5);
        self.platt_cache.get(provider).copied().flatten()
    }

    pub fn provider_accuracy(&self, provider: &str) -> f64 {
        self.provider_results
            .get(provider)
            .map(|s| {
                if s.total == 0 {
                    return 0.5;
                }
                s.correct as f64 / s.total as f64
            })
            .unwrap_or(0.5)
    }

    pub fn provider_stats(&self, provider: &str) -> Option<&ProviderStats> {
        self.provider_results.get(provider)
    }

    pub fn calibration_error(&self) -> f64 {
        if self.calibration_bins.is_empty() {
            return 0.0;
        }
        let mut total_error = 0.0;
        let mut total_weight = 0.0;
        for bin in &self.calibration_bins {
            if bin.total > 0 {
                let ece = (bin.accuracy() - bin.mean_confidence()).abs();
                total_error += ece * bin.total as f64;
                total_weight += bin.total as f64;
            }
        }
        if total_weight == 0.0 {
            0.0
        } else {
            total_error / total_weight
        }
    }

    pub fn ece(&self) -> f64 {
        self.calibration_error()
    }
}

fn action_from_label(label: &str) -> Option<Action> {
    match label {
        "Buy" => Some(Action::Buy),
        "Sell" => Some(Action::Sell),
        "Hold" => Some(Action::Hold),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed a deterministic pseudo-random history so tests are repeatable.
    fn feed_history(
        tracker: &mut PredictionTracker,
        provider: &str,
        confidence: f64,
        success_rate: f64,
        samples: usize,
    ) {
        // xorshift64* — same seed, same sequence.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..samples {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let r = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
            let correct = (r as f64 / u64::MAX as f64) < success_rate;
            tracker.record_outcome(provider, confidence, confidence, Action::Buy, correct, None);
        }
    }

    #[test]
    fn platt_passes_through_below_min_samples() {
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "llm", 0.9, 0.5, MIN_CALIBRATION_SAMPLES - 1);
        assert!(!t.is_calibrated("llm"));
        assert_eq!(t.calibrate("llm", 0.9), 0.9);
        assert!(t.platt_model("llm").is_none());
    }

    #[test]
    fn overconfident_provider_is_calibrated_down() {
        // Says 0.9, succeeds half the time: calibrated must land below raw.
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "llm", 0.9, 0.5, 200);
        let calibrated = t.calibrate("llm", 0.9);
        assert!(calibrated < 0.9, "calibrated {calibrated} should be < 0.9");
        // The fit itself exists and its mapping is monotone.
        let m = t.platt_model("llm").unwrap();
        assert!(m.apply(0.7) < calibrated);
    }

    #[test]
    fn underconfident_provider_is_calibrated_up() {
        // Says 0.5, succeeds most of the time: calibrated must rise above raw.
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "fundamental", 0.5, 0.9, 200);
        let calibrated = t.calibrate("fundamental", 0.5);
        assert!(calibrated > 0.5, "calibrated {calibrated} should be > 0.5");
    }

    #[test]
    fn calibration_is_per_provider() {
        // Provider A overconfident, provider B underconfident — corrections in
        // opposite directions, one must not leak into the other.
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "llm", 0.9, 0.5, 200);
        feed_history(&mut t, "fundamental", 0.5, 0.9, 200);
        assert!(t.calibrate("llm", 0.9) < 0.9);
        assert!(t.calibrate("fundamental", 0.5) > 0.5);
        // A provider without history stays passthrough.
        assert_eq!(t.calibrate("zscore", 0.8), 0.8);
    }

    #[test]
    fn well_calibrated_history_keeps_confidence_close() {
        // Confidence 0.7 succeeds ~70% of the time: calibrated ≈ raw.
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "llm", 0.7, 0.7, 500);
        let calibrated = t.calibrate("llm", 0.7);
        assert!((calibrated - 0.7).abs() < 0.1, "calibrated {calibrated}");
    }

    #[test]
    fn new_outcomes_invalidate_the_cached_fit() {
        let mut t = PredictionTracker::new();
        feed_history(&mut t, "llm", 0.9, 0.5, 100);
        let before = t.platt_model("llm");
        // A streak of successes must change the fit.
        for _ in 0..50 {
            t.record_outcome("llm", 0.9, 0.9, Action::Buy, true, None);
        }
        let after = t.platt_model("llm");
        assert_ne!(before, after);
    }

    #[test]
    fn fit_needs_minimum_samples() {
        let short: Vec<(f64, bool)> = (0..MIN_CALIBRATION_SAMPLES - 1)
            .map(|i| (0.8, i % 2 == 0))
            .collect();
        assert!(PlattModel::fit(&short).is_none());
        let enough: Vec<(f64, bool)> = (0..MIN_CALIBRATION_SAMPLES + 10)
            .map(|i| (0.8, i % 2 == 0))
            .collect();
        assert!(PlattModel::fit(&enough).is_some());
    }

    #[test]
    fn logit_and_sigmoid_are_inverses() {
        for p in [0.05, 0.3, 0.5, 0.8, 0.95] {
            assert!((sigmoid(logit(p)) - p).abs() < 1e-9);
        }
    }

    #[test]
    fn outcomes_are_queued_for_persistence_and_reloaded_from_rows() {
        let mut tracker = PredictionTracker::new();
        for i in 0..MIN_CALIBRATION_SAMPLES {
            tracker.record_outcome_for(
                "technical",
                "SBER",
                0.9,
                0.9,
                Action::Buy,
                i % 2 == 0,
                Some(if i % 2 == 0 { 1.0 } else { -1.0 }),
            );
        }
        let pending = tracker.take_pending_outcomes();
        assert_eq!(pending.len(), MIN_CALIBRATION_SAMPLES);
        assert_eq!(pending[0].ticker, "SBER");
        assert_eq!(pending[0].predicted, "Buy");
        assert!(tracker.take_pending_outcomes().is_empty());

        // A fresh tracker that reads the stored rows calibrates the same way.
        let rows: Vec<CalibrationOutcomeRow> = pending
            .into_iter()
            .enumerate()
            .map(|(i, row)| CalibrationOutcomeRow {
                id: i as i64 + 1,
                provider: row.provider,
                ticker: row.ticker,
                predicted: row.predicted,
                confidence: row.confidence,
                outcome: row.outcome,
                pnl: row.pnl,
                ts: row.ts,
            })
            .collect();
        let mut restored = PredictionTracker::new();
        restored.load_outcomes(&rows);
        let restored_accuracy = restored.provider_accuracy("technical");
        let first_accuracy = tracker.provider_accuracy("technical");
        assert!((restored_accuracy - first_accuracy).abs() < 1e-12);
        assert_eq!(
            restored.calibrate("technical", 0.9),
            tracker.calibrate("technical", 0.9)
        );
        assert!(restored.take_pending_outcomes().is_empty());
    }
}
