# Tasks

## 1. Зависимости

- [x] 1.1 `t-invest-sdk` 0.17.0 → 0.18.0: обновить, собрать, поправить изменения API

## 2. Core-типы

- [x] 2.1 `OrderType` += `Stop`, `StopLimit`; валидация спеки (стоп-исполнение — через
  `place_stop_order`/mock); обработка новых вариантов в брокерах (tinkoff/finam/finam_mcp/
  t_invest_mcp/mock), `order_execution`, `backtest`
- [x] 2.2 `OrderResponse.commission: f64` (+ обновить все конструкторы; backtest проставляет
  фактическую)
- [x] 2.3 `BrokerKind::Finam` (as_str "finam") + finam-брокер возвращает его; обновить тесты

## 3. Калибровка и супервайзер

- [x] 3.1 `calibration.rs`: per-provider истории (confidence, correct), Platt-фит (log-loss,
  градиентный спуск), `calibrate(provider, raw)` с passthrough при < MIN_SAMPLES, кэш фита,
  тесты: overconfident → ниже, underconfident → выше, независимость провайдеров, passthrough
- [x] 3.2 Супервайзер применяет `calibrate()` к proposal.confidence перед решением
- [x] 3.3 `RiskAgent`: max-loss проверка (stop-loss риск vs max_loss_pct), balance-reserve,
  win-rate провайдера из DecisionMemory (<40% → +, >60% → −, min 10 записей), компоненты
  в `RiskAssessment.components`, кламп score [0,1]; тесты по сценариям спеки
- [x] 3.4 Супервайзер-feasibility: Buy при балансе < одной бумаги → Hold, Sell без позиции
  → Hold; тесты
- [x] 3.5 `AnalystProposal.predictors: Vec<PredictorOutput>` (name/action/confidence/weight/
  reasoning) из ensemble-фич; few-shot примеры из DecisionMemory в LLM-промпт
  (`PredictionContext.memory_examples`); тесты

## 4. Стратегии

- [x] 4.1 `momentum`: переписать на MA-crossover (golden/death) + RSI-гейт + MACD
  N-bar confirmation; `MomentumConfig` (fast_ma/slow_ma/rsi_period/overbought/oversold/
  macd_fast/slow/signal/confirmation_bars) в `StrategyParameters.momentum_config`
  (serde default); confidence: cross-only < 0.5, всё выровнено > 0.8; тесты сценариев спеки
- [x] 4.2 `mean_reversion`: RSI-гейт (oversold/overbought) + z-score фильтр
  (`MeanReversionConfig`: bb_period/bb_std_dev/rsi_period/overbought/oversold/lookback/
  z_score_threshold); confidence по выравниванию (> 0.85 при полном), z-экстремальность
  повышает; тесты
- [x] 4.3 `interval`: переписать на расписание (`IntervalConfig`: interval_seconds/action/
  quantity/order_type; `StrategyParameters.interval_config`); monotonic Instant, кэш
  последнего исполнения; закрытый MOEX → отложить до открытия сессии (TradingCalendar);
  `order_type` через metadata → `signal_to_decision` → `TradingDecision.order_type` →
  execution; тесты (интервал, дрифт часов, перенос на открытие)
- [x] 4.4 `multi`: health-monitoring — счётчик последовательных ошибок на суб-стратегию,
  после N подряд (default 3) исключение из голосования + перераспределение весов,
  возврат после успешного cooldown; `adjust_weight()` для перф-подстройки; тесты

## 5. Mock-брокер

- [x] 5.1 `MockScenario`: price_series (шаг на market-data вызов), fill_mode
  Immediate/Delayed(k)/Partial(f), error_rate, seed (xorshift64*), spread_bps; детерминизм
  при одном seed
- [x] 5.2 Resting limit-ордера: New до пересечения цены; fill при `set_price`/`advance_days`;
  стоп-заявки (`place_stop_order`) с триггером по stop/limit цене; виртуальное время
  (`advance_days` двигает окно свечей и created_at); тесты

## 6. Мелкие расхождения

- [x] 6.1 `DecisionMemory::ticker_win_rate(ticker, n)` + `confidence_bins()` (10 корзин
  по recorded confidence); тесты
- [x] 6.2 Фильтр `get_orders(Some(instrument))` в finam и mock (клиентская фильтрация
  по bare-тикеру); тесты
- [x] 6.3 `position_manager`: не затирать `client_order_id` из OrderRequest
- [x] 6.4 LLM-гейт: rule-based/Ai без `use_llm` и без `llm_config` → `make_rule_based_decision`
  без вызова LLM
- [x] 6.5 Дашборд `/api/status`: брокеры (имена/kind), активные стратегии, режим (sandbox/
  production) по спеке; тесты формы ответа
- [x] 6.6 Grid: противоположная заявка после fill — на соседнем уровне (не на том же);
  рецентринг при выходе цены за [lower_price, upper_price]; тесты

## 7. Проверка

- [x] 7.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test -p trader-bot`
  — зелёные; smoke-запуск на mock-конфиге с каждой стратегией (momentum/mean_reversion/
  interval/multi) без паник
- [x] 7.2 Проверить выполнение планов: `plans/README.md` статусы vs реальность
  (01–05 закрыты, 06 фазы 1–3, feature/finam-mcp-live отложен), `dashboard-data-endpoints`
  13/13, базовая спека 25/25 задач `[x]`; обновить счётчики тестов в README
