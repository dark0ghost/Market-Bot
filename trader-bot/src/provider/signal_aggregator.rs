//! Weighted vote over strategy [`Signal`]s.
//!
//! Each signal votes for its side with `confidence × weight(source)`. The winner
//! needs both a clear margin over the other side and enough confidence after the
//! market-regime adjustment, otherwise the result is "no trade" (`None`).

use std::collections::HashMap;

use chrono::Utc;

use crate::core::traits::MarketRegime;
use crate::core::types::{OrderAction, Signal};

/// Buy/sell scores from `(weight, signed_strength)` pairs: positive strength votes buy.
/// Shared with [`super::prediction::EnsemblePredictor`].
pub(crate) fn weighted_vote(items: impl IntoIterator<Item = (f64, f64)>) -> (f64, f64) {
    items.into_iter().fold((0.0, 0.0), |(buy, sell), (w, s)| {
        if s > 0.0 {
            (buy + w * s, sell)
        } else {
            (buy, sell + w * s.abs())
        }
    })
}

pub struct SignalAggregator {
    /// Weight per `Signal.source`; sources not listed vote with weight 1.0.
    pub weights: HashMap<String, f64>,
    /// Minimum final confidence (after regime adjustment) to emit a signal.
    pub min_confidence: f64,
    /// Minimum `(winner - loser) / (winner + loser)`; below it the vote is a conflict.
    pub min_margin: f64,
}

impl Default for SignalAggregator {
    fn default() -> Self {
        Self {
            weights: HashMap::new(),
            min_confidence: 0.3,
            min_margin: 0.2,
        }
    }
}

impl SignalAggregator {
    pub fn new(weights: HashMap<String, f64>) -> Self {
        Self {
            weights,
            ..Self::default()
        }
    }

    fn weight(&self, source: &str) -> f64 {
        self.weights.get(source).copied().unwrap_or(1.0)
    }

    pub fn aggregate(&self, signals: &[Signal], regime: MarketRegime) -> Option<Signal> {
        let ticker = &signals.first()?.ticker;
        let sign = |s: &Signal| match s.action {
            OrderAction::Buy => 1.0,
            OrderAction::Sell => -1.0,
        };
        let (buy, sell) = weighted_vote(signals.iter().map(|s| {
            (
                self.weight(&s.source),
                s.confidence.clamp(0.0, 1.0) * sign(s),
            )
        }));
        let (winner, loser, action) = if buy >= sell {
            (buy, sell, OrderAction::Buy)
        } else {
            (sell, buy, OrderAction::Sell)
        };
        if winner <= 0.0 || (winner - loser) / (winner + loser) < self.min_margin {
            return None;
        }

        let total_weight: f64 = signals.iter().map(|s| self.weight(&s.source)).sum();
        let confidence =
            ((winner - loser) / total_weight * regime.weight_adjustment()).clamp(0.0, 1.0);
        if confidence < self.min_confidence {
            return None;
        }

        let side: Vec<&Signal> = signals.iter().filter(|s| s.action == action).collect();
        let side_weight: f64 = side.iter().map(|s| self.weight(&s.source)).sum();
        let price = side
            .iter()
            .map(|s| s.price * self.weight(&s.source))
            .sum::<f64>()
            / side_weight;
        let mut metadata = HashMap::new();
        metadata.insert(
            "voters".to_string(),
            side.iter()
                .map(|s| s.source.as_str())
                .collect::<Vec<_>>()
                .join(","),
        );
        metadata.insert("buy_score".to_string(), format!("{buy:.4}"));
        metadata.insert("sell_score".to_string(), format!("{sell:.4}"));
        metadata.insert("regime".to_string(), format!("{regime:?}"));

        Some(Signal {
            ticker: ticker.clone(),
            timestamp: Utc::now(),
            action,
            confidence,
            price,
            source: "aggregator".to_string(),
            metadata,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(source: &str, action: OrderAction, confidence: f64, price: f64) -> Signal {
        Signal {
            ticker: "SBER".into(),
            timestamp: Utc::now(),
            action,
            confidence,
            price,
            source: source.into(),
            metadata: HashMap::new(),
        }
    }

    fn agg() -> SignalAggregator {
        SignalAggregator::new(
            [
                ("momentum".to_string(), 2.0),
                ("mean_reversion".to_string(), 1.0),
            ]
            .into(),
        )
    }

    #[test]
    fn empty_input_is_none() {
        assert!(agg().aggregate(&[], MarketRegime::Ranging).is_none());
    }

    #[test]
    fn single_strong_signal_passes() {
        let s = agg()
            .aggregate(
                &[sig("momentum", OrderAction::Buy, 0.8, 100.0)],
                MarketRegime::Ranging,
            )
            .unwrap();
        assert_eq!(s.action, OrderAction::Buy);
        assert!((s.confidence - 0.8).abs() < 1e-9);
        assert_eq!(s.price, 100.0);
        assert_eq!(s.metadata["voters"], "momentum");
    }

    #[test]
    fn near_equal_opposite_votes_are_a_conflict() {
        let signals = [
            sig("momentum", OrderAction::Buy, 0.5, 100.0),
            sig("mean_reversion", OrderAction::Sell, 0.9, 101.0),
        ];
        // buy 2.0*0.5=1.0 vs sell 1.0*0.9=0.9 → margin 0.05 < 0.2
        assert!(agg().aggregate(&signals, MarketRegime::Ranging).is_none());
    }

    #[test]
    fn weights_decide_the_winner_and_price() {
        let signals = [
            sig("momentum", OrderAction::Sell, 0.9, 99.0),
            sig("mean_reversion", OrderAction::Buy, 0.3, 101.0),
            sig("ai", OrderAction::Sell, 0.9, 102.0),
        ];
        let s = agg().aggregate(&signals, MarketRegime::Ranging).unwrap();
        assert_eq!(s.action, OrderAction::Sell);
        // sell = 2*0.9 + 1*0.9 = 2.7, buy = 0.3, total weight 4 → 0.6
        assert!((s.confidence - 0.6).abs() < 1e-9);
        // weighted over sell side: (99*2 + 102*1) / 3
        assert!((s.price - 100.0).abs() < 1e-9);
    }

    #[test]
    fn unknown_source_votes_with_unit_weight() {
        let s = agg()
            .aggregate(
                &[sig("ai", OrderAction::Buy, 0.5, 1.0)],
                MarketRegime::Ranging,
            )
            .unwrap();
        assert!((s.confidence - 0.5).abs() < 1e-9);
    }

    #[test]
    fn volatile_regime_dampens_confidence_below_threshold() {
        let signals = [sig("momentum", OrderAction::Buy, 0.4, 100.0)];
        assert!(agg().aggregate(&signals, MarketRegime::Ranging).is_some());
        // 0.4 * 0.7 = 0.28 < 0.3
        assert!(agg().aggregate(&signals, MarketRegime::Volatile).is_none());
        // Trending boosts: 0.4 * 1.2
        let t = agg().aggregate(&signals, MarketRegime::Trending).unwrap();
        assert!((t.confidence - 0.48).abs() < 1e-9);
    }

    #[test]
    fn weighted_vote_splits_sides() {
        assert_eq!(
            weighted_vote([(2.0, 0.5), (1.0, -0.3), (1.0, 0.0)]),
            (1.0, 0.3)
        );
    }
}
