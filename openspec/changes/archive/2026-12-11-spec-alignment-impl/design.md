# Design

## Context

Спеки уже описывают целевое поведение; код расходится с ними. Правки сгруппированы так,
чтобы не ломать существующие конфиги и поведение аккаунтов без новых полей: все новые
config-структуры — `Option` с `serde(default)`, при отсутствии стратегия ведёт себя по
умолчаниям спеки; существующие юнит-тесты обновляются под новые правила генерации сигналов.

## Goals / Non-Goals

- Goals: поведение кода = сценарии из спек; обратная совместимость `account.json`; полная
  проверяемость unit-тестами на сценариях спек.
- Non-Goals: grid на `Broker`-trait, pairs-стат-арб, переименование `TimeHorizon` (см. proposal).

## Decisions

1. **Platt-калибровка — градиентный спуск по log-loss в памяти трекера.** Внешние
   ML-крейты не нужны: параметры `(a, b)` для `sigmoid(a * logit(conf) + b)` фитятся по
   историям `(confidence, correct)` per-provider (несколько сотен записей сходятся за сотни
   итераций). Фит ленивый при запросе `calibrate()` и кэшируется до следующего
   `record_outcome`; минимум выборки `MIN_SAMPLES = 30` → passthrough. Refit по требованию
   также exposes.
2. **Supervisor**: `calibrate()` применяется к `proposal.confidence` до решения;
   feasibility — по уже имеющимся в `DecisionContext` данным (`available_balance`,
   `current_position`, `current_price`): Buy при балансе меньше одной бумаги/лота → Hold,
   Sell без позиции → Hold; клампинг количества остаётся в order_sizing (уже есть).
3. **RiskAgent**: `DecisionMemory` передаётся `Arc<RwLock<…>>` из `SupervisorAgent::new`
   (раннер уже держит `agent.memory`). Проверки: stop-loss-риск позиции vs `max_loss_pct`,
   баланс после сделки vs `min_balance_reserve`, win-rate провайдера (порог 40%/60%,
   минимум 10 записей). Компоненты собираются в `RiskAssessment.components`, score клампится.
4. **Momentum/mean_reversion** — переписаны по спеке, но крестики MACD/MA считаются
   stateless из серии свечей (MA на последнем и предпоследнем баре) — `analyze(&self)`
   остаётся чистым. Конфиг-структуры — `serde(default)` поля в `StrategyParameters`.
5. **Interval** — расписание внутри `analyze` через `Instant` (monotonic) под `Mutex`
   (анализ вызывается из рантайма последовательно, lock короткий). Пока MOEX закрыт,
   сигнал не выдаётся и исполнение помечается отложенным; на первом тике после открытия
   сигнал выдаётся немедленно. `order_type` пробрасывается через metadata сигнала и
   `signal_to_decision` → `TradingDecision.order_type` (новое поле, default Limit) →
   execution.
6. **Mock-сценарии** — `MockScenario` с xorshift64* seed (без новых зависимостей),
   `fill_mode` (Immediate/Delayed(k)/Partial(f)), `error_rate`, `price_series` (каждый
   вызов market-data двигает индекс), `spread_bps`, виртуальные часы `advance_days`.
   Лимитки/стопы живут в списке resting и проверяются при `set_price`/`advance`.
7. **OrderType::Stop/StopLimit** — добавлены в enum; `place_order` у брокеров возвращает
   понятную ошибку «используйте place_stop_order» (параметры стопа живут в
   `StopOrderRequest`), mock-брокер исполняет по своей спеке; backtest/replay маппит.

## Risks / Trade-offs

- Переписанный `interval` меняет поведение существующих аккаунтов с `strategy: "interval"`
  (было: RSI dip-buy; станет: расписание) — это и требует спека; в конфиге появится
  `interval_config`.
- Серия ошибок в суб-стратегии multi теперь отключает её — она сама вернётся после cooldown.
- Commission в `OrderResponse` = 0.0 у брокеров, которые не отдают комиссию в API ответе;
  backtest считает свою.
