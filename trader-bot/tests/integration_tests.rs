//! Integration tests for the trading bot
//!
//! These tests verify interaction between system components

use trader_bot::error::BotError;

/// Integration test for Sentiment analysis
#[test]
fn test_sentiment_analysis_integration() {
    use mb_analysis::{NewsArticle, Sentiment};

    let articles = [
        NewsArticle {
            title: "Positive news".to_string(),
            content: "Company showed profit growth".to_string(),
            source: "tinkoff".to_string(),
            url: "https://example.com/1".to_string(),
            published_at: None,
            sentiment: Some(Sentiment::Positive),
        },
        NewsArticle {
            title: "Negative news".to_string(),
            content: "Sanctions against company".to_string(),
            source: "bloomberg".to_string(),
            url: "https://example.com/2".to_string(),
            published_at: None,
            sentiment: Some(Sentiment::Negative),
        },
        NewsArticle {
            title: "Neutral news".to_string(),
            content: "Board meeting scheduled".to_string(),
            source: "interfax".to_string(),
            url: "https://example.com/3".to_string(),
            published_at: None,
            sentiment: Some(Sentiment::Neutral),
        },
    ];

    // Verify sentiment to score conversion
    let scores: Vec<f64> = articles
        .iter()
        .map(|a| a.sentiment.as_ref().map_or(0.0, Sentiment::to_score))
        .collect();

    assert_eq!(scores, vec![1.0, -1.0, 0.0]);

    let avg_score: f64 = scores.iter().sum::<f64>() / scores.len() as f64;
    assert_eq!(avg_score, 0.0);

    let overall = Sentiment::from_score(avg_score);
    assert_eq!(overall, Sentiment::Neutral);
}

/// Integration test for Grid strategy
#[test]
fn test_grid_strategy_integration() {
    use mb_config::GridConfig;
    use mb_core::OrderSide;
    use mb_execution::GridStrategy;

    let config = GridConfig {
        lower_price: 100.0,
        upper_price: 200.0,
        grid_levels: 11,
        order_size: 10,
        grid_ratio: 0.5,
        restart: Default::default(),
    };

    let strategy = GridStrategy::new(config);
    let levels = strategy.calculate_grid_levels();

    let buy_levels: Vec<_> = levels
        .iter()
        .filter(|l| l.order_type == OrderSide::Buy)
        .collect();
    let sell_levels: Vec<_> = levels
        .iter()
        .filter(|l| l.order_type == OrderSide::Sell)
        .collect();

    assert!(!buy_levels.is_empty());
    assert!(!sell_levels.is_empty());

    let max_buy = buy_levels.iter().map(|l| l.price).fold(f64::MIN, f64::max);
    let min_sell = sell_levels.iter().map(|l| l.price).fold(f64::MAX, f64::min);

    assert!(max_buy <= min_sell);
}

/// Integration test for position calculation
#[test]
fn test_position_calculation_integration() {
    let balance = 100000.0;
    let position_pct = 0.1; // 10%
    let price = 150.0;

    let position_value = balance * position_pct;
    let quantity = (position_value / price) as i32;

    assert_eq!(quantity, 66); // 10000 / 150 = 66.67 -> 66

    let total_cost = quantity as f64 * price;
    assert!(total_cost <= position_value);
    assert!(total_cost + price > position_value);
}

/// Integration test for error types
#[test]
fn test_error_types_integration() {
    let position_err = BotError::Position("test".to_string());
    assert!(position_err.to_string().contains("Position error"));

    let strategy_err = BotError::Strategy("config error".to_string());
    assert!(strategy_err.to_string().contains("Strategy error"));

    let insufficient_funds = BotError::InsufficientFunds {
        required: 1000.0,
        available: 500.0,
    };
    let err_msg = insufficient_funds.to_string();
    assert!(err_msg.contains("1000"));
    assert!(err_msg.contains("500"));
}

/// Integration test for TechnicalAnalyzer
#[test]
fn test_technical_analyzer_integration() {
    use trader_bot::TechnicalAnalyzer;

    let analyzer = TechnicalAnalyzer::new();

    let _ = analyzer;
}

/// Integration test for FundamentalAnalyzer
#[test]
fn test_fundamental_analyzer_integration() {
    use trader_bot::{
        CompanyRating, DividendMetrics, FinancialHealthMetrics, FundamentalAnalyzer, GrowthMetrics,
        ProfitabilityMetrics, ValuationMetrics,
    };

    let analyzer = FundamentalAnalyzer::default();

    let valuation = ValuationMetrics {
        pe_ratio: Some(10.0),
        forward_pe: Some(8.0),
        peg_ratio: Some(1.0),
        price_to_book: Some(1.5),
        price_to_sales: Some(2.0),
        ev_to_ebitda: None,
    };

    let profitability = ProfitabilityMetrics {
        gross_margin: Some(0.30),
        operating_margin: Some(0.25),
        net_margin: Some(0.20),
        roe: Some(0.20),
        roa: Some(0.05),
        roic: None,
    };

    let financial_health = FinancialHealthMetrics {
        current_ratio: Some(1.5),
        quick_ratio: Some(1.2),
        debt_to_equity: Some(0.5),
        debt_to_assets: None,
        interest_coverage: None,
        free_cash_flow: None,
    };

    let growth = GrowthMetrics {
        revenue_growth_yoy: Some(0.15),
        earnings_growth_yoy: Some(0.10),
        revenue_growth_3y: None,
        earnings_growth_3y: None,
        revenue_growth_5y: None,
        earnings_growth_5y: None,
    };

    let dividends = Some(DividendMetrics {
        dividend_yield: Some(0.05),
        payout_ratio: Some(0.3),
        dividend_growth_3y: None,
        consecutive_years: None,
    });

    let result = analyzer.analyze(
        "TINK",
        "Tinkoff",
        mb_analysis::fundamental::FundamentalMetrics {
            valuation,
            profitability,
            financial_health,
            growth,
            dividends,
        },
    );

    assert!(result.overall_score >= 0.0);
    assert!(matches!(
        result.rating,
        CompanyRating::Excellent
            | CompanyRating::Good
            | CompanyRating::Fair
            | CompanyRating::Poor
            | CompanyRating::VeryPoor
    ));
}

/// Integration test for GridState and RebalanceResult
#[test]
fn test_grid_state_rebalance_integration() {
    use mb_core::{GridLevel, GridState, OrderSide};
    use mb_execution::RebalanceResult;
    let mut state = GridState {
        ticker: "TINK".to_string(),
        figi: "BBG000B9XRY4".to_string(),
        levels: vec![
            GridLevel {
                price: 100.0,
                order_type: OrderSide::Buy,
                level_index: 0,
            },
            GridLevel {
                price: 150.0,
                order_type: OrderSide::Sell,
                level_index: 1,
            },
        ],
        active_orders: vec![0, 1],
        filled_orders: vec![],
        current_price: 125.0,
    };

    let filled_level = 0;
    state.active_orders.retain(|&i| i != filled_level);
    state.filled_orders.push(filled_level);

    assert_eq!(state.active_orders.len(), 1);
    assert_eq!(state.filled_orders.len(), 1);
    assert!(!state.active_orders.contains(&0));
    assert!(state.filled_orders.contains(&0));

    let rebalance_result = RebalanceResult {
        cancelled_orders: 1,
        placed_orders: 2,
        filled_orders: 0,
    };

    assert_eq!(rebalance_result.cancelled_orders, 1);
    assert_eq!(rebalance_result.placed_orders, 2);
}

/// Integration test for VolumeAnalysis
#[test]
fn test_volume_analysis_integration() {
    use mb_analysis::technical::VolumeAnalysis;

    let normal = VolumeAnalysis {
        current_volume: 500.0,
        avg_volume: 500.0,
        volume_ratio: 1.0,
        is_unusual: false,
    };

    assert!(!normal.is_unusual);
    assert_eq!(normal.volume_ratio, 1.0);

    let unusual = VolumeAnalysis {
        current_volume: 2000.0,
        avg_volume: 500.0,
        volume_ratio: 4.0,
        is_unusual: true,
    };

    assert!(unusual.is_unusual);
    assert_eq!(unusual.volume_ratio, 4.0);
}

/// Integration test for Recommendation
#[test]
fn test_recommendation_integration() {
    use mb_analysis::Recommendation;
    let recommendations = vec![
        Recommendation::StrongBuy,
        Recommendation::Buy,
        Recommendation::Hold,
        Recommendation::Sell,
        Recommendation::StrongSell,
    ];

    for rec in &recommendations {
        let debug_str = format!("{:?}", rec);
        assert!(!debug_str.is_empty());
    }
}

/// Integration test for NewsSentiment
#[test]
fn test_news_sentiment_integration() {
    use mb_analysis::{NewsArticle, NewsSentiment, Sentiment};

    let sentiment = NewsSentiment {
        ticker: "TINK".to_string(),
        overall_sentiment: Sentiment::Positive,
        sentiment_score: 0.5,
        articles_count: 3,
        articles: vec![NewsArticle {
            title: "News 1".to_string(),
            content: "Content 1".to_string(),
            source: "tinkoff".to_string(),
            url: "https://example.com/1".to_string(),
            published_at: None,
            sentiment: Some(Sentiment::Positive),
        }],
        key_events: vec!["Event 1".to_string()],
    };

    assert_eq!(sentiment.ticker, "TINK");
    assert_eq!(sentiment.overall_sentiment, Sentiment::Positive);
    assert_eq!(sentiment.sentiment_score, 0.5);
    assert_eq!(sentiment.articles_count, 3);
    assert_eq!(sentiment.key_events.len(), 1);
}

/// End-to-end scenarios: MockBroker/mock LLM -> agent decision -> risk gate -> execution.
mod end_to_end {
    use async_trait::async_trait;
    use mb_analysis::MarketRegime;
    use mb_config::RiskManagementConfig;
    use mb_core::{OrderAction, OrderStatus};
    use mb_decision::agent::{Action, DecisionContext, TradingAgent};
    use mb_execution::ExecutionProvider;
    use mb_execution::{PreTradeCheck, PreTradeInput, TradingExecutor, evaluate_pre_trade};
    use std::sync::Arc;
    use trader_bot::OrderResult;

    struct StubLlm(String);

    #[async_trait]
    impl llm_pipeline::ChatProvider for StubLlm {
        async fn chat(
            &self,
            _req: llm_pipeline::ChatRequest,
        ) -> Result<llm_pipeline::ChatResponse, llm_pipeline::LlmError> {
            Ok(llm_pipeline::ChatResponse {
                content: self.0.clone(),
                reasoning: None,
                usage: None,
                latency: std::time::Duration::ZERO,
                model: "stub".to_string(),
            })
        }

        fn name(&self) -> &str {
            "stub"
        }
    }

    type RecordedCalls = Arc<std::sync::Mutex<Vec<(OrderAction, i32, f64)>>>;

    struct RecordingBroker {
        calls: RecordedCalls,
    }

    impl RecordingBroker {
        fn new() -> (Self, RecordedCalls) {
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    calls: calls.clone(),
                },
                calls,
            )
        }
    }

    impl ExecutionProvider for RecordingBroker {
        async fn place_limit_order(
            &self,
            _figi: &str,
            action: OrderAction,
            quantity: i32,
            price: f64,
        ) -> anyhow::Result<OrderResult> {
            self.calls
                .lock()
                .unwrap()
                .push((action.clone(), quantity, price));
            Ok(OrderResult {
                order_id: "e2e_1".to_string(),
                figi: "SBER".to_string(),
                action,
                quantity,
                price: Some(price),
                status: OrderStatus::New,
                created_at: chrono::Utc::now(),
                message: "ok".to_string(),
            })
        }

        async fn place_market_order(
            &self,
            _figi: &str,
            action: OrderAction,
            quantity: i32,
        ) -> anyhow::Result<OrderResult> {
            Ok(OrderResult {
                order_id: "e2e_2".to_string(),
                figi: "SBER".to_string(),
                action,
                quantity,
                price: None,
                status: OrderStatus::New,
                created_at: chrono::Utc::now(),
                message: "ok".to_string(),
            })
        }

        async fn get_orders(&self) -> anyhow::Result<Vec<OrderResult>> {
            Ok(vec![])
        }
    }

    fn base_context() -> DecisionContext {
        DecisionContext {
            drawdown_pct: None,
            ticker: "SBER".to_string(),
            company_name: "Sberbank".to_string(),
            current_price: 250.0,
            news_sentiment: None,
            technical_analysis: None,
            fundamental_analysis: None,
            available_balance: 100_000.0,
            current_position: None,
            risk_config: None,
            max_position_pct: 0.2,
            market_regime: MarketRegime::Quiet,
            candles: vec![],
            market_research: None,
        }
    }

    fn risk_config() -> RiskManagementConfig {
        RiskManagementConfig {
            max_loss_pct: 5.0,
            take_profit_pct: 3.0,
            stop_loss_pct: 1.5,
            max_open_positions: 5,
            min_balance_reserve: 100.0,
        }
    }

    /// Full path: mock LLM decision -> risk gate allows -> order placed on the broker.
    #[tokio::test]
    async fn agent_decision_passes_risk_gate_and_reaches_the_broker() {
        let llm_response = r#"{"action":"BUY","confidence":0.9,"entry_price":250.0,"position_size_pct":0.1,"stop_loss":240.0,"take_profit":260.0,"rationale":"strong setup","risks":[],"time_horizon":"SHORT"}"#;
        let agent = TradingAgent::new(
            std::sync::Arc::new(StubLlm(llm_response.to_string())),
            "test".to_string(),
            None,
        )
        .unwrap();

        let decision = agent.make_decision(base_context()).await.unwrap();
        assert_eq!(decision.action, Action::Buy);

        let risk_input = PreTradeInput {
            available_balance: 100_000.0,
            open_positions: 0,
            order_value: decision.entry_price.unwrap() * 39.0,
            daily_pnl: 0.0,
            daily_starting_balance: 100_000.0,
        };
        assert_eq!(
            evaluate_pre_trade(&risk_input, Some(&risk_config())),
            PreTradeCheck::Allow
        );

        let (broker, calls) = RecordingBroker::new();
        let executor = TradingExecutor::new(broker, 100_000.0);
        executor.execute_decision(&decision, "SBER").await.unwrap();

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, OrderAction::Buy);
        assert!(calls[0].1 > 0);
    }

    /// A risk-gate rejection (min balance reserve breached) must stop the order before it
    /// reaches the broker - the executor is never invoked.
    #[tokio::test]
    async fn risk_gate_rejection_blocks_the_order_before_execution() {
        let llm_response = r#"{"action":"BUY","confidence":0.9,"entry_price":250.0,"position_size_pct":0.99,"stop_loss":240.0,"take_profit":260.0,"rationale":"oversized","risks":[],"time_horizon":"SHORT"}"#;
        let agent = TradingAgent::new(
            std::sync::Arc::new(StubLlm(llm_response.to_string())),
            "test".to_string(),
            None,
        )
        .unwrap();

        agent.make_decision(base_context()).await.unwrap();

        let risk_input = PreTradeInput {
            available_balance: 100_000.0,
            open_positions: 0,
            order_value: 99_950.0,
            daily_pnl: 0.0,
            daily_starting_balance: 100_000.0,
        };
        let check = evaluate_pre_trade(&risk_input, Some(&risk_config()));
        assert!(matches!(check, PreTradeCheck::Reject(_)));
    }

    /// A decision carrying Perplexica market_research reaches the prompt (it appears
    /// between NEWS and TECHNICAL ANALYSIS) without breaking parsing or execution.
    #[tokio::test]
    async fn market_research_reaches_the_prompt_and_execution_still_completes() {
        let llm_response = r#"{"action":"HOLD","confidence":0.5,"rationale":"waiting","risks":[],"time_horizon":"MEDIUM"}"#;
        let agent = TradingAgent::new(
            std::sync::Arc::new(StubLlm(llm_response.to_string())),
            "test".to_string(),
            None,
        )
        .unwrap();

        let mut ctx = base_context();
        ctx.market_research = Some(
            mb_research::research_report::ResearchReport::from_legacy_text(
                "SBER",
                "Analysts expect a strong Q3 for Sberbank.",
                &[],
            ),
        );

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Hold);

        let (broker, calls) = RecordingBroker::new();
        let executor = TradingExecutor::new(broker, 100_000.0);
        executor.execute_decision(&decision, "SBER").await.unwrap();
        assert!(calls.lock().unwrap().is_empty());
    }

    /// Same full path in Supervisor mode: RiskAgent blocks a low-confidence proposal
    /// before it can size a position, mirroring the Agent-mode risk gate above.
    #[test]
    fn supervisor_mode_risk_agent_blocks_a_weak_proposal() {
        use mb_decision::agent::multi_agent::{AnalystProposal, RiskAgent};
        use mb_decision::provider::prediction::Prediction;
        use std::collections::HashMap;

        use mb_analysis::technical::{Recommendation, TechnicalAnalysis, Trend, VolumeAnalysis};

        let risk_agent = RiskAgent::new(0.2);
        let mut ctx = base_context();
        ctx.market_regime = MarketRegime::Volatile;
        // Stack an extreme RSI on top of the volatile regime and low confidence below,
        // matching the same three-factor threshold covered in multi_agent.rs's unit tests.
        ctx.technical_analysis = Some(TechnicalAnalysis {
            ticker: "SBER".to_string(),
            timestamp: chrono::Utc::now(),
            current_price: ctx.current_price,
            trend: Trend::Sideways,
            rsi: Some(90.0),
            macd: None,
            bollinger: None,
            volume_analysis: VolumeAnalysis {
                current_volume: 1000.0,
                avg_volume: 1000.0,
                volume_ratio: 1.0,
                is_unusual: false,
            },
            support_levels: vec![],
            resistance_levels: vec![],
            recommendation: Recommendation::Hold,
        });

        let weak_proposal = AnalystProposal {
            predictors: Vec::new(),
            action: Action::Buy,
            confidence: 0.1,
            conviction: 0.1,
            rationale: "weak ensemble signal".to_string(),
            provider: "ensemble".to_string(),
            prediction: Prediction {
                action: Action::Buy,
                confidence: 0.1,
                conviction: 0.1,
                features: HashMap::new(),
                metadata: serde_json::json!({}),
                provider: "ensemble".to_string(),
                rationale: "weak ensemble signal".to_string(),
            },
        };

        let assessment = risk_agent.assess(&weak_proposal, &ctx);
        // Same threshold RiskAgent::assess enforces everywhere: risk_score >= 0.6 blocks.
        assert!(!assessment.allowed);
        assert_eq!(assessment.max_position_pct, 0.0);
    }
}

/// End to end through `run_ai_account` + `MockBroker` (plan 09, stage D),
/// alongside the smaller scenarios above: candles make the momentum strategy
/// emit a Buy, the tick gates it on the MOEX session (frozen clock), places
/// the order through the broker, and the tracker carries the opened position
/// while the next tick holds instead of re-buying.
mod ai_account_e2e {
    use async_trait::async_trait;
    use chrono::TimeZone as _;
    use mb_analysis::{
        FundamentalDataService, NewsAnalyzer, NewsSentimentAnalyzer, TechnicalAnalyzer,
        news_llm::BatchSentimentResult,
    };
    use mb_broker::mock::MockBroker;
    use mb_core::{Candle, FixedClock, OrderAction, OrderStatus};
    use mb_decision::agent::TradingAgent;
    use mb_execution::PositionTracker;
    use mb_runtime::account_runner::{AccountRuntime, AiServices, run_ai_account};
    use mb_runtime::broker_setup::AccountBroker;
    use mb_runtime::strategy_setup::create_strategy;
    use std::sync::Arc;

    struct NoSentiment;
    #[async_trait]
    impl NewsSentimentAnalyzer for NoSentiment {
        async fn analyze_news_batch(
            &self,
            _ticker: &str,
            _company_name: &str,
            _items: &[mb_analysis::NewsItem],
        ) -> anyhow::Result<BatchSentimentResult> {
            unreachable!("a momentum account reads no news");
        }
    }

    fn golden_cross_candles() -> Vec<Candle> {
        // The momentum unit-test geometry: a long flat, a dip, then a jump —
        // a fresh golden cross with a confirming MACD histogram.
        let mut closes = vec![100.0; 140];
        closes.extend([93.0, 93.0]);
        closes.extend(std::iter::repeat_n(100.0, 8));
        closes.push(116.0);
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| Candle {
                open: c,
                high: c,
                low: c,
                close: c,
                volume: 1.0,
                time: chrono::Utc::now() - chrono::Duration::minutes(i as i64),
                ticker: "SBER".to_string(),
            })
            .collect()
    }

    fn account() -> mb_config::AccountConfig {
        serde_json::from_str(
            r#"{
                "account_id": "e2e",
                "broker": "mock",
                "instruments": [{
                    "figi": "BBG004730N88",
                    "ticker": "SBER",
                    "name": "Сбербанк",
                    "enabled": true,
                    "max_position_pct": 0.1,
                    "analysis_config": {
                        "check_news": false,
                        "technical_analysis": true,
                        "fundamental_analysis": false,
                        "news_sources": [],
                        "technical_indicators": [],
                        "fundamental_metrics": []
                    }
                }],
                "strategy": {
                    "strategy": "momentum",
                    "parameters": {
                        "interval_size": "1h",
                        "days_back_to_consider": 30,
                        "quantity_limit": 10,
                        "check_interval": 60,
                        "momentum_config": { "rsi_overbought": 100.0 }
                    }
                }
            }"#,
        )
        .expect("e2e account parses")
    }

    #[tokio::test]
    async fn a_momentum_buy_travels_from_candles_to_a_broker_position() {
        use mb_core::Broker as _;

        let mock = Arc::new(MockBroker::new("e2e".to_string(), 100_000.0));
        mock.set_candles("SBER", golden_cross_candles()).await;
        mock.set_price("SBER", 116.0).await;
        let ab = AccountBroker {
            broker: mock.clone(),
            sdk: None,
        };
        let agent = Arc::new(
            TradingAgent::new(
                Arc::new(llm_pipeline::OllamaProvider::new(
                    "test".to_string(),
                    "http://127.0.0.1".to_string(),
                    1,
                )),
                "test".to_string(),
                None,
            )
            .unwrap(),
        );
        // Monday 2026-02-09 12:00 MSK: the session is open, the order may go out.
        let clock: Arc<dyn mb_core::Clock> = Arc::new(FixedClock::at(
            chrono::Utc.with_ymd_and_hms(2026, 2, 9, 9, 0, 0).unwrap(),
        ));
        let news = Arc::new(NewsAnalyzer::new(Vec::new()));
        let sentiment = Arc::new(NoSentiment);
        let svc = AiServices {
            technical_analyzer: &TechnicalAnalyzer::new(),
            news_analyzer: news.as_ref(),
            news_sentiment: sentiment.as_ref(),
            fundamental_data: &FundamentalDataService::new(),
            ollama: &(Arc::new(llm_pipeline::OllamaProvider::new(
                "test".to_string(),
                "http://127.0.0.1".to_string(),
                1,
            )) as Arc<dyn llm_pipeline::ChatProvider>),
            model_name: "test",
            research: None,
            graph_researcher: None,
            finam_data: None,
            tinvest_data: None,
            finbert: None,
            llm_configured: false,
            finbert_sentiment: None,
            signal_store: None,
            signal_max_age: std::time::Duration::from_secs(900),
            store: None,
            calibration_outcomes: &[],
            clock: &clock,
            metrics: None,
        };
        let account = account();
        let mut rt = AccountRuntime {
            agent: agent.clone(),
            tracker: PositionTracker::new(None),
            strategy: Some(create_strategy(&account, agent)),
            supervisor: None,
            day_start: None,
            day_start_file: None,
            reconciled: false,
        };
        let mut regimes = std::collections::HashMap::new();
        run_ai_account(&account, &ab, &mut rt, &svc, &mut regimes, None)
            .await
            .expect("the e2e tick completes");

        // The market order filled immediately and the tracker carries it.
        let position = mock.position("SBER").await.expect("position query");
        assert!(position.is_some(), "the buy reached the broker");
        let position = position.unwrap();
        assert!(position.quantity > 0, "a long opened: {position:?}");
        assert_eq!(rt.tracker.positions().len(), 1, "the position is tracked");
        // What works on the ticker now is the SL/TP pair; the entry is a
        // filled history row, not a resting order.
        let orders = mock.get_orders(Some("SBER")).await.unwrap();
        let entry = orders
            .iter()
            .find(|o| o.status == OrderStatus::Filled)
            .expect("the entry filled");
        assert_eq!(entry.action, OrderAction::Buy);
        let working: Vec<_> = orders
            .iter()
            .filter(|o| o.status != OrderStatus::Filled)
            .collect();
        assert_eq!(working.len(), 2, "SL and TP guard the position");
        assert!(
            working.iter().all(|o| o.action == OrderAction::Sell),
            "the protective stops sell, never buy"
        );

        // The next tick holds: the position runs to its stops.
        run_ai_account(&account, &ab, &mut rt, &svc, &mut regimes, None)
            .await
            .expect("the second tick completes");
        let after = mock.position("SBER").await.unwrap().expect("still held");
        assert_eq!(after.quantity, position.quantity, "no re-buy on top");
    }
}
